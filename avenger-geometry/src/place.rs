//! Apply the same viewport to a scene and its hit geometry.
use avenger_layout::Rect;
use avenger_scenegraph::marks::{
    group::{Clip, SceneGroup},
    mark::SceneMark,
};
use std::sync::Arc;

/// Shift a subtree's global z-indices and intersect its clips with a
/// viewport in the parent's coordinates. The viewport applies to all
/// descendants. A descendant that originally opted out of its group's
/// clip now obeys the intersection of that clip and the viewport. Put
/// unconstrained decorations in a separate unclipped sibling group.
pub fn place_mark(mut mark: SceneMark, offset: i32, clip: Option<Rect>) -> SceneMark {
    if offset != 0 || clip.is_some() {
        position(&mut mark, offset, 0, clip);
        if let Some(r) = clip.filter(|_| !matches!(mark, SceneMark::Group(_))) {
            return clip_leaf(mark, r);
        }
    }
    mark
}

fn as_clip(r: Rect) -> Clip {
    Clip::Rect {
        x: r.x,
        y: r.y,
        width: r.width,
        height: r.height,
    }
}

fn position(mark: &mut SceneMark, offset: i32, inherited: i32, clip: Option<Rect>) {
    let z = mark.zindex().unwrap_or(inherited);
    let absolute = Some(offset + z);
    macro_rules! leaf {
        ($m:expr) => {{
            let m = $m;
            m.zindex = absolute;
            if clip.is_some() {
                m.clip = true;
            }
        }};
    }
    match mark {
        SceneMark::Group(g) => {
            g.zindex = absolute;
            let local = clip.map(|mut r| {
                r.x -= g.origin[0];
                r.y -= g.origin[1];
                r
            });
            if let Some(r) = local {
                g.clip = match g.clip {
                    Clip::Rect {
                        x,
                        y,
                        width,
                        height,
                    } => as_clip(r.intersection(Rect::new(x, y, width, height))),
                    Clip::Path(ref path) => Clip::Path(crate::shape::clip_path_to_rect(
                        path,
                        [r.x, r.y, r.width, r.height],
                    )),
                    Clip::None => as_clip(r),
                };
            }
            let effective = match (&g.clip, local) {
                (
                    Clip::Rect {
                        x,
                        y,
                        width,
                        height,
                    },
                    Some(_),
                ) => Some(Rect::new(*x, *y, *width, *height)),
                _ => local,
            };
            for child in &mut g.marks {
                position(child, offset, z, effective);
            }
        }
        SceneMark::Text(m) => leaf!(Arc::make_mut(m)),
        SceneMark::Image(m) => leaf!(Arc::make_mut(m)),
        SceneMark::MeshImage(m) => leaf!(Arc::make_mut(m)),
        SceneMark::Rect(m) => leaf!(m),
        SceneMark::Rule(m) => leaf!(m),
        SceneMark::Path(m) => leaf!(m),
        SceneMark::Symbol(m) => leaf!(m),
        SceneMark::Trail(m) => leaf!(m),
        SceneMark::Arc(m) => leaf!(m),
        SceneMark::Area(m) => leaf!(m),
        SceneMark::Line(m) => leaf!(m),
    }
}

fn clip_leaf(mark: SceneMark, clip: Rect) -> SceneMark {
    SceneGroup {
        clip: as_clip(clip),
        marks: vec![mark],
        ..Default::default()
    }
    .into()
}
