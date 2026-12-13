use crate::{
    error::geometry,
    paint::color,
    path::convert,
    renderer::{buffer, pixmap, Canvas},
    Error, Result,
};
use avenger_common::{
    pattern::{PatternFill, PatternLayerKind, PatternLayerOperation, SymbolPaint},
    types::SCENE_MITER_LIMIT,
};
use avenger_scenegraph::render::pattern::{
    build_layered_pattern_geometry_bounded, PatternCoveragePrimitive, PatternRect,
    PatternRenderContext,
};
use tiny_skia as sk;

const TILE: i32 = 256;

fn combine(d: u8, s: u8, op: PatternLayerOperation) -> u8 {
    let (d, s) = (u32::from(d), u32::from(s));
    let sum = match op {
        PatternLayerOperation::Add => d * 255 + s * (255 - d),
        PatternLayerOperation::Subtract => d * (255 - s),
        PatternLayerOperation::Xor => d * (255 - s) + s * (255 - d),
    };
    ((sum + 127) / 255) as u8
}

impl Canvas<'_> {
    pub fn pattern(
        &mut self,
        host: Option<&sk::Path>,
        pattern: &PatternFill,
        mut context: PatternRenderContext,
    ) -> Result<()> {
        pattern.validate()?;
        if !context
            .host_bounds
            .corners()
            .iter()
            .flatten()
            .all(|v| v.is_finite())
        {
            return Err(geometry("invalid pattern bounds"));
        }
        let (Some(host), Some(bounds)) = (host, self.clip.bounds) else {
            return Ok(());
        };
        let Some(visible) = host
            .bounds()
            .transform(self.transform)
            .and_then(|r| r.intersect(&bounds))
            .and_then(|r| r.round_out())
        else {
            return Ok(());
        };
        // The geometry builder accounts for half the stroke width. A miter
        // may reach farther into the tile than that.
        let extra = pattern
            .layers
            .iter()
            .filter_map(|layer| {
                if let PatternLayerKind::Symbol(symbol) = &layer.kind {
                    if let SymbolPaint::Open { stroke_width } = symbol.paint {
                        return Some((SCENE_MITER_LIMIT - 1.) * stroke_width / 2.);
                    }
                }
                None
            })
            .fold(0., f32::max);
        for y in (visible.top()..visible.bottom()).step_by(TILE as usize) {
            for x in (visible.left()..visible.right()).step_by(TILE as usize) {
                let w = (visible.right() - x).min(TILE) as u32;
                let h = (visible.bottom() - y).min(TILE) as u32;
                let size = sk::IntSize::from_wh(w, h).ok_or(Error::Allocation(w, h))?;
                // Only constrain generation. Anchors and dash phase stay in scene space.
                context.host_bounds = PatternRect::new(
                    x as f32 / self.scale,
                    y as f32 / self.scale,
                    w as f32 / self.scale,
                    h as f32 / self.scale,
                )
                .expanded(1. / self.scale + extra);
                let Some(coverage) =
                    build_layered_pattern_geometry_bounded(pattern, &context, &mut self.remaining)?
                else {
                    continue;
                };
                let ts = self.transform.post_translate(-(x as f32), -(y as f32));
                let mut mask =
                    sk::Mask::from_vec(buffer(size, 1)?, size).ok_or(Error::Allocation(w, h))?;
                mask.fill_path(host, sk::FillRule::Winding, true, ts);
                let mut accumulated = buffer(size, 1)?;
                let mut scratch = pixmap(size)?;
                let paint = sk::Paint::default();
                for layer in coverage.layers {
                    scratch.data_mut().fill(0);
                    for primitive in layer.primitives {
                        let reach = match &primitive {
                            PatternCoveragePrimitive::Filled(_) => 0.,
                            PatternCoveragePrimitive::Stroked { stroke_width, .. } => {
                                stroke_width * SCENE_MITER_LIMIT / 2.
                            }
                        };
                        let area = context.host_bounds.expanded(reach);
                        let bounds = lyon_algorithms::aabb::fast_bounding_box(primitive.path());
                        if bounds.max.x < area.min_x()
                            || bounds.max.y < area.min_y()
                            || bounds.min.x > area.max_x()
                            || bounds.min.y > area.max_y()
                        {
                            continue;
                        }
                        let Some(path) = convert(primitive.path()) else {
                            continue;
                        };
                        // Match the winding and miter conventions of SVG and PDF.
                        match primitive {
                            PatternCoveragePrimitive::Filled(_) => {
                                scratch.fill_path(&path, &paint, sk::FillRule::Winding, ts, None)
                            }
                            PatternCoveragePrimitive::Stroked { stroke_width, .. } => scratch
                                .stroke_path(
                                    &path,
                                    &paint,
                                    &sk::Stroke {
                                        width: stroke_width,
                                        miter_limit: SCENE_MITER_LIMIT,
                                        ..Default::default()
                                    },
                                    ts,
                                    None,
                                ),
                        }
                    }
                    for (dst, pixel) in accumulated.iter_mut().zip(scratch.pixels()) {
                        *dst = combine(*dst, pixel.alpha(), layer.operation);
                    }
                }
                for (host, ink) in mask.data_mut().iter_mut().zip(accumulated) {
                    *host = ((u16::from(*host) * u16::from(ink) + 127) / 255) as u8;
                }
                scratch.fill(color(coverage.ink)?);
                scratch.apply_mask(&mask);
                self.page.draw_pixmap(
                    x,
                    y,
                    scratch.as_ref(),
                    &sk::PixmapPaint::default(),
                    sk::Transform::identity(),
                    self.clip.mask.as_ref(),
                );
            }
        }
        Ok(())
    }
}
