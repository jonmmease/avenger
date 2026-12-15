// The loader of the interactive charts of a Quarto 2 page, which `avenger quarto2-engine` puts in
// the page's header once, inline, after the page's configuration, a JSON script `avenger-runtime`:
// the URL of the runtime's folder relative to the page, the runtime's version, which each URL
// carries so a browser never reads a cached file of another build, the name of the page's library,
// `avenger_query_web` for a page whose charts run a graph and the smaller `avenger_chart_web` for
// the others, the names of its fonts, the project's stylesheets, the directory of published images,
// and the color schemes. A module
// script runs after the page parses, so the page never waits for it. When the first
// `<avenger-chart>` is within one screen of the screen, it imports the runtime's element once, which
// loads the library and the fonts and draws the charts. Each element keeps the room of its chart
// until then, by the style that the engine writes on it.
const config = JSON.parse(document.getElementById("avenger-runtime").textContent);
const base = new URL(config.runtime, document.baseURI);
const url = (path) => {
  const href = new URL(path, base);
  href.searchParams.set("v", config.version);
  return href.href;
};
let started = false;
const observer = new IntersectionObserver(
  (entries) => {
    if (started || !entries.some((entry) => entry.isIntersecting)) return;
    started = true;
    observer.disconnect();
    import(config.publication ? new URL(config.element, base).href : url("avenger-chart.js"))
      .then(({ start }) =>
        start(config.publication ? {
          publication: config.publication,
          runtime: new URL(config.query, base).href,
          graphs: base.href,
          styles: config.styles ?? undefined,
          colorSchemes: config.colorSchemes,
        } : {
          worker: config.library === "avenger_query_web" ? url("avenger-query-worker.js") : undefined,
          glue: url(`${config.library}.js`),
          wasm: url(`${config.library}_bg.wasm.gz`),
          fonts: config.fonts.map((font) => url(`fonts/${font}.gz`)),
          imageBaseUrl: config.imageBaseUrl ?? undefined,
          styles: config.styles ?? undefined,
          colorSchemes: config.colorSchemes,
          // The graphs' files are named by their content, beside the runtime's folder.
          graphs: new URL("../graphs/", base).href,
        }),
      )
      .catch((error) => console.warn("avenger-chart: the runtime did not load", error));
  },
  { rootMargin: "100%" },
);
for (const element of document.querySelectorAll("avenger-chart")) observer.observe(element);
