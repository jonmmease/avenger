// Analytical SDF renderer for circle and unit-square instanced symbols.
struct SymbolUniform {
    size: vec2<f32>,
    scale: f32,
    _pad: f32,
};

@group(0) @binding(0)
var<uniform> chart_uniforms: SymbolUniform;

struct MarkUniform {
    adjustment_scale: vec2<f32>,
    adjustment_offset: vec2<f32>,
    origin: vec2<f32>,
    x_wrap_center: f32,
    x_wrap_period: f32,
};

@group(0) @binding(1)
var<uniform> mark_uniforms: MarkUniform;

struct VertexInput {
    @location(0) corner: vec2<f32>,
};

struct InstanceInput {
    @location(1) position: vec2<f32>,
    @location(2) fill_color: vec4<f32>,
    @location(3) stroke_color: vec4<f32>,
    @location(4) radius: f32,
    @location(5) stroke_width: f32,
    @location(6) angle: f32,
    @location(7) shape_kind: u32,
};

struct VertexOutput {
    @builtin(position) clip_position: vec4<f32>,
    @location(0) local_pos: vec2<f32>,
    @location(1) @interpolate(flat) fill_color: vec4<f32>,
    @location(2) @interpolate(flat) stroke_color: vec4<f32>,
    @location(3) @interpolate(flat) radius: f32,
    @location(4) @interpolate(flat) stroke_width: f32,
    @location(5) @interpolate(flat) shape_kind: u32,
};

const PI: f32 = 3.14159265359;
const SQRT2: f32 = 1.41421356;

@vertex
fn vs_main(
    model: VertexInput,
    instance: InstanceInput,
) -> VertexOutput {
    var out: VertexOutput;
    out.local_pos = vec2<f32>(0.0, 0.0);
    out.fill_color = instance.fill_color;
    out.stroke_color = instance.stroke_color;
    out.radius = instance.radius;
    out.stroke_width = instance.stroke_width;
    out.shape_kind = instance.shape_kind;

    let visible = (instance.radius > 0.0 && instance.fill_color.a > 0.0)
        || (instance.stroke_width > 0.0 && instance.stroke_color.a > 0.0);
    if (!visible) {
        out.clip_position = vec4<f32>(2.0, 2.0, 0.0, 1.0);
        return out;
    }

    var adjusted = instance.position * mark_uniforms.adjustment_scale + mark_uniforms.adjustment_offset;
    if (mark_uniforms.x_wrap_period > 0.0) {
        let d = adjusted.x - mark_uniforms.x_wrap_center;
        adjusted.x = mark_uniforms.x_wrap_center + d
            - mark_uniforms.x_wrap_period * floor(d / mark_uniforms.x_wrap_period + 0.5);
    }
    let position = adjusted + mark_uniforms.origin;

    let outer_radius = instance.radius + 0.5 * instance.stroke_width;
    let aa_pad = 0.75 / max(chart_uniforms.scale, 1e-4);
    let half_extent = outer_radius + aa_pad;

    let is_rotated_square = instance.shape_kind == 1u && instance.angle != 0.0;
    let bound = select(half_extent, half_extent * SQRT2, is_rotated_square);
    if (
        position.x + bound < 0.0
        || position.x - bound > chart_uniforms.size.x
        || position.y + bound < 0.0
        || position.y - bound > chart_uniforms.size.y
    ) {
        out.clip_position = vec4<f32>(2.0, 2.0, 0.0, 1.0);
        return out;
    }

    let local_pos = model.corner * half_extent;
    var offset = local_pos;
    if (is_rotated_square) {
        let angle_rad = PI * instance.angle / 180.0;
        let rot = mat2x2<f32>(cos(angle_rad), -sin(angle_rad), sin(angle_rad), cos(angle_rad));
        offset = rot * local_pos;
    }

    let pos = vec2<f32>(position.x + offset.x, (chart_uniforms.size.y - position.y) + offset.y);
    let normalized_pos = 2.0 * pos / chart_uniforms.size - 1.0;
    out.clip_position = vec4<f32>(normalized_pos, 0.0, 1.0);
    out.local_pos = local_pos;
    return out;
}

// Whether the target texture encodes sRGB itself. Colors arrive sRGB-encoded, so the shader then
// writes them as linear values, which the target encodes back.
override srgb_target: bool = false;

fn target_color(color: vec4<f32>) -> vec4<f32> {
    if (!srgb_target) {
        return color;
    }
    let lower = color.rgb / 12.92;
    let higher = pow((max(color.rgb, vec3<f32>(0.0)) + 0.055) / 1.055, vec3<f32>(2.4));
    return vec4<f32>(select(higher, lower, color.rgb <= vec3<f32>(0.04045)), color.a);
}

// 1-pixel linear AA coverage ramp for a disc/box of physical half-extent `r_px`.
fn disc_cov(dist_px: f32, r_px: f32) -> f32 {
    return clamp(0.5 + r_px - dist_px, 0.0, 1.0) * clamp(2.0 * r_px, 0.0, 1.0);
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    let dist = select(
        length(in.local_pos),
        max(abs(in.local_pos.x), abs(in.local_pos.y)),
        in.shape_kind == 1u,
    );
    let scale = chart_uniforms.scale;
    let dist_px = dist * scale;

    var fill_a = 0.0;
    if (in.radius > 0.0 && in.fill_color.a > 0.0) {
        fill_a = in.fill_color.a * disc_cov(dist_px, in.radius * scale);
    }

    var stroke_a = 0.0;
    if (in.stroke_width > 0.0 && in.stroke_color.a > 0.0) {
        let half_sw = 0.5 * in.stroke_width;
        let r_outer_px = (in.radius + half_sw) * scale;
        let r_inner_px = max(0.0, in.radius - half_sw) * scale;
        let stroke_cov = max(0.0, disc_cov(dist_px, r_outer_px) - disc_cov(dist_px, r_inner_px));
        stroke_a = in.stroke_color.a * stroke_cov;
    }

    let fill_rgb = target_color(in.fill_color).rgb * fill_a;
    let stroke_rgb = target_color(in.stroke_color).rgb * stroke_a;
    return vec4<f32>(
        stroke_rgb + fill_rgb * (1.0 - stroke_a),
        stroke_a + fill_a * (1.0 - stroke_a),
    );
}
