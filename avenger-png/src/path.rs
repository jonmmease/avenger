use crate::{error::geometry, paint::paint, renderer::Canvas, Result};
use avenger_color::ColorOrGradient;
use avenger_common::types::{StrokeCap, StrokeJoin, SCENE_MITER_LIMIT};
use avenger_scenegraph::render::{
    items::PathItem,
    stroke::{dash_path_bounded, dash_pattern, needs_explicit_caps, stroke_outline_bounded},
};
use lyon_path::{Event, Path};
use tiny_skia as sk;

pub(crate) fn convert(path: &Path) -> Option<sk::Path> {
    let mut b = sk::PathBuilder::new();
    for event in path.iter() {
        match event {
            Event::Begin { at } => b.move_to(at.x, at.y),
            Event::Line { to, .. } => b.line_to(to.x, to.y),
            Event::Quadratic { ctrl, to, .. } => b.quad_to(ctrl.x, ctrl.y, to.x, to.y),
            Event::Cubic {
                ctrl1, ctrl2, to, ..
            } => b.cubic_to(ctrl1.x, ctrl1.y, ctrl2.x, ctrl2.y, to.x, to.y),
            Event::End { close: true, .. } => b.close(),
            Event::End { .. } => {}
        }
    }
    b.finish()
}

impl Canvas<'_> {
    pub fn path(&mut self, item: &PathItem, group: [f32; 2]) -> Result<()> {
        let path = convert(&item.path);
        if let Some(fill) = item.fill {
            if let (Some(path), Some(paint)) = (&path, paint(fill.paint, item)?) {
                self.page.fill_path(
                    path,
                    &paint,
                    sk::FillRule::Winding,
                    self.transform,
                    self.clip.mask.as_ref(),
                );
            }
            if let Some((pattern, context)) = fill.pattern.and_then(|_| item.pattern(group)) {
                self.pattern(path.as_ref(), pattern, context)?;
            }
        }
        let Some(stroke) = item.stroke else {
            return Ok(());
        };
        let Some(paint) = paint(stroke.paint, item)? else {
            return Ok(());
        };
        let dash = stroke.dash.and_then(dash_pattern);
        // Butt and square have the same degenerate cases. Round dots also
        // require an outline when the native stroker would drop the segment.
        let explicit = needs_explicit_caps(&item.path, dash.as_deref(), StrokeCap::Butt)
            || (dash.is_some() && !matches!(stroke.paint, ColorOrGradient::Color(c) if c[3] >= 1.));
        if explicit {
            let outline = stroke_outline_bounded(
                &item.path,
                dash.as_deref(),
                stroke.width,
                stroke.cap,
                stroke.join,
                &mut self.remaining,
            )
            .map_err(geometry)?;
            if let Some(outline) = convert(&outline) {
                self.page.fill_path(
                    &outline,
                    &paint,
                    sk::FillRule::Winding,
                    self.transform,
                    self.clip.mask.as_ref(),
                );
            }
        } else {
            let centerline = match dash {
                Some(dash) => convert(
                    &dash_path_bounded(&item.path, &dash, &mut self.remaining).map_err(geometry)?,
                ),
                None => path,
            };
            let style = sk::Stroke {
                width: stroke.width,
                miter_limit: SCENE_MITER_LIMIT,
                line_cap: match stroke.cap {
                    StrokeCap::Butt => sk::LineCap::Butt,
                    StrokeCap::Round => sk::LineCap::Round,
                    StrokeCap::Square => sk::LineCap::Square,
                },
                line_join: match stroke.join {
                    StrokeJoin::Miter => sk::LineJoin::Miter,
                    StrokeJoin::Bevel => sk::LineJoin::Bevel,
                    StrokeJoin::Round => sk::LineJoin::Round,
                },
                ..Default::default()
            };
            if let Some(path) = centerline {
                self.page.stroke_path(
                    &path,
                    &paint,
                    &style,
                    self.transform,
                    self.clip.mask.as_ref(),
                );
            }
        }
        Ok(())
    }
}
