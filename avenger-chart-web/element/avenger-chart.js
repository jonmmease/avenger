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
// statement of each frame, each frame that the page draws has one pass, which runs after the
// frame and nowhere else: the frames of events that waited, the tick, and one run of the graph,
// whose charts the next frame draws. Otherwise the page ticks the graph at the time that the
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
/** Whether the page warned that its library runs no graphs. */
let graphless = false;

/**
 * Loads the library and the fonts of `options`, and defines `<avenger-chart>`. A second call
 * returns the first one's promise. `options` holds:
 *
 * - `glue`: the URL of wasm-bindgen's module of the library, `avenger_chart_web.js`, or
 *   `avenger_query_web.js` for a page whose elements draw from graphs.
 * - `wasm`: the URL of the library's WebAssembly module, `.wasm`, or `.wasm.gz` as gzip.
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
  if (!new URL(url, document.baseURI).pathname.endsWith(".gz")) return response.body;
  return response.body.pipeThrough(new DecompressionStream("gzip"));
}

async function load() {
  const glue = await import(new URL(config.glue, document.baseURI).href);
  // The module compiles while it downloads and decompresses.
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

/**
 * The groups of the page, whose elements share their selections and their variables: the elements
 * of one graph, by the URL of its file, and the elements that name one `group`, by its name. Each
 * holds its elements, the last change of each selection, and the last change of each variable. A
 * graph's group also holds its decoded graph and the charts of its last run once it loads,
 * whether a run or a push is in progress or a run is due again, the frames of events that wait
 * for the graph, whether a tick waits for it, the time of its latest tick, what stops the ticks
 * of its schedules while they run, and whether the page runs one pass in each of its frames, as
 * it does while the graph wants a tick at each frame.
 */
const groups = new Map();

/** The group of the key `key`, which `element` joins. */
function join(key, element) {
  let group = groups.get(key);
  if (!group) {
    group = {
      elements: new Set(),
      graph: undefined,
      charts: [],
      selections: new Map(),
      variables: new Map(),
      running: false,
      again: false,
      warm: false,
      frames: [],
      tick: false,
      ticked: undefined,
      stop: undefined,
      framed: false,
    };
    groups.set(key, group);
  }
  group.elements.add(element);
  return group;
}

/** The group of the graph that `element` names, which it joins, and which loads on first use. */
function graphOf(element) {
  const url = new URL(element.getAttribute("graph"), config.graphs ?? document.baseURI).href;
  const group = join(`graph ${url}`, element);
  group.loaded ??= (async () => {
    const response = await fetch(url);
    if (!response.ok) throw new Error(`cannot load ${url}: status ${response.status}`);
    group.graph = new library.ChartGraph(new Uint8Array(await response.arrayBuffer()));
    group.writes = new Set(group.graph.writes);
    group.charts = await group.graph.run();
    rememberState(group, group.charts);
  })();
  // The schedules of the graph tick while an element of the page shows it.
  group.loaded.then(
    () => schedule(group),
    () => {},
  );
  return group;
}

/**
 * Starts the ticks of `group`'s graph, or sets its next tick, as the graph wants its ticks now,
 * for its statements with `OPTIONS (every = ...)`, unless no element shows the graph. A tick
 * gives the graph the time of the page, `performance.now()`, and the graph runs the statements
 * that are due at that time. What the graph wants can change with a tick, so this runs again
 * after each one.
 *
 * While the graph wants a tick at each frame, each frame that the page draws has one pass, and
 * nothing else gives the graph an event or a tick: the frames of events wait for the pass, and a
 * period of milliseconds ends at the first frame at or after its time. The pass runs in a task
 * of its own after the frame, and not in the frame: the views draw the charts of a pass in the
 * next frame, so each frame draws one chart, where a pass in the frame draws its chart in that
 * frame or in none, by turns.
 *
 * Otherwise a timer ticks the graph at the time that it names, the earliest end of a period,
 * and about a frame after the tick before at the earliest, as for a period shorter than a frame
 * and for a tick that failed. The graph keeps the times of its periods, so a tick that runs
 * late does not delay the ticks after it, and a tick that the page missed is not made up.
 */
function schedule(group) {
  if (!group.graph || !group.elements.size) return;
  const framed = group.graph.ticksEachFrame;
  // The passes of the frames go on.
  if (framed && group.framed && group.stop) return;
  group.stop?.();
  group.stop = undefined;
  group.framed = framed;
  const tick = () => {
    group.tick = true;
    drain(group);
  };
  if (framed) {
    let request;
    let task;
    const step = () => {
      request = requestAnimationFrame(step);
      clearTimeout(task);
      task = setTimeout(tick, 0);
    };
    request = requestAnimationFrame(step);
    group.stop = () => {
      cancelAnimationFrame(request);
      clearTimeout(task);
    };
    return;
  }
  const next = group.graph.nextTick;
  if (next === undefined) return;
  const now = performance.now();
  const floor = group.ticked === undefined ? now : group.ticked + 16;
  // A timer of a part of a millisecond can end before its time, where no period has ended.
  const timer = setTimeout(tick, Math.ceil(Math.max(next, floor) - now));
  group.stop = () => clearTimeout(timer);
}

/**
 * Stops the ticks of `group`'s graph, as when its last element leaves the page, and drops the
 * frames of events and the tick that waited for a pass.
 */
function unschedule(group) {
  group.stop?.();
  group.stop = undefined;
  group.tick = false;
  if (group.framed) group.frames.length = 0;
  group.framed = false;
}

/**
 * Gives `group`'s graph the tick that waits, at the time of the page, after the frames of events
 * that waited, and tells whether a statement gave its variable another value or its table other
 * rows. The caller holds the group's run. The next tick follows what the graph wants after
 * this one, also after a tick that failed.
 */
async function takeTicks(group) {
  if (!group.tick) return false;
  group.tick = false;
  group.ticked = performance.now();
  try {
    return await group.graph.tick(group.ticked);
  } catch (error) {
    console.warn("avenger-chart: the graph did not run its schedules", error);
    return false;
  } finally {
    schedule(group);
  }
}

/**
 * Gives a change of `from`'s selections and variables to the other elements of its group, which
 * restyle by the selections and show the values of the variables in their widgets, keeps it for
 * the elements that draw their first views later, and runs the group's graph again when the
 * change writes a selection or sets a variable that the graph reads.
 */
function changed(group, from, change) {
  // Only the graph can merge complete gesture snapshots with SQL contributions.
  const selections = change.selections.filter((name) => !group.writes?.has(name));
  for (const name of selections) group.selections.set(name, change.bytes);
  for (const name of change.variables) group.variables.set(name, change.bytes);
  if (selections.length || change.variables.length) {
    for (const other of group.elements) {
      if (other !== from) other.setState(change.bytes, { selections, modes: false, views: false });
    }
  }
  if (group.graph && (change.selections.length || change.variables.length)) {
    from.focusKey ??= nextFocus++;
    // A local clear can drop a SQL clause without changing any graph input.
    // Restore the origin even when the accepted bytes are unchanged.
    if (selections.length !== change.selections.length) from.resync = true;
    if (group.graph.change(change.bytes, from.focusKey)) rerun(group);
    else if (from.resync && group.charts.state) {
      from.view?.setState(group.charts.state, { variables: false, modes: false, views: false });
      from.resync = false;
    }
  }
}

/** Keep the accepted state even when no view is mounted. */
function rememberState(group, charts) {
  if (!charts.state) return;
  for (const name of group.writes) group.selections.set(name, charts.state);
}

/** The number of the next element that tells a graph its focus. */
let nextFocus = 1;

/**
 * Tells the graph of `group` the focus of `from`, the bytes of the focus message of its view, or
 * `undefined` for an element whose view went away. The graph keeps the latest focus, and only the
 * element that holds it clears it, so the report that the pointer left one element does not clear
 * the focus of the element that it entered. A new focus whose selection the graph reads runs the
 * graph once, which aggregates the rows that its queries filter by the selection into the cells
 * that the next runs read.
 */
function focused(group, from, bytes) {
  if (!group.graph) return;
  if (bytes === undefined && from.focusKey === undefined) return;
  from.focusKey ??= nextFocus++;
  try {
    if (group.graph.focus(from.focusKey, bytes)) warm(group);
  } catch (error) {
    console.warn("avenger-chart: the graph did not take a focus", error);
  }
}

/**
 * Runs `group`'s graph for its new focus, which changes no chart, so the run gives the elements
 * nothing. While a run is in progress, the run waits for it.
 */
async function warm(group) {
  if (group.running) {
    group.warm = true;
    return;
  }
  group.running = true;
  try {
    await group.graph.warm();
  } catch (error) {
    console.warn("avenger-chart: the graph did not run", error);
  } finally {
    group.running = false;
  }
  if (group.again) rerun(group);
  else if (!group.framed) drain(group);
}

/**
 * Gives the frames of events that wait in `group` to its graph, in their order and together, so
 * the graph's queries take their rows once, and tells whether one of them changed a table that
 * the queries read. The frames that arrive meanwhile follow, together too. The caller holds the
 * group's run.
 */
async function takeFrames(group) {
  let changed = false;
  while (group.frames.length) {
    try {
      changed = (await group.graph.push(group.frames.splice(0))) || changed;
    } catch (error) {
      // The graph can hold the frames before the one that it refused, so it runs again.
      changed = true;
      console.warn("avenger-chart: the graph did not take frames of events", error);
    }
  }
  return changed;
}

/**
 * Gives `group`'s graph the frames that wait and then the ticks that wait, unless a run or a
 * push is in progress, and runs the graph again when a frame changed a table that its queries
 * read or a tick changed a value. The run or the push in progress takes them when it ends, or,
 * in a group with one pass in each frame, they wait for the pass of the next frame. This is
 * that pass.
 */
async function drain(group) {
  if (group.running || (!group.frames.length && !group.tick)) return;
  group.running = true;
  let changed = false;
  try {
    changed = await takeFrames(group);
    changed = (await takeTicks(group)) || changed;
  } finally {
    group.running = false;
  }
  if (changed || group.again) rerun(group);
  else {
    if (group.warm) {
      group.warm = false;
      warm(group);
    }
    // What arrived meanwhile, in a group without a pass in each frame, which has no later pass
    // to wait for.
    if (!group.framed && (group.frames.length || group.tick)) drain(group);
  }
}

/**
 * Gives the frame `bytes` of the events of an element's view to the graph of `group`, after the
 * frames that wait: at once, or, in a group with one pass in each frame, in that pass.
 */
function pushed(group, bytes) {
  group.frames.push(bytes);
  if (!group.framed) drain(group);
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
 * Runs `group`'s graph, once more for each change that arrives meanwhile, for the frames of
 * events that arrive meanwhile and change a table that it reads, and for the ticks that arrive
 * meanwhile and change a value, and gives each element whose chart changed its new chart. In a
 * group with one pass in each frame, the frames and the ticks that arrive meanwhile wait for
 * the next pass. An element keeps the values of its widgets across the new chart, so a chart
 * that holds a widget beside the marks that read its variable keeps the widget's gesture.
 */
async function rerun(group) {
  if (group.running) {
    group.again = true;
    return;
  }
  group.running = true;
  try {
    do {
      group.again = false;
      let charts;
      try {
        charts = await group.graph.run();
      } catch (error) {
        // A newer gesture may already have corrected the invalid input.
        if (group.again) continue;
        throw error;
      }
      // A gesture overtook this render. Retry the inputs before taking another tick.
      if (!charts) {
        group.again = true;
        continue;
      }
      rememberState(group, charts);
      const restyled = charts.state && !same(charts.state, group.charts.state);
      for (const element of group.elements) {
        const index = Number(element.getAttribute("output") ?? 0);
        const bytes = charts[index];
        const replaced = bytes && !same(bytes, group.charts[index]);
        if (replaced) element.view?.setChart(bytes);
        if (charts.state && (replaced || restyled || element.resync)) {
          element.resync = false;
          element.view?.setState(charts.state, { variables: false, modes: false, views: false });
        }
      }
      group.charts = charts;
      if (!group.framed) {
        if (await takeFrames(group)) group.again = true;
        if (await takeTicks(group)) group.again = true;
      }
    } while (group.again);
  } catch (error) {
    console.warn("avenger-chart: the graph did not run", error);
  } finally {
    group.running = false;
  }
  // A focus that arrived during the runs, which ran with it, has its cells unless the last run
  // started before it.
  if (group.warm) {
    group.warm = false;
    warm(group);
  }
  // What arrived during a run that failed, in a group without a pass in each frame: the tick
  // of the graph's one timer, which sets the next one, must not wait for an event.
  if (!group.framed && (group.frames.length || group.tick)) drain(group);
}

/** Whether the byte arrays `a` and `b` hold the same bytes. */
function same(a, b) {
  if (!a || !b || a.length !== b.length) return false;
  for (let at = 0; at < a.length; at++) if (a[at] !== b[at]) return false;
  return true;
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
    if (this.group) focused(this.group, this, undefined);
    this.group?.elements.delete(this);
    if (this.group && !this.group.elements.size) unschedule(this.group);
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
    this.creating = this.create().finally(() => {
      this.creating = undefined;
    });
  }

  /** The bytes of the element's chart: its own, or the chart of its output of its graph. */
  async chartBytes() {
    const script = this.querySelector(`script[type="${CHART_TYPE}"]`);
    if (script) {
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
    await this.group.loaded;
    return this.group.charts[Number(this.getAttribute("output") ?? 0)] ?? undefined;
  }

  async create() {
    let bytes;
    try {
      bytes = await this.chartBytes();
    } catch (error) {
      console.warn("avenger-chart: the chart did not load", error);
      return;
    }
    if (!bytes) return;
    const schemes = config.colorSchemes;
    const transparent = schemes.length > 1;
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
          canvas.style.width = minWidth === undefined ? "100%" : `max(100%, ${Math.ceil(minWidth)}px)`;
          if (fills || height === undefined) return;
          this.laidOut = height;
          canvas.style.height = `${height}px`;
        },
        onChange: (change) => {
          if (this.group) changed(this.group, this, change);
          this.dispatchEvent(new CustomEvent("avenger-change", { detail: change, bubbles: true }));
        },
        onFocus: (focus) => {
          if (this.group) focused(this.group, this, focus.bytes);
          this.dispatchEvent(new CustomEvent("avenger-focus", { detail: focus, bubbles: true }));
        },
        // The view captures its events only for a graph that reads them.
        onEvents: this.group?.graph?.readsEvents ? (frame) => pushed(this.group, frame) : undefined,
      });
    } catch (error) {
      canvas.remove();
      this.reserve();
      console.warn("avenger-chart: the chart did not draw", error);
      return;
    }
    // The element left the screen, or the page, while its view was created.
    if (!this.wanted || !this.isConnected) {
      view.free();
      canvas.remove();
      this.reserve();
      return;
    }
    this.view = view;
    this.canvas = canvas;
    // The state of the last view, and the calls since, apply before the first frame shows. A first
    // view starts from the selections and the variables of its group, which changed before the
    // element joined it.
    try {
      // A run may have finished while ChartView.create waited for the device.
      const current = this.group?.charts[Number(this.getAttribute("output") ?? 0)];
      if (current && current !== bytes && !same(current, bytes)) view.setChart(current);
      if (this.saved) view.setState(this.saved);
      if (this.group) applyGroup(view, this.group);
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
    let script = this.querySelector(`script[type="${CHART_TYPE}"]`);
    if (!script) {
      script = document.createElement("script");
      script.type = CHART_TYPE;
      this.append(script);
    }
    script.textContent = encodeBase64(bytes);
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
