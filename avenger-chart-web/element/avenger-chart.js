// The `<avenger-chart>` element: a chart that the WebAssembly library draws in a canvas, with the
// tools that the chart declares. Plain JavaScript, with no build step.
//
// A page calls `start(config)` once, which loads the library, adds the fonts, and defines the
// element, and every `<avenger-chart>` of the page then upgrades. An element holds its chart's
// bytes as base64 in an inner `<script type="application/vnd.avenger.chart+base64">`, and its
// `width` and `height` in CSS pixels, its chart's natural size, of which it takes less width on a
// narrower page:
//
//   <avenger-chart width="300" height="268">
//     <script type="application/vnd.avenger.chart+base64">…</script>
//   </avenger-chart>
//
// With the attribute `out-width`, the element takes the size that its container gives it: its
// width is a share of the width of its container, such as `out-width="100%"`, or a length in CSS
// pixels, such as `out-width="480"`, and its height is the height that its chart needs at that
// width, which its view reports after each layout. A plot without a size keeps the height of its
// styles, a plot that keeps its aspect grows with its width, and a wrap stands its panels in more
// rows in a narrower element. A panel of widgets with `out-width="100%"` fills the sidebar of a
// dashboard.
//
// In a card of a Quarto dashboard that fills, the element fills the card, with or without
// `out-width`: its chart lays out at the width and the height of the card. Where the card has no
// height of its own, as in a narrow window that stands the cards in a column, the element has the
// height of its `height`. In a row that flows and in a card that does not fill, it has the sizes
// of the paragraphs above.
//
// The attribute `fixed` names the dimensions that the element keeps at its `width` and its
// `height` in every container: `fixed="width"`, `fixed="height"`, or `fixed="width height"`.
//
// Without `out-width`, a chart of widgets alone still takes the height that its widgets need at
// the width of the element, whatever its `height`.
//
// A chart can need more width than the element has, as a plot of a fixed width does on a narrow
// page. The canvas then takes the width that the chart needs, which its view reports, and the
// element scrolls sideways.
//
// An element creates its view when it is within one screen of the screen, and frees it when it is
// farther than a screen and a half, and keeps the state of its selections, its variables, and its
// modes for its next view. Without a view, the element keeps the room of its chart, empty: the
// height of its `height`, or the height that its last view laid its chart out at. So does an
// element whose view cannot draw, as in a browser without WebGPU, with a warning in the console.
// Before `start` defines the element, it takes the room that the page's styles give it, so a page
// that loads the library late writes `style="display: block; height: …px"` on it.
//
// Once the element is defined, a page listens to the reader's changes as `avenger-change` events,
// whose `detail` is the view's change, `{ bytes, selections, variables, modes, settled }`, and
// updates the
// element with `setChart(bytes, options)`, `setState(bytes, parts)`, `setMode(name, on)`,
// `clearSelection(name)`, `resetViews()`, and `refitLayout()`, which apply at once or when the element's next view
// appears. `state(parts)` gives the bytes of the element's state: its selections, the values of
// its variables, its modes, and its views. The `reports` attribute picks the changes that the events carry: `settled`, by default,
// the changes when a gesture ends, or `every`, such as each move of a brush's drag.
//
// An element can take its chart from a document's graph instead of its own bytes: `graph` names the
// graph's file, relative to `start`'s `graphs`, and `output` the graph's output whose chart it
// draws. The elements of one graph share one decoded graph, their selections, and the variables
// that their widgets set: a change of one element's selections restyles the others at once, a
// widget that sets a variable moves its copies in the others, an element that draws its first
// view later starts from them, and when the graph reads the selection or the variable, as a
// chart filtered by `WHERE brush` or binned by `maxbins => bins` does, the graph runs again and
// each element whose chart changed draws its new chart with its views, its brushes, and the
// values of its widgets. Such an element reports every change, at most once in its tool's
// throttle during a gesture, unless its `reports` attribute says otherwise. When the pointer rests
// or presses on a plot whose selection the graph reads, a box that selects cells or a point
// selection, the element tells the graph the focus of its view, and the graph runs once to
// aggregate the rows that its queries filter by the selection into cells. Each move of the
// selection then reads those cells and not the rows, and that first run changes no chart. A page
// hears each focus as an `avenger-focus` event, whose `detail` is the view's focus,
// `{ bytes, selection }`.
// When a query of the graph reads the events of the document, each element of the graph captures
// the events of its view and gives their frames to the graph, which appends them to its log. The
// frames apply in their order, and wait while the graph runs. After the frames that change a
// table that the queries read, the graph runs again, as for a change.
// When the document has statements on a schedule, the elements of its graph tick it while one
// of them is in the page: each tick gives the graph the time of the page, and the graph runs the
// statements that are due at that time. While the graph wants a tick at each frame, as for a
// statement of each frame, the page signals the worker after drawing. While a pass runs,
// further signals coalesce. The next pass takes all waiting events, ticks once and runs
// the graph if needed. The page delivers changed outputs to the views on receipt. Otherwise the page ticks the graph at the time that the
// graph names.
// Graphs run in avenger-query-web's library, whose module holds this library's exports too. With
// avenger-chart-web's own library, an element of a graph draws nothing, and the page warns once.
//
// Elements with their own bytes share their selections and their variables without a graph when
// they name one `group`: a change of one element's selections restyles the others of its group,
// and a widget moves its copies there, as in the elements of a graph, with either library. An
// element that names a `graph` is of its graph's group.

const CHART_TYPE = "application/vnd.avenger.chart+base64";

/** The page's configuration, which `start` sets. */
let config;
/** The library, once it loads. */
let library;
let client;
/** Whether the page warned that its library runs no graphs. */
let graphless = false;

/**
 * Loads the library and the fonts of `options`, and defines `<avenger-chart>`. A second call
 * returns the first one's promise. `options` holds:
 *
 * - `glue`: the URL of wasm-bindgen's module of the library, `avenger_chart_web.js`, or
 *   `avenger_query_web.js` for a page whose elements draw from graphs.
 * - `wasm`: the URL of the library's WebAssembly module, `.wasm`, or `.wasm.gz` as gzip.
 * - `runtime`: URL of avenger-query.js, by default beside this module.
 * - `worker`: the same-origin module worker URL for graphs. Defaults to avenger-query-worker.js
 *   beside the query runtime, with the same version query.
 * - `fonts`: the URLs of the font files, the faces that `avenger-fonts` bundles first, in their
 *   order, then the page's own; a URL that ends in `.gz` is gzip.
 * - `imageBaseUrl`: directory URL for relative image paths. The `image-base-url` attribute
 *   overrides it for one element.
 * - `styles`: the project's stylesheets, `{ entry, files }`, or none.
 * - `colorSchemes`: `["light"]`, `["dark"]`, or `["light", "dark"]`. With one scheme, a chart
 *   draws in it on its background. With two, it draws on a transparent canvas and follows the
 *   `quarto-light` and `quarto-dark` classes of `body`, as Quarto's light and dark themes switch.
 * - `graphs`: the URL of the folder of the graphs' files that elements name with `graph`, the
 *   page's own URL by default.
 */
export function start(options) {
  if (!start.started) {
    config = { colorSchemes: ["light"], fonts: [], ...options };
    start.started = load().then(() => {
      // With two schemes, the charts follow the scheme of the page.
      if (config.colorSchemes.length > 1) {
        new MutationObserver(() => connected.forEach((element) => element.schemeChanged())).observe(
          document.body,
          { attributes: true, attributeFilter: ["class"] },
        );
      }
      if (!customElements.get("avenger-chart")) customElements.define("avenger-chart", AvengerChart);
    });
    start.started.catch((error) => console.warn("avenger-chart: the library did not load", error));
  }
  return start.started;
}

/** The response of `url`, decompressed when its name ends in `.gz`. */
async function fetchBody(url) {
  const response = await fetch(url);
  if (!response.ok) throw new Error(`cannot load ${url}: status ${response.status}`);
  const body = response.body ?? new Blob([await response.arrayBuffer()]).stream();
  if (!new URL(url, document.baseURI).pathname.endsWith(".gz")) return body;
  return body.pipeThrough(new DecompressionStream("gzip"));
}

async function load() {
  const glue = await import(new URL(config.glue, document.baseURI).href);
  if (glue.ChartGraph) {
    const runtime = new URL("./avenger-query.js", import.meta.url);
    runtime.search = new URL(import.meta.url).search;
    const { createClient } = await import(config.runtime ? new URL(config.runtime, document.baseURI).href : runtime.href);
    client = await createClient(config);
    library = client.library;
    return;
  }
  const wasm = new Response(await fetchBody(config.wasm), {
    headers: { "Content-Type": "application/wasm" },
  });
  await glue.default({ module_or_path: wasm });
  const fonts = await Promise.all(
    config.fonts.map(async (url) => new Uint8Array(await new Response(await fetchBody(url)).arrayBuffer())),
  );
  for (const font of fonts) glue.addFonts(font);
  library = glue;
}

/** The scheme of the page: dark while `body` has `quarto-dark`. */
function pageScheme() {
  return document.body.classList.contains("quarto-dark") ? "dark" : "light";
}

/**
 * The observers that mark an element near the screen when it is within one screen of it, so its
 * chart has drawn when it arrives, and far when it is farther than a screen and a half.
 */
const near = new IntersectionObserver(
  (entries) =>
    entries.forEach((entry) => {
      if (entry.isIntersecting) entry.target.setNear(true);
    }),
  { rootMargin: "100%" },
);
const far = new IntersectionObserver(
  (entries) =>
    entries.forEach((entry) => {
      if (!entry.isIntersecting) entry.target.setNear(false);
    }),
  { rootMargin: "150%" },
);

/** The connected elements, which a change of revealjs's slide or of the page's scheme updates. */
const connected = new Set();
// revealjs lays every slide out in one place and shows one, so an element of another slide counts
// as near the screen. A change of slide decides again which elements hold views.
document.addEventListener("slidechanged", () => connected.forEach((element) => element.update()));
document.addEventListener("ready", () => connected.forEach((element) => element.update()));

function frame() {
  return new Promise((resolve) => requestAnimationFrame(() => resolve()));
}

// The element shares a session by resolved URL and retains it across remounts.
const groups = new Map();
let nextFocus = 1;

function join(key, element) {
  let group = groups.get(key);
  if (!group) {
    group = { elements: new Set(), selections: new Map(), variables: new Map() };
    groups.set(key, group);
  }
  group.elements.add(element);
  return group;
}

function report(group, phase, recoverable, elements = group.elements) {
  const message = "graph " + phase + " failed";
  console.warn("avenger-chart: " + message);
  const url = new URL(group.url);
  const graph = url.protocol === "http:" || url.protocol === "https:" ? url.pathname : url.protocol;
  for (const element of [...elements]) {
    element.dispatchEvent(new CustomEvent("avenger-graph-error", {
      bubbles: true, detail: { graph, phase, message, recoverable },
    }));
  }
}

function graphOf(element) {
  const url = new URL(element.getAttribute("graph"), config.graphs ?? document.baseURI).href;
  const group = join("graph " + url, element);
  if (!group.session) {
    group.url = url;
    group.session = client.connect(url,
      (...args) => update(group, ...args),
      (phase, recoverable) => report(group, phase, recoverable));
  } else if (group.session.failed) {
    report(group, group.session.failed, false, [element]);
  } else if (group.elements.size === 1) {
    group.session.setActive(true);
  }
  return group;
}

function update(group, slots, order, restyled, restore, activation) {
  for (const element of [...group.elements]) {
    const index = element.output();
    if (element.group !== group) continue;
    const bytes = slots.has(index) && order > element.override && group.session.charts[index];
    if (!element.view) {
      if (!bytes) continue;
      if (element.wanted && element.waitingForChart) element.approach();
      if (element.creating) element.replacement = bytes;
      continue;
    }
    if (bytes) applyChart(element, bytes, activation && activation.origin === element.inputKey ? activation.interaction : undefined);
    if (bytes || restyled || restore?.has(element.focusKey)) {
      try {
        group.session.applyState(element.view);
      } catch {
        report(group, "view", true, [element]);
      }
    }
  }
}

function applyChart(element, bytes, interaction) {
  try {
    element.view.setChart(bytes, interaction === undefined ? undefined : { interaction });
  } catch {
    report(element.group, "view", true, [element]);
  }
}

function changed(group, from, change) {
  const bytes = change.bytes.slice();
  // SQL-written selections are shared only after the graph merges the
  // originating view's gesture with the other views and the SQL clauses.
  const local = change.selections.filter(name => !group.session?.writes.has(name));
  for (const name of local) group.selections.set(name, bytes);
  for (const name of change.variables) group.variables.set(name, bytes);
  if (local.length || change.variables.length) {
    for (const other of group.elements) {
      if (other !== from) other.view?.setState(bytes, { selections: local, modes: false, views: false });
    }
  }
  if (group.session && (change.selections.length || change.variables.length)) {
    from.focusKey ??= nextFocus++;
    group.session.change(bytes, from.focusKey, local.length !== change.selections.length);
  }
}

function focused(group, from, bytes) {
  if (!group.session || (bytes === undefined && !from.focused)) return;
  from.focusKey ??= nextFocus++;
  from.focused = bytes !== undefined;
  group.session.focus(from.focusKey, bytes);
}

/**
 * Applies to `view` the last change of each selection and of each variable of `group`: of each
 * change, only the selection or the variable that it wrote last, since a change holds everything
 * that its gesture wrote.
 */
function applyGroup(view, group) {
  for (const [name, bytes] of group.selections) {
    view.setState(bytes, { selections: [name], variables: false, modes: false, views: false });
  }
  for (const [name, bytes] of group.variables) {
    view.setState(bytes, { selections: false, variables: [name], modes: false, views: false });
  }
}

/**
 * Applies a call of `setState`, `setMode`, `clearSelection`, `resetViews`, or `refitLayout` to
 * `view`.
 */
function apply(view, call) {
  if (call.state) view.setState(call.state, call.parts);
  else if (call.mode !== undefined) view.setMode(call.mode, call.on);
  else if (call.clear !== undefined) view.clearSelection(call.clear);
  else if (call.reset) view.resetViews();
  else if (call.refit) view.refitLayout();
}

/** The base64 text of `bytes`. */
function encodeBase64(bytes) {
  if (bytes.toBase64) return bytes.toBase64();
  let text = "";
  for (let at = 0; at < bytes.length; at += 0x8000) {
    text += String.fromCharCode(...bytes.subarray(at, at + 0x8000));
  }
  return btoa(text);
}

/** The bytes of the base64 text `text`. */
function decodeBase64(text) {
  const clean = text.replace(/\s+/g, "");
  if (Uint8Array.fromBase64) return Uint8Array.fromBase64(clean);
  return Uint8Array.from(atob(clean), (char) => char.charCodeAt(0));
}

class AvengerChart extends HTMLElement {
  constructor() {
    super();
    this.view = undefined;
    this.canvas = undefined;
    this.creating = undefined;
    this.mount = 0;
    this.override = 0;
    /** Whether the element is near the screen, as the observers last said. */
    this.near = false;
    /** Whether the element wants a view: near the screen, and on the present slide of a deck. */
    this.wanted = false;
    /** The bytes of the state of the last view, which the next view applies. */
    this.saved = undefined;
    /**
     * The calls of `setState` and `setMode` since, in order, which the next view applies after it,
     * until a view has drawn and holds them in its state.
     */
    this.pending = [];
    /** Whether the view drew its first frame, after it applied the saved state and the calls. */
    this.drawn = false;
    /** The graph that the element takes its chart from, once it joins it. */
    this.group = undefined;
    /** The height that the last view reported for its chart's layout, or none. */
    this.laidOut = undefined;
  }

  connectedCallback() {
    this.style.display = "block";
    // The element scrolls sideways when its chart needs a canvas wider than it.
    this.style.overflowX = "auto";
    this.style.overflowY = "hidden";
    this.fit();
    connected.add(this);
    near.observe(this);
    far.observe(this);
  }

  static observedAttributes = ["width", "height", "out-width", "fixed"];

  attributeChangedCallback() {
    if (this.isConnected) this.fit();
  }

  /** Whether the element keeps `dimension`, `width` or `height`, at its attribute's size. */
  fixed(dimension) {
    return (this.getAttribute("fixed") ?? "").split(/\s+/).includes(dimension);
  }

  /**
   * The width of the element's output, from `out-width`: `{ share }`, a percentage of the width of
   * its container, or `{ pixels }`, a length in CSS pixels. None without the attribute, and for an
   * element whose width is fixed.
   */
  outWidth() {
    const text = this.getAttribute("out-width")?.trim();
    const number = Number.parseFloat(text);
    if (!(number > 0) || this.fixed("width")) return undefined;
    return text.endsWith("%") ? { share: number } : { pixels: number };
  }

  /**
   * Whether the element stands in a card of a Quarto dashboard that fills: the display of its
   * output is a container of items that fill, in the body of a card, and neither the body nor
   * the row or the column that holds the card flows, as q2 marks them.
   */
  inFillCard() {
    if (!this.parentElement?.classList.contains("html-fill-container")) return false;
    const body = this.closest(".card-body");
    if (!body || body.classList.contains("flow")) return false;
    return this.closest("[data-layout]")?.getAttribute("data-layout") !== "flow";
  }

  /** Whether the element takes the height of a card that fills, and not a height of its own. */
  fillsHeight() {
    return !this.fixed("height") && this.inFillCard();
  }

  /**
   * Whether the element takes the height that its chart needs at its width, which its view
   * reports: with `out-width`, unless its height is fixed or a card gives it one.
   */
  freeHeight() {
    return Boolean(this.outWidth()) && !this.fixed("height") && !this.fillsHeight();
  }

  /**
   * Gives the element its width and its room. In a card that fills, the width is the width of the
   * card. With `out-width`, it is that share of the width of its container, or that length.
   * Otherwise it is the width of its `width`. A length is less in a narrower container, where the
   * chart lays out again at the width it gets. Where its container takes the width of its content,
   * as the toolbar of a dashboard does, a share gives the element the width of its `width`.
   */
  fit() {
    this.reserve();
    const out = this.outWidth();
    if (!this.fixed("width") && this.inFillCard()) {
      this.style.width = "100%";
      this.style.minWidth = "";
      this.style.maxWidth = "";
    } else if (out?.share) {
      this.style.width = `${this.size()[0]}px`;
      this.style.minWidth = `${out.share}%`;
      this.style.maxWidth = `${out.share}%`;
    } else {
      this.style.width = `${out?.pixels ?? this.size()[0]}px`;
      this.style.minWidth = "";
      this.style.maxWidth = "100%";
    }
  }

  disconnectedCallback() {
    connected.delete(this);
    this.group?.elements.delete(this);
    if (this.group?.url && !this.group.elements.size) this.group.session.setActive(false);
    // Clearing focus can dispatch immediately. Stop the last view's ticks first.
    if (this.group) focused(this.group, this, undefined);
    this.group = undefined;
    near.unobserve(this);
    far.unobserve(this);
    this.leave();
  }

  /**
   * The width of the element's `width`, and its height: the height that its last view reported
   * for its chart's layout, or its `height`.
   */
  size() {
    const width = Number(this.getAttribute("width")) || 300;
    const height = this.laidOut ?? (Number(this.getAttribute("height")) || 200);
    return [width, height];
  }

  setNear(near) {
    this.near = near;
    this.update();
  }

  /** Whether the element is on the present slide of a revealjs deck, or in no deck. */
  shown() {
    const slide = this.closest(".reveal .slides section");
    return !slide || slide.classList.contains("present");
  }

  /** Creates the element's view when it is near the screen and shown, and frees it otherwise. */
  update() {
    if (this.near && this.shown()) this.approach();
    else this.leave();
  }

  approach() {
    this.wanted = true;
    if (this.view || this.creating) return;
    const mount = this.mount;
    this.waitingForChart = false;
    this.replacement = undefined;
    this.creating = this.create(mount).finally(() => {
      this.creating = undefined;
      this.replacement = undefined;
      if (mount !== this.mount && this.wanted) this.approach();
    });
  }

  /** The bytes of the element's chart: its own, or the chart of its output of its graph. */
  async chartBytes() {
    const script = this.querySelector(`script[type="${CHART_TYPE}"]`);
    if (script && (script !== this.hostScript || !library.ChartGraph || !this.hasAttribute("graph"))) {
      // An element with its own bytes shares its selections with the elements of its `group`.
      if (!this.hasAttribute("graph") && this.hasAttribute("group")) {
        this.group ??= join(`group ${this.getAttribute("group")}`, this);
      }
      return decodeBase64(script.textContent);
    }
    if (!this.hasAttribute("graph")) return undefined;
    if (!library.ChartGraph) {
      if (!graphless) {
        graphless = true;
        console.warn("avenger-chart: the library runs no graphs, so its graphs' charts do not draw; load avenger-query-web");
      }
      return undefined;
    }
    this.group ??= graphOf(this);
    const group = this.group.session;
    // Keep an explicit chart across remounts until a later input changes
    // this slot. The inline script itself belongs to the host.
    if (script && !(group.updated[this.output()] > this.override)) {
      group.loaded.catch(() => {}); // graph errors already reach the element
      return decodeBase64(script.textContent);
    }
    if (!group.open) {
      try {
        await Promise.race([group.loaded, new Promise(resolve => { this.cancelLoad = resolve; })]);
      } finally {
        this.cancelLoad = undefined;
      }
    }
    return group.charts[this.output()] ?? undefined;
  }

  output() {
    return Number(this.getAttribute("output") ?? 0);
  }

  async create(mount = this.mount) {
    let bytes;
    try {
      bytes = await this.chartBytes();
    } catch (error) {
      console.warn("avenger-chart: the chart did not load", error);
      return;
    }
    if (mount !== this.mount || !this.wanted || !this.isConnected) return;
    if (!bytes) {
      this.waitingForChart = true;
      return;
    }
    const group = this.group;
    const current = () => mount === this.mount && this.group === group && this.isConnected;
    const schemes = config.colorSchemes;
    const transparent = schemes.length > 1;
    const inputKey = Symbol();
    const canvas = document.createElement("canvas");
    const [, height] = this.size();
    // The canvas takes the width of the element. In a card that fills, it takes the height of the
    // element too. Elsewhere it has the height of the chart, and the element the height of its
    // canvas.
    const fills = this.fillsHeight();
    const free = this.freeHeight();
    canvas.style.width = "100%";
    canvas.style.display = "block";
    if (fills) {
      canvas.style.position = "absolute";
      canvas.style.inset = "0";
      canvas.style.height = "100%";
    } else {
      canvas.style.height = `${height}px`;
      this.style.height = "";
    }
    this.append(canvas);
    let view;
    try {
      view = await library.ChartView.create(canvas, bytes, {
        imageBaseUrl: this.getAttribute("image-base-url") ?? config.imageBaseUrl,
        styles: config.styles ?? undefined,
        colorScheme: transparent ? pageScheme() : schemes[0],
        transparent,
        reports: this.getAttribute("reports") ?? (this.group ? "every" : "settled"),
        freeHeight: free,
        // The canvas takes the height that the chart needs at its width, which changes as the
        // width does: a wrap stands its panels in more rows, and the items of a check box list
        // stand in a row where they fit, and in a column where they do not. The view reports it
        // for every chart under a free height, and otherwise for a chart of widgets alone. A
        // chart that needs more width than the element has takes that width, and the element
        // scrolls.
        onLayout: ({ height, minWidth }) => {
          if (!current()) return;
          canvas.style.width = minWidth === undefined ? "100%" : `max(100%, ${Math.ceil(minWidth)}px)`;
          if (fills || height === undefined) return;
          this.laidOut = height;
          canvas.style.height = `${height}px`;
        },
        onChange: (change) => {
          if (!current()) return;
          if (this.group) changed(this.group, this, change);
          this.dispatchEvent(new CustomEvent("avenger-change", { detail: change, bubbles: true }));
        },
        onFocus: (focus) => {
          if (!current()) return;
          if (this.group) focused(this.group, this, focus.bytes);
          this.dispatchEvent(new CustomEvent("avenger-focus", { detail: focus, bubbles: true }));
        },
        // A host chart can draw before open tells us whether to keep events.
        onEvents: group?.session && group.session.readsEvents !== false ? (frame, interaction) => {
          if (current()) group.session.push(frame, inputKey, interaction);
        } : undefined,
      });
    } catch (error) {
      canvas.remove();
      this.reserve();
      console.warn("avenger-chart: the chart did not draw", error);
      return;
    }
    // The element left the screen, or the page, while its view was created.
    if (!this.wanted || !current()) {
      view.free();
      canvas.remove();
      this.reserve();
      return;
    }
    this.view = view;
    this.canvas = canvas;
    this.inputKey = inputKey;
    // The state of the last view, and the calls since, apply before the first frame shows. A first
    // view starts from the selections and the variables of its group, which changed before the
    // element joined it.
    if (this.replacement && this.replacement !== bytes) applyChart(this, this.replacement);
    if (!current()) return;
    try {
      if (this.saved) view.setState(this.saved);
      if (group) applyGroup(view, group);
      group?.session?.applyState(view);
      for (const call of this.pending) apply(view, call);
    } catch (error) {
      console.warn("avenger-chart: the saved state did not apply", error);
    }
    // The view draws its first frame.
    await frame();
    await frame();
    if (this.view !== view) return;
    // The view has applied the saved state and the calls, which its state now holds.
    this.drawn = true;
    this.pending = [];
  }

  /** Draws the element's chart in the page's scheme. */
  schemeChanged() {
    this.view?.setColorScheme(pageScheme());
  }

  leave() {
    this.mount++;
    this.cancelLoad?.();
    this.wanted = false;
    if (!this.view) return;
    // A view that has not drawn may not have applied the saved state and the calls yet, so they
    // stay for the next view.
    if (this.drawn) {
      try {
        this.saved = this.view.state();
        this.pending = [];
      } catch (error) {
        console.warn("avenger-chart: the state did not save", error);
      }
    }
    this.drawn = false;
    this.view.free();
    this.view = undefined;
    // A view that went away holds no focus.
    if (this.group) focused(this.group, this, undefined);
    this.canvas?.remove();
    this.canvas = undefined;
    this.reserve();
  }

  /**
   * Gives the element the room of its chart: the height of `size`, unless a canvas of a chart
   * outside a card that fills gives the element its height. In a card that fills, the element is
   * an item that fills the display of its output, a column of flexible items, from that height:
   * it takes the height of a card that has one, and keeps its own in a card without one.
   */
  reserve() {
    const fills = this.fillsHeight();
    this.classList.toggle("html-fill-item", fills);
    this.style.position = fills ? "relative" : "";
    if (fills || !this.querySelector("canvas")) this.style.height = `${this.size()[1]}px`;
  }

  /**
   * Replaces the element's chart with the chart message `bytes`, which its view draws now, with
   * `options` of `ChartView.setChart`, or its next view draws.
   */
  setChart(bytes, options) {
    // The view checks the bytes and the options first, so an error leaves the element as it was.
    this.view?.setChart(bytes, options);
    this.override = client?.order ?? 0;
    if (!this.view && this.creating) {
      this.mount++;
      // An explicit chart can draw even if the worker never finishes opening.
      this.cancelLoad?.();
    }
    let script = this.querySelector(`script[type="${CHART_TYPE}"]`);
    if (!script) {
      script = document.createElement("script");
      script.type = CHART_TYPE;
      this.append(script);
    }
    script.textContent = encodeBase64(bytes);
    this.hostScript = script;
    if (this.wanted && !this.view) this.approach();
    if (options?.selections === "reset") {
      this.saved = undefined;
      this.pending = this.pending.filter((call) => !call.state && call.clear === undefined);
    }
  }

  /**
   * The bytes of the state of the element's chart: its selections, the modes that are on, and its
   * views, or the parts of `parts`, as `ChartView.state` takes them. Without a view, it is the whole
   * state of the last view, without the calls since, or null before any view.
   */
  state(parts) {
    return this.view ? this.view.state(parts) : (this.saved ?? null);
  }

  /**
   * Applies a change message, such as `state()` or an event's `detail.bytes` of another chart, or
   * the parts of it that `parts` names, as `ChartView.setState` takes them.
   */
  setState(bytes, parts) {
    this.call({ state: bytes, parts });
  }

  /** Turns the chart's mode `name` on or off. */
  setMode(name, on) {
    this.call({ mode: name, on });
  }

  /** Clears the selection `name`. */
  clearSelection(name) {
    this.call({ clear: name });
  }

  /** Returns every scale of the chart to its fit. */
  resetViews() {
    this.call({ reset: true });
  }

  /**
   * Refits the layout of the chart, so each strip around its plots takes the size of its
   * content. Between refits the chart holds its layout, so its plots stay still.
   */
  refitLayout() {
    this.call({ refit: true });
  }

  /** Applies `call` to the view, and keeps it for the next view until a view has drawn. */
  call(call) {
    if (this.view) apply(this.view, call);
    if (!this.drawn) this.pending.push(call);
  }
}
