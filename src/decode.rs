use crate::probe::VideoInfo;
use std::io::Read;
use std::path::Path;
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::sync::mpsc::{sync_channel, Receiver};
use std::thread::JoinHandle;

pub struct Frame { pub pts: f64, pub width: u32, pub height: u32, pub rgba: Vec<u8> }

pub struct Decoder {
    rx: Option<Receiver<Frame>>,
    child: Child,
    reader: Option<JoinHandle<()>>,
    sent: Arc<AtomicUsize>, // frames pushed into the channel (tests use it to prove it is full)
    ended: Arc<AtomicBool>,
}

impl Decoder {
    pub fn start(file: &Path, info: &VideoInfo, from: f64, max_width: u32) -> anyhow::Result<Decoder> {
        anyhow::ensure!(info.width > 0 && info.height > 0 && info.fps > 0.0, "invalid video info");
        let w = (max_width.min(info.width) & !1).max(2);
        let h = (((w as f64 * info.height as f64 / info.width as f64).round() as u32) & !1).max(2);
        let mut child = crate::settings::hidden_command(crate::settings::ffmpeg_path())
            .args(["-hide_banner", "-loglevel", "error", "-hwaccel", "auto", "-ss"]).arg(from.to_string())
            .arg("-i").arg(file)
            .args(["-vf", &format!("scale={w}:{h}:flags=bilinear"), "-f", "rawvideo", "-pix_fmt", "rgba", "-"])
            .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
        let mut out = child.stdout.take().ok_or_else(|| anyhow::anyhow!("no ffmpeg stdout"))?;
        let (tx, rx) = sync_channel(8);
        let fps = info.fps;
        let sent = Arc::new(AtomicUsize::new(0));
        let sent2 = sent.clone();
        let ended = Arc::new(AtomicBool::new(false));
        let ended2 = ended.clone();
        let reader = std::thread::spawn(move || {
            for n in 0u64.. {
                let mut rgba = vec![0u8; w as usize * h as usize * 4];
                if out.read_exact(&mut rgba).is_err() { break; }
                let pts = from + n as f64 / fps;
                if tx.send(Frame { pts, width: w, height: h, rgba }).is_err() { break; }
                sent2.fetch_add(1, Ordering::SeqCst);
            }
            ended2.store(true, Ordering::SeqCst);
        });
        Ok(Decoder { rx: Some(rx), child, reader: Some(reader), sent, ended })
    }

    pub fn try_next(&self) -> Option<Frame> { self.rx.as_ref()?.try_recv().ok() }

    /// ffmpeg stopped producing frames (EOF or a decode error; the two look the same).
    pub fn ended(&self) -> bool { self.ended.load(Ordering::SeqCst) }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        drop(self.rx.take()); // unblocks a reader stuck on a full channel
        if let Some(r) = self.reader.take() { let _ = r.join(); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test] fn decodes_scaled_frames_and_drops_fast() {
        let ff = crate::settings::ffmpeg_path();
        if !ff.exists() || !crate::settings::ffprobe_path().exists() { eprintln!("skip: ffmpeg missing"); return; }
        let dir = std::env::temp_dir().join(format!("vr2n decode.{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("a b.mp4");
        let o = crate::settings::hidden_command(&ff)
            .args(["-v", "error", "-f", "lavfi", "-i", "testsrc2=size=1280x640:rate=25:duration=3", "-y"]).arg(&f).output().unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        let info = crate::probe::probe(&f).unwrap();
        let d = Decoder::start(&f, &info, 1.0, 640).unwrap();
        let (mut n, mut first) = (0, None);
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(5) && n < 40 {
            match d.try_next() {
                Some(fr) => { if first.is_none() { first = Some((fr.pts, fr.width, fr.height, fr.rgba.len())); } n += 1; }
                None => std::thread::sleep(Duration::from_millis(5)),
            }
        }
        let (pts, w, h, len) = first.expect("no frame");
        assert_eq!((w, h, len), (640, 320, 640 * 320 * 4));
        assert!((pts - 1.0).abs() < 1e-6);
        assert!(n >= 40, "only {n} frames");
        while !d.ended() && t.elapsed() < Duration::from_secs(5) { if d.try_next().is_none() { std::thread::sleep(Duration::from_millis(5)) } }
        assert!(d.ended(), "no EOF after the 3 s clip");
        let t = Instant::now();
        drop(d);
        assert!(t.elapsed() < Duration::from_secs(1), "drop took {:?}", t.elapsed());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test] fn drop_with_full_channel_does_not_hang() {
        let ff = crate::settings::ffmpeg_path();
        if !ff.exists() || !crate::settings::ffprobe_path().exists() { eprintln!("skip: ffmpeg missing"); return; }
        let dir = std::env::temp_dir().join(format!("vr2n decode full.{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("a b.mp4");
        let o = crate::settings::hidden_command(&ff)
            .args(["-v", "error", "-f", "lavfi", "-i", "testsrc2=size=1280x640:rate=25:duration=20", "-y"]).arg(&f).output().unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        let info = crate::probe::probe(&f).unwrap();
        let d = Decoder::start(&f, &info, 0.0, 640).unwrap();
        let mut got = 0;
        let t = Instant::now();
        while got < 3 && t.elapsed() < Duration::from_secs(5) {
            if d.try_next().is_some() { got += 1 } else { std::thread::sleep(Duration::from_millis(5)) }
        }
        assert_eq!(got, 3);
        // 8 queued + the reader holding one more, blocked on send.
        while d.sent.load(Ordering::SeqCst) < got + 8 && t.elapsed() < Duration::from_secs(10) { std::thread::sleep(Duration::from_millis(5)); }
        assert_eq!(d.sent.load(Ordering::SeqCst), got + 8, "channel never filled");
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(d.sent.load(Ordering::SeqCst), got + 8, "reader not blocked");
        let t = Instant::now();
        drop(d);
        assert!(t.elapsed() < Duration::from_secs(1), "drop took {:?}", t.elapsed());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
