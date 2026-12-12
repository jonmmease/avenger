//! Research harness only. See the accompanying report for the temporary manifest.
use avenger_color::ColorOrGradient;
use avenger_render_fixtures::{parity, raster, scene};
use avenger_scenegraph::{
    marks::rect::SceneRectMark,
    render::{
        items::path_items,
        paint::{resolve_paint, ResolvedPaint},
    },
    scene_graph::SceneGraph,
};
use avenger_svg::{SvgRenderOptions, SvgRenderer};
use avenger_typst_label::{EngineOptions, LabelEngine};
use base64::{prelude::BASE64_STANDARD, Engine};
use raqote as rq;
use resvg::{tiny_skia as sk, usvg};
use std::{hint::black_box, time::Instant};
use vello_cpu::{
    color::palette::css, kurbo::Rect, peniko::Gradient, Pixmap, RenderContext, Resources,
};

// Only parses the exact format emitted by Avenger's fixture writer.
struct Faces(Vec<(String, usvg::FontData)>);
impl usvg::FontResolver for Faces {
    fn select_font(&self, font: &usvg::Font) -> Option<usvg::FontKey> {
        font.families().iter().find_map(|f| match f {
            usvg::FontFamily::Named(name) => self
                .0
                .iter()
                .position(|(alias, _)| alias == name)
                .map(|i| usvg::FontKey(i as u64)),
            _ => None,
        })
    }
    fn select_fallback(
        &self,
        _: char,
        _: &usvg::Font,
        _: &[usvg::FontKey],
    ) -> Option<usvg::FontKey> {
        None
    }
    fn load(&self, k: usvg::FontKey) -> Option<usvg::FontData> {
        Some(self.0.get(k.0 as usize)?.1.clone())
    }
}
fn raster51(svg: &str, scale: f32) -> sk::Pixmap {
    let faces = Faces(
        svg.split("@font-face {")
            .skip(1)
            .map(|rule| {
                let field = |key: &str| rule.split_once(key).unwrap().1.split('"').next().unwrap();
                let alias = field("font-family: \"");
                let (header, body) = field("src: url(\"").split_once(',').unwrap();
                let bytes = BASE64_STANDARD.decode(body).unwrap();
                let bytes = if header.contains("woff2") {
                    font_subset::FontReader::new(&bytes)
                        .unwrap()
                        .read()
                        .unwrap()
                        .to_opentype()
                } else {
                    bytes
                };
                (alias.into(), usvg::FontData::new(bytes, 0))
            })
            .collect(),
    );
    let tree = usvg::Tree::from_str(
        svg,
        &Default::default(),
        &usvg::Resolvers {
            font: &faces,
            ..Default::default()
        },
    )
    .unwrap();
    let mut buf = sk::Pixmap::new(
        (tree.size().width() * scale) as u32,
        (tree.size().height() * scale) as u32,
    )
    .unwrap();
    resvg::render(
        &tree,
        sk::Transform::from_scale(scale, scale),
        &mut buf.as_mut(),
    );
    buf
}

// All nine radial fixtures are single rectangles with opaque red-to-blue stops on white.
// Samples lie inside the rectangle, so painting the whole page tests the paint in isolation.
fn direct(case: &parity::Case) -> [usize; 3] {
    let scene = &case.scene;
    let items = path_items(&scene.marks[0], scene.origin).unwrap();
    assert_eq!(items.len(), 1);
    let item = &items[0];
    let Some(ResolvedPaint::Radial(g, b)) =
        resolve_paint(item.fill.unwrap().paint, item.gradients, item.bounds).unwrap()
    else {
        assert_eq!(case.name, "radial-identical");
        assert!(case.samples.iter().all(|(_, p)| *p == [255; 4]));
        return [0; 3];
    };
    assert_eq!(g.stops.len(), 2);
    assert_eq!(g.stops[0].color, [1., 0., 0., 1.]);
    assert_eq!(g.stops[1].color, [0., 0., 1., 1.]);
    let (w, h) = ((scene.width * 2.) as u16, (scene.height * 2.) as u16);
    let s = 2. * (b.max[0] - b.min[0]);
    let (x, y) = (2. * b.min[0], 2. * b.min[1]);
    let (x0, y0, r0, x1, y1, r1) = (
        x + s * g.x0,
        y + s * g.y0,
        s * g.r0,
        x + s * g.x1,
        y + s * g.y1,
        s * g.r1,
    );
    let mut tiny = sk::Pixmap::new(w.into(), h.into()).unwrap();
    tiny.fill(sk::Color::WHITE);
    let paint = sk::Paint {
        shader: sk::RadialGradient::new(
            (g.x0, g.y0).into(),
            g.r0,
            (g.x1, g.y1).into(),
            g.r1,
            vec![
                sk::GradientStop::new(0., sk::Color::from_rgba8(255, 0, 0, 255)),
                sk::GradientStop::new(1., sk::Color::from_rgba8(0, 0, 255, 255)),
            ],
            sk::SpreadMode::Pad,
            sk::Transform::from_row(s, 0., 0., s, x, y),
        )
        .unwrap(),
        ..Default::default()
    };
    tiny.fill_rect(
        sk::Rect::from_xywh(0., 0., w as _, h as _).unwrap(),
        &paint,
        Default::default(),
        None,
    );

    let mut ctx = RenderContext::new(w, h);
    let page = Rect::new(0., 0., w as _, h as _);
    ctx.set_paint(css::WHITE);
    ctx.fill_rect(&page);
    ctx.set_paint(
        Gradient::new_two_point_radial((x0 as f64, y0 as f64), r0, (x1 as f64, y1 as f64), r1)
            .with_stops([css::RED, css::BLUE]),
    );
    ctx.fill_rect(&page);
    let v = render(ctx, w, h);

    let mut dt = rq::DrawTarget::new(w.into(), h.into());
    dt.clear(rq::SolidSource::from_unpremultiplied_argb(
        255, 255, 255, 255,
    ));
    let grad = rq::Gradient {
        stops: vec![
            rq::GradientStop {
                position: 0.,
                color: rq::Color::new(255, 255, 0, 0),
            },
            rq::GradientStop {
                position: 1.,
                color: rq::Color::new(255, 0, 0, 255),
            },
        ],
    };
    let src = rq::Source::new_two_circle_radial_gradient(
        grad,
        rq::Point::new(x0, y0),
        r0,
        rq::Point::new(x1, y1),
        r1,
        rq::Spread::Pad,
    );
    dt.fill_rect(0., 0., w as _, h as _, &src, &Default::default());
    let mut failures = [0; 3];
    for &([x, y], expected) in &case.samples {
        let i = (2 * y * w as u32 + 2 * x) as usize;
        let p = v.data()[i];
        let [a, r, g, b] = dt.get_data()[i].to_be_bytes();
        for (n, value) in [rgba(&tiny, i), [p.r, p.g, p.b, p.a], [r, g, b, a]]
            .into_iter()
            .enumerate()
        {
            failures[n] += mismatch(value, expected) as usize;
        }
    }
    failures
}
fn render(mut ctx: RenderContext, w: u16, h: u16) -> Pixmap {
    let mut out = Pixmap::new(w, h);
    ctx.flush();
    ctx.render(&mut out, &mut Resources::new());
    out
}
fn rgba(buf: &sk::Pixmap, i: usize) -> [u8; 4] {
    buf.data()[4 * i..4 * i + 4].try_into().unwrap()
}
fn mismatch(p: [u8; 4], q: [u8; 4]) -> bool {
    p.into_iter().zip(q).any(|(a, b)| a.abs_diff(b) > 3)
}
fn main() {
    let engine = LabelEngine::new(EngineOptions {
        fonts: scene::fonts(),
    });
    let renderer = SvgRenderer::new().with_options(SvgRenderOptions {
        allow_unready_images: true,
        ..Default::default()
    });
    smoke(&engine);
    let cases = parity::cases();
    let mut no_points = 0;
    let mut large_diff = 0;
    let mut total = [0; 2];
    let mut samples = [0; 2];
    println!("case points mismatches: resvg47 resvg51 [tiny12 vello raqote]");
    for case in &cases {
        let svg = renderer.render_scene_graph(&case.scene, &engine).unwrap();
        let old = raster::svg_to_png(&svg, 2.);
        let new = raster51(&svg, 2.);
        assert_eq!(old.dimensions(), (new.width(), new.height()));
        let ix = case.resvg_reference as usize;
        if case.samples.is_empty() {
            no_points += 1;
        }
        assert!(new.pixels().iter().all(|p| p.alpha() == 255));
        if case.resvg_reference {
            let count = old
                .pixels()
                .enumerate()
                .filter(|(i, p)| {
                    p.0.into_iter()
                        .zip(rgba(&new, *i))
                        .any(|(a, b)| a.abs_diff(b) > 20)
                })
                .count();
            if count >= old.pixels().len() / 100 {
                large_diff += 1;
                println!("{} differs {count}", case.name);
            }
        }
        total[ix] += 1;
        samples[ix] += case.samples.len();
        let mut failed = [0; 2];
        for &([x, y], expected) in &case.samples {
            let i = (2 * y * new.width() + 2 * x) as usize;
            failed[0] += mismatch(old.get_pixel(2 * x, 2 * y).0, expected) as usize;
            failed[1] += mismatch(rgba(&new, i), expected) as usize;
        }
        if !case.resvg_reference {
            println!(
                "{} {} {:?} {:?}",
                case.name,
                case.samples.len(),
                failed,
                direct(case)
            );
        } else if failed != [0; 2] {
            println!("{} {:?}", case.name, failed)
        }
    }
    println!(
        "{no_points} cases without samples, {large_diff} reference cases exceeding image tolerance"
    );
    println!("samples only / full reference: {total:?} cases {samples:?} samples");
    for (name, scene) in [
        ("gallery", scene::gallery()),
        ("contrast", scene::contrast_labels()),
        ("path", scene::konva_text_path()),
    ] {
        let svg = renderer.render_scene_graph(&scene, &engine).unwrap();
        let old = raster::svg_to_png(&svg, 2.);
        let new = raster51(&svg, 2.);
        assert_eq!(old.dimensions(), (new.width(), new.height()));
        assert!(new.pixels().iter().all(|p| p.alpha() == 255));
        let mae = old
            .as_raw()
            .iter()
            .zip(new.data())
            .map(|(a, b)| a.abs_diff(*b) as f64)
            .sum::<f64>()
            / new.data().len() as f64;
        println!("{name} MAE {mae:.5}, {} SVG bytes", svg.len());
        time("scene to SVG", || {
            renderer.render_scene_graph(&scene, &engine).unwrap()
        });
        time("SVG to pixels", || raster51(&svg, 2.));
        encode(&new);
    }
    bench(&renderer, &engine);
}
fn time<T>(label: &str, mut f: impl FnMut() -> T) {
    black_box(f());
    let mut samples = [0.; 9];
    for value in &mut samples {
        let start = Instant::now();
        black_box(f());
        *value = start.elapsed().as_secs_f64() * 1000.;
    }
    samples.sort_by(f64::total_cmp);
    println!("{label}: {:.3} ms", samples[4]);
}

fn bench(renderer: &SvgRenderer, engine: &LabelEngine) {
    let mut state = 71u32;
    let mut rnd = || {
        state = state.wrapping_mul(1664525).wrapping_add(1013904223);
        (state >> 8) as f32 / 16777216.
    };
    for n in [100, 10000] {
        let pts: Vec<_> = (0..n).map(|_| (rnd() * 1194., rnd() * 794.)).collect();
        let mark = SceneRectMark {
            len: n,
            x: pts.iter().map(|p| p.0).collect::<Vec<_>>().into(),
            y: pts.iter().map(|p| p.1).collect::<Vec<_>>().into(),
            width: Some(6.0.into()),
            height: Some(6.0.into()),
            fill: ColorOrGradient::Color([0., 0., 1., 0.6]).into(),
            ..Default::default()
        };
        let scene = SceneGraph {
            width: 1200.,
            height: 800.,
            origin: [0.; 2],
            marks: vec![mark.into()],
        };
        let svg = renderer.render_scene_graph(&scene, engine).unwrap();
        println!("{n} rects, {} SVG bytes", svg.len());
        time("scene to SVG", || {
            renderer.render_scene_graph(&scene, engine).unwrap()
        });
        time("SVG to pixels", || raster51(&svg, 1.));
        let mut paint = sk::Paint::default();
        paint.set_color_rgba8(0, 0, 255, 153);
        let draw = || {
            let mut out = sk::Pixmap::new(1200, 800).unwrap();
            out.fill(sk::Color::WHITE);
            for &(x, y) in &pts {
                out.fill_rect(
                    sk::Rect::from_xywh(x, y, 6., 6.).unwrap(),
                    &paint,
                    Default::default(),
                    None,
                )
            }
            out
        };
        time("tiny 12", draw);
        let pix = draw();
        time("encode_png", || pix.encode_png().unwrap());
        let pixels = raster51(&svg, 1.);
        encode(&pixels);
        if n == 10000 {
            circles(&pts);
        }
        time("vello", || {
            let mut ctx = RenderContext::new(1200, 800);
            ctx.set_paint(css::WHITE);
            ctx.fill_rect(&Rect::new(0., 0., 1200., 800.));
            ctx.set_paint(vello_cpu::peniko::Color::from_rgba8(0, 0, 255, 153));
            for &(x, y) in &pts {
                ctx.fill_rect(&Rect::new(x as _, y as _, (x + 6.) as _, (y + 6.) as _));
            }
            render(ctx, 1200, 800)
        });
        let blue = rq::Source::Solid(rq::SolidSource::from_unpremultiplied_argb(153, 0, 0, 255));
        time("raqote", || {
            let mut dt = rq::DrawTarget::new(1200, 800);
            dt.clear(rq::SolidSource::from_unpremultiplied_argb(
                255, 255, 255, 255,
            ));
            for &(x, y) in &pts {
                dt.fill_rect(x, y, 6., 6., &blue, &Default::default());
            }
            dt
        });
    }
}

fn encode(pix: &sk::Pixmap) {
    let fast = || {
        let data = pix.clone().take_demultiplied();
        let mut buf = Vec::new();
        let mut enc = png::Encoder::new(&mut buf, pix.width(), pix.height());
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.set_compression(png::Compression::Fast);
        enc.write_header().unwrap().write_image_data(&data).unwrap();
        buf
    };
    let normal = || pix.encode_png().unwrap();
    assert_eq!(sk::Pixmap::decode_png(&fast()).unwrap().data(), pix.data());
    println!(
        "{}x{} default {} bytes, fast {} bytes",
        pix.width(),
        pix.height(),
        normal().len(),
        fast().len()
    );
    time("default PNG", normal);
    time("fast PNG", fast);
}
fn circles(pts: &[(f32, f32)]) {
    use vello_cpu::kurbo::{Circle, Shape};
    time("tiny12 circles", || {
        let mut paint = sk::Paint::default();
        paint.set_color_rgba8(0, 0, 255, 153);
        let mut out = sk::Pixmap::new(1200, 800).unwrap();
        out.fill(sk::Color::WHITE);
        for &(x, y) in pts {
            let path = sk::PathBuilder::from_circle(x + 3., y + 3., 3.).unwrap();
            out.fill_path(
                &path,
                &paint,
                sk::FillRule::Winding,
                Default::default(),
                None,
            );
        }
        out
    });
    time("vello circles", || {
        let mut ctx = RenderContext::new(1200, 800);
        ctx.set_paint(css::WHITE);
        ctx.fill_rect(&Rect::new(0., 0., 1200., 800.));
        ctx.set_paint(vello_cpu::peniko::Color::from_rgba8(0, 0, 255, 153));
        for &(x, y) in pts {
            ctx.fill_path(&Circle::new((x as f64 + 3., y as f64 + 3.), 3.).to_path(0.1));
        }
        render(ctx, 1200, 800)
    });
}

// Check straight alpha in the file, not the premultiplied bytes in the pixmap.
fn smoke(engine: &LabelEngine) {
    let renderer = SvgRenderer::new().with_options(SvgRenderOptions {
        background: None,
        ..Default::default()
    });
    let mut scene = SceneGraph {
        width: 200.5,
        height: 70.5,
        origin: [0.; 2],
        marks: vec![SceneRectMark {
            x: 10.0.into(),
            y: 10.0.into(),
            width: Some(50.0.into()),
            height: Some(25.0.into()),
            fill: ColorOrGradient::Color([1., 0., 0., 0.25]).into(),
            ..Default::default()
        }
        .into()],
    };
    let svg = renderer.render_scene_graph(&scene, engine).unwrap();
    let buf = raster51(&svg, 1.5);
    assert_eq!((buf.width(), buf.height()), (300, 105));
    let bytes = buf.encode_png().unwrap();
    let mut reader = png::Decoder::new(std::io::Cursor::new(&bytes))
        .read_info()
        .unwrap();
    let mut out = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut out).unwrap();
    assert_eq!(info.color_type, png::ColorType::Rgba);
    assert_eq!(out[3], 0);
    let i = 4 * (30 * 300 + 30);
    assert!(!mismatch(
        out[i..i + 4].try_into().unwrap(),
        [255, 0, 0, 64]
    ));
    println!("alpha smoke: {:?}", &out[i..i + 4]);

    scene.marks = vec![scene::text("Avenger", 10., 45., 30.).into()];
    let svg = renderer.render_scene_graph(&scene, engine).unwrap();
    let mut empty = sk::Pixmap::new(200, 70).unwrap();
    let tree = usvg::Tree::from_str(&svg, &Default::default(), &Default::default()).unwrap();
    resvg::render(&tree, sk::Transform::identity(), &mut empty.as_mut());
    let ink = |p: &sk::Pixmap| p.pixels().iter().filter(|px| px.alpha() > 0).count();
    println!(
        "text pixels without / with resolver: {} / {}",
        ink(&empty),
        ink(&raster51(&svg, 1.))
    );
}
