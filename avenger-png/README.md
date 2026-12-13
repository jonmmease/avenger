# avenger-png

Render a finished Avenger scene synchronously on the CPU with tiny-skia 0.12.0. The native exporter needs no graphics adapter, display, or async runtime. Interactive views continue to use their existing renderers.

```rust
use avenger_png::{AvengerPngError, PngRenderOptions, PngRenderer};
use avenger_scenegraph::scene_graph::SceneGraph;
use avenger_typst_label::LabelEngine;

fn transparent_png(scene: &SceneGraph, engine: &LabelEngine) -> Result<Vec<u8>, AvengerPngError> {
    PngRenderer::new()
        .with_options(PngRenderOptions {
            scale: 2.0,
            background: None,
            ..Default::default()
        })
        .render_scene_graph(scene, engine)
}
```

Reuse the engine and fonts used for layout. The caller supplies any image resolver through `with_images`. Each export reads ready images once per URL. Resolve or wait for resources first. By default, missing resources produce `ImagesNotReady` with their URLs in scene order. Set `allow_unready_images` to draw available placeholders and skip missing pixels.

The defaults are 1× and opaque white. Backgrounds use straight sRGB and alpha from 0 to 1. `render_rgba` returns top-to-bottom straight RGBA8, the same pixels that `render_scene_graph` encodes with fast PNG compression. Antialiasing, image filtering and compressed sizes can differ from GPU output.

Both logical sides and scale must be finite and positive. Each scaled side truncates to whole pixels and must be at least one pixel. Each surface is limited to 64 Mi pixels (8192 × 8192, or another aspect ratio). At that limit, RGBA takes 256 MiB. Additional memory includes a clip mask, image and label surfaces, cached resources and encoded bytes. Mesh layers crop to the viewport and reduce resolution above 8192 pixels per side. Patterns use 256-pixel tiles. One export allows a combined million stripe, lattice, dash and gap candidates, including tile margins.

Run `cargo test --release --locked -p avenger-png` for scene parity, pixel, resource and visual regression tests. Visual tests write to `tests/output` for comparison with `tests/baselines`.
