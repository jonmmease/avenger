//! Android cursor artwork for recordings. See cursors/NOTICE for source and license.
//! Each recorder rasterizes a shape once at the video scale and caches it.
use avenger_common::cursor::CursorIcon::{self, *};
use avenger_style::ColorScheme;
use resvg::{
    tiny_skia::{Pixmap, Transform},
    usvg,
};

// The canvas size alone doesn't bound the cursor on tiny charts. At 16x,
// each cached 24-pixel cursor takes at most 384 × 384 × 4 bytes.
pub(super) fn check_scale(name: &str, scale: f32) -> Result<(), String> {
    if scale > 0. && scale <= 16. {
        Ok(())
    } else {
        Err(format!("{name} must be greater than 0 and at most 16"))
    }
}

pub(super) struct Cursor {
    hot: [i32; 2],
    bitmap: Pixmap,
}

/// AOSP's 24-unit canvases and their pointer-icon hotspots, in logical pixels.
fn artwork(icon: CursorIcon) -> (&'static str, [f32; 2]) {
    match icon {
        ContextMenu => (include_str!("cursors/context_menu.svg"), [4.5, 3.5]),
        Help | DndAsk => (include_str!("cursors/help.svg"), [4.5, 3.5]),
        Pointer => (include_str!("cursors/hand.svg"), [9.5, 2.5]),
        Progress | Wait => (include_str!("cursors/wait.svg"), [12., 12.]),
        Cell => (include_str!("cursors/cell.svg"), [12., 12.]),
        Crosshair => (include_str!("cursors/crosshair.svg"), [12., 12.]),
        Text => (include_str!("cursors/text.svg"), [12., 11.]),
        VerticalText => (include_str!("cursors/vertical_text.svg"), [12., 12.]),
        Alias => (include_str!("cursors/alias.svg"), [11.5, 11.5]),
        Copy => (include_str!("cursors/copy.svg"), [8.5, 7.5]),
        Move | AllScroll | AllResize => (include_str!("cursors/all_scroll.svg"), [12., 12.]),
        NoDrop | NotAllowed => (include_str!("cursors/nodrop.svg"), [8.5, 7.5]),
        Grab => (include_str!("cursors/grab.svg"), [9.5, 4.5]),
        Grabbing => (include_str!("cursors/grabbing.svg"), [8.5, 7.5]),
        EwResize | ColResize | EResize | WResize => (
            include_str!("cursors/horizontal_double_arrow.svg"),
            [12., 12.],
        ),
        NsResize | RowResize | NResize | SResize => (
            include_str!("cursors/vertical_double_arrow.svg"),
            [12., 12.],
        ),
        NeswResize | NeResize | SwResize => (
            include_str!("cursors/top_right_diagonal_double_arrow.svg"),
            [12., 12.],
        ),
        NwseResize | NwResize | SeResize => (
            include_str!("cursors/top_left_diagonal_double_arrow.svg"),
            [12., 12.],
        ),
        ZoomIn => (include_str!("cursors/zoom_in.svg"), [10.5, 9.5]),
        ZoomOut => (include_str!("cursors/zoom_out.svg"), [10.5, 9.5]),
        _ => (include_str!("cursors/arrow.svg"), [4.5, 3.5]),
    }
}

impl Cursor {
    pub(super) fn new(icon: CursorIcon, scale: f32, scheme: ColorScheme) -> Result<Self, String> {
        check_scale("--video-scale", scale)?;
        let (svg, hot) = artwork(icon);
        let mut options = usvg::Options::default();
        if scheme == ColorScheme::Dark {
            options.style_sheet = Some(
                ".ink { fill: white } .edge { fill: black } .ink[stroke] { stroke: black }".into(),
            );
        }
        let tree = usvg::Tree::from_str(svg, &options).expect("valid embedded cursor SVG");
        let side = (tree.size().width() * scale).ceil() as u32;
        let mut bitmap = Pixmap::new(side, side).ok_or("invalid cursor size")?;
        resvg::render(
            &tree,
            Transform::from_scale(scale, scale),
            &mut bitmap.as_mut(),
        );
        Ok(Self {
            hot: hot.map(|n| (n * scale).round() as i32),
            bitmap,
        })
    }

    pub(super) fn draw(&self, frame: &mut image::RgbaImage, x: f32, y: f32) {
        let left = x.round() as i64 - self.hot[0] as i64;
        let top = y.round() as i64 - self.hot[1] as i64;
        for (row, pixels) in self
            .bitmap
            .pixels()
            .chunks_exact(self.bitmap.width() as usize)
            .enumerate()
        {
            let Ok(y) = u32::try_from(top + row as i64) else {
                continue;
            };
            for (i, p) in pixels.iter().enumerate() {
                if p.alpha() == 0 {
                    continue;
                }
                let Ok(x) = u32::try_from(left + i as i64) else {
                    continue;
                };
                let Some(dst) = frame.get_pixel_mut_checked(x, y) else {
                    continue;
                };
                // tiny-skia stores premultiplied RGBA. The recording background is opaque.
                for (channel, src) in
                    dst.0
                        .iter_mut()
                        .zip([p.red(), p.green(), p.blue(), p.alpha()])
                {
                    *channel =
                        src + ((*channel as u16 * (255 - p.alpha() as u16) + 127) / 255) as u8;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scale_bounds_the_bitmap_independently_of_canvas_size() {
        let cursor = Cursor::new(Default, 16., ColorScheme::Light).unwrap();
        assert_eq!(cursor.bitmap.width(), 384);
        for scale in [0., 16.01, f32::NAN, f32::INFINITY] {
            assert!(Cursor::new(Default, scale, ColorScheme::Light).is_err());
        }
    }

    #[test]
    fn every_asset_renders_in_both_schemes() {
        let mut shapes = std::collections::HashSet::new();
        for icon in [
            Default,
            ContextMenu,
            Help,
            Pointer,
            Wait,
            Cell,
            Crosshair,
            Text,
            VerticalText,
            Alias,
            Copy,
            Move,
            NoDrop,
            Grab,
            Grabbing,
            EwResize,
            NsResize,
            NeswResize,
            NwseResize,
            ZoomIn,
            ZoomOut,
        ] {
            assert!(
                shapes.insert(artwork(icon).0),
                "duplicate artwork for {icon:?}"
            );
            let light = Cursor::new(icon, 1.5, ColorScheme::Light).unwrap();
            let dark = Cursor::new(icon, 1.5, ColorScheme::Dark).unwrap();
            assert_eq!(light.bitmap.width(), 36);
            assert_eq!(light.hot, dark.hot);
            assert_ne!(light.bitmap.data(), dark.bitmap.data(), "{icon:?}");
            for cursor in [light, dark] {
                let pixels = cursor.bitmap.pixels();
                assert!(
                    pixels.iter().any(|p| p.alpha() == 255 && p.red() < 10),
                    "{icon:?}"
                );
                assert!(
                    pixels.iter().any(|p| p.alpha() == 255 && p.red() > 245),
                    "{icon:?}"
                );
            }
        }
    }

    #[test]
    fn scale_hotspots_before_rounding_and_clip_at_the_canvas_edge() {
        for (icon, hot) in [
            (Default, [9, 7]),
            (Grab, [19, 9]),
            (Grabbing, [17, 15]),
            (Move, [24, 24]),
            (NwseResize, [24, 24]),
        ] {
            assert_eq!(Cursor::new(icon, 2., ColorScheme::Light).unwrap().hot, hot);
        }
        for (scheme, ink) in [(ColorScheme::Light, 0), (ColorScheme::Dark, 255)] {
            let mut frame = image::RgbaImage::new(40, 40);
            let cursor = Cursor::new(Crosshair, 2., scheme).unwrap();
            cursor.draw(&mut frame, 0., 39.);
            assert_eq!(frame.get_pixel(0, 39).0, [ink, ink, ink, 255]);
            assert_eq!(frame.get_pixel(39, 0).0, [0; 4]);
        }
    }
}
