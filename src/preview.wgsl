struct Uniforms {
    cam: vec4<f32>,      // yaw, pitch, roll, fov (degrees)
    out_size: vec2<f32>, // output width, height (only the aspect matters)
    in_layout: u32,      // 0 Equirect360, 1 HalfEquirect180, 2 Fisheye180
    stereo: u32,         // 0 Mono, 1 SideBySide, 2 TopBottom
};

@group(0) @binding(0) var<uniform> u: Uniforms;
@group(0) @binding(1) var tex: texture_2d<f32>;
@group(0) @binding(2) var samp: sampler;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>, // 0..1 over the rect, y down
};

@vertex
fn vs_main(@builtin(vertex_index) i: u32) -> VsOut {
    // one triangle covering the viewport
    let p = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    var o: VsOut;
    o.pos = vec4<f32>(p.x * 2.0 - 1.0, 1.0 - p.y * 2.0, 0.0, 1.0);
    o.uv = p;
    return o;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let s = source_uv(in.uv.x * u.out_size.x, in.uv.y * u.out_size.y, u.out_size.x, u.out_size.y, u.cam, u.in_layout, u.stereo);
    // sample unconditionally (uniform control flow), then black where not visible
    let c = textureSampleLevel(tex, samp, s.xy, 0.0);
    return select(vec4<f32>(0.0, 0.0, 0.0, 1.0), vec4<f32>(c.rgb, 1.0), s.z > 0.5);
}
