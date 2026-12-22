//! HSV on straight sRGB. Hue is in degrees, other channels in the unit interval.

pub fn from_rgba([r, g, b, a]: [f32; 4]) -> [f64; 4] {
    let v = r.max(g).max(b);
    let d = v - r.min(g).min(b);
    let h = if d == 0. {
        0.
    } else if v == r {
        ((g - b) / d).rem_euclid(6.)
    } else if v == g {
        (b - r) / d + 2.
    } else {
        (r - g) / d + 4.
    };
    [
        f64::from(h) * 60.,
        if v == 0. { 0. } else { f64::from(d / v) },
        v.into(),
        a.into(),
    ]
}

pub fn to_rgba([h, s, v, a]: [f64; 4]) -> Option<[f32; 4]> {
    if !h.is_finite() || ![s, v, a].iter().all(|x| (0.0..=1.0).contains(x)) {
        return None;
    }
    let hue = h.rem_euclid(360.) / 60.;
    let channel = |offset: f64| {
        let k = (hue + offset) % 6.;
        (v * (1. - s * k.min(4. - k).clamp(0., 1.))) as f32
    };
    Some([channel(5.), channel(3.), channel(1.), a as f32])
}

/// Canonical CSS hex with an alpha suffix only when the rounded color needs it.
pub fn hex(rgba: [f32; 4]) -> String {
    let [r, g, b, a] = rgba.map(|c| (c * 255.).round() as u8);
    if a == 255 {
        format!("#{r:02x}{g:02x}{b:02x}")
    } else {
        format!("#{r:02x}{g:02x}{b:02x}{a:02x}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hsv_keeps_straight_rgb_and_rounds_alpha() {
        for css in [
            "#000000",
            "#ffffff",
            "#808080",
            "#23706b",
            "#13af4600",
            "#ac57f589",
            "#ff0077",
        ] {
            let color = crate::parse_color_string(css).unwrap();
            assert_eq!(hex(to_rgba(from_rgba(color)).unwrap()), css);
        }
        assert_eq!(hex(to_rgba([-120., 1., 1., 0.5]).unwrap()), "#0000ff80");
        assert!(to_rgba([0., 1.01, 0., 1.]).is_none());
        assert!(to_rgba([f64::NAN, 0., 1., 1.]).is_none());
    }
}
