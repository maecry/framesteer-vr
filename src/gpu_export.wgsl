struct Params {
    cam: vec4<f32>,
    size: vec2<f32>,
    input_layout: u32,
    stereo: u32,
    black: f32,
};

@group(0) @binding(0) var<uniform> params: Params;
@group(0) @binding(1) var luma: texture_2d<f32>;
@group(0) @binding(2) var cb: texture_2d<f32>;
@group(0) @binding(3) var cr: texture_2d<f32>;
@group(0) @binding(4) var linear_sampler: sampler;
@group(0) @binding(5) var<storage, read_write> output: array<u32>;

fn sample_plane(plane: texture_2d<f32>, projected: vec4<f32>, outside: f32) -> f32 {
    if projected.z == 0.0 {
        return outside;
    }
    let size = vec2<f32>(textureDimensions(plane));
    let edge = vec2<f32>(select(1.0, 0.5, params.stereo == 1u), select(1.0, 0.5, params.stereo == 2u));
    let first = 0.5 / size;
    let last = edge - first;
    let uv = clamp(projected.xy, first, last);
    if params.input_layout == 0u && uv.x != projected.x {
        // The 360-degree seam joins the last and first columns of the selected eye.
        let left = textureSampleLevel(plane, linear_sampler, vec2<f32>(last.x, uv.y), 0.0).r;
        let right = textureSampleLevel(plane, linear_sampler, vec2<f32>(first.x, uv.y), 0.0).r;
        return mix(left, right, fract(projected.x * size.x - 0.5));
    }
    return textureSampleLevel(plane, linear_sampler, uv, 0.0).r;
}

@compute @workgroup_size(64)
fn project(@builtin(global_invocation_id) invocation: vec3<u32>) {
    let width = u32(params.size.x);
    let height = u32(params.size.y);
    let luma_words = width * height / 4u;
    let chroma_words = luma_words / 4u;
    let word = invocation.x;
    if word >= luma_words + 2u * chroma_words {
        return;
    }
    let is_luma = word < luma_words;
    let is_cb = word < luma_words + chroma_words;
    let stride = select(width / 2u, width, is_luma);
    let plane_word = select((word - luma_words) % chroma_words, word, is_luma);
    let scale = select(2.0, 1.0, is_luma);
    var packed = 0u;
    for (var i = 0u; i < 4u; i += 1u) {
        let pixel = plane_word * 4u + i;
        let pos = (vec2<f32>(f32(pixel % stride), f32(pixel / stride)) + 0.5) * scale;
        let uv = source_uv(pos.x, pos.y, params.size.x, params.size.y, params.cam, params.input_layout, params.stereo);
        var value: f32;
        if is_luma {
            value = sample_plane(luma, uv, params.black);
        } else if is_cb {
            value = sample_plane(cb, uv, 128.0 / 255.0);
        } else {
            value = sample_plane(cr, uv, 128.0 / 255.0);
        }
        packed |= u32(round(clamp(value, 0.0, 1.0) * 255.0)) << (8u * i);
    }
    output[word] = packed;
}
