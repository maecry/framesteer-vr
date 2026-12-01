// Line-by-line port of projection.rs `source_uv` (ffmpeg vf_v360: flat output, ypr rotation).
const PI: f32 = 3.14159265358979323846;
const FRAC_PI_2: f32 = 1.57079632679489661923;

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

fn qmul(a: vec4<f32>, b: vec4<f32>) -> vec4<f32> {
    return vec4<f32>(
        a.x * b.x - a.y * b.y - a.z * b.z - a.w * b.w,
        a.y * b.x + a.x * b.y + a.z * b.w - a.w * b.z,
        a.z * b.x + a.x * b.z + a.w * b.y - a.y * b.w,
        a.w * b.x + a.x * b.w + a.y * b.z - a.z * b.y,
    );
}

fn normalize3(v: vec3<f32>) -> vec3<f32> {
    let n = sqrt(v.x * v.x + v.y * v.y + v.z * v.z);
    return vec3<f32>(v.x / n, v.y / n, v.z / n);
}

fn half_rad(deg: f32) -> f32 { return deg * PI / 180.0 * 0.5; }

fn rotation(cam: vec4<f32>) -> vec4<f32> {
    let y = half_rad(cam.x);
    let p = half_rad(cam.y);
    let r = half_rad(cam.z);
    let q = qmul(vec4<f32>(cos(y), 0.0, sin(y), 0.0), vec4<f32>(cos(p), sin(p), 0.0, 0.0));
    return qmul(q, vec4<f32>(cos(r), 0.0, 0.0, sin(r)));
}

fn rotate(q: vec4<f32>, v: vec3<f32>) -> vec3<f32> {
    let r = qmul(qmul(q, vec4<f32>(0.0, v.x, v.y, v.z)), vec4<f32>(q.x, -q.y, -q.z, -q.w));
    return r.yzw;
}

// Returns (u, v, visible, 0).
fn source_uv(out_x: f32, out_y: f32, out_w: f32, out_h: f32, cam: vec4<f32>, in_layout: u32, stereo: u32) -> vec4<f32> {
    let da = tan(0.5 * min(cam.w, 359.0) * PI / 180.0);
    let diag = sqrt(out_w * out_w + out_h * out_h);
    let x = da * out_w / diag * (2.0 * out_x / out_w - 1.0);
    let y = da * out_h / diag * (2.0 * out_y / out_h - 1.0);
    let v = normalize3(rotate(rotation(cam), normalize3(vec3<f32>(x, y, 1.0))));
    var uu: f32;
    var ww: f32;
    if (in_layout == 0u) {
        uu = atan2(v.x, v.z) / PI;
        ww = asin(v.y) / FRAC_PI_2;
    } else if (in_layout == 1u) {
        let phi = atan2(v.x, v.z) / FRAC_PI_2;
        if (abs(phi) > 1.0) { return vec4<f32>(0.0); }
        uu = phi;
        ww = asin(v.y) / FRAC_PI_2;
    } else {
        let h = sqrt(v.x * v.x + v.y * v.y);
        let lh = select(1.0, h, h > 0.0);
        let phi = atan2(h, v.z) / PI;
        if (phi >= 0.5) { return vec4<f32>(0.0); }
        uu = v.x / lh * phi * 2.0;
        ww = v.y / lh * phi * 2.0;
    }
    uu = 0.5 * uu + 0.5;
    ww = 0.5 * ww + 0.5;
    if (stereo == 1u) { uu = uu * 0.5; } else if (stereo == 2u) { ww = ww * 0.5; }
    return vec4<f32>(uu, ww, 1.0, 0.0);
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let s = source_uv(in.uv.x * u.out_size.x, in.uv.y * u.out_size.y, u.out_size.x, u.out_size.y, u.cam, u.in_layout, u.stereo);
    // sample unconditionally (uniform control flow), then black where not visible
    let c = textureSampleLevel(tex, samp, s.xy, 0.0);
    return select(vec4<f32>(0.0, 0.0, 0.0, 1.0), vec4<f32>(c.rgb, 1.0), s.z > 0.5);
}
