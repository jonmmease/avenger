// Appended to the classic wasm-bindgen bundle. Each worker owns one session.
const languageMethods = new Set([
  "diagnostics", "completions", "hover", "signatureHelp", "symbols", "highlights",
  "definition", "references", "prepareRename", "rename", "formatting", "foldingRanges",
]);

self.onmessage = async ({ data, ports }) => {
  self.onmessage = null;
  const [rpc] = ports;
  const { role, name, files, wasm, version } = data;
  const language = role === "language";
  let project;
  let tail = Promise.resolve();
  const fatal = () => rpc.postMessage({ fatal: true });
  // A trap during a later Rust future poll can leave its JS promise pending.
  self.onunhandledrejection = fatal;
  try {
    if (version !== 1 || (!language && role !== "query")) throw Error("Invalid worker role");
    await wasm_bindgen({ module_or_path: await wasm.arrayBuffer() });
    if (language) {
      project = await wasm_bindgen.SqlProject.language(name, files);
      if (data.schemas) project.applySchemas(data.schemas);
      rpc.postMessage({ ready: true, charts: project.chartScripts(), modules: project.modules() });
    } else {
      project = await wasm_bindgen.SqlQueries.open(name, files);
      rpc.postMessage({ ready: true });
    }
  } catch (error) {
    rpc.postMessage({ fatal: true, error: String(error) });
    return;
  }

  async function run({ id, method, args }) {
    try {
      let value;
      let transfers = [];
      if (language) {
        if (languageMethods.has(method)) value = project[method](...args);
        else if (method === "edit") await project.setText(...args);
        else if (method === "schemas") value = project.applySchemas(...args);
        else throw Error("Unknown language request");
      } else if (method === "load") {
        for (const [path, text] of args) await project.update(path, text);
        value = await project.schemas();
        transfers = [value.buffer];
      } else if (method === "preview") {
        value = await project.charts(...args);
        transfers = value.map(bytes => bytes.buffer);
      } else {
        throw Error("Unknown query request");
      }
      rpc.postMessage({ id, value }, transfers);
    } catch (error) {
      if (error instanceof WebAssembly.RuntimeError) throw error;
      rpc.postMessage({ id, error: String(error) });
    }
  }
  rpc.onmessageerror = fatal;
  rpc.onmessage = ({ data }) => {
    tail = tail.then(() => run(data)).catch(fatal);
  };
};
