// Wait until a chart approaches the viewport before importing the page's runtime.
const config = JSON.parse(document.getElementById("avenger-runtime").textContent);
const observer = new IntersectionObserver(entries => {
  if (!entries.some(entry => entry.isIntersecting)) return;
  observer.disconnect();
  import(new URL(config.element, document.baseURI))
    .then(({ start }) => start(config))
    .catch(error => console.warn("avenger-chart: the runtime did not load", error));
}, { rootMargin: "100%" });
for (const element of document.querySelectorAll("avenger-chart")) observer.observe(element);
