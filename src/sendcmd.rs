use crate::camera::Camera;
use crate::path::Path;
use serde::{Deserialize, Serialize};
use std::fmt::Write;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum InputLayout { Equirect360, HalfEquirect180, Fisheye180 }

impl InputLayout {
    pub fn v360_input(&self) -> &'static str {
        match self { Self::Equirect360 => "equirect", Self::HalfEquirect180 => "hequirect", Self::Fisheye180 => "fisheye" }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum Stereo { Mono, SideBySide, TopBottom }

impl Stereo {
    fn v360(&self) -> &'static str {
        match self { Self::Mono => "2d", Self::SideBySide => "sbs", Self::TopBottom => "tb" }
    }
}

pub fn write_sendcmd(path: &Path, fps: f64, duration: f64, video_start_offset: f64) -> String {
    let mut out = String::new();
    let mut prev = None;
    let mut n = 0u64;
    while (n as f64 / fps) < duration {
        let t = n as f64 / fps;
        n += 1;
        let c = path.sample(t).clamped();
        let values = [c.yaw, c.pitch, c.roll, c.fov].map(|v| format!("{v:.3}"));
        // Put each change between its frame and the previous one so timestamp rounding cannot delay it.
        let command_t = if t == 0.0 { 0.0 } else { t + video_start_offset - 0.5 / fps };
        let mut separator = None;
        // v360 rebuilds its projection map for each command.
        for (i, name) in ["yaw", "pitch", "roll", "d_fov"].into_iter().enumerate() {
            if prev.as_ref().is_some_and(|p: &[String; 4]| p[i] == values[i]) { continue; }
            if let Some(s) = separator { out.push_str(s); } else { let _ = write!(out, "{command_t:.6} "); }
            let _ = write!(out, "[enter] v360 {name} {}", values[i]);
            separator = Some(", ");
        }
        if separator.is_some() { out.push_str(";\n"); }
        prev = Some(values);
    }
    out
}

pub fn filter_string(name: &str, layout: InputLayout, stereo: Stereo, out_w: u32, out_h: u32, start: Camera, interp: &str) -> String {
    assert!(!name.contains(['\\', '/', ':']), "sendcmd file must be a bare file name");
    format!("sendcmd=f='{name}',{}", projection_filter(layout, stereo, out_w, out_h, start, interp))
}

pub fn projection_filter(layout: InputLayout, stereo: Stereo, out_w: u32, out_h: u32, start: Camera, interp: &str) -> String {
    // reset_rot=1: runtime yaw/pitch/roll commands are absolute; without it v360 adds them to the current rotation.
    let mut s = format!(
        "v360=input={}:output=flat:in_stereo={}:out_stereo=2d:w={out_w}:h={out_h}:yaw={:.3}:pitch={:.3}:roll={:.3}:d_fov={:.3}:interp={interp}:reset_rot=1",
        layout.v360_input(), stereo.v360(), start.yaw, start.pitch, start.roll, start.fov);
    if layout == InputLayout::Fisheye180 { s.push_str(":ih_fov=180:iv_fov=180"); }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::camera::Camera;
    use crate::path::{Ease, Keyframe, Path};

    #[test] fn static_path_emits_single_line() {
        let s = write_sendcmd(&Path::default(), 30.0, 10.0, 0.0);
        assert_eq!(s.lines().count(), 1);
        assert!(s.starts_with("0.000000 [enter] v360 yaw 0.000, [enter] v360 pitch 0.000, [enter] v360 roll 0.000, [enter] v360 d_fov 100.000;"));
    }
    #[test] fn moving_path_emits_per_frame_and_wrapped_yaw() {
        let mut p = Path::default();
        p.insert(Keyframe{ t:0.0, cam:Camera{yaw:170.0,..Default::default()}, ease:Ease::Linear });
        p.insert(Keyframe{ t:1.0, cam:Camera{yaw:-170.0,..Default::default()}, ease:Ease::Linear });
        let s = write_sendcmd(&p, 29.97, 2.0, 0.0);
        assert!(s.lines().count() >= 29 && s.lines().count() <= 32);
        for l in s.lines() { let y: f32 = l.split_whitespace().nth(4).unwrap().trim_end_matches([',', ';']).parse().unwrap(); assert!((-180.0..=180.0).contains(&y)); }
        assert!(s.lines().skip(1).all(|line| !line.contains(',')));
    }
    #[test] fn out_of_range_keyframe_is_clamped() {
        let mut p = Path::default();
        p.insert(Keyframe{ t:0.0, cam:Camera{yaw:190.0,..Default::default()}, ease:Ease::Linear });
        assert!(write_sendcmd(&p, 30.0, 1.0, 0.0).contains("v360 yaw -170.000,"));
    }
    #[test] fn filter_string_golden() {
        assert_eq!(filter_string("cam.cmd", InputLayout::HalfEquirect180, Stereo::SideBySide, 1920, 1080, Camera::default(), "lanczos"),
          "sendcmd=f='cam.cmd',v360=input=hequirect:output=flat:in_stereo=sbs:out_stereo=2d:w=1920:h=1080:yaw=0.000:pitch=0.000:roll=0.000:d_fov=100.000:interp=lanczos:reset_rot=1");
    }
    #[test] fn filter_string_fisheye_adds_fov() {
        assert!(filter_string("c.cmd", InputLayout::Fisheye180, Stereo::Mono, 640, 360, Camera::default(), "linear").ends_with(":interp=linear:reset_rot=1:ih_fov=180:iv_fov=180"));
    }
    #[test] #[should_panic] fn filter_string_rejects_full_path() {
        filter_string(r"C:\Users\x\cam.cmd", InputLayout::Equirect360, Stereo::Mono, 1920, 1080, Camera::default(), "linear");
    }
    #[test] fn ffmpeg_accepts_generated_files() {
        let ff = crate::settings::ffmpeg_path();
        if !ff.exists() { eprintln!("skip: ffmpeg missing"); return; }
        let dir = std::env::temp_dir().join(format!("vr2n test.{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut p = Path::default();
        p.insert(Keyframe{ t:0.0, cam:Camera{yaw:-30.0,..Default::default()}, ease:Ease::Linear });
        p.insert(Keyframe{ t:2.0, cam:Camera{yaw:30.0, pitch:10.0, roll:5.0, fov:120.0}, ease:Ease::Smooth });
        std::fs::write(dir.join("cam.cmd"), write_sendcmd(&p, 30.0, 2.0, 0.0)).unwrap();
        let vf = filter_string("cam.cmd", InputLayout::Equirect360, Stereo::Mono, 640, 360, Camera::default(), "linear");
        let out = std::process::Command::new(&ff).current_dir(&dir)
            .args(["-hide_banner", "-f", "lavfi", "-i", "testsrc2=size=1024x512:rate=30:duration=2", "-vf", &vf, "-f", "null", "-"])
            .output().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }
    /// v360 commands must set the camera absolutely: re-sending the start camera, or leaving it and
    /// coming back, must render exactly like the static options (without reset_rot they accumulate).
    #[test] fn commands_are_absolute() {
        let ff = crate::settings::ffmpeg_path();
        if !ff.exists() { eprintln!("skip: ffmpeg missing"); return; }
        let dir = std::env::temp_dir().join(format!("vr2n absolute.{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let start = Camera { yaw: 30.0, pitch: -20.0, roll: 10.0, fov: 120.0 };
        let mut p = Path::default();
        p.insert(Keyframe{ t:0.0, cam:start, ease:Ease::Linear });
        let fps = 30000.0 / 1001.0;
        p.insert(Keyframe{ t:1.0 / fps, cam:Camera{yaw:31.0, pitch:-21.0, roll:11.0, fov:110.0}, ease:Ease::Linear });
        p.insert(Keyframe{ t:2.0 / fps, cam:start, ease:Ease::Linear });
        let vf = filter_string("cam.cmd", InputLayout::Equirect360, Stereo::Mono, 320, 180, start, "linear");
        let render = |vf: &str, offset_ms: u32| {
            // Reproduce Matroska's millisecond timestamps, including frame 1 rounding down.
            let vf = format!("settb=1/1000,setpts=PTS+{offset_ms},{vf}");
            let o = crate::settings::hidden_command(&ff).current_dir(&dir)
                .args(["-hide_banner", "-v", "error", "-f", "lavfi", "-i", "testsrc2=size=1024x512:rate=30000/1001", "-vf", &vf, "-frames:v", "5", "-f", "rawvideo", "-pix_fmt", "rgb24", "-"])
                .output().unwrap();
            assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
            o.stdout
        };
        let frames = |v: &[u8]| v.chunks(320 * 180 * 3).map(<[u8]>::to_vec).collect::<Vec<_>>();
        for offset_ms in [0, 21] {
            let cmds = write_sendcmd(&p, fps, 5.0 / fps, f64::from(offset_ms) / 1000.0);
            assert_eq!(cmds.lines().count(), 3, "{cmds}");
            std::fs::write(dir.join("cam.cmd"), cmds).unwrap();
            let moving = frames(&render(&vf, offset_ms));
            let fixed = frames(&render(vf.split_once(',').unwrap().1, offset_ms));
            assert_eq!((moving.len(), fixed.len()), (5, 5));
            assert!(moving[1] != fixed[1], "the camera must move at frame 1 (offset {offset_ms} ms)");
            for i in [0, 2, 3, 4] {
                assert!(moving[i] == fixed[i], "frame {i} differs from the static render (offset {offset_ms} ms)");
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
