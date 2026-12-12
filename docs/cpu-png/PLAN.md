# Implementation plan for avenger-png

Revised after [Gemini 4 Neon High's read-only review](GEMINI-REVIEW.md). The review covered the initial draft. The decisions below include the follow-up source checks.

Target the native static PNG path at `889da20834`. See the [renderer comparison and probe](README.md) for the evidence behind the choice.

After implementation, the CLI gained an explicit `avenger render --wgpu` opt-in for PNGs. This supersedes the original CPU-only CLI decision below. The [verification notes](VERIFICATION.md) cover the current behavior.

## What will change

An application with a finished `SceneGraph` and `LabelEngine` will be able to render straight-alpha RGBA pixels or PNG bytes synchronously without a graphics adapter, driver, display, device or window. All native CLI PNG output will use this path, including `render --all`, chart tables, static widget drawings, Quarto PNG and retina figures, and Quarto's static image fallbacks. Preserve options, filenames, error reporting, layout, resource waiting and logical image sizes. Expect small pixel differences at antialiased edges.

Keep `avenger-wgpu::PngCanvas`, its examples and tests available to callers. Leave the viewer, egui, interactive HTML, Wasm, SVG and PDF paths alone. The CLI still links the viewer. No backend flag, runtime adapter probe, fallback to WGPU, new scene format or shared renderer trait is needed. Switch the CLI only once the CPU library passes the tests below.

## 1. Set up the smallest dependency graph

* Add `avenger-png` beside `avenger-pdf` in [Cargo.toml](../../Cargo.toml). Follow [avenger-pdf](../../avenger-pdf/Cargo.toml) for package metadata, error style and module visibility. Make the exporter native-only with a crate-level `#![cfg(not(target_arch = "wasm32"))]`, native dependency sections and native-only test targets via file-level cfg. Add it only to the native CLI dependency graph. Keep browser entry points unchanged.
* Inherit `tiny-skia = { workspace = true }` and `png = { workspace = true }`. The workspace uses tiny-skia 0.12.0 for Avenger rendering, including label rasterization and resvg/usvg 0.47.0. Encode directly with png 0.18 for compression control. Adding the exporter should require no new external package versions.
* Other normal dependencies are `avenger-scenegraph`, `avenger-common`, `avenger-color`, `avenger-image` with defaults disabled, `avenger-typst-label` with `raster`, and workspace `lyon_path`, `lyon_algorithms` and `thiserror`. Use the existing `avenger_image::RgbaImage` for public pixels. Keep direct dependencies on `image`, `avenger-svg`, `avenger-render-fixtures` and bundled label fonts as dev dependencies where needed. No added network client, system font lookup, font embedding, SVG parser or GPU dependency in the exporter.
* Build this package alone to catch features accidentally enabled by other workspace members. Check `cargo tree -p avenger-png -e normal` for WGPU, egui, resvg and reqwest, and check the web crate trees for `avenger-png`. Require tiny-skia and tiny-skia-path 0.12.0 as the only versions in the exporter's normal tree. The full workspace lock retains 0.11.4 for Linux Wayland window decorations through `winit → sctk-adwaita`. Preserve those settings. The `image` dependency still brings in png 0.17.

## 2. Establish the public contract and pixel pipeline

Expose these types from `avenger-png/src/lib.rs`. Use `options.rs`, `error.rs`, `renderer.rs` and focused private drawing modules. The signatures below describe the proposed API.

```rust
pub struct PngRenderOptions {
    pub scale: f32,
    pub background: Option<[f32; 4]>,
    pub allow_unready_images: bool,
}

// Methods on PngRenderer
pub fn new() -> Self
pub fn with_options(self, options: PngRenderOptions) -> Self
pub fn with_images(self, images: Arc<dyn ImageResolver>) -> Self
pub fn render_scene_graph(&self, scene: &SceneGraph, engine: &LabelEngine)
    -> Result<Vec<u8>, AvengerPngError>
pub fn render_rgba(&self, scene: &SceneGraph, engine: &LabelEngine)
    -> Result<avenger_image::RgbaImage, AvengerPngError>
```

* Default to 1×, opaque white and strict resource readiness. `None` means transparent. Accept a translucent straight-alpha background. Implement `Default` and `Clone` on the renderer. Keep all mutable draw state per export. The caller can reuse the renderer and the label engine across charts.
* Validate finite, positive logical dimensions and scale. Check the products before float-to-integer casts, preserve [CanvasDimensions](../../avenger-common/src/canvas.rs) truncation of positive products, and reject zero physical sides with a clear error. This explicitly handles subpixel requests instead of relying on WGPU's internal minimum texture extent of one. Check tiny-skia size/stride constraints, `usize` byte counts and allocation limits before allocating. Use a documented initial ceiling of 64 Mi pixels (256 MiB of RGBA) per output surface, including long narrow pages within backend dimension limits. This proposed guard covers 8192², limits extreme CLI requests and needs a compatibility check against existing large exports. Keep it separate from the mesh helper's cap. Report logical size, scale and requested physical size on failure.
* Use checked arithmetic and fallible reservation for owned buffers, then construct a pixmap from the initialized bytes. Keep at most one full-page clip mask alive and bound pattern scratch to tiles. The ceiling applies to a single surface. At the limit the canvas occupies 256 MiB, an active clip adds 64 MiB and an incompressible encoded result can occupy another 256 MiB or more. Release masks and drawing scratch before encoding. Caller-owned inputs, label caches, encoder scratch and Quarto base64 output also count toward RSS.
* Start with a premultiplied RGBA8 pixmap, fill the entire physical target with the requested background, and draw source-over. Use Avenger's straight sRGB channel values, clamping finite out-of-range channels consistently with the other exporters. Avoid an extra linear-light conversion. Consume the pixmap with `take_demultiplied()` once at the RGBA boundary. Canonicalize zero-alpha pixels to transparent black. Encode that same straight buffer with `png::Encoder`, RGBA, 8 bits per channel, `Compression::Fast` and explicit writer finalization. This favors batch speed over file size. Test by decoding and comparing pixels. No intermediate PNG or second full-page RGBA copy.
* Use typed errors for invalid dimensions/scale, unsupported or excessive size, allocation failure, invalid geometry, paint/gradient index, pattern, unready URLs, invalid image data, label layout/rasterization and PNG encoding. Propagate sources with `thiserror`. Never unwrap user-provided geometry or dimensions. Keep intentional no-paint results distinct from failures.

### Bound intermediate work before switching the CLI

A small page can still contain an enormous mark. Use opt-in bounded helper variants in the existing crates where only the helper knows the required allocation. Keep the existing SVG, PDF and interactive call sites and behavior intact. Test the limits in the helper crates as well as through the new exporter.

* In [mesh_image.rs](../../avenger-scenegraph/src/marks/mesh_image.rs), share the current triangle loop with a fallible viewport-aware variant. Intersect the raster extent with visible page/clip bounds plus a sampling margin, keeping the original vertex and UV transforms, scene pixel grid and draw order. Check finite translated/scaled values, area calculations, offsets and integer conversions. Require positive progress when halving scale. Bound and fallibly allocate both the output and the current instance layer. Release or reuse each layer immediately. Even one 8192² instance can otherwise need two 256 MiB buffers.
* Add a bounded sibling of `LabelEngine::raster` passing the limit to [`rasterize_items`](../../avenger-typst-label/src/typst_render/mod.rs). Validate actual scaled ink bounds, one-pixel margins, differences and bitmap glyph resize dimensions with checked wide arithmetic before allocating, including intermediate textures. Return `RasterError::TooLarge` for excessive rasters. Check cached images against the same limits and avoid caching failed draws. Preserve the existing positioning and markup fallback logic.
* In [pattern.rs](../../avenger-scenegraph/src/render/pattern.rs), expose a bounded path to the existing geometry builder. Check finite projections, stripe, dash and lattice index ranges in wide arithmetic before converting to loop indices. Check range products before generating paths, and decrement a per-export work budget across layers and tiles. Start with a proposed one million candidate primitives per export, validate on the fixture suite and dense charts, and return a typed complexity error on exhaustion. For ordinary stroke dashes guard against non-advancing positive increments and unbounded expansion in the shared dash loop. Preserve intentional zero dashes.
* Prove bounded behavior on a 10 × 10 page with an 8192² mesh, extreme finite vertices, huge text, an infinite halo, stripes spaced 0.00001 apart and tiny dash periods. Test budget arithmetic with small injected limits. Require a bounded draw or typed error without panic, silent partial output or long loops.

**First checkpoint** — a blank or solid scene renders, PNG decodes to the exact `render_rgba` result, invalid requests return errors without allocating huge buffers, and a standalone build has no GPU dependency.

## 3. Draw the display list

Use [the scene rendering rules](../../avenger-scenegraph/README.md#rendering-semantics) and [PDF traversal](../../avenger-pdf/src/renderer.rs) as the implementation references.

1. Validate the page and call [`SceneGraph::resolve_images`](../../avenger-scenegraph/src/scene_graph.rs) once before drawing. Fail strict mode with the complete ordered list of unready URLs. In permissive mode use each placeholder or skip if absent. Pass this stable snapshot through the export. The renderer neither requests resources nor waits on them.
2. Consume [`SceneDisplayList::from_scene_graph(scene).ordered_items()`](../../avenger-scenegraph/src/render/order.rs). Preserve z-order, item origin, resolved clip and pattern origin. Lower owned group paths with `path_mark_items`. Handle text, image and mesh image explicitly. Lower other borrowed marks with [`path_items`](../../avenger-scenegraph/src/render/items.rs), covering rect, rule, arc, path, symbol, line, area and trail. Process one mark at a time. Skip invalid instances according to the shared helpers.
3. In `path.rs`, convert Lyon begin, line, quadratic, cubic and closed-end events into tiny-skia paths. Keep open subpaths open for strokes. Avoid bridging contours, discarding holes or flattening curves. Geometry already includes its origin. Apply a single logical-to-device scale when drawing. Test a nonzero scene origin inside nested translated groups.
4. In `clip.rs`, distinguish unclipped, empty and masked draws. Use the display item's scene-space `Clip::Rect` or `Clip::Path` as supplied. Empty, degenerate or non-finite clips hide the item. Rasterize valid clips at device scale with winding fill and antialiasing. Reuse the last identical clip across consecutive items and discard it on change. Apply the same mask to fills, strokes, images, text and pattern ink. A label's local rotation must never rotate the scene clip.
5. In `paint.rs`, call [`resolve_paint`](../../avenger-scenegraph/src/render/paint.rs) for each paint with the original item bounds and gradient table. Preserve transparent and degenerate cases. Use solid colors or ordered RGBA stops with pad extension. Map normalized linear controls through the full bounds transform, including non-square bounds. Map both radial centers and both radii through the returned enclosing square. Use a shader transform from the unit square to logical bounds with diagonal (width, height) and translation (min_x, min_y). Only the draw transform scales to device pixels. Validate referenced paint inputs for finite channels, controls, radii and offsets. Reject negative radii. Clamp finite offsets to [0, 1] and raise decreasing offsets to the preceding value in source order, preserving hard stops. Treat a resolved no-paint as a skip, a resolved constant as a solid and unexpected shader construction failure as a typed paint error. Test malformed inputs, repeated stops and near-singular bounds. Test translucent stops, rotated symbols, reversed circles, tiny circle differences and non-square linear gradients.
6. Draw the base fill with winding, then the pattern, then the stroke. Select the shared [`stroke_outline`](../../avenger-scenegraph/src/render/stroke.rs) directly on the original centerline before dropping degenerate segments. Use it when `needs_explicit_caps` applies, when round caps meet an isolated subpath or zero-length on-dash (including odd-pattern repetition), and for dashed paint other than a fully opaque solid. This extends the [WGPU policy](../../avenger-wgpu/src/marks/multi.rs) to protect round dots regardless of native stroker behavior. Fill returned outlines as one winding path with the original stroke paint and bounds. Otherwise use the scene caps, joins and `SCENE_MITER_LIMIT` of 8. Use [`dash_path`](../../avenger-scenegraph/src/render/stroke.rs) to preserve odd arrays, zero gaps, restarts and seam joins. Submit all dashed subpaths in a single stroke. Verify `isolated-Round`, `zero-dash-Round`, translucent and gradient dash crossings, `dash-overlap`, separate overlapping rules and a self-crossing figure eight. Each stroke applies ink once. Distinct marks still composite separately. Trails already arrive as filled outlines.

**Second checkpoint** — exercise all geometric marks, nested groups and clip changes, subpaths, stroke caps and gradients at 1× and 2×. Require all nine radial cases to pass the independent samples. The upgraded SVG renderer now passes these cases too. Keep independent sample assertions because both backends share tiny-skia.

## 4. Compose patterns, images and text

### Patterns

Validate the original pattern and finite host bounds before any visibility shortcut. Use `PathItem::pattern(item.pattern_origin)` and [`build_layered_pattern_geometry` and its bounded variant](../../avenger-scenegraph/src/render/pattern.rs) for phase, contrast ink, alpha and validation. Intersect visible device bounds with the page and clip. Work in bounded tiles with an integer device offset. Use a one-device-pixel antialias margin plus any necessary stroke reach when generating geometry, then crop back to each tile's interior. Keep global coordinates for anchor calculations. Cull offscreen primitives before rasterization. For huge partially visible hosts, restrict generation to the visible logical region while preserving the original mark/group origin and stripe dash phase. Verify this against rendering a full host and cropping it.

For each tile, maintain a host mask, accumulated coverage and scratch layer. Use winding for the host. Within a layer union the coverage of distinct primitives. For PNG, follow the implemented [SVG](../../avenger-svg/src/renderer.rs) and [PDF](../../avenger-pdf/src/renderer.rs) exporters for compound winding fills, butt caps, miter joins and scene miter limit 8. The shared primitive comments instead specify even-odd and 4. Add explicit open-star, triangle and compound-hole tests to document the choice and flag any observable drift before rollout. Leave the other exporters unchanged. Render opaque coverage into a cleared scratch pixmap and use its alpha. With accumulated coverage `d` and layer coverage `s` in [0, 1], combine in order from zero.

| Operation | New coverage |
| --- | --- |
| Add | `d + s - d*s` |
| Subtract | `d*(1-s)` |
| XOR | `d*(1-s) + s*(1-d)` |

Validate and clamp resolved ink channels. Multiply by host and scene clip coverage, apply the returned ink alpha once, then source-over composite at the tile's physical origin. Use widened intermediates and round consistently. A tile-sized mask must match its scratch destination. Composite the resulting transparent tile onto the page at 1:1 without reapplying scale or clip. Test overlapping translucent stripes, holes, group/mark/scene anchors, dashed stripes, all three operations and continuity across tile boundaries.

### Image marks and mesh images

In `image.rs`, zip `image_iter()` with [`transformed_path_iter(origin)`](../../avenger-scenegraph/src/marks/image.rs). Use the path bounds for placement so aspect, alignment, baseline, indexing and declared resource sizes agree with the vector exporters. Skip non-finite or nonpositive target extents and invalid declared aspect dimensions before path construction, factoring a checked placement helper out of the iterator if necessary. Treat absent pixels and an empty 0 × 0 source as no draw. Reject all other zero-sided or incorrectly sized RGBA buffers with a typed error, using checked lengths. Apply this validation to selected mesh sources too, before the mesh helper can silently filter them. Premultiply straight RGBA into private pixels with rounded integer arithmetic. Never mutate shared `Arc` data. Use a padded tiny-skia image pattern on the destination quad with a fractional source-to-scene affine and matching geometry. Disable edge antialiasing for axis-aligned images and enable it for rotated quads. Map source pixels into destination bounds, use nearest for `smooth = false` and bilinear for `true`, clamp at the edges, and apply the resolved clip. Test transparent colored neighbors to catch fringes.

Call the bounded variant of [`SceneMeshImageMark::rasterize`](../../avenger-scenegraph/src/marks/mesh_image.rs) once per mesh mark with item origin, requested export scale and snapshot lookup. Draw its single returned straight RGBA image at the returned placement. Honor the helper's scale reduction above 8192 pixels, use exact 1:1 nearest placement when aligned and the mark's smoothing preference when resampling a reduced layer, and avoid reapplying group translation. Check seams and texture coordinates with the [existing tile fixtures](../../avenger-svg/tests/geo_tiles.rs).

### Text

In `text.rs`, reject non-finite halo widths and draw `halo_mark(engine)` paths before any label of the mark. For each finite label, add the item origin to its anchor and call the bounded variant of [`LabelEngine::raster`](../../avenger-typst-label/src/label/engine.rs) at output scale. Use `text_origin` with the raster's bounds and alignment/baseline. Skip a missing image. Follow [WGPU's label positioning](../../avenger-wgpu/src/marks/text.rs) for raster offsets, including rounding only `raster.x * scale` for unrotated text. Leave box coordinates and vertical offset fractional. Map bitmap pixels to logical space by dividing by scale, rotate in degrees about the anchor, then apply the page scale. Match the axis-aligned filter rule in [multi.rs](../../avenger-wgpu/src/marks/multi.rs), with nearest sampling for quarter turns and bilinear otherwise. Reuse the image compositor and the scene clip.

Let the supplied engine handle caches, markup fallback, wrapping, ellipsis, math, path labels and bitmap glyphs. Use bundled faces with system fonts disabled in tests. Verify fractional positions at 0°, 90°, 180°, 270° and 28°, skip non-finite angles, and check glyph overhangs, baselines, non-Latin shaping, emoji, long labels, empty labels and transparent faint edges. If rotation blur exceeds the reference tolerance, first inspect transforms and filtering. Consider positioned outlines via the label engine only if those checks demonstrate a need.

**Third checkpoint** — all shared parity cases, label scenes, resource states, patterns and tile checks pass through the standalone CPU renderer before the CLI changes.

## 5. Route native exports to the library

* In [avenger-cli/Cargo.toml](../../avenger-cli/Cargo.toml), add the native dependency. Remove the direct `avenger-wgpu` dependency once no direct uses remain. Keep eframe and egui-wgpu for the viewer. Remove the normal `image` dependency if unused, retaining its dev dependency.
* Validate the effective PNG scale as finite and positive at entry to both `run` and `run_all`, before project work or directory creation. Invalid PNG scales are usage errors (exit 2). Leave irrelevant flags for SVG/PDF alone. Keep allocation and size errors tied to each actual scene. Validate Quarto's effective PNG scale after retina and DPI overrides in the static image path, using the existing cell error policy. Keep library validation independent.
* In [render.rs](../../avenger-cli/src/render.rs), replace only the PNG branch of `draw` with `PngRenderer`. Pass the existing `background`, `options.scale`, `allow_unready_images: true`, the shared image resolver and `&renderer.engine`. Return encoded bytes directly. Remove the GPU hint and unused canvas imports. Make `draw` synchronous and remove its single await. Keep chart evaluation, waiting, timeout warnings and file output in the caller. Preserve per-target errors and continuation of `--all`.
* [Quarto 2](../../avenger-cli/src/quarto2_engine.rs) already uses `result_image`. Preserve CSS dimensions from the scene, PNG scaling from retina or DPI, transparent scheme pairs, base64 encoding and the interactive runtime. No protocol or CLI flag changes.
* Update [CLI documentation](../../avenger-cli/README.md), the workspace crate list and [scene graph integration notes](../../avenger-scenegraph/README.md). Add a crate README with a minimal usage example, font and resolver ownership, resource readiness policy, sizing/limits, alpha conventions and how to run tests. Document possible edge and compression differences from earlier GPU PNGs.

## 6. Verification and rollout

| Test location | Required evidence |
| --- | --- |
| `avenger-png` unit tests | Invalid dimensions including NaN, infinity, negative, subpixel-to-zero, overflow and over-budget requests. Test limits by calculation without huge allocations. Include 200.5 × 70.5 at 1.5× → 300 × 105. Test transparent exterior, translucent background, source-over, quarter-opacity red → approximately [255, 0, 0, 64], and exact decoded PNG/RGBA equality. |
| `avenger-png/tests/parity.rs` | Use every [parity case](../../avenger-render-fixtures/src/parity.rs) at 2× with permissive resources. Check dimensions first. Call `case.assert_image` with tolerance 3 and compare against the SVG rendering of all 67 scenes, including the nine radial cases. There are 155 point samples and 11 scenes without point samples. The `resvg_reference` flag governs the existing PDF and WGPU comparisons. Require fewer than 1% of pixels differing by more than 20 in any channel for reference cases. |
| `tests/export.rs` and `tests/geo_tiles.rs` in the new crate | Use gallery, contrast labels, curved text, nested clipping, transparent backgrounds and map fixtures. Exercise ready, missing, failed, repeated and placeholder URLs with a counting resolver and no network. Check output at 1×, fractional scale, 2× and above 2×. Add reviewed CPU baselines where there is no reliable independent pixel oracle. Reuse `raster::assert_baseline` and its 0.1 mean channel threshold. Keep existing backend baselines unchanged. |
| [CLI render tests](../../avenger-cli/tests/render.rs) | Remove all three no-adapter early returns and obsolete optional-result plumbing. Require scale, theme, static widgets and variable defaults. Check the controls fixture's actual logical dimensions. Replace its `.ceil()` expectation with the renderer's truncation rule, using unrounded scene values when SVG precision could cross an integer boundary. Include fractional-size tests independent of the fixture SVG helper, which rounds before scaling. Test 0, negative and NaN scale on single and batch PNG. Add a PNG table, `--all` success and partial failure, repeatability and invalid scale tests. |
| [Quarto tests](../../avenger-cli/tests/quarto2_engine.rs) | Remove the transparent-edge skip and the retina test's allowance for an adapter error. Assert 288 × 192 CSS pixels with a decoded 576 × 384 retina PNG. Test 150 DPI (1.5625×), invalid image scale and both transparent color schemes. Retain the majority-bright check on red channels for faint text pixels with alpha 1–63. |
| [CI](../../.github/workflows/rust.yml) | The existing Linux workspace job excludes only `avenger-wgpu` from normal tests. Keep CPU and CLI checks mandatory without a display or adapter. Add an explicit standalone `cargo check --locked --release -p avenger-png --lib` step to isolate features from the workspace, audit its normal dependency tree and keep the existing Wasm checks. |

When differences exceed thresholds, write actual, reference and diff artifacts under ignored test output. Inspect origin, masks, sampling, alpha and paint semantics before accepting any baseline. Compare representative outputs to `PngCanvas` separately on a GPU machine using matching inputs, fonts and scale. An optional GPU comparison must never prevent running the CPU suite on headless CI.

Use focused builds first. Update the workspace lockfile once when adding dependencies, review it, then run from the worktree root.

```sh
export CARGO_TARGET_DIR="$PWD/target"
export CARGO_INCREMENTAL=0
cargo tree --locked -p avenger-png -e normal
cargo check --locked --release -p avenger-png --lib
cargo test --locked --release -p avenger-png
cargo test --locked --release -p avenger-png --doc
cargo test --locked --release -p avenger-scenegraph
cargo test --locked --release -p avenger-typst-label --features raster,bundled-fonts
cargo test --locked --release -p avenger-cli --test render --test quarto2_engine
cargo test --locked --release -p avenger-svg
cargo fmt --all -- --check
cargo clippy --locked --release -p avenger-png -p avenger-cli --all-targets -- -D warnings
cargo tree --locked --target wasm32-unknown-unknown -e normal -p avenger-chart-web -p avenger-query-web -p avenger-sql-web
```

Measure the finished renderer on a label-heavy chart, 10,000 symbols, a long dashed line, a map and repeated Quarto exports. Record wall time, peak RSS and PNG size with compression held constant. Compare cold and warm runs. Inspect per-item mask allocation and repeated image conversion first if performance is poor. Avoid adding a second backend or benchmark dependency.

Land in reviewable increments following sections 1–2, 3, 4 and 5, adding the corresponding tests in each. Keep the integration change separable so it can be reverted independently if a regression appears. Finish when the native CPU and CLI tests pass without GPU skips, the normal exporter tree is clean, the existing web and interactive paths remain unchanged, and the output and dependency differences have been reviewed.
