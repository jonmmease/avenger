# CPU rendering for native PNG export

Research on 2026-12-12 at `889da20834` · macOS arm64 · Apple M4 Pro · rustc 1.96.0

See the [implementation checks and timings](VERIFICATION.md) for the completed exporter.

## Dependency update after the study

The [implementation plan](PLAN.md) now uses one workspace version of tiny-skia, 0.12.0, for all Avenger rendering. [resvg 0.47.0](https://docs.rs/crate/resvg/0.47.0) and [usvg 0.47.0](https://docs.rs/crate/usvg/0.47.0) allow that upgrade while retaining the existing fontdb and rustybuzz versions. The new SVG test checks all 67 scenes. The updated probe matched all 155 sampled colors with both resvg 0.47 and 0.51. The workspace lock retains tiny-skia 0.11.4 solely for winit's Wayland decorations through sctk-adwaita.

The original study below describes the starting checkout. Its dependency inventory and timing tables are historical.

## Recommendation

**Build a native `avenger-png` exporter that draws the scene directly with tiny-skia 0.12.0.** Give it the same scene, label engine and image resolver as the SVG and PDF exporters. Make CPU the default for static native PNGs once it passes the existing rendering tests. Keep the WGPU renderer for interactive clients and for comparisons. No changes to egui, the viewer or Wasm are needed.

Three findings drive that choice.

* **The version matters.** The workspace locks tiny-skia 0.11.4. Its radial shader cannot express the starting radius of Avenger's gradients. Version 0.12.0 can, and it matched every tested radial sample. It can use the versions of `tiny-skia-path` and `png` already in the CLI.
* **Most renderer semantics already live in Avenger.** The [scene graph](../../avenger-scenegraph/README.md#rendering-semantics) supplies drawing order, geometry, strokes, patterns, paints and a mesh rasterizer. The label engine already rasterizes shaped text. A direct renderer avoids serializing a large SVG and recovering the fonts and images from it.
* **Vello CPU is the strongest alternative.** Its quality pipeline drew 10,000 translucent rectangles in 1.85 ms versus 9.61 ms for tiny-skia 0.12 on this Mac. For 100 rectangles tiny-skia was faster. If dense charts or batch throughput dominate, compare Vello on complete exports before committing to the backend. The measured advantage is large enough to warrant that test.

**For the smallest initial implementation**, use the existing SVG writer and resvg 0.51.0 with an explicit font strategy. That was the only approach I exercised across the entire scene suite. It passed all sampled colors. Its costs are a second document representation, font handling, image re-encoding and a fixed 2× mesh pass. I would choose this route if time to first release outweighs those costs. I would ship one CPU path and keep the other as a test reference.

The original research used an isolated [probe](probe.rs). The subsequent dependency update is described above.

## Where to integrate

[Native rendering](../../avenger-cli/src/render.rs) already evaluates charts, lays out widget scenes or tables, and waits for images. `result_image` passes the completed `SceneGraph` to `draw`. The PNG branch alone creates a `PngCanvas`, sets the background, renders, reads back pixels and encodes them with `image`. [Quarto 2](../../avenger-cli/src/quarto2_engine.rs) calls the same `result_image` for static PNG, retina and DPI requests. Changing this branch covers both entry points, including `render --all`.

[WGPU](../../avenger-wgpu/src/canvas.rs) already retries a missing adapter with `force_fallback_adapter: true`. That still needs an available adapter, device and graphics stack. CPU export should invoke the exporter directly, with no adapter probe. Keep the choice deterministic across developer laptops and CI. An explicit GPU option could be retained if users need the old output.

A GPU-free **execution path** is sufficient for this request. The [CLI manifest](../../avenger-cli/Cargo.toml) also links the viewer, eframe and WGPU. A binary built without those dependencies would require separate feature work. The new renderer can have a GPU-free dependency tree on its own. Limit the dependency to native targets and avoid exposing a new interactive canvas API.

## What's already available

I checked [Cargo.lock](../../Cargo.lock), [workspace versions](../../Cargo.toml), normal native CLI dependency edges and the code that calls them. A locked package can be a development dependency or a path library without a renderer.

| Component | Resolved versions | How it helps |
| --- | --- | --- |
| tiny-skia and tiny-skia-path | Renderer 0.11.4, path 0.11.4 and 0.12.0 | `avenger-image`, resvg and the label raster feature use 0.11.4. The 0.12.0 **path** dependency comes through Krilla. A native-only dependency on renderer 0.12.0 would temporarily keep two renderer versions. |
| resvg and usvg | 0.45.1 each | Already used by [avenger-image](../../avenger-image/src/svg.rs) and [test fixtures](../../avenger-render-fixtures/src/raster.rs). The former uses system fonts and a global mutex. The latter parses generated CSS aliases, expands WOFF2, registers faces and encodes then decodes a PNG. Both have assumptions unsuitable for an export API. |
| Geometry | lyon_path 1.0.7, lyon_algorithms 1.0.5, lyon_tessellation 1.0.15, kurbo 0.11.1 and 0.13.1 | Keep the existing Lyon paths. Convert move, line, quadratic, cubic and close events directly. Kurbo helps with Vello, but the scene still needs conversion. |
| Labels | fontdb 0.23.0, rustybuzz 0.20.1, ttf-parser 0.25.1, font-subset 0.1.0 | [LabelEngine](../../avenger-typst-label/src/label/engine.rs) already owns shaping, fallback, positioning and caching. The [raster feature](../../avenger-typst-label/src/typst_render/mod.rs) draws paths and bitmap glyphs with tiny-skia. No second text layout system is needed. |
| Pixels and encoding | image 0.25.6, png 0.17.14 and 0.18.1 | Existing RGBA buffers and an explicit speed/size choice at encode time. These codecs alone do not draw paths. |
| Other routes | krilla 0.8.2, pdfium-render 0.9.4, wgpu 27.0.1 | PDF round-tripping adds document construction and a [separately installed PDFium library](../../avenger-pdf/tests/support/pdf_raster.rs). [DataFusion rasterization](../../avenger-datafusion-rasterize/src/lib.rs) bins data into grids. Neither replaces a scene renderer. |

Vello CPU, Peniko, Raqote, cairo-rs and skia-safe are absent from the workspace lock. The subsequent workspace upgrade lets the planned exporter use 0.12 directly.

## What the prototype found

The existing release suite passed **41 tests** in `avenger-svg` (22 unit, 15 export, 3 geo tiles, 1 parity). At the starting revision its [parity test](../../avenger-svg/tests/parity.rs) deliberately skipped nine scenes. I ran the [shared cases](../../avenger-render-fixtures/src/parity.rs) through both resvg versions, including those nine. Both used the existing SVG writer, bundled fonts, explicit alias resolution, opaque white backgrounds and 2× scale.

### Color and image checks

| Route | 92 samples in the usual 58 scenes | 63 samples in the nine excluded scenes |
| --- | ---: | ---: |
| SVG → resvg 0.45.1 | 92 passed | 24 passed |
| SVG → resvg 0.51.0 | 92 passed | 63 passed |
| Direct tiny-skia 0.12.0 | Untested | 63 passed |
| Direct Vello CPU 0.5.0, f32 | Untested | 63 passed |
| Direct Raqote 0.8.5 | Untested | 56 passed |

The tolerance was three levels per 8-bit channel. Eleven of the 67 cases have no point samples. For all 58 usual scenes, the new SVG route also passed the existing whole-image threshold against the old route (fewer than 1% of pixels with any channel differing by more than 20). At 2×, mean absolute channel differences for gallery, contrast labels and text on a path were 0.00002, 0.00000 and 0.00000 respectively. Both routes share the SVG writer, so this comparison cannot detect errors common to that writer.

The direct probes isolate the radial paint on a white page at interior sample positions. They reuse `path_items` and `resolve_paint`. Seven of the 63 points exercise Avenger's identical-circle no-paint decision before the backend runs. The other cases cover offset, concentric, zero inner radius, tangent, separated, reversed and nearly coincident circles at two sizes. Raqote missed all seven reversed samples with its native two-circle constructor. No workaround was attempted. The direct probes establish paint feasibility only. They do not establish complete mark, text, clip, image or stroke parity.

Two more checks exposed practical integration details.

* A transparent SVG containing the bundled Lato label “Avenger” drew **zero** nontransparent pixels with the default usvg 0.51 resolver and **952** with the embedded face registered. Using the SVG string alone can silently lose labels. The probe parses the writer's exact CSS for testing. In production, expose face aliases and face data directly to a resolver, or add an internal outline mode that calls the label engine's existing lowering with `native_text: false` while preserving placement, fallback and bitmap glyphs. Disabling font embedding alone still emits text.
* A 200.5 × 70.5 scene at 1.5× produced 300 × 105 pixels. A quarter-opacity red rectangle decoded from PNG as `[255, 0, 0, 64]` with a transparent exterior. This checks fractional sizing and straight alpha on one simple input. Quarto's faint text edges still need an integration test.

### Performance

Release build, one warm-up and median of nine timed iterations per stage. These are local, warm measurements on one Apple M4 Pro. The probe runs single-threaded, with Vello's `std` and `f32_pipeline` features and Raqote defaults disabled. Timings exclude query execution, scene construction, GPU initialization, disk I/O and process startup. I did not measure peak RSS, cold starts, x86 performance or GPU speed.

**Direct drawing to a fresh 1200 × 800 white buffer**, in milliseconds. Each mark is blue at 60% opacity with a deterministic fractional position. Rectangles use each backend's rectangle API. Circles include creation of a fresh path per mark with each library's own curve approximation. Vello includes command submission, flush and render. No PNG encoding or Avenger path conversion is included.

| Workload | tiny-skia 0.11.4 | tiny-skia 0.12.0 | Vello CPU 0.5.0 | Raqote 0.8.5 |
| --- | ---: | ---: | ---: | ---: |
| 100 rectangles, 6 × 6 | 0.14 | 0.13 | 0.63 | 0.09 |
| 10,000 rectangles, 6 × 6 | 9.54 | 9.61 | 1.85 | 4.54 |
| 10,000 circles, radius 3 | — | 21.21 | 5.92 | — |

**Avenger scene → SVG → resvg 0.51 → PNG**, in milliseconds. Each column was measured separately. SVG to pixels includes font recovery, parsing and drawing. Both PNG measurements include a buffer copy and demultiplication. The last column shows the actual output sizes.

| Scene | Pixels | Write SVG | SVG to pixels | Default PNG | Fast PNG | Default / fast bytes |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Gallery | 1600 × 1056 | 1.68 | 16.01 | 21.62 | 3.70 | 189,337 / 389,315 |
| Contrast labels | 2000 × 812 | 1.79 | 6.04 | 10.88 | 2.24 | 93,491 / 172,756 |
| Text on a path | 840 × 480 | 0.23 | 2.14 | 2.60 | 0.59 | 20,979 / 44,510 |
| 100 rectangles | 1200 × 800 | 0.13 | 0.28 | 4.39 | 1.25 | 8,931 / 24,184 |
| 10,000 rectangles | 1200 × 800 | 12.96 | 19.82 | 15.68 | 2.88 | 211,309 / 409,659 |

The dense rectangle scene produced 1,149,340 bytes of SVG before parsing. The direct timings start from coordinates and use specialized primitives, so they are optimistic for a general scene exporter. A fair end-to-end comparison should use the same Avenger traversal, path conversion, output pixels and encoder settings. Edge coverage may vary across libraries.

**Choose PNG compression explicitly.** [tiny-skia's encoder](https://docs.rs/tiny-skia/0.12.0/src/tiny_skia/pixmap.rs.html) copies the buffer to demultiply it and uses the PNG encoder defaults. [png 0.18](https://docs.rs/png/latest/png/enum.Compression.html) offers a fast mode. In the gallery this saved about 18 ms while doubling the file size. For a consumed pixmap, `take_demultiplied()` can avoid the extra full-frame copy. Evaluate fast compression for batch jobs and balanced compression for embedded Quarto documents where size matters. Compare decoded pixels, since compressed bytes can legitimately differ.

## Alternatives in Rust

| Candidate | Fit for Avenger | Tradeoff |
| --- | --- | --- |
| **[tiny-skia 0.12](https://docs.rs/crate/tiny-skia/0.12.0)** | Pure Rust CPU rasterizer, BSD-3-Clause. Paths, strokes, gradients, masks and image sampling fit the existing geometry. [0.12 accepts two circles](https://docs.rs/tiny-skia/0.12.0/tiny_skia/struct.RadialGradient.html) where [0.11 accepts one radius](https://docs.rs/tiny-skia/0.11.4/tiny_skia/struct.RadialGradient.html). | Requires a new traversal and Lyon adapter, mask management and careful alpha conversion. It has [no text engine](https://github.com/linebender/tiny-skia), which is acceptable here. Avoid full-page masks per item. |
| **[Vello CPU 0.5](https://docs.rs/vello_cpu/latest/vello_cpu/)** | Pure Rust SIMD renderer, MIT or Apache-2.0. [RenderContext](https://docs.rs/vello_cpu/latest/vello_cpu/struct.RenderContext.html) supports paths, clips, layers and images. [Peniko](https://docs.rs/peniko/0.6.1/peniko/struct.Gradient.html) supports two-circle paint. Optional multithreading and u8/f32 pipelines. | Adds Vello Common, Peniko and SIMD dependencies. Convert Lyon to Kurbo. Its context takes `u16` dimensions, so validate bounds or tile. [0.5.0](https://docs.rs/crate/vello_cpu/latest) was published December 7. Pin and test upgrades. Filters and glyph caching have documented limitations that this exporter can avoid. |
| **[resvg 0.51](https://docs.rs/crate/resvg/latest) + existing SVG** | Reuses the broadest tested set of Avenger code. Pulls in tiny-skia 0.12 and usvg 0.51. Best short path. | usvg 0.51 takes a separate resolver and uses a different font API from 0.45. SVG images are encoded, base64 embedded, parsed and decoded again. The [SVG writer](../../avenger-svg/src/renderer.rs) rasterizes meshes at 2× even for higher export scales. Verify non-embeddable fonts and text paths. |
| **[Raqote 0.8.5](https://docs.rs/crate/raqote/latest)** | Rust [drawing target](https://docs.rs/raqote/latest/raqote/struct.DrawTarget.html) with masks, layers, clips and [two-circle gradients](https://docs.rs/raqote/latest/raqote/enum.Source.html). Fast on the small rectangle sample. | Reversed-gradient failures, ARGB conversion, and an older release make it less appealing here. |
| **[Skia via skia-safe](https://docs.rs/skia-safe/latest/src/skia_safe/core/surface.rs.html)** | Mature CPU raster surfaces and extensive canvas features. Consider if future chart effects demand broader capabilities. | Native C++ dependency. [Binary availability depends on target and features](https://github.com/rust-skia/rust-skia/wiki/Generation-of-Binaries), with source builds adding CI and cross-compilation work. |
| **[Cairo via cairo-rs](https://gtk-rs.org/gtk-rs-core/stable/latest/docs/cairo/struct.ImageSurface.html)** | CPU image surfaces, paths and [two-circle radial patterns](https://www.cairographics.org/manual/cairo-cairo-pattern-t.html). Reasonable in a managed Linux environment. | Native Cairo packaging, stride and native-endian premultiplied pixel handling across platforms. |
| **Other options** | [Blend2D](https://blend2d.com/about.html) offers C++ CPU rendering with JIT optimization. [rusty_raster](https://docs.rs/crate/rusty_raster/latest) is a newer tiny-skia fork. [Piet](https://docs.rs/piet-common/latest/piet_common/) abstracts backends. [Plotters Bitmap](https://docs.rs/plotters-bitmap/latest/plotters_bitmap/) targets Plotters drawing commands. | Blend2D adds native integration, the fork has little demonstrated advantage for this scene graph, Piet adds another abstraction, and Plotters would require reconstructing Avenger's paint semantics. None justified another prototype. |

## Suggested implementation and acceptance tests

1. **One synchronous exporter.** Mirror [PdfRenderer](../../avenger-pdf/src/renderer.rs) with options for scale, optional background and unready resources. Expose PNG bytes and a pixel result for tests. Check finite positive scene dimensions and scale, use the [existing physical dimensions](../../avenger-common/src/canvas.rs) for valid requests, reject zero-sized results and bound checked allocation sizes before creating buffers. Keep Quarto metadata in CSS units. An 8000 × 8000 RGBA buffer consumes about 244 MiB and each full-page 8-bit mask another 61 MiB.
2. **Use the shared drawing rules.** Traverse [ordered items](../../avenger-scenegraph/src/render/order.rs) with origins, clips and owned group paths. Use [path_items](../../avenger-scenegraph/src/render/items.rs), [resolve_paint](../../avenger-scenegraph/src/render/paint.rs), dash normalization and `stroke_outline()` for exceptional caps. Preserve nonzero fills and clips, the scene miter limit of 8, nominal symbol bounds and the unit-box gradient transform. Paint fill, pattern and stroke in order. Union each [pattern layer's](../../avenger-scenegraph/src/render/pattern.rs) coverage, combine add/subtract/XOR inside the host clip and apply translucent ink once. Reuse clip masks and bound temporary masks to affected regions.
3. **Use Avenger's text and images.** Draw halos before labels. Start with cached `LabelEngine::raster(label, scale)`, `text_origin`, raster offsets and rotation about the anchor. Test rotated text for resampling blur. If necessary, expose positioned paths and bitmap glyphs via the existing [label lowering](../../avenger-typst-label/src/typst_svg/mod.rs) to draw at the final transform. Resolve images once, preserve CLI placeholders after timeout and allow strict library errors. Premultiply before filtering. Use [mesh rasterization](../../avenger-scenegraph/src/marks/mesh_image.rs) at the requested scale and respect its 8192-pixel downsampling limit. Demultiply exactly once before writing PNG.
4. **Prove headless operation.** Run the CPU exporter tests in CI without an adapter or display. Check its normal dependency tree for WGPU and egui. Require all 67 fixtures, including the radial cases. Check independent samples and decoded images, gallery, text paths, halo ordering, rotated labels, math, emoji, missing images, map seams, fractional and retina scales, oversized inputs and transparent edges. Use the existing per-channel and whole-image thresholds as starting points. Compare against WGPU on an equipped machine separately.
5. **Connect the CLI and Quarto.** Make the PNG checks in [render.rs](../../avenger-cli/tests/render.rs) and [quarto2_engine.rs](../../avenger-cli/tests/quarto2_engine.rs) mandatory on CPU. Remove their GPU-unavailable escape paths for this mode. Exercise dark and light schemes, widget defaults, tables, batch export and CSS sizing. Measure complete exports on arm64 and x86_64, including a large scatterplot, long stroked lines, many labels and a tile map. Use identical compression settings and record peak memory before deciding whether to switch to Vello.

## Run the updated probe

The current probe compares the workspace resvg 0.47.0 with 0.51.0, both on tiny-skia 0.12.0. It omits the historical 0.11.4 benchmark and resvg 0.45.1 measurements.

Run from the checkout root with Git LFS data available. The [probe manifest](probe.toml) creates an independent workspace under the ignored target directory. The first run may download crates. Its lock starts from a copy of Avenger's lock and Cargo resolves extra dependencies there. The research used resvg 0.51.0 with tiny-skia 0.12.0, Vello CPU 0.5.0 with Peniko 0.6.1, and Raqote 0.8.5 with sw-composite 0.7.16. No timings are enforced as tests.

```sh
export CARGO_TARGET_DIR="$PWD/target"
export CARGO_INCREMENTAL=0
cargo test --locked --release -p avenger-svg --tests
cargo tree --locked -p avenger-cli -e normal -i tiny-skia@0.12.0
cargo tree --locked -p avenger-cli -e normal -i tiny-skia-path@0.12.0

probe=target/cpu-png-probe
mkdir -p "$probe"
cp docs/cpu-png/probe.rs "$probe/"
cp docs/cpu-png/probe.toml "$probe/Cargo.toml"
cp Cargo.lock "$probe/Cargo.lock"
cargo run --release --manifest-path "$probe/Cargo.toml"
```

The probe prints mismatch counts in backend order and the stage medians. It assumes the fixture writer's CSS format, opaque comparison backgrounds and the current radial test shapes. Keep those assumptions out of production code.
