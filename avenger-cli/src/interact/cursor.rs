//! Artwork is cached at the recording's pixel density. Hotspots, unlike the
//! top-left corner of the artwork, always coincide with the pointer position.
use avenger_common::cursor::CursorIcon::{self, *};
use tiny_skia::{Paint, PathBuilder, Pixmap, Stroke, Transform};

pub(super) struct Cursor {
    hot: [i32; 2],
    bitmap: Pixmap,
}

impl Cursor {
    pub fn new(icon: CursorIcon, scale: f32) -> Self {
        #[cfg(target_os = "macos")]
        if let Some(cursor) = native(icon, scale) {
            return cursor;
        }
        vector(icon, scale)
    }
    pub fn draw(&self, frame: &mut image::RgbaImage, x: f32, y: f32) {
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

#[cfg(target_os = "macos")]
fn native(icon: CursorIcon, scale: f32) -> Option<Cursor> {
    use std::ffi::c_char;
    extern "C" {
        fn av_cursor(
            name: *const c_char,
            scale: f32,
            pixels: *mut u8,
            side: i32,
            hot: *mut i32,
        ) -> bool;
    }
    let name = match icon {
        Default => c"arrowCursor",
        Pointer => c"pointingHandCursor",
        Grab => c"openHandCursor",
        Grabbing => c"closedHandCursor",
        Text => c"IBeamCursor",
        VerticalText => c"IBeamCursorForVerticalLayout",
        Copy => c"dragCopyCursor",
        Alias => c"dragLinkCursor",
        NotAllowed | NoDrop => c"operationNotAllowedCursor",
        ContextMenu => c"contextualMenuCursor",
        Crosshair => c"crosshairCursor",
        EResize => c"resizeRightCursor",
        WResize => c"resizeLeftCursor",
        NResize => c"resizeUpCursor",
        SResize => c"resizeDownCursor",
        EwResize | ColResize => c"resizeLeftRightCursor",
        NsResize | RowResize => c"resizeUpDownCursor",
        ZoomIn => c"zoomInCursor",
        ZoomOut => c"zoomOutCursor",
        _ => return None,
    };
    let side = (64. * scale).ceil() as u32;
    let mut bitmap = Pixmap::new(side, side)?;
    let mut hot = [0; 2];
    // The native function writes a side-by-side RGBA square and two integers.
    unsafe {
        av_cursor(
            name.as_ptr(),
            scale,
            bitmap.data_mut().as_mut_ptr(),
            side as i32,
            hot.as_mut_ptr(),
        )
    }
    .then_some(Cursor { bitmap, hot })
}

fn vector(icon: CursorIcon, scale: f32) -> Cursor {
    let side = (28. * scale).ceil() as u32;
    let mut bitmap = Pixmap::new(side, side).unwrap();
    let mut path = PathBuilder::new();
    let mut hot = [14., 14.];
    let mut fill = false;
    let mut line = |points: &[(f32, f32)]| {
        path.move_to(points[0].0, points[0].1);
        for &(x, y) in &points[1..] {
            path.line_to(x, y);
        }
    };
    match icon {
        Crosshair | Cell => {
            line(&[(4., 14.), (24., 14.)]);
            line(&[(14., 4.), (14., 24.)]);
        }
        Text | VerticalText => {
            line(&[(11., 5.), (17., 5.)]);
            line(&[(14., 5.), (14., 23.)]);
            line(&[(11., 23.), (17., 23.)]);
        }
        Grab | Grabbing | Pointer => {
            fill = true;
            let top = if icon == Grabbing { 10. } else { 5. };
            let index = if icon == Pointer {
                hot = [10., 3.];
                3.
            } else {
                top + 1.
            };
            let top = if icon == Pointer { 11. } else { top };
            line(&[
                (9., 23.),
                (9., 21.),
                (4., 14.),
                (5., 12.),
                (9., 15.),
                (8., index),
                (11., index),
                (12., 12.),
                (12., top),
                (15., top),
                (16., 12.),
                (16., top + 1.),
                (19., top + 1.),
                (19., 13.),
                (20., top + 4.),
                (22., top + 4.),
                (21., 18.),
                (19., 23.),
                (9., 23.),
            ]);
        }
        Move | AllScroll | EwResize | ColResize | EResize | WResize | NsResize | RowResize
        | NResize | SResize | NeswResize | NeResize | SwResize | NwseResize | NwResize
        | SeResize => {
            let mut axis = |dx: f32, dy: f32| {
                let point = |a: f32, b: f32| (14. + a * dx - b * dy, 14. + a * dy + b * dx);
                line(&[point(-10., 0.), point(10., 0.)]);
                for d in [-1., 1.] {
                    line(&[point(6. * d, 4.), point(10. * d, 0.), point(6. * d, -4.)]);
                }
            };
            match icon {
                Move | AllScroll => {
                    axis(1., 0.);
                    axis(0., 1.)
                }
                NsResize | RowResize | NResize | SResize => axis(0., 1.),
                NeswResize | NeResize | SwResize => axis(0.8, -0.8),
                NwseResize | NwResize | SeResize => axis(0.8, 0.8),
                _ => axis(1., 0.),
            }
        }
        _ => {
            fill = true;
            hot = [4., 3.];
            line(&[
                (4., 3.),
                (4., 20.),
                (8., 16.),
                (12., 24.),
                (15., 22.5),
                (11., 15.),
                (17., 15.),
                (4., 3.),
            ]);
        }
    }
    let path = path.finish().unwrap();
    let transform = Transform::from_scale(scale, scale);
    for (color, width) in [(255, 3.6), (20, 1.6)] {
        let mut paint = Paint::default();
        paint.set_color_rgba8(color, color, color, 255);
        if fill && color == 20 {
            bitmap.fill_path(&path, &paint, tiny_skia::FillRule::Winding, transform, None);
        } else {
            bitmap.stroke_path(
                &path,
                &paint,
                &Stroke {
                    width,
                    ..Stroke::default()
                },
                transform,
                None,
            );
        }
    }
    Cursor {
        hot: hot.map(|n| (n * scale).round() as i32),
        bitmap,
    }
}
