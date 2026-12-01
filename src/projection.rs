use crate::camera::Camera;
use crate::sendcmd::{InputLayout, Stereo};
use std::f32::consts::{FRAC_PI_2, PI};

/// Hamilton product, as ffmpeg's `multiply_quaternion` (w, x, y, z).
fn qmul(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    [
        a[0] * b[0] - a[1] * b[1] - a[2] * b[2] - a[3] * b[3],
        a[1] * b[0] + a[0] * b[1] + a[2] * b[3] - a[3] * b[2],
        a[2] * b[0] + a[0] * b[2] + a[3] * b[1] - a[1] * b[3],
        a[3] * b[0] + a[0] * b[3] + a[1] * b[2] - a[2] * b[1],
    ]
}

fn normalize(v: [f32; 3]) -> [f32; 3] {
    let n = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    [v[0] / n, v[1] / n, v[2] / n]
}

/// ffmpeg `calculate_rotation` with rorder=ypr: q = yaw(about +y) * pitch(about +x) * roll(about +z).
fn rotation(cam: Camera) -> [f32; 4] {
    let h = |deg: f32| deg * PI / 180.0 * 0.5;
    let (y, p, r) = (h(cam.yaw), h(cam.pitch), h(cam.roll));
    let q = qmul([y.cos(), 0.0, y.sin(), 0.0], [p.cos(), p.sin(), 0.0, 0.0]);
    qmul(q, [r.cos(), 0.0, 0.0, r.sin()])
}

/// ffmpeg `rotate`: q * v * conj(q).
fn rotate(q: [f32; 4], v: [f32; 3]) -> [f32; 3] {
    let r = qmul(qmul(q, [0.0, v[0], v[1], v[2]]), [q[0], -q[1], -q[2], -q[3]]);
    [r[1], r[2], r[3]]
}

/// Port of vf_v360 flat output -> rotate -> equirect/hequirect/fisheye input. `out_x/out_y` are pixel
/// centers; returns uv in [0,1]^2 of the whole input frame (left/top eye for stereo).
// shortcut: uses the continuous (u*W - 0.5) pixel mapping, not ffmpeg's (W-1) scale; <=0.5 px apart.
pub fn source_uv(out_x: f32, out_y: f32, out_w: f32, out_h: f32, cam: Camera, layout: InputLayout, stereo: Stereo) -> Option<(f32, f32)> {
    // fov_from_dfov(FLAT) + prepare_flat_out: tan(h_fov/2) = da*w/diag
    let da = (0.5 * cam.fov.min(359.0) * PI / 180.0).tan();
    let diag = out_w.hypot(out_h);
    // flat_to_xyz: rescale(i, w) = (2i+1)/w - 1, with out_x = i + 0.5
    let x = da * out_w / diag * (2.0 * out_x / out_w - 1.0);
    let y = da * out_h / diag * (2.0 * out_y / out_h - 1.0);
    let v = normalize(rotate(rotation(cam), normalize([x, y, 1.0])));
    let (u, w) = match layout {
        InputLayout::Equirect360 => (v[0].atan2(v[2]) / PI, v[1].asin() / FRAC_PI_2),
        InputLayout::HalfEquirect180 => {
            let phi = v[0].atan2(v[2]) / FRAC_PI_2;
            if phi.abs() > 1.0 { return None; }
            (phi, v[1].asin() / FRAC_PI_2)
        }
        InputLayout::Fisheye180 => {
            // ih_fov = iv_fov = 180, so iflat_range = 1
            let h = v[0].hypot(v[1]);
            let lh = if h > 0.0 { h } else { 1.0 };
            let phi = h.atan2(v[2]) / PI;
            if phi >= 0.5 { return None; } // outside the image circle
            (v[0] / lh * phi * 2.0, v[1] / lh * phi * 2.0)
        }
    };
    // scale(): [-1,1] -> [0,1]; in_stereo picks the first half (out_stereo=2d)
    let (u, w) = (0.5 * u + 0.5, 0.5 * w + 0.5);
    Some(match stereo {
        Stereo::Mono => (u, w),
        Stereo::SideBySide => (u * 0.5, w),
        Stereo::TopBottom => (u, w * 0.5),
    })
}

/// Bilinear, clamp-to-edge reprojection on the CPU; black where `source_uv` is None.
pub fn reproject_cpu(src: &image::RgbaImage, out_w: u32, out_h: u32, cam: Camera, layout: InputLayout, stereo: Stereo) -> image::RgbaImage {
    let (sw, sh) = src.dimensions();
    let px = |x: i64, y: i64| src.get_pixel(x.clamp(0, sw as i64 - 1) as u32, y.clamp(0, sh as i64 - 1) as u32);
    image::RgbaImage::from_fn(out_w, out_h, |i, j| {
        let Some((u, v)) = source_uv(i as f32 + 0.5, j as f32 + 0.5, out_w as f32, out_h as f32, cam, layout, stereo)
        else { return image::Rgba([0, 0, 0, 255]) };
        let (fx, fy) = (u * sw as f32 - 0.5, v * sh as f32 - 0.5);
        let (x0, y0) = (fx.floor(), fy.floor());
        let (dx, dy) = (fx - x0, fy - y0);
        let (x0, y0) = (x0 as i64, y0 as i64);
        let (a, b, c, d) = (px(x0, y0), px(x0 + 1, y0), px(x0, y0 + 1), px(x0 + 1, y0 + 1));
        image::Rgba(std::array::from_fn(|k| {
            let top = a[k] as f32 * (1.0 - dx) + b[k] as f32 * dx;
            let bot = c[k] as f32 * (1.0 - dx) + d[k] as f32 * dx;
            (top * (1.0 - dy) + bot * dy).round() as u8
        }))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::hidden_command;

    fn ffmpeg(ff: &std::path::Path, dir: &std::path::Path, args: &[&str]) {
        let o = hidden_command(ff).current_dir(dir).args(["-hide_banner", "-v", "error", "-y"]).args(args).output().unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    }

    /// Mean absolute RGB error between `reproject_cpu` and ffmpeg's v360 (interp=linear) on a testsrc2 frame.
    fn parity(dir: &std::path::Path, ff: &std::path::Path, n: usize, layout: InputLayout, stereo: Stereo, cam: Camera) -> f64 {
        let size = if stereo == Stereo::TopBottom { "2048x2048" } else { "2048x1024" };
        let (src, out) = (format!("src {n}.png"), format!("out {n}.png"));
        ffmpeg(ff, dir, &["-f", "lavfi", "-i", &format!("testsrc2=size={size}"), "-frames:v", "1", &src]);
        // same option set as the export, minus the sendcmd prefix
        let vf = crate::sendcmd::filter_string("x.cmd", layout, stereo, 320, 180, cam, "linear");
        let vf = vf.split_once(',').unwrap().1;
        ffmpeg(ff, dir, &["-i", &src, "-vf", vf, "-frames:v", "1", &out]);
        let src = image::open(dir.join(&src)).unwrap().to_rgba8();
        let want = image::open(dir.join(&out)).unwrap().to_rgba8();
        let got = reproject_cpu(&src, 320, 180, cam, layout, stereo);
        assert_eq!(got.dimensions(), want.dimensions());
        let sum: u64 = got.pixels().zip(want.pixels())
            .map(|(a, b)| (0..3).map(|c| a[c].abs_diff(b[c]) as u64).sum::<u64>()).sum();
        sum as f64 / (320.0 * 180.0 * 3.0)
    }

    #[test] fn projection_matches_ffmpeg_v360() {
        let ff = crate::settings::ffmpeg_path();
        if !ff.exists() { eprintln!("skip: ffmpeg missing"); return; }
        let dir = std::env::temp_dir().join(format!("vr2n projection.{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let cam = |yaw, pitch, roll, fov| Camera { yaw, pitch, roll, fov };
        let cases = [
            (InputLayout::HalfEquirect180, Stereo::SideBySide, cam(0.0, 0.0, 0.0, 100.0)),
            (InputLayout::HalfEquirect180, Stereo::SideBySide, cam(30.0, -20.0, 10.0, 120.0)),
            (InputLayout::Equirect360, Stereo::Mono, cam(170.0, 45.0, 0.0, 90.0)),
            (InputLayout::Equirect360, Stereo::TopBottom, cam(-90.0, 0.0, -30.0, 150.0)),
            (InputLayout::Fisheye180, Stereo::Mono, cam(20.0, 10.0, 0.0, 100.0)),
        ];
        let errs: Vec<f64> = cases.iter().enumerate().map(|(n, &(l, s, c))| parity(&dir, &ff, n, l, s, c)).collect();
        let _ = std::fs::remove_dir_all(&dir);
        for (e, c) in errs.iter().zip(&cases) { eprintln!("{:?} {:?} {:?}: mean abs err {e:.3}", c.0, c.1, c.2); }
        assert!(errs.iter().all(|&e| e < 6.0), "{errs:?}");
    }
}
