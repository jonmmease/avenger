// Images in the layers of a texture array. The texture coordinates are the color's second and
// third components, and the layer is its fourth.
@group(2) @binding(0)
var image_texture: texture_2d_array<f32>;
@group(2) @binding(1)
var image_sampler: sampler;

fn sample_image(color: vec4<f32>, dx: vec2<f32>, dy: vec2<f32>) -> vec4<f32> {
    let tex_coords = vec2<f32>(color[1], color[2]);
    return textureSampleGrad(image_texture, image_sampler, tex_coords, i32(round(color[3])), dx, dy);
}

fn sample_image_crisp(color: vec4<f32>, uv_fw: vec2<f32>, dx: vec2<f32>, dy: vec2<f32>) -> vec4<f32> {
    let dims = vec2<f32>(textureDimensions(image_texture));
    let tex_coords = vec2<f32>(color[1], color[2]);
    let fw = clamp(uv_fw * dims, vec2<f32>(1e-5), vec2<f32>(1.0));
    let tc = tex_coords * dims - 0.5;
    let i = floor(tc);
    let f = tc - i;
    let smooth_f = clamp((f - 0.5) / fw + 0.5, vec2<f32>(0.0), vec2<f32>(1.0));
    let uv = clamp((i + smooth_f + 0.5) / dims, vec2<f32>(0.5) / dims, (dims - 0.5) / dims);
    return textureSampleGrad(image_texture, image_sampler, uv, i32(round(color[3])), dx, dy);
}
