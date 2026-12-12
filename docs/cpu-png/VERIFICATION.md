# Native CPU PNG export checks

The [implementation plan](PLAN.md) targets static native output. The CLI and Quarto default to the same CPU exporter. A later CLI change adds `avenger render --wgpu` for single and batch PNG exports. Run `cargo test --release --locked -p avenger-cli --test render wgpu_png_exports_a_chart_and_a_batch -- --ignored` on a machine with an adapter to exercise this option. The viewer retains WGPU, including the Wayland decoration dependencies. The standalone exporter's normal Cargo tree uses tiny-skia and tiny-skia-path 0.12.0 and contains no WGPU, egui, resvg or reqwest. The three web packages have no dependency on avenger-png.

## Image checks

The CPU tests compare all 67 shared scenes at 2× against SVG rasterization and check the 155 independent color samples. They include the nine two-circle radial gradients. Synthetic maps test seams and sampling. The reviewed CPU baselines cover five OpenStreetMap projections, the gallery, contrast and halo labels, and text following a curve. Existing backend baselines are unchanged. A separate `avenger-wgpu` run rendered the same five map fixtures with PngCanvas at 1×. ImageMagick's normalized mean absolute difference from the CPU images ranged from 0.000135 (Web Mercator) to 0.000739 (Alps limb). The GPU run is optional and separate from the CPU test suite.

A CLI check at 1.5× also rendered Latin overhangs, Greek text, a chart emoji, an empty label and a long label. This check used the Mac's available fonts. Regression fixtures disable system fonts.

The controls fixture measured 184 × 92 logical units and 184 × 92 pixels at 1×. A separate test renders 200.5 × 70.5 at 1.5× to 300 × 105. For the 3 × 2 inch Quarto figure the CSS dimensions stay 288 × 192 while retina produces 576 × 384 and 150 DPI produces 450 × 300.

## Release measurements

On this Apple M4 Pro Mac, one process per scene, six synchronous PNG exports at 2× with fast compression. The first timing includes cold label caches. The warm timing is the median of the next five. Timings exclude scene construction and loading the tile fixtures. Peak resident memory covers the whole process, including inputs, measured by `/usr/bin/time -l`. These measurements are descriptive, with no performance gate.

| Scene | First (ms) | Warm (ms) | Peak RSS (MiB) | PNG bytes |
| --- | ---: | ---: | ---: | ---: |
| Contrast and halo labels | 17.46 | 13.00 | 25.0 | 169,713 |
| 10,000 symbols | 60.23 | 58.53 | 30.5 | 1,905,581 |
| 10,000-point dashed line | 32.91 | 32.22 | 29.3 | 301,695 |
| Conic Alps map | 29.44 | 28.91 | 29.9 | 996,183 |

```sh
cargo build --release --locked -p avenger-png --example profile_png
for scene in labels symbols line map
do
  /usr/bin/time -l target/release/examples/profile_png "$scene"
done
```

The Quarto engine also rendered the two-bar retina fixture in a loose document, using one light scheme and no network resources. A single cell took 391 ms. Ten identical cells took 450–553 ms in three separate processes (median 538 ms), with a peak of 79.3 MiB RSS and 19,072 bytes per PNG. This includes starting the CLI, query evaluation, layout, rendering and base64 output. Other builds were running during the measurements.

## Independent implementation review

After the local code review, Cursor Agent ran an independent read-only review with `gemini-4-neon-high` on December 12, 2026. It inspected the renderer, shared helpers, tests, CLI and dependency changes. This was separate from the [earlier design review](GEMINI-REVIEW.md). The follow-up changes below were checked locally.

| Review finding | Resolution |
| --- | --- |
| Aspect fitting could turn a negative or negative-zero height into a visible image. | Check the original target dimensions before fitting. The regression test covers signed zero, a negative height and NaN. |
| Near-degenerate gradients could fail. | Reproduced the concentric 0.5 → 0.5001 case. Normalize the circle separation and undo the change in the shader transform. Test microscopic circles and a rule with 1e-9 vertical extent. Check the actual inverse for finite components. Tiny-skia's padded linear constructor already handles coincident controls. |
| Sampling margins could cause an 8192-pixel mesh to render at half resolution. | Choose resolution from the visible extent. Keep the extra sampling margin only when it fits. An oversized mesh over an 8192 × 4 viewport now keeps all 8192 columns. |
| Filtering differed just above and below zero degrees. Extremely large halo widths could overflow. | Treat 360° as a quarter turn at the same tolerance as 0°. Reject non-finite halo diameters before outline expansion. Test infinite and maximum finite widths. |
| A zero-sided bitmap glyph could fail the export. | Skip empty bitmap glyphs before computing the aspect ratio. The helper test checks both zero axes and an over-budget resize. |
