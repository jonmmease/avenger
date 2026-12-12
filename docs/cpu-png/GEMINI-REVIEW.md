# Gemini Neon review of the avenger-png plan

Cursor Agent completed a read-only review on December 12, 2026 with `gemini-4-neon-high`. The CLI identified the model as Gemini 4 Neon 300K High. Gemini reviewed the first draft and recommended revision before implementation. The [current plan](PLAN.md) incorporates follow-up changes. See also the [separate implementation review and follow-up fixes](VERIFICATION.md#independent-implementation-review).

## How the findings were addressed

| Finding | Decision after checking the code |
| --- | --- |
| Unbounded intermediate work | Section 2 specifies opt-in bounded helper paths for mesh rasterization, label ink and pattern generation. The page ceiling is a surface limit. Actual peak memory depends on allocations alive together. The label helper is called `rasterize_items`. Extreme mesh values warrant guards, though the suggested scale-underflow example was not reproduced. |
| Round dots and dashed overlap | Section 3 chooses shared outlines explicitly, following the WGPU treatment of dashed paint and covering isolated round caps. Regression fixtures will verify behavior. No assumption about every degenerate tiny-skia stroke is required. |
| Sizing and scale validation | Sections 2, 5 and 6 preserve physical pixel truncation and specify upfront PNG validation for single and batch invocations. The controls test currently expects a ceiling. Whether its present dimensions are fractional still needs checking during implementation. SVG and PDF behavior stays unchanged. |
| Gradient stops | Section 3 retains authored color order. The installed tiny-skia 0.12 source clamps offsets and makes positions monotonic. Sorting would reorder some authored colors. The exporter should validate non-finite values itself. |
| Pattern coverage | Section 4 follows SVG/PDF behavior for winding and miter limit 8 and calls out the discrepancy with the shared comments. The plan adds targeted tests, validation before culling and a tile margin. |
| Images and text | Section 4 distinguishes missing and malformed buffers and specifies filtering, alpha and fractional placement. A pattern is convenient for explicit edge antialiasing. The installed tiny-skia `draw_pixmap` also accepts a transform, despite its integer origin arguments. |
| Isolation and CI | An offline manifest check confirmed only tiny-skia 0.12.0 was new among external packages. Section 6 adds a standalone build and doctest verification to protect against Cargo feature unification. |
| Optional suggestions | Measure Quarto file sizes, bitmap conversion and clip memory before introducing compression options or additional caches. Both balanced and fast PNGs get the same base64 expansion factor. |

## Original reviewer response

The text below is the original CLI response about the earlier draft. The decisions above distinguish verified behavior from concerns raised for investigation.

---

# Engineering Design Review: `docs/cpu-png/PLAN.md`

## Executive Summary

The plan's core architecture—a native-only `avenger-png` crate backed by `tiny-skia 0.12.0`, direct `png 0.18` encoding, `SceneDisplayList` traversal, tiled pattern masks, and a clean swap of `avenger-cli/src/render.rs::draw`—is sound and well-aligned with `avenger-pdf` and `avenger-svg`.

However, cross-checking the plan against the workspace source reveals **several implementation blockers and correctness gaps** in memory safety (unbounded allocations inside existing shared helpers), stroke cap/overlap parity, gradient error semantics, pattern validation and miter/fill drift, dimension parity with existing CLI tests, and text/image compositing details.

---

## Required Changes (Blockers & Correctness Gaps)

### P0 — Blockers

#### 1. Unbounded allocations and float/int overflows in shared helpers bypass the page memory cap (Plan §2, §4)
Plan §2 correctly notes that a 64 Mi px page cap does not bound source images, glyph rasters, or mesh helpers, and calls for testing tiny scenes with oversized marks—but three shared helpers the plan depends on directly currently have **panic, infinite-underflow, or OOM hazards** that must be fixed or guarded *before* switching the CLI:
- **`SceneMeshImageMark::rasterize`** (`avenger-scenegraph/src/marks/mesh_image.rs:150-184, 274`):
  - A mesh spanning `[0, 0]..[8192, 8192]` inside a `10×10` scene allocates **two** infallible `8192×8192×4` buffers (`data` + `layer` = **512 MiB**), ignoring `avenger-png`'s 256 MiB ceiling and without clipping to the visible viewport.
  - Non-finite or huge coordinates (e.g. `±1e38`) overflow `max_x * scale` to `inf`, saturate `width` to `usize::MAX`, and halve `scale` down to `0.0` in the `while` loop, returning `NaN` placement (`left / scale`) at line 274.
- **`LabelEngine::raster` / `render_frame`** (`avenger-typst-label/src/typst_render/mod.rs:118-126`):
  - `(bounds.right * scale).ceil() as i32 + 1` and `right - left` have no overflow check (debug panic / release wrap on huge `font_size` or huge `text_path`), and `tiny_skia::Pixmap::new(width, height)` allows allocations up to `i32::MAX / 4` (~2 GiB) for a single label in a tiny scene.
- **`build_layered_pattern_geometry`** (`avenger-scenegraph/src/render/pattern.rs:250-252, 370-373, 392-393`):
  - `k_start..=k_end`, `min_i..=max_i`, and `j_start..=j_end` use unchecked `as i32` casts and unbounded loops. Even after clamping `host_bounds` to a `1000×1000` visible page, a valid tiny `spacing = 1e-5` or tiny `cell_area` generates $10^8+$ primitives and OOMs/hangs before tile rasterization.
- **Peak memory accounting** (Plan §2): A 64 Mi px `Pixmap` (256 MiB) + one full-page `Mask` (64 MiB) + `Vec<u8>` PNG output buffer (up to ~256 MiB for incompressible data) peaks near **384–576 MiB**, not 256 MiB.

**Concrete fixes:**
1. Pass viewport clip bounds and a byte/pixel budget into `SceneMeshImageMark::rasterize` (or add a bounded/clipped variant) with finite-extent validation and fallible allocation (`try_reserve_exact`), rejecting non-finite bounds before the `scale /= 2.0` loop.
2. Add checked `i64` extent arithmetic and a max-pixel ceiling in `avenger-typst-label/src/typst_render/mod.rs::render_frame` returning `RasterError::TooLarge` before allocating.
3. Guard `build_layered_pattern_geometry` (or validate in `avenger-png` prior to generation) with checked `i64` index bounds and a documented primitive-count ceiling, returning a typed error instead of OOMing.
4. Document the true worst-case peak (~384–576 MiB) alongside the 64 Mi px surface cap, or tighten the default cap if 256 MiB total RSS is intended.

---

#### 2. `PathItem::stroke_outline()` does not cover `isolated-Round`, `zero-dash-Round`, or translucent overlapping dashes (Plan §3.6)
Plan §3.6 directs calling `PathItem::stroke_outline()` first and submitting other dashed strokes through `dash_path` into `tiny-skia`'s stroker:
- `PathItem::stroke_outline()` (`avenger-scenegraph/src/render/items.rs:56-70`) delegates to `needs_explicit_caps` (`avenger-scenegraph/src/render/stroke.rs:214-228`), which returns **`false`** for:
  1. **Undashed `StrokeCap::Round` isolated points** (`isolated-Round`, `avenger-render-fixtures/src/parity.rs:835-854`), because `needs_explicit_caps` assumes native SVG/PDF draws round caps on `M x y L x y`.
  2. **Dashed `StrokeCap::Round` with zero-length dashes** (`zero-dash-Round`, `parity.rs:858-875`), because the undashed rule path has nonzero length (`zero_length_subpath == false`)—only `dash_path` later emits the zero-length `Begin(at); Line(at); End(false)` subpaths (`stroke.rs:64-67`).
  3. **Translucent self-crossing / overlapping dashes** (`dash-crossing-translucent`, `dash-crossing-gradient`, `dash-overlap`, `parity.rs:878-928`). Notice `avenger-wgpu/src/marks/multi.rs:2223-2228` explicitly bypasses `PathItem::stroke_outline()` and calls `stroke_outline()` directly whenever `stroke_dash.is_some() && !opaque`.
- In `tiny-skia`, `PathStroker` drops degenerate zero-length `move_to(p); line_to(p)` segments unless explicitly handled, and self-crossing strokes with opposing orientations can cancel under `FillRule::Winding` instead of unioning like `stroke_outline` (`resolve_contours` via `i_overlay`).

**Concrete fix:**
- Do not rely solely on `PathItem::stroke_outline()`. Call `avenger_scenegraph::render::stroke::stroke_outline` directly whenever:
  - `needs_explicit_caps` is true, **or**
  - `cap == StrokeCap::Round` and either `!zero_length_subpaths(&item.path).is_empty()` or `dash_pattern` contains a `0.0` on-dash (accounting for odd-length repetition), **or**
  - the stroke paint is translucent and dashed (or self-intersecting), matching `avenger-wgpu/src/marks/multi.rs:2223-2228`.
- Verify `isolated-Round`, `zero-dash-Round`, `dash-crossing-translucent`, `dash-crossing-gradient`, and `dash-overlap` explicitly at Checkpoint 2.

---

#### 3. Existing CLI test assertion conflicts with `CanvasDimensions` truncation, and `--scale` validation is underspecified (Plan §2, §5, §6)
- **Truncation vs `.ceil()` mismatch**: Plan §2 commits to preserving `CanvasDimensions` truncation (`(size * scale) as u32`, `avenger-common/src/canvas.rs:8-13`). However, `avenger-cli/tests/render.rs:178-181` (`a_chart_of_widgets_renders_at_its_natural_size`) currently asserts:
  ```rust
  assert_eq!(
      [image.width() as f32, image.height() as f32],
      [controls[0].ceil(), controls[1].ceil()]
  );
  ```
  `avenger-chart-eval` does not unconditionally ceil scene dimensions. Once the `without a GPU` early return at line 172 is removed, any fractional natural width/height on `controls.av.sql` will fail this test by 1 px under truncation.
- **Unchecked `--scale` and Quarto `scale` / `fig-dpi`**:
  - `avenger-cli/src/lib.rs:270, 390, 405` accepts any `f32` for `--scale` (no parser validation like `parse_size`). Under `render --all` (`avenger-cli/src/render.rs:193-195`), an error from `draw()` becomes a per-target `Report` (exit 1) rather than an upfront usage error (exit 2), and invalid `--scale` is silently ignored for SVG/PDF.
  - `avenger-cli/src/quarto2_engine.rs:189, 248-251` passes unchecked JSON `request.image.scale` and `(dpi / 96.0) as f32` into `options.scale`.
- **Parity reference sizing caveat**: `avenger-render-fixtures/src/raster.rs:53` computes `resvg` reference dimensions via `tree.size().to_int_size().scale_by(scale)` (rounds/ceils to integer logical size *before* scaling), which differs from `CanvasDimensions` truncation for fractional logical sizes.

**Concrete fixes:**
1. Verify `controls`'s actual logical dimensions in `a_chart_of_widgets_renders_at_its_natural_size` and reconcile the assertion with `CanvasDimensions` truncation before removing the skip.
2. Decide and specify where `--scale` validation lives in `avenger-cli`: validate `--scale` (finite, `> 0.0`) at CLI argument parsing (exit 2 across formats) in addition to `PngRenderer` validation, and validate `request.image.scale` / `fig-dpi` in `quarto2_engine.rs`.
3. Note in §2 that rejecting zero physical sides (`0.4 × 1.0 -> 0`) intentionally differs from `avenger-wgpu/src/offscreen.rs:33-34` (`.max(1)`), and keep parity scenes on integer logical dimensions when comparing against `raster::svg_to_png`.

---

### P1 — Important Correctness Gaps

#### 4. Gradient control/stop validation and `tiny-skia` `None` return semantics are missing (Plan §3.5)
`resolve_paint` (`avenger-scenegraph/src/render/paint.rs:64-110`) checks bounds positivity and gradient index bounds, but does **not** validate finite gradient coordinates/radii, non-negative radii, stop offset finiteness/range `[0, 1]`, or stop monotonicity. In `tiny-skia 0.12.0`:
- `GradientStop::new` / `NormalizedF32::new` rejects offsets outside `[0, 1]` or `NaN`.
- `LinearGradient::new` and `RadialGradient::new` return `None` on non-finite coordinates, negative `r0`/`r1`, non-invertible transforms (e.g. subnormal bounds), or unsorted stops.
- Compare `avenger-svg/src/renderer.rs:725-729` (errors on non-finite controls) and `avenger-pdf/src/renderer.rs:656` (clamps stop offsets to `0..=1`).
- Also, `docs/cpu-png/probe.rs:109-140` baked the 2× scene scale into the shader transform and drew with `Transform::identity()`. Plan §3.5 warns "Avoid applying the scene scale twice", which should be nailed down to an explicit contract.

**Concrete fixes:**
- Specify the exact transform split: shader local transform maps unit-box `[0, 1]^2` to **logical** bounds (`(w, 0, 0, h, min_x, min_y)` for linear; `(side, 0, 0, side, sq_min_x, sq_min_y)` for radial), and `fill_path`/`stroke_path` receives `Transform::from_scale(scale, scale)`.
- Validate finite controls and non-negative finite radii (returning a typed `InvalidPaint` error on malformed gradients, matching SVG/PDF), clamp finite stop offsets to `[0.0, 1.0]`, and stably sort stops while preserving repeated offsets.
- Explicitly distinguish `resolve_paint` `Ok(None)` (transparent/zero-area -> no-paint) from `Shader::new(...) == None` due to malformed input (error) vs degenerate coincident stops/subnormal bounds (fallback to final stop or no-paint).

---

#### 5. Pattern mask subtle bugs: validation bypass on offscreen hosts, miter limit drift vs SVG/PDF, tile margin, and ink alpha clamping (Plan §4 Patterns)
1. **Offscreen validation bypass**: Plan §4 restricts `context.host_bounds` to the visible logical region for large partially visible hosts. If a mark is completely offscreen, clamped `host_bounds` is empty, and `build_layered_pattern_geometry` (`avenger-scenegraph/src/render/pattern.rs:134-138`) returns `Ok(None)` *before* calling `pattern.validate()?`. That silently swallows invalid patterns that WGPU/PDF/SVG reject (`avenger-wgpu/src/marks/multi.rs:2379`).
2. **Miter limit drift against SVG/PDF**: Plan §4 sets pattern stroked primitives to miter limit `4` (matching the doc comment at `avenger-scenegraph/src/render/pattern.rs:100`) and filled primitives to `EvenOdd` (`pattern.rs:98`). However, both `avenger-pdf/src/renderer.rs:542, 550` (`FillRule::NonZero`, `miter_limit: SCENE_MITER_LIMIT` = 8) and `avenger-svg/src/renderer.rs:153, 897-907` (default `nonzero`, root `stroke-miterlimit="8"`) use **miter limit 8**. Sharp `SymbolPaint::Open` pattern symbols (`star`, `star-4`, `triangle`) will bevel differently against SVG/PDF reference images.
3. **Viewport-clamping margin**: Clamping `host_bounds` to the exact visible device rect without padding by at least AA margin (`>= 1.0 / scale`) can clip antialiased fringe coverage along tile/page edges.
4. **Unclamped ink alpha**: `PatternFill::validate` checks `opacity` in `0..=1`, but does not clamp `PatternInk::Solid { color, .. }` channels to `[0, 1]`; `geometry.ink` channels must be clamped before applying ink alpha.

**Concrete fixes:**
- Always call `pattern.validate()?` (and reject non-finite original host bounds) *before* intersecting `host_bounds` with the visible page/clip rect.
- Expand clamped logical `host_bounds` by `>= 1.0 / scale` (plus half stroke width if needed) before passing to `build_layered_pattern_geometry`.
- Resolve the miter limit discrepancy (`4` vs `SCENE_MITER_LIMIT = 8`) explicitly across `pattern.rs`, `avenger-png`, `avenger-svg`, and `avenger-pdf` (prefer `SCENE_MITER_LIMIT = 8` for parity with SVG/PDF, or update all three together).
- Clamp `geometry.ink` channels to `[0.0, 1.0]` before multiplying coverage.

---

#### 6. Image, mesh image, and text compositing mechanics need explicit specification (Plan §4)
- **`draw_pixmap` vs `Pattern` fill**: `tiny_skia::Pixmap::draw_pixmap` takes integer `(x: i32, y: i32)` and cannot express fractional destination bounds or non-uniform scaling cleanly. To match WGPU's fractional `(x0, y0)..(x1, y1)` text/image placement, rotation about `anchor`, non-uniform `SceneImageMark` scaling, and `SpreadMode::Pad` edge clamping, `avenger-png` should composite via `fill_rect` / `fill_path` with a `tiny_skia::Pattern` (`SpreadMode::Pad`, `FilterQuality::Nearest`/`Bilinear`) and explicitly choose `anti_alias`:
  - `anti_alias = false` for axis-aligned `SceneImageMark` / 1:1 `SceneMeshImageMark` quads avoids translucent edge seams on fractional bounds; `anti_alias = true` for rotated quads.
- **`SceneImageMark::transformed_path_iter` division-by-zero and negative-size flip** (`avenger-scenegraph/src/marks/image.rs:184-205`):
  - When `self.aspect == true`, `img_width as f32 / img_height as f32` and `*width / *height` produce `NaN`/`inf` if `img_height == 0` or `*height == 0.0`.
  - Negative `width` or `height` gets silently flipped into a positive box by `bounding_box(&path)`.
  - Guard `width > 0.0 && height > 0.0 && width.is_finite() && height.is_finite()` and `img.width > 0 && img.height > 0` before using `transformed_path_iter` bounds (matching `avenger-svg/src/renderer.rs:536` and `avenger-pdf/src/renderer.rs:387`).
- **Empty (`0×0`) vs malformed `RgbaImage` contract**: Plan §2 lists "invalid image data" as a typed error, while §4 says "Skip ... missing pixels. For nonempty sources validate checked RGBA lengths". Clarify:
  - `width == 0 && height == 0 && data.is_empty()` -> missing/placeholder -> **skip** (matches WGPU and `parity.rs` unready placeholders; intentionally differs from `avenger-pdf/src/renderer.rs:761-766`, which errors).
  - `(width == 0 || height == 0)` with `!data.is_empty()`, or `width * height * 4 != data.len()` -> **typed error** (`InvalidImageData`, matching `avenger-pdf/tests/export.rs:110`).
  - Apply the same validation to every `MeshImage` source **before** calling `SceneMeshImageMark::rasterize`, because `mesh_image.rs:123` silently skips `!image.has_pixels()` instead of returning an error.
- **Mesh image downscaling filter**: When `SceneMeshImageMark::rasterize` reduces scale above 8192 px, the returned bitmap is smaller than destination pixels and requires `FilterQuality::Bilinear` (`smooth = true`); when unreduced and pixel-aligned, use exact 1:1 placement with `FilterQuality::Nearest` to preserve sharp map tile seams.
- **Text positioning & faint-alpha round-trip**:
  - In `avenger-wgpu/src/marks/text.rs:99, 239-244`, `(raster.x * scale).round()` only removes float noise from `left as f32 / scale` (`typst_render/mod.rs:164`); `box_left`, `box_top`, and `raster.y` (`origin_y + LineBox::top`, `label/raster.rs:47`) remain fractional. Match `is_axis_aligned_angle` (`avenger-wgpu/src/marks/multi.rs:85-90`) including checking `angle.is_finite()`!
  - `SceneTextMark::halo_mark` (`avenger-scenegraph/src/marks/text.rs:309`) checks `halo.width > 0.0` without `is_finite()`, so `f32::INFINITY` passes through to `expanded_outline`. Guard `halo.width.is_finite()` (or fix in `halo_mark`).
  - `LabelEngine::raster` demultiplies its internal `tiny-skia 0.11` pixmap (`typst_render/mod.rs:160`), and `avenger-png` premultiplies it back for `tiny-skia 0.12`, then demultiplies the final page. Verify rounding on faint text edges (`alpha 1..63`) directly against `avenger-cli/tests/quarto2_engine.rs:259-267` (`a_transparent_png_keeps_the_colors_of_its_edges`).

---

#### 7. Dependency isolation documentation and CI standalone verification gaps (Plan §1, §6)
- **Transitive `image` and `png 0.17` are unavoidable in `avenger-png`'s normal tree**: Plan §1 bullet 3 states *"Keep `image`, `avenger-svg`, `avenger-render-fixtures` and bundled label fonts as dev dependencies where needed."* While `avenger-png` avoids a *direct* normal `image` dependency (inherent methods on `TextRaster::image: Option<Arc<image::RgbaImage>>` work without naming `image`), `image` (with workspace `png` feature) is **still** in `avenger-png`'s normal transitive graph via both `avenger-image/Cargo.toml:13` (unconditional) and `avenger-typst-label/Cargo.toml:10` (`raster = ["dep:image", "dep:tiny-skia"]`). Likewise, `avenger-typst-label/raster` pulls `tiny-skia 0.11.4` with default features, bringing `png 0.17.14` alongside workspace `png 0.18.1`. State this explicitly in §1 so tree audits don't treat `image` or `png 0.17` as unexpected regressions.
- **Standalone CI check must be added explicitly to `.github/workflows/rust.yml`**: The existing Linux workflow (`.github/workflows/rust.yml:37-44`) runs `--workspace` commands, which unify features across all workspace members (accidentally enabling `avenger-image/svg`, `avenger-typst-label/bundled-fonts`, etc.). Plan §6 mentions verifying normal features separately, so §5/§6 should explicitly plan adding a standalone `-p avenger-png` check step to `.github/workflows/rust.yml` (analogous to lines 48–51 for `avenger-layout`).
- **Doc tests with `bundled-fonts` in `[dev-dependencies]`**: `.github/workflows/rust.yml:74` runs `cargo test --release --workspace --locked --doc`. Unlike `avenger-pdf/Cargo.toml:29-31` (which puts `bundled-fonts` in normal `[dependencies]`), keeping `bundled-fonts` in `[dev-dependencies]` for `avenger-png` is preferable for binary size and works in doctests—verify `cargo test --locked --release -p avenger-png --doc` explicitly in §6's command list.

---

## Optional Improvements

1. **Expose PNG compression level (especially for Quarto)** (Plan §2, §5): `docs/cpu-png/README.md:79-89` measured `Compression::Fast` roughly doubling PNG size (189 KB → 389 KB) and flagged evaluating balanced compression for Quarto. In `avenger-cli/src/quarto2_engine.rs:601`, PNGs are base64-encoded inline into JSON/HTML (~2.7× size impact vs balanced). Adding a small `PngCompression` enum (`Fast` / `Balanced`, or defaulting Quarto to `Balanced`) avoids baking in size bloat without adding dependencies.
2. **Per-export cache for premultiplied `TextRaster` / `RgbaImage` bitmaps** (Plan §4, §6): `LabelEngine` caches straight-alpha rasters (`TextRasterKey`), so label-heavy charts and 10,000-symbol scenes will repeatedly convert the same `Arc<image::RgbaImage>` to premultiplied `tiny_skia::Pixmap` unless memoized per export (keyed by `TextRasterKey` or `Arc::as_ptr`).
3. **Shrink clip mask allocation for `Clip::Rect` / small clips** (Plan §3.4): Allocating a single full-page `Mask` costs 64 MiB on an 8192² surface. Using a tight mask or fast-pathing axis-aligned `Clip::Rect` bounds (when integer-aligned) cuts peak memory and zero-fill time on large pages.
4. **Update `CLAUDE.md` workspace crate list** alongside `avenger-cli/README.md` and `avenger-scenegraph/README.md` (Plan §5), and verify `avenger-cli` truly drops all direct `avenger-wgpu` and normal `image` usages (confirmed via grep: both are currently used only in `avenger-cli/src/render.rs:39, 1695, 1701`).

---

## Additional Validation Cases to Add to Plan §6

Add these targeted cases before switching `avenger-cli`:

| Area | Validation Case |
| --- | --- |
| **Memory safety (tiny scene, huge mark)** | `10×10` scene with: (a) `SceneMeshImageMark` spanning `[0, 0]..[8192, 8192]` and `±1e38` coords; (b) `SceneTextMark` with `font_size = 1e7` and `halo.width = f32::INFINITY`; (c) `PatternFill` with `spacing = 1e-5`. All must return typed errors (or bounded work) with low RSS and no panic. |
| **Strokes** | Explicit pixel assertions on `isolated-Round`, `zero-dash-Round`, `dash-crossing-translucent`, `dash-crossing-gradient`, `dash-overlap`, and a self-crossing translucent stroked figure-8 path. |
| **Gradients** | Negative radial `r0`/`r1`, `NaN`/`inf` controls, unsorted and out-of-`[0, 1]` stop offsets, repeated stops at identical offsets, 1D horizontal rule with `RadialGradient`, and `LinearGradient` on stroked paths (both native stroke and `stroke_outline` path). |
| **Patterns** | Offscreen mark carrying an **invalid** `PatternFill` (must still error); partially visible huge host verified pixel-identical to full-host crop across a tile boundary; `SymbolPaint::Open` sharp `star`/`triangle` checked against SVG/PDF miter limit; `PatternInk::Solid` with alpha `1.5` / `-0.2`. |
| **Images & mesh images** | `0×0` empty `RgbaImage` (skipped) vs `2×2` truncated buffer and `0×2` non-empty buffer (typed error), both on `SceneImageMark` and `SceneMeshImageMark`; negative `width`/`height` and `aspect = true` with `0` side; mesh image exceeding 8192 px at scale > 1 verifying smooth downscale vs aligned 1:1 sharpness. |
| **Text & alpha** | Unrotated + 90°/180°/270° + 28° rotated text with fractional `x`/`y`, `TextAlign::Center`, `TextBaseline::Middle`, `angle = NaN`; transparent-background light text checking faint-alpha RGB preservation (`r > 150` for `0 < a < 64`). |
| **CLI & Quarto** | `a_chart_of_widgets_renders_at_its_natural_size` without GPU skip verifying exact pixel dimensions; `--scale 0`, `--scale -1`, `--scale NaN` on single render and `render --all`; Quarto `fig-dpi: 150` (fractional scale `1.5625`) and invalid JSON `image.scale`; `cargo test --locked --release -p avenger-png --doc`. |

---

## Verdict

**Revise before implementation (approve with required changes).**

The architecture, crate boundaries, and rollout phasing are strong, and `tiny-skia 0.12.0` + `png 0.18` is the right technical choice. However, **P0 items 1–3** (bounding/validating the three shared helpers against DoS/OOM, closing the `Round`-cap and translucent-overlap stroke gaps, and resolving the `controls.png` `.ceil()` vs truncation mismatch and `--scale` validation) and **P1 items 4–7** (gradient validation, pattern offscreen validation & miter parity, image/text compositing contracts, and standalone CI gating) should be folded into `docs/cpu-png/PLAN.md` before coding starts so implementation doesn't hit avoidable rework at Checkpoints 2–3 or during the CLI switch.
