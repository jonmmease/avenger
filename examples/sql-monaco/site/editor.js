// Monaco and ChartView stay on the page. The language worker reads each edit
// while the query worker runs previews.
import { openProject } from "./lib/sql/client.mjs";

const MONACO = "https://cdn.jsdelivr.net/npm/monaco-editor@0.52.2/min";

// Monaco's workers load from the CDN through a script of the page's origin.
window.MonacoEnvironment = {
  getWorkerUrl() {
    const source = `self.MonacoEnvironment = { baseUrl: "${MONACO}/" };
importScripts("${MONACO}/vs/base/worker/workerMain.js");`;
    return URL.createObjectURL(new Blob([source], { type: "text/javascript" }));
  },
};

const status = document.getElementById("status");
const chartsElement = document.getElementById("charts");

function show(message, error = false) {
  status.textContent = message;
  status.classList.toggle("error", error);
}

async function bytes(url) {
  // The site's files change as the example builds, so each fetch checks the server's copy.
  const response = await fetch(url, { cache: "no-cache" });
  if (!response.ok) throw new Error(`cannot load ${url}: status ${response.status}`);
  return new Uint8Array(await response.arrayBuffer());
}

const loadMonaco = new Promise((resolve) => {
  window.require.config({ paths: { vs: `${MONACO}/vs` } });
  window.require(["vs/editor/editor.main"], () => resolve(window.monaco));
});

const manifest = await (await fetch("manifest.json")).json();
const library = await import("./lib/avenger_chart_web.js");
await library.default({ module_or_path: fetch("./lib/avenger_chart_web_bg.wasm", { cache: "no-cache" }) });
for (const font of manifest.fonts) library.addFonts(await bytes(font));

// The project's files: text for the scripts, the stylesheets, and the manifest, bytes for data.
const TEXT = /\.(sql|css|toml|qmd|m?js)$/;
const files = {};
for (const path of manifest.files) {
  files[path] = TEXT.test(path) ? new TextDecoder().decode(await bytes(`project/${path}`)) : await bytes(`project/${path}`);
}
show("Loading the project…");
let schemaChanged = () => {};
const report = error => {
  if (error.name !== "AbortError") show(String(error), true);
};
const project = await openProject("vega", files, {
  onError: report, onSchemas: () => schemaChanged(),
});
window.addEventListener("pagehide", event => { if (!event.persisted) project.close(); });
const monaco = await loadMonaco;

// The files that the editor edits: the scripts and modules, which avenger-sql-web analyzes, and
// the stylesheets, which style the charts.
const SCRIPT = /\.av\.sql$/;
const MODULE = /\.m?js$/;
const editable = manifest.files.filter((path) => SCRIPT.test(path) || MODULE.test(path) || path.endsWith(".css"));
// A script and a module have one extension, and the project gives each file its role.
const charts = new Set(project.chartScripts());
const modules = new Set(project.modules());

monaco.languages.register({ id: "avenger-sql", extensions: [".av.sql"] });
monaco.languages.setLanguageConfiguration("avenger-sql", {
  comments: { lineComment: "--", blockComment: ["/*", "*/"] },
  brackets: [
    ["(", ")"],
    ["[", "]"],
  ],
  autoClosingPairs: [
    { open: "(", close: ")" },
    { open: "[", close: "]" },
    { open: "'", close: "'", notIn: ["string"] },
  ],
});

const uri = (path) => monaco.Uri.parse(`file:///${path}`);
const pathOf = (model) => model.uri.path.slice(1);
const models = new Map();
for (const path of editable) {
  const language = SCRIPT.test(path) ? "avenger-sql" : MODULE.test(path) ? "javascript" : "css";
  models.set(path, monaco.editor.createModel(files[path], language, uri(path)));
}
const modelOf = (path) => models.get(path);

/** The Monaco range of `range`, a range of UTF-16 offsets of `model`. */
function rangeOf(model, range) {
  const start = model.getPositionAt(range.start);
  const end = model.getPositionAt(range.end);
  return new monaco.Range(start.lineNumber, start.column, end.lineNumber, end.column);
}

const tokensChanged = new monaco.Emitter();
let drawing = 0;
function changed(model) {
  drawing++;
  fixes.clear();
  const path = pathOf(model);
  if (SCRIPT.test(path) || MODULE.test(path)) project.setText(path, model.getValue()).catch(report);
  scheduleRefresh();
}

// Monaco ignores a cancelled provider result. Each query uses positions from
// the model version that was current when the request was sent.
async function language(method, model, position, ...extra) {
  const version = model.getVersionId();
  const args = position ? [model.getOffsetAt(position), ...extra] : [];
  try {
    const result = await project.language(method, pathOf(model), ...args);
    if (version === model.getVersionId()) return result;
  } catch (error) {
    if (error.name !== "AbortError") throw error;
  }
  throw Object.assign(new Error("Canceled"), { name: "Canceled" });
}

let refreshTimer;
function scheduleRefresh() {
  clearTimeout(refreshTimer);
  refreshTimer = setTimeout(refresh, 250);
}

/** The fixes of each marker, by its model and its range, which the quick fixes offer. */
const fixes = new Map();
const fixKey = (model, range) => `${pathOf(model)}:${range.startLineNumber}:${range.startColumn}:${range.endLineNumber}:${range.endColumn}`;

async function publishDiagnostics() {
  const results = await Promise.all([...models].filter(([path]) => SCRIPT.test(path))
    .map(async ([path, model]) => [model, await project.language("diagnostics", path)]));
  fixes.clear();
  for (const [model, diagnostics] of results) {
    const markers = diagnostics.map((found) => {
      let range = rangeOf(model, found.range);
      if (range.isEmpty()) range = new monaco.Range(range.startLineNumber, range.startColumn, range.endLineNumber, range.endColumn + 1);
      if (found.fixes.length) fixes.set(fixKey(model, range), found.fixes);
      return {
        severity: found.severity === "error" ? monaco.MarkerSeverity.Error : monaco.MarkerSeverity.Warning,
        message: found.help ? `${found.message}\n${found.help}` : found.message,
        source: found.source,
        startLineNumber: range.startLineNumber,
        startColumn: range.startColumn,
        endLineNumber: range.endLineNumber,
        endColumn: range.endColumn,
      };
    });
    monaco.editor.setModelMarkers(model, "avenger-sql", markers);
  }
}

// The chart script that the preview shows: the open file when it is a chart script, or the last
// one that was open.
let previewed = [...charts][0];
let views = [];

function styles() {
  const css = {};
  for (const [path, model] of models) if (path.endsWith(".css")) css[path] = model.getValue();
  return "styles/main.css" in css ? { entry: "styles/main.css", files: css } : null;
}

async function drawCharts() {
  if (!previewed) return;
  const current = ++drawing;
  const path = previewed;
  const next = [];
  try {
    const found = await project.charts(path);
    if (drawing !== current) return;
    const options = { styles: styles(), colorScheme: "light", fetchImages: false };
    if (views.length === found.length) {
      found.forEach((chart, index) => views[index].setChart(chart));
      views.forEach(view => view.setStyles(options.styles));
    } else {
      const canvases = [];
      for (const chart of found) {
        const canvas = document.createElement("canvas");
        canvas.style.width = "560px";
        canvas.style.height = "360px";
        canvas.style.visibility = "hidden";
        chartsElement.append(canvas);
        const view = await library.ChartView.create(canvas, chart, options)
          .finally(() => canvas.remove());
        next.push(view);
        canvases.push(canvas);
        if (current !== drawing) return;
      }
      views.forEach(view => view.free());
      chartsElement.replaceChildren(...canvases);
      canvases.forEach(canvas => { canvas.style.visibility = ""; });
      views = next.splice(0);
    }
    show(path + ": " + found.length + (found.length === 1 ? " chart" : " charts"));
  } catch (error) {
    if (drawing === current) report(error);
  } finally {
    next.forEach(view => view.free());
  }
}

schemaChanged = () => {
  tokensChanged.fire();
  publishDiagnostics().catch(report);
};

function refresh() {
  schemaChanged();
  void drawCharts();
}

const editor = monaco.editor.create(document.getElementById("editor"), {
  model: modelOf(previewed),
  theme: "avenger",
  automaticLayout: true,
  minimap: { enabled: false },
  fontSize: 13,
  "semanticHighlighting.enabled": true,
});
for (const model of models.values()) model.onDidChangeContent(() => changed(model));

// The file list, by role.
const nav = document.getElementById("files");
const buttons = new Map();
function open(path) {
  editor.setModel(modelOf(path));
  for (const [other, button] of buttons) button.classList.toggle("active", other === path);
  if (charts.has(path) && path !== previewed) {
    previewed = path;
    views.forEach((view) => view.free());
    views = [];
    chartsElement.replaceChildren();
    drawCharts();
  }
}
const roles = [
  ["Charts", (path) => charts.has(path)],
  ["Modules", (path) => modules.has(path)],
  ["Styles", (path) => path.endsWith(".css")],
];
for (const [role, test] of roles) {
  const heading = document.createElement("div");
  heading.className = "role";
  heading.textContent = role;
  nav.append(heading);
  for (const path of editable.filter(test)) {
    const button = document.createElement("button");
    button.textContent = path;
    button.onclick = () => open(path);
    buttons.set(path, button);
    nav.append(button);
  }
}

// A definition, a reference, or a peek in another file opens that file.
monaco.editor.registerEditorOpener({
  openCodeEditor(_source, resource, selection) {
    const path = resource.path.slice(1);
    if (!models.has(path)) return false;
    open(path);
    if (selection) {
      const range = monaco.Range.isIRange(selection) ? selection : monaco.Range.fromPositions(selection);
      editor.setSelection(range);
      editor.revealRangeInCenter(range);
    }
    return true;
  },
});

// The editor's requests, each by avenger-sql-web.
const COMPLETION = monaco.languages.CompletionItemKind;
function completionKind(kind) {
  if (kind.startsWith("Function")) return COMPLETION.Function;
  return (
    {
      Keyword: COMPLETION.Keyword,
      Column: COMPLETION.Field,
      RangeVariable: COMPLETION.Variable,
      Variable: COMPLETION.Variable,
      Field: COMPLETION.Property,
      Table: COMPLETION.Class,
      Query: COMPLETION.Class,
      Constant: COMPLETION.Constant,
      Parameter: COMPLETION.Property,
      EnumValue: COMPLETION.EnumMember,
      Type: COMPLETION.TypeParameter,
      Window: COMPLETION.Variable,
      Option: COMPLETION.Property,
      File: COMPLETION.File,
      Folder: COMPLETION.Folder,
    }[kind] ?? COMPLETION.Text
  );
}

monaco.languages.registerCompletionItemProvider("avenger-sql", {
  triggerCharacters: [".", ">", "(", ",", "'", "/"],
  async provideCompletionItems(model, position) {
    const found = await language("completions", model, position);
    if (!found) return { suggestions: [] };
    const range = rangeOf(model, found.range);
    return {
      suggestions: found.items.map((item) => ({
        label: item.label,
        kind: completionKind(item.kind),
        detail: item.detail ?? undefined,
        documentation: item.documentation ? { value: item.documentation } : undefined,
        insertText: item.insert,
        filterText: item.filter ?? undefined,
        sortText: item.sort,
        range,
      })),
    };
  },
});

monaco.languages.registerHoverProvider("avenger-sql", {
  async provideHover(model, position) {
    const found = await language("hover", model, position);
    return found ? { range: rangeOf(model, found.range), contents: [{ value: found.markdown }] } : null;
  },
});

monaco.languages.registerSignatureHelpProvider("avenger-sql", {
  signatureHelpTriggerCharacters: ["(", ","],
  signatureHelpRetriggerCharacters: [","],
  async provideSignatureHelp(model, position) {
    const found = await language("signatureHelp", model, position);
    if (!found || !found.signatures.length) return null;
    const active = found.signatures[found.active_signature];
    return {
      value: {
        signatures: found.signatures.map((form) => ({
          label: form.label,
          // An unmatched argument should leave the whole signature unhighlighted.
          activeParameter: form.active_parameter ?? -1,
          documentation: form.documentation ? { value: form.documentation } : undefined,
          parameters: form.parameters.map((parameter) => ({
            label: [parameter.start, parameter.end],
            documentation: parameter.documentation ? { value: parameter.documentation } : undefined,
          })),
        })),
        activeSignature: found.active_signature,
        activeParameter: active?.active_parameter ?? -1,
      },
      dispose() {},
    };
  },
});

monaco.languages.registerDefinitionProvider("avenger-sql", {
  async provideDefinition(model, position) {
    const found = await language("definition", model, position);
    const target = found && modelOf(found.path);
    return target ? { uri: target.uri, range: rangeOf(target, found.target) } : null;
  },
});

monaco.languages.registerReferenceProvider("avenger-sql", {
  async provideReferences(model, position) {
    return (await language("references", model, position))
      .filter((found) => models.has(found.path))
      .map((found) => ({ uri: uri(found.path), range: rangeOf(modelOf(found.path), found.range) }));
  },
});

monaco.languages.registerRenameProvider("avenger-sql", {
  async resolveRenameLocation(model, position) {
    try {
      const range = rangeOf(model, await language("prepareRename", model, position));
      return { range, text: model.getValueInRange(range) };
    } catch (error) {
      return { range: new monaco.Range(position.lineNumber, position.column, position.lineNumber, position.column), text: "", rejectReason: error.message ?? String(error) };
    }
  },
  async provideRenameEdits(model, position, name) {
    try {
      const renamed = await language("rename", model, position, name);
      return {
        edits: renamed.flatMap((file) =>
          file.edits.map((edit) => ({
            resource: uri(file.path),
            versionId: modelOf(file.path).getVersionId(),
            textEdit: { range: rangeOf(modelOf(file.path), edit.range), text: edit.text },
          })),
        ),
      };
    } catch (error) {
      return { edits: [], rejectReason: error.message ?? String(error) };
    }
  },
});

monaco.languages.registerDocumentFormattingEditProvider("avenger-sql", {
  async provideDocumentFormattingEdits(model) {
    return (await language("formatting", model)).map((edit) => ({ range: rangeOf(model, edit.range), text: edit.text }));
  },
});

monaco.languages.registerFoldingRangeProvider("avenger-sql", {
  async provideFoldingRanges(model) {
    return (await language("foldingRanges", model)).map((folding) => ({
      start: model.getPositionAt(folding.range.start).lineNumber,
      end: model.getPositionAt(folding.range.end).lineNumber,
      kind: folding.comment ? monaco.languages.FoldingRangeKind.Comment : undefined,
    }));
  },
});

const SYMBOL = monaco.languages.SymbolKind;
const symbolKinds = {
  Variable: SYMBOL.Variable,
  Table: SYMBOL.Class,
  View: SYMBOL.Interface,
  Schema: SYMBOL.Namespace,
  Function: SYMBOL.Function,
  Module: SYMBOL.Module,
  Query: SYMBOL.Object,
  Operator: SYMBOL.Operator,
};
function symbolOf(model, symbol) {
  return {
    name: symbol.name,
    detail: symbol.detail ?? "",
    kind: symbolKinds[symbol.kind] ?? SYMBOL.Object,
    tags: [],
    range: rangeOf(model, symbol.range),
    selectionRange: rangeOf(model, symbol.name_range),
    children: symbol.children.map((child) => symbolOf(model, child)),
  };
}
monaco.languages.registerDocumentSymbolProvider("avenger-sql", {
  async provideDocumentSymbols(model) {
    return (await language("symbols", model)).map((symbol) => symbolOf(model, symbol));
  },
});

monaco.languages.registerCodeActionProvider("avenger-sql", {
  provideCodeActions(model, _range, context) {
    const actions = [];
    for (const marker of context.markers) {
      const range = new monaco.Range(marker.startLineNumber, marker.startColumn, marker.endLineNumber, marker.endColumn);
      for (const fix of fixes.get(fixKey(model, range)) ?? []) {
        actions.push({
          title: fix.label,
          kind: "quickfix",
          diagnostics: [marker],
          isPreferred: true,
          edit: {
            edits: fix.edits.map((edit) => ({
              resource: model.uri,
              versionId: model.getVersionId(),
              textEdit: { range: rangeOf(model, edit.range), text: edit.text },
            })),
          },
        });
      }
    }
    return { actions, dispose() {} };
  },
});

// Semantic highlighting: the classes of avenger-sql-language's highlights, by Monaco's token types.
const TOKEN_TYPES = ["keyword", "comment", "string", "number", "operator", "variable", "parameter", "property", "type", "function", "namespace", "enumMember", "macro"];
function tokenType(kind) {
  if (kind.startsWith("Typst")) return "string";
  if (kind.startsWith("Name(Function")) return "function";
  const type = {
    Keyword: "keyword",
    Comment: "comment",
    String: "string",
    EnumValue: "enumMember",
    Format: "macro",
    Uri: "string",
    Number: "number",
    QueryParameter: "parameter",
    Operator: "operator",
    "Name(Column)": "property",
    "Name(Table)": "type",
    "Name(Schema)": "namespace",
    "Name(Type)": "type",
    "Name(Alias)": "variable",
    "Name(Field)": "property",
    "Name(Window)": "variable",
    "Name(PatternVariable)": "variable",
    "Name(Query)": "type",
    "Name(Parameter)": "parameter",
    "Name(Variable)": "variable",
    "Name(RangeVariable)": "variable",
    "Name(Module)": "namespace",
    "Name(DatePart)": "enumMember",
    "Name(Option)": "parameter",
  }[kind];
  return type === undefined ? -1 : TOKEN_TYPES.indexOf(type);
}

monaco.languages.registerDocumentSemanticTokensProvider("avenger-sql", {
  onDidChange: tokensChanged.event,
  getLegend: () => ({ tokenTypes: TOKEN_TYPES, tokenModifiers: ["declaration"] }),
  async provideDocumentSemanticTokens(model) {
    const data = [];
    let lastLine = 0;
    let lastStart = 0;
    for (const highlight of (await language("highlights", model))) {
      const type = tokenType(highlight.kind);
      if (type < 0) continue;
      // A token spans one line, so a range over lines, such as a block comment, splits.
      let offset = highlight.range.start;
      while (offset < highlight.range.end) {
        const position = model.getPositionAt(offset);
        const lineEnd = model.getOffsetAt({ lineNumber: position.lineNumber, column: model.getLineMaxColumn(position.lineNumber) });
        const end = Math.min(highlight.range.end, lineEnd);
        const line = position.lineNumber - 1;
        const start = position.column - 1;
        if (end > offset) {
          data.push(line - lastLine, line === lastLine ? start - lastStart : start, end - offset, type, highlight.definition ? 1 : 0);
          lastLine = line;
          lastStart = start;
        }
        offset = lineEnd + 1;
      }
    }
    return { data: new Uint32Array(data) };
  },
  releaseDocumentSemanticTokens() {},
});

monaco.editor.defineTheme("avenger", {
  base: "vs",
  inherit: true,
  rules: [
    { token: "keyword", foreground: "8250df", fontStyle: "bold" },
    { token: "comment", foreground: "6e7781", fontStyle: "italic" },
    { token: "string", foreground: "0a3069" },
    { token: "number", foreground: "0550ae" },
    { token: "operator", foreground: "cf222e" },
    { token: "function", foreground: "6639ba" },
    { token: "type", foreground: "953800" },
    { token: "namespace", foreground: "953800" },
    { token: "property", foreground: "0550ae" },
    { token: "parameter", foreground: "116329" },
    { token: "variable", foreground: "1f2328" },
    { token: "enumMember", foreground: "0550ae" },
    { token: "macro", foreground: "0550ae" },
  ],
  colors: {},
});
monaco.editor.setTheme("avenger");

open(previewed);
refresh();
