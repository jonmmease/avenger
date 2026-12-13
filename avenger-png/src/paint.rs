use crate::{Error, Result};
use avenger_color::{ColorOrGradient, Gradient, GradientStop};
use avenger_scenegraph::render::{
    items::PathItem,
    paint::{resolve_paint, GradientBounds, ResolvedPaint},
};
use tiny_skia as sk;

pub(crate) fn color(channels: [f32; 4]) -> Result<sk::Color> {
    finite(&channels)?;
    let [r, g, b, a] = channels.map(|c| c.clamp(0., 1.));
    sk::Color::from_rgba(r, g, b, a).ok_or(Error::Paint("invalid color"))
}

fn finite(values: &[f32]) -> Result<()> {
    if values.iter().all(|v| v.is_finite()) {
        Ok(())
    } else {
        Err(Error::Paint("non-finite color or gradient"))
    }
}

fn stops(input: &[GradientStop]) -> Result<Vec<sk::GradientStop>> {
    let mut previous = 0.0;
    input
        .iter()
        .map(|stop| {
            previous = stop.offset.clamp(previous, 1.);
            Ok(sk::GradientStop::new(previous, color(stop.color)?))
        })
        .collect()
}

fn transform(bounds: GradientBounds) -> Result<sk::Transform> {
    let [x, y] = bounds.min;
    let ts = sk::Transform::from_row(bounds.max[0] - x, 0., 0., bounds.max[1] - y, x, y);
    // A sub-epsilon side (for example, a nearly horizontal rule) can
    // still have a finite, usable inverse in a scale/translate transform.
    if !ts.is_finite() || !ts.invert().is_some_and(|inverse| inverse.is_finite()) {
        return Err(Error::Paint("singular gradient bounds"));
    }
    Ok(ts)
}

pub(crate) fn paint(
    value: &ColorOrGradient,
    item: &PathItem,
) -> Result<Option<sk::Paint<'static>>> {
    let resolved = resolve_paint(value, item.gradients, item.bounds)?;
    // Validate before accepting a transparent or degenerate paint.
    match value {
        ColorOrGradient::Color(rgba) => finite(rgba)?,
        ColorOrGradient::GradientIndex(i) => {
            let gradient = &item.gradients[*i as usize]; // checked by resolve_paint
            match gradient {
                Gradient::LinearGradient(g) => finite(&[g.x0, g.y0, g.x1, g.y1])?,
                Gradient::RadialGradient(g) => {
                    finite(&[g.x0, g.y0, g.r0, g.x1, g.y1, g.r1])?;
                    if g.r0 < 0. || g.r1 < 0. {
                        return Err(Error::Paint("negative gradient radius"));
                    }
                }
            }
            for stop in gradient.stops() {
                finite(&[stop.offset])?;
                finite(&stop.color)?;
            }
        }
    }
    let shader = match resolved {
        None => return Ok(None),
        Some(ResolvedPaint::Solid(c)) => sk::Shader::SolidColor(color(c)?),
        Some(ResolvedPaint::Linear(g, b)) => sk::LinearGradient::new(
            (g.x0, g.y0).into(),
            (g.x1, g.y1).into(),
            stops(&g.stops)?,
            sk::SpreadMode::Pad,
            transform(b)?,
        )
        .ok_or(Error::Paint("invalid linear gradient"))?,
        Some(ResolvedPaint::Radial(g, b)) => {
            let ts = transform(b)?;
            let start = sk::Point::from_xy(g.x0, g.y0);
            let end = sk::Point::from_xy(g.x1, g.y1);
            let colors = stops(&g.stops)?;
            // tiny-skia 0.12 tests the center and radius differences against
            // absolute tolerances. Normalize a tiny separation to one unit and
            // undo that scaling in the shader's transform.
            let delta = end - start;
            let extent = delta.x.abs().max(delta.y.abs()).max((g.r1 - g.r0).abs());
            let (from, r0, to, r1, ts) = if extent > 0. && extent <= 1.0 / 4096.0 {
                (
                    sk::Point::zero(),
                    g.r0 / extent,
                    sk::Point::from_xy(delta.x / extent, delta.y / extent),
                    g.r1 / extent,
                    ts.pre_translate(g.x0, g.y0).pre_scale(extent, extent),
                )
            } else {
                (start, g.r0, end, g.r1, ts)
            };
            finite(&[r0, r1])?;
            if !ts.invert().is_some_and(|inverse| inverse.is_finite()) {
                return Err(Error::Paint("unrepresentable radial gradient"));
            }
            sk::RadialGradient::new(from, r0, to, r1, colors, sk::SpreadMode::Pad, ts)
                .ok_or(Error::Paint("invalid radial gradient"))?
        }
    };
    Ok(Some(sk::Paint {
        shader,
        ..Default::default()
    }))
}
