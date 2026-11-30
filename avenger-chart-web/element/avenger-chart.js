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
// rows in a narrower element. Until the first layout, the element keeps the room of its `height`.
// A panel of widgets with `out-width="100%"` fills the sidebar of a dashboard.
//
// In a card of a Quarto dashboard that fills, the element fills the card, with or without
// `out-width`: its chart lays out at the width and the height of the card. In a row that flows and
// in a card that does not fill, it has the sizes of the paragraphs above.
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
// An element creates its view as it nears the screen and frees it as it leaves, and keeps the
// state of its selections, its variables, and its modes for its next view. Inside a Quarto figure or cell, it hides
// the chart's images once its canvas draws, and shows them again when the view goes away, so a
// page without WebGPU keeps its images. An element with `out-width`, or whose view laid its chart
// out at a height of its own, keeps its room when the view goes away, and its images stay hidden,
// since the page scales them to another size.
//
// Once the element is defined, a page listens to the reader's changes as `avenger-change` events,
// whose `detail` is the view's change, `{ bytes, selections, variables, modes, settled }`, and
// updates the
// element with `setChart(bytes, options)`, `setState(bytes, parts)`, `setMode(name, on)`,
// `clearSelection(name)`, and `resetViews()`, which apply at once or when the element's next view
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
// throttle during a gesture, unless its `reports` attribute says otherwise.
// Graphs run in avenger-query-web's library, whose module holds this library's exports too. With
// avenger-chart-web's own library, an element of a graph keeps its images, and the page warns once.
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

/** The observers that mark an element near the screen as it nears it, and far as it leaves. */
const near = new IntersectionObserver(
  (entries) =>
    entries.forEach((entry) => {
      if (entry.isIntersecting) entry.target.setNear(true);
    }),
  { rootMargin: "200px" },
);
const far = new IntersectionObserver(
  (entries) =>
    entries.forEach((entry) => {
      if (!entry.isIntersecting) entry.target.setNear(false);
    }),
  { rootMargin: "600px" },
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
 * graph's group also holds its decoded graph and the charts of its last run once it loads, and
 * whether a run is in progress or due again.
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
    group.charts = await group.graph.run();
  })();
  return group;
}

/**
 * Gives a change of `from`'s selections and variables to the other elements of its group, which
 * restyle by the selections and show the values of the variables in their widgets, keeps it for
 * the elements that draw their first views later, and runs the group's graph again when the
 * change writes a selection or sets a variable that the graph reads.
 */
function changed(group, from, change) {
  // The last change of each selection and of each variable.
  for (const name of change.selections) group.selections.set(name, change.bytes);
  for (const name of change.variables) group.variables.set(name, change.bytes);
  for (const other of group.elements) {
    if (other !== from) other.setState(change.bytes, { modes: false, views: false });
  }
  const wrote = change.selections.length || change.variables.length;
  if (group.graph && wrote && group.graph.change(change.bytes)) rerun(group);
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
 * Runs `group`'s graph, once more for each change that arrives meanwhile, and gives each element
 * whose chart changed its new chart. An element keeps the values of its widgets across the new
 * chart, so a chart that holds a widget beside the marks that read its variable keeps the
 * widget's gesture.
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
      const charts = await group.graph.run();
      for (const element of group.elements) {
        const index = Number(element.getAttribute("output") ?? 0);
        const bytes = charts[index];
        if (bytes && !same(bytes, group.charts[index])) element.setChart(bytes);
      }
      group.charts = charts;
    } while (group.again);
  } catch (error) {
    console.warn("avenger-chart: the graph did not run", error);
  } finally {
    group.running = false;
  }
}

/** Whether the byte arrays `a` and `b` hold the same bytes. */
function same(a, b) {
  if (!a || !b || a.length !== b.length) return false;
  for (let at = 0; at < a.length; at++) if (a[at] !== b[at]) return false;
  return true;
}

/** Applies a call of `setState`, `setMode`, `clearSelection`, or `resetViews` to `view`. */
function apply(view, call) {
  if (call.state) view.setState(call.state, call.parts);
  else if (call.mode !== undefined) view.setMode(call.mode, call.on);
  else if (call.clear !== undefined) view.clearSelection(call.clear);
  else if (call.reset) view.resetViews();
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
    this.hiddenOutputs = [];
    /** The bytes of the state of the last view, which the next view applies. */
    this.saved = undefined;
    /**
     * The calls of `setState` and `setMode` since, in order, which the next view applies after it,
     * until a view has drawn and holds them in its state.
     */
    this.pending = [];
    /** Whether `setChart` replaced the chart, whose images then show another chart. */
    this.replaced = false;
    /** Whether the view drew its first frame, after it applied the saved state and the calls. */
    this.drawn = false;
    /** Whether the element is an item that fills a card, while its view shows. */
    this.filling = false;
    /** The graph that the element takes its chart from, once it joins it. */
    this.group = undefined;
    /** The height that the last view reported for its chart's layout, or none. */
    this.laidOut = undefined;
    /** Whether a canvas of the element has shown in place of its images. */
    this.appeared = false;
  }

  connectedCallback() {
    // Until its canvas draws, the element takes no room, and the chart's images show.
    this.style.display = "block";
    this.style.height = "0";
    this.style.overflow = "hidden";
    this.fit();
    connected.add(this);
    near.observe(this);
    far.observe(this);
  }

  static observedAttributes = ["width", "out-width", "fixed"];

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
   * Gives the element its width. In a card that fills, it is the width of the card. With
   * `out-width`, it is that share of the width of its container, or that length. Otherwise it is
   * the width of its `width`. A length is less in a narrower container, where the chart lays out
   * again at the width it gets, as its image would shrink. Where its container takes the width of
   * its content, as the toolbar of a dashboard does, a share gives the element the width of its
   * `width`.
   */
  fit() {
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
        console.warn("avenger-chart: the library runs no graphs, so its graphs' charts stay images; load avenger-query-web");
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
      console.warn("avenger-chart: the chart stays an image", error);
      return;
    }
    if (!bytes) return;
    const schemes = config.colorSchemes;
    const transparent = schemes.length > 1;
    const canvas = document.createElement("canvas");
    const [, height] = this.size();
    // The canvas takes the width of the element. In a card that fills, it takes the height of the
    // element once the element shows, and the height of the chart until then.
    const fills = this.fillsHeight();
    const free = this.freeHeight();
    canvas.style.width = "100%";
    canvas.style.height = `${height}px`;
    canvas.style.display = "block";
    this.append(canvas);
    let view;
    try {
      view = await library.ChartView.create(canvas, bytes, {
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
      });
    } catch (error) {
      canvas.remove();
      console.warn("avenger-chart: the chart stays an image", error);
      return;
    }
    // The element left the screen, or the page, while its view was created.
    if (!this.wanted || !this.isConnected) {
      view.free();
      canvas.remove();
      return;
    }
    this.view = view;
    this.canvas = canvas;
    this.filling = fills;
    // The state of the last view, and the calls since, apply before the first frame shows. A first
    // view starts from the selections and the variables of its group, which changed before the
    // element joined it.
    try {
      if (this.saved) view.setState(this.saved);
      else if (this.group) applyGroup(view, this.group);
      for (const call of this.pending) apply(view, call);
    } catch (error) {
      console.warn("avenger-chart: the saved state did not apply", error);
    }
    // The view's first frame draws before the images give way to the canvas.
    await frame();
    await frame();
    if (this.view !== view) return;
    // The view has applied the saved state and the calls, which its state now holds.
    this.drawn = true;
    this.appeared = true;
    this.pending = [];
    this.style.height = "";
    // The element scrolls sideways when its chart needs a canvas wider than it.
    this.style.overflowX = "auto";
    this.style.overflowY = "hidden";
    this.hideImages();
    if (fills) this.fill(canvas);
  }

  /**
   * Makes the element an item that fills the display of its output, a column of flexible items of
   * a card, and gives `canvas` the size of the element.
   */
  fill(canvas) {
    this.classList.add("html-fill-item");
    this.style.position = "relative";
    canvas.style.position = "absolute";
    canvas.style.inset = "0";
    canvas.style.height = "100%";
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
    this.canvas?.remove();
    this.canvas = undefined;
    if (this.filling) {
      this.classList.remove("html-fill-item");
      this.style.position = "";
      this.filling = false;
    }
    // The images of a chart with `out-width`, and of a chart that its view laid out at a height
    // of its own, have another size than its canvas, as pictures that the page scales. So once
    // its canvas has shown, the element keeps its room in their place.
    const resized = this.laidOut !== undefined || this.outWidth() !== undefined;
    if (this.replaced || (this.appeared && resized)) {
      this.reserve();
    } else {
      this.style.height = "0";
      this.style.overflow = "hidden";
      this.showImages();
    }
  }

  /**
   * Keeps the room of the element's chart while it has no view, in place of its images, which
   * show another chart or have another size.
   */
  reserve() {
    const [, height] = this.size();
    this.style.height = `${height}px`;
    this.style.overflow = "hidden";
  }

  /**
   * Replaces the element's chart with the chart message `bytes`, which its view draws now, with
   * `options` of `ChartView.setChart`, or its next view draws. The images of the first chart stay
   * hidden after it.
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
    this.replaced = true;
    if (options?.selections === "reset") {
      this.saved = undefined;
      this.pending = this.pending.filter((call) => !call.state && call.clear === undefined);
    }
    if (!this.view) {
      this.hideImages();
      this.reserve();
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

  /** Applies `call` to the view, and keeps it for the next view until a view has drawn. */
  call(call) {
    if (this.view) apply(this.view, call);
    if (!this.drawn) this.pending.push(call);
  }

  /**
   * Hides the chart's images: each image of the element's figure, or of its Quarto cell, with the
   * wrapper that holds it, the image's ancestor just below the one that holds the element too, so
   * it hides the image's output whether q2 writes each output in its own `.cell-output-display`,
   * as an HTML page does, or a figure's outputs in one, as a dashboard does. Where neither a
   * figure nor a cell holds the element, the images are those of `imagesBefore`.
   */
  hideImages() {
    const scope = this.closest("figure") ?? this.closest(".cell");
    const images = scope ? scope.querySelectorAll("img") : this.imagesBefore();
    for (const image of images) {
      if (this.contains(image)) continue;
      let output = image;
      while (output.parentElement && !output.parentElement.contains(this)) output = output.parentElement;
      // An output that holds another element holds the images of that element's chart, as the
      // header of a dashboard's card holds the outputs of the cell of its toolbar, in one cell
      // with the card's own.
      if (output.querySelector("avenger-chart")) continue;
      if (output.style.display === "none") continue;
      output.style.display = "none";
      this.hiddenOutputs.push(output);
    }
  }

  /**
   * The images of the element's chart where no figure and no cell holds them with the element, as
   * in the sidebar or a toolbar of a dashboard, where q2 writes the outputs of every cell of the
   * section side by side: the images of the outputs just before the element's own output, back to
   * the output of another element, or to what is no output of an image.
   */
  imagesBefore() {
    const output = this.closest(".cell-output-display");
    const images = [];
    for (let before = output?.previousElementSibling; before; before = before.previousElementSibling) {
      const found = before.querySelectorAll("img");
      const stop = !before.classList.contains("cell-output-display") || before.querySelector("avenger-chart");
      if (stop || !found.length) break;
      images.push(...found);
    }
    return images;
  }

  showImages() {
    for (const output of this.hiddenOutputs) output.style.display = "";
    this.hiddenOutputs = [];
  }
}
