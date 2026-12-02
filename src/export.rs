use crate::path::Path as CamPath;
use crate::probe::VideoInfo;
use crate::sendcmd::{projection_filter, write_sendcmd, InputLayout, Stereo};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::ffi::OsString;
use std::fmt::Write;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

const EXPORT_WORK_PREFIX: &str = "vr2n-export-";
const COMMANDS_PER_FILE: usize = 512;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum Codec { X265, X264 }

impl Codec {
    fn encoder(&self) -> &'static str { match self { Self::X265 => "libx265", Self::X264 => "libx264" } }
    fn amf_encoder(&self) -> &'static str { match self { Self::X265 => "hevc_amf", Self::X264 => "h264_amf" } }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ExportOptions {
    pub out_w: u32,
    pub out_h: u32,
    pub codec: Codec,
    pub preset: String,
    pub crf: u8,
    pub audio_copy: bool,
    pub interp: String,
    #[serde(default)]
    pub amd_hardware: bool,
}

impl Default for ExportOptions {
    fn default() -> Self {
        Self { out_w: 1920, out_h: 1080, codec: Codec::X265, preset: "medium".into(), crf: 24, audio_copy: true, interp: "lanczos".into(), amd_hardware: false }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ExportProgress {
    pub fraction: f32,
    pub projected_frames: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ExportStatus { Running(ExportProgress), Done, Failed(String), Cancelled }

pub fn default_output(input: &Path) -> PathBuf {
    let stem = input.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    input.with_file_name(format!("{stem}_VR2Normal.mkv"))
}

/// Seconds from an ffmpeg `-progress` line (both out_time_us and out_time_ms are in microseconds).
pub fn parse_progress_line(line: &str) -> Option<f64> {
    let v = line.strip_prefix("out_time_us=").or_else(|| line.strip_prefix("out_time_ms="))?;
    v.trim().parse::<i64>().ok().map(|us| us as f64 / 1e6)
}

fn progress_seconds(line: &str, fps: f64) -> Option<f64> {
    parse_progress_line(line).or_else(|| {
        let frames: u64 = line.strip_prefix("frame=")?.trim().parse().ok()?;
        Some(frames as f64 / fps)
    })
}

fn projected_frames(line: &str) -> Option<u64> {
    let (source, details) = line.split_once("] ")?;
    if !source.starts_with("[Parsed_showinfo_") { return None; }
    let frame: u64 = details.trim_start().strip_prefix("n:")?.split_whitespace().next()?.parse().ok()?;
    frame.checked_add(1)
}

pub fn export_timing(progress: ExportProgress, elapsed: f64) -> String {
    let elapsed_text = hhmmss(elapsed);
    if progress.fraction <= 0.0 {
        return format!("elapsed {elapsed_text}   Preparing export");
    }
    if progress.fraction >= 1.0 {
        return format!("elapsed {elapsed_text}   Finishing export");
    }
    let f = f64::from(progress.fraction);
    let eta = hhmmss(elapsed * (1.0 - f) / f);
    format!("{} frames projected   elapsed {elapsed_text}   ETA {eta}", progress.projected_frames)
}

fn hhmmss(seconds: f64) -> String {
    let s = seconds.max(0.0).round() as u64;
    format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

/// Whether `output` names the existing file `input` (case, separators and 8.3 names resolved).
fn same_file(input: &Path, output: &Path) -> bool {
    if !output.exists() { return false; }
    let c = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    c(input).as_os_str().eq_ignore_ascii_case(c(output).as_os_str())
}

fn write_filter_graph(dir: &Path, commands: &str, projection: &str) -> std::io::Result<()> {
    // FFmpeg takes much longer to parse one large sendcmd file than several small ones.
    let mut graph = String::new();
    let mut lines = commands.split_inclusive('\n').peekable();
    for batch in 0.. {
        if lines.peek().is_none() { break; }
        let name = format!("camera-{batch}.cmd");
        let commands: String = lines.by_ref().take(COMMANDS_PER_FILE).collect();
        std::fs::write(dir.join(&name), commands)?;
        let _ = write!(graph, "sendcmd=f={name},");
    }
    graph.push_str(projection);
    graph.push_str(",showinfo=checksum=0");
    std::fs::write(dir.join("export.ffgraph"), graph)
}

pub struct ExportJob {
    child: Child,
    secs: Arc<Mutex<f64>>,
    projected: Arc<AtomicU64>,
    fps: f64,
    tail: Arc<Mutex<VecDeque<String>>>,
    readers: Vec<JoinHandle<()>>,
    duration: f64,
    output: PathBuf,
    overwrite: bool,
    /// What ffmpeg writes; renamed over `output` only once ffmpeg succeeded.
    partial: PathBuf,
    work: Option<tempfile::TempDir>,
    state: Option<ExportStatus>,
}

impl ExportJob {
    pub fn start(input: &Path, output: &Path, info: &VideoInfo, layout: InputLayout, stereo: Stereo, path: &CamPath, opts: &ExportOptions) -> anyhow::Result<ExportJob> {
        let input = std::path::absolute(input)?;
        let output = std::path::absolute(output)?;
        // Here, not in the UI: the finished export is renamed over `output`.
        anyhow::ensure!(!same_file(&input, &output), "Output can't be the input video");
        let dir = output.parent().ok_or_else(|| anyhow::anyhow!("output has no directory"))?.to_path_buf();
        // Bare file names keep FFmpeg's filter parser insulated from Windows paths.
        let work = tempfile::Builder::new().prefix(EXPORT_WORK_PREFIX).tempdir_in(&dir)?;
        let commands = write_sendcmd(path, info.fps, info.duration, info.video_start_offset);
        let projection = projection_filter(layout, stereo, opts.out_w, opts.out_h, path.sample(0.0).clamped(), &opts.interp);
        write_filter_graph(work.path(), &commands, &projection)?;
        // Same directory (rename stays on one volume), same extension (ffmpeg picks the muxer from it).
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let mut partial = output.file_stem().unwrap_or_default().to_os_string();
        partial.push(format!(".vr2n-partial-{}-{nanos}", std::process::id()));
        if let Some(ext) = output.extension() { partial.push("."); partial.push(ext); }
        let partial = dir.join(partial);

        let mut args: Vec<OsString> = ["-hide_banner", "-loglevel", "info", "-y", "-nostats", "-progress", "pipe:1", "-i"].map(OsString::from).to_vec();
        args.push(input.into_os_string());
        args.extend(["-/vf", "export.ffgraph"].map(OsString::from));
        let quality = opts.crf.to_string();
        let encoding: &[&str] = if opts.amd_hardware {
            &["-c:v", opts.codec.amf_encoder(), "-pix_fmt", "nv12", "-quality", "balanced", "-rc", "cqp", "-qp_i", &quality, "-qp_p", &quality]
        } else {
            &["-c:v", opts.codec.encoder(), "-preset", &opts.preset, "-crf", &quality]
        };
        args.extend(encoding.iter().map(OsString::from));
        if info.has_audio && opts.audio_copy { args.extend(["-c:a", "copy"].map(OsString::from)); } else { args.push("-an".into()); }
        args.push(partial.clone().into_os_string());

        let mut child = crate::settings::hidden_command(crate::settings::ffmpeg_path())
            .current_dir(work.path()).args(&args)
            .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()
            .map_err(|e| anyhow::Error::from(e).context("Can't start ffmpeg"))?;
        let secs = Arc::new(Mutex::new(0.0));
        let projected = Arc::new(AtomicU64::new(0));
        let tail = Arc::new(Mutex::new(VecDeque::new()));
        let (out, err) = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
        let s = secs.clone();
        let fps = info.fps;
        let r1 = std::thread::spawn(move || {
            for l in BufReader::new(out).lines().map_while(Result::ok) {
                if let Some(t) = progress_seconds(&l, fps) {
                    let mut reported = s.lock().unwrap();
                    *reported = f64::max(*reported, t);
                }
            }
        });
        let t = tail.clone();
        let frames = projected.clone();
        let r2 = std::thread::spawn(move || {
            for l in BufReader::new(err).lines().map_while(Result::ok) {
                if l.starts_with("[Parsed_showinfo_") {
                    if let Some(count) = projected_frames(&l) {
                        frames.fetch_max(count, Ordering::Relaxed);
                    }
                    continue;
                }
                let mut q = t.lock().unwrap();
                if q.len() == 20 { q.pop_front(); }
                q.push_back(l);
            }
        });
        Ok(ExportJob { child, secs, projected, fps, tail, readers: vec![r1, r2], duration: info.duration, output, overwrite: true, partial, work: Some(work), state: None })
    }

    /// What the Export dialog calls.
    pub fn from_project(p: &crate::project::Project, info: &VideoInfo, output: &Path) -> anyhow::Result<ExportJob> {
        Self::start(&p.video, output, info, p.layout, p.stereo, &p.path, &p.export)
    }

    pub fn require_new_output(&mut self) {
        self.overwrite = false;
    }

    fn publish(&self) -> std::io::Result<()> {
        if self.overwrite {
            return std::fs::rename(&self.partial, &self.output);
        }
        let mut partial = tempfile::TempPath::try_from_path(self.partial.clone())?;
        partial.disable_cleanup(true); // Preserve the render on failure, as with rename.
        partial.persist_noclobber(&self.output).map_err(|e| e.error)
    }

    fn finish(&mut self, st: ExportStatus) -> ExportStatus {
        for r in self.readers.drain(..) { let _ = r.join(); }
        self.work.take();
        let _ = std::fs::remove_file(&self.partial);
        self.state = Some(st.clone());
        st
    }

    pub fn poll(&mut self) -> ExportStatus {
        if let Some(s) = &self.state { return s.clone(); }
        match self.child.try_wait() {
            Ok(None) => {
                let projected_frames = self.projected.load(Ordering::Relaxed);
                let secs = f64::max(*self.secs.lock().unwrap(), projected_frames as f64 / self.fps);
                let fraction = (secs / self.duration.max(f64::EPSILON)).clamp(0.0, 1.0) as f32;
                ExportStatus::Running(ExportProgress { fraction, projected_frames })
            }
            Ok(Some(st)) if st.success() => match self.publish() {
                Ok(()) => self.finish(ExportStatus::Done),
                Err(e) => {
                    // Only the last step failed (e.g. the target is open in a player): keep the render.
                    let kept = std::mem::take(&mut self.partial);
                    self.finish(ExportStatus::Failed(format!("Can't replace {}: {e}
The finished export was kept as {}", self.output.display(), kept.display())))
                }
            },
            Ok(Some(st)) => {
                for r in self.readers.drain(..) { let _ = r.join(); } // stderr tail must be complete
                let msg = self.tail.lock().unwrap().iter().cloned().collect::<Vec<_>>().join("\n");
                let msg = if msg.trim().is_empty() { format!("ffmpeg exited with code {}", st.code().map_or("?".into(), |c| c.to_string())) } else { msg };
                self.finish(ExportStatus::Failed(msg))
            }
            Err(e) => self.finish(ExportStatus::Failed(e.to_string())),
        }
    }

    pub fn cancel(&mut self) {
        if self.state.is_some() { return; }
        // ffmpeg already exited: keep its result (a finished export must not be thrown away).
        if let Ok(Some(_)) = self.child.try_wait() { self.poll(); return; }
        let _ = self.child.kill();
        let _ = self.child.wait();
        self.finish(ExportStatus::Cancelled);
    }
}

impl Drop for ExportJob {
    fn drop(&mut self) { self.cancel(); }
}

/// Owns the GUI's export process on a worker so setup and cancellation cannot block input.
pub struct ActiveExport {
    cancelled: Arc<AtomicBool>,
    status: Arc<Mutex<ExportStatus>>,
    worker: JoinHandle<()>,
}

impl ActiveExport {
    pub fn start(project: crate::project::Project, info: VideoInfo, output: PathBuf) -> std::io::Result<Self> {
        let cancelled = Arc::new(AtomicBool::new(false));
        let status = Arc::new(Mutex::new(ExportStatus::Running(ExportProgress::default())));
        let cancel = cancelled.clone();
        let shared_status = status.clone();
        let worker = std::thread::Builder::new().name("video export".into()).spawn(move || {
            if cancel.load(Ordering::Relaxed) {
                *shared_status.lock().unwrap() = ExportStatus::Cancelled;
                return;
            }
            let mut job = match ExportJob::from_project(&project, &info, &output) {
                Ok(job) => job,
                Err(error) => {
                    *shared_status.lock().unwrap() = ExportStatus::Failed(format!("{error:#}"));
                    return;
                }
            };
            loop {
                if cancel.load(Ordering::Relaxed) {
                    job.cancel();
                }
                let current = job.poll();
                let running = matches!(current, ExportStatus::Running(_));
                *shared_status.lock().unwrap() = current;
                if !running { return; }
                std::thread::park_timeout(Duration::from_millis(100));
            }
        })?;
        Ok(Self { cancelled, status, worker })
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
        self.worker.thread().unpark();
    }

    pub fn cancelling(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }

    pub fn poll(&self) -> ExportStatus {
        let finished = self.worker.is_finished();
        let status = self.status.lock().unwrap().clone();
        if finished && matches!(status, ExportStatus::Running(_)) {
            return ExportStatus::Failed("Export worker stopped unexpectedly".into());
        }
        status
    }
}

impl Drop for ActiveExport {
    fn drop(&mut self) {
        self.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::camera::Camera;
    use crate::path::{Ease, Keyframe};
    use crate::probe::probe;

    #[test] fn progress_lines() {
        assert_eq!(parse_progress_line("out_time_us=1500000"), Some(1.5));
        assert_eq!(parse_progress_line("out_time_ms=2000000"), Some(2.0));
        assert_eq!(parse_progress_line("out_time_us=N/A"), None);
        assert_eq!(parse_progress_line("frame=10"), None);
        assert_eq!(progress_seconds("frame=  30", 30.0), Some(1.0));
        assert_eq!(projected_frames("[Parsed_showinfo_2 @ 000000] n:  13 pts: 13000"), Some(14));
        assert_eq!(projected_frames("[Parsed_showinfo_2 @ 000000] color_range:tv"), None);
    }

    #[test] fn eta_starts_as_soon_as_progress_is_reported() {
        let timing = |fraction, elapsed| export_timing(ExportProgress { fraction, projected_frames: 3 }, elapsed);
        assert_eq!(timing(0.0, 5.0), "elapsed 00:00:05   Preparing export");
        assert_eq!(timing(0.005, 5.0), "3 frames projected   elapsed 00:00:05   ETA 00:16:35");
        assert_eq!(timing(1.0, 10.0), "elapsed 00:00:10   Finishing export");
    }
    #[test] fn default_output_name() {
        assert_eq!(default_output(Path::new(r"C:\v\a b.c.mkv")), PathBuf::from(r"C:\v\a b.c_VR2Normal.mkv"));
    }

    /// Returns (dir, source, info), or None when ffmpeg is missing.
    fn setup(tag: &str, secs: u32) -> Option<(PathBuf, PathBuf, VideoInfo)> {
        if !crate::settings::ffmpeg_path().exists() || !crate::settings::ffprobe_path().exists() { eprintln!("skip: ffmpeg missing"); return None; }
        let dir = std::env::temp_dir().join(format!("out dir.x{tag}{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("src in.mp4");
        let o = std::process::Command::new(crate::settings::ffmpeg_path())
            .args(["-v", "error", "-f", "lavfi", "-i", &format!("testsrc2=size=1024x512:rate=30:duration={secs}"), "-pix_fmt", "yuv420p", "-y"]).arg(&src).output().unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        let info = probe(&src).unwrap();
        Some((dir, src, info))
    }
    /// A command directory or a partial export left in `dir`.
    fn leftovers(dir: &Path) -> bool {
        std::fs::read_dir(dir).unwrap().any(|e| {
            let name = e.unwrap().file_name();
            let name = name.to_string_lossy();
            name.starts_with(EXPORT_WORK_PREFIX) || name.contains(".vr2n-partial-")
        })
    }

    #[test] fn filter_graph_keeps_commands_across_batch_boundaries() {
        let work = tempfile::tempdir().unwrap();
        let commands = "first;\n".repeat(COMMANDS_PER_FILE) + "last;\n";
        write_filter_graph(work.path(), &commands, "v360").unwrap();
        assert_eq!(std::fs::read_to_string(work.path().join("camera-0.cmd")).unwrap().lines().count(), COMMANDS_PER_FILE);
        assert_eq!(std::fs::read_to_string(work.path().join("camera-1.cmd")).unwrap(), "last;\n");
        assert_eq!(std::fs::read_to_string(work.path().join("export.ffgraph")).unwrap(),
            "sendcmd=f=camera-0.cmd,sendcmd=f=camera-1.cmd,v360,showinfo=checksum=0");
    }
    fn moving() -> CamPath {
        let mut p = CamPath::default();
        p.insert(Keyframe { t: 0.0, cam: Camera { yaw: -30.0, ..Default::default() }, ease: Ease::Linear });
        p.insert(Keyframe { t: 2.0, cam: Camera { yaw: 30.0, ..Default::default() }, ease: Ease::Linear });
        p
    }
    fn opts() -> ExportOptions {
        ExportOptions { out_w: 320, out_h: 180, codec: Codec::X264, preset: "ultrafast".into(), ..Default::default() }
    }
    fn run(job: &mut ExportJob) -> ExportStatus {
        let end = std::time::Instant::now() + std::time::Duration::from_secs(120);
        loop {
            match job.poll() {
                ExportStatus::Running(_) => { assert!(std::time::Instant::now() < end, "timeout"); std::thread::sleep(std::time::Duration::from_millis(20)); }
                s => return s,
            }
        }
    }

    #[test] fn exports_done() {
        let Some((dir, src, info)) = setup("a", 2) else { return };
        let out = dir.join("o.mkv");
        std::fs::write(&out, "previous render, replaced on success").unwrap();
        let mut job = ExportJob::start(&src, &out, &info, InputLayout::HalfEquirect180, Stereo::Mono, &moving(), &opts()).unwrap();
        let st = run(&mut job);
        let again = job.poll();
        let cmd_left = leftovers(&dir);
        let pi = probe(&out);
        drop(job);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(st, ExportStatus::Done);
        assert_eq!(again, st);
        assert!(!cmd_left);
        let pi = pi.unwrap();
        assert_eq!(pi.width, 320);
        assert!((pi.duration - 2.0).abs() < 0.2, "{}", pi.duration);
    }
    #[test] fn exports_from_project() {
        let Some((dir, src, info)) = setup("p", 2) else { return };
        let out = dir.join("o.mkv");
        let p = crate::project::Project { version: 1, video: src, layout: InputLayout::HalfEquirect180, stereo: Stereo::Mono, right_eye: false, path: moving(), export: opts() };
        let mut job = ExportJob::from_project(&p, &info, &out).unwrap();
        let st = run(&mut job);
        let exists = out.exists();
        drop(job);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(st, ExportStatus::Done);
        assert!(exists);
    }
    #[test] fn active_export_cancels_and_preserves_the_destination() {
        let Some((dir, src, info)) = setup("active", 3) else { return };
        let out = dir.join("o.mkv");
        std::fs::write(&out, "previous render").unwrap();
        let project = crate::project::Project { version: 1, video: src, layout: InputLayout::HalfEquirect180, stereo: Stereo::Mono, right_eye: false, path: moving(), export: opts() };
        let job = ActiveExport::start(project, info, out.clone()).unwrap();
        job.cancel();
        assert!(job.cancelling());
        let end = std::time::Instant::now() + Duration::from_secs(10);
        let status = loop {
            let status = job.poll();
            if !matches!(status, ExportStatus::Running(_)) { break status; }
            assert!(std::time::Instant::now() < end, "cancellation timed out");
            std::thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(status, ExportStatus::Cancelled);
        assert_eq!(std::fs::read_to_string(&out).unwrap(), "previous render");
        assert!(!leftovers(&dir));
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test] fn refuses_to_overwrite_input() {
        let Some((dir, src, info)) = setup("i", 1) else { return };
        let upper = dir.join("SRC IN.MP4"); // same file, other spelling (NTFS is case-insensitive)
        let r1 = ExportJob::start(&src, &src, &info, InputLayout::HalfEquirect180, Stereo::Mono, &moving(), &opts()).map(drop);
        let r2 = ExportJob::start(&src, &upper, &info, InputLayout::HalfEquirect180, Stereo::Mono, &moving(), &opts()).map(drop);
        let kept = std::fs::metadata(&src).map(|m| m.len()).unwrap_or(0);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(r1.is_err_and(|e| e.to_string() == "Output can't be the input video"));
        assert!(r2.is_err());
        assert!(kept > 0);
    }
    #[test] fn apostrophe_in_output_name() {
        let Some((dir, src, info)) = setup("d", 1) else { return };
        let out = dir.join("it's a test.mkv");
        let mut job = ExportJob::start(&src, &out, &info, InputLayout::HalfEquirect180, Stereo::Mono, &moving(), &opts()).unwrap();
        let st = run(&mut job);
        drop(job);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(st, ExportStatus::Done);
    }
    #[test] fn bad_preset_fails() {
        let Some((dir, src, info)) = setup("b", 1) else { return };
        let mut o = opts();
        o.preset = "nonsense".into();
        let out = dir.join("o.mkv");
        std::fs::write(&out, "previous good render").unwrap();
        let mut job = ExportJob::start(&src, &out, &info, InputLayout::HalfEquirect180, Stereo::Mono, &moving(), &o).unwrap();
        let st = run(&mut job);
        let left = (std::fs::read(&out).ok(), leftovers(&dir));
        drop(job);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(matches!(&st, ExportStatus::Failed(m) if !m.is_empty()), "{st:?}");
        assert_eq!(left, (Some(b"previous good render".to_vec()), false));
    }
    #[test] fn cancel_after_ffmpeg_finished_keeps_the_export() {
        let Some((dir, src, info)) = setup("f", 1) else { return };
        let out = dir.join("o.mkv");
        let mut job = ExportJob::start(&src, &out, &info, InputLayout::HalfEquirect180, Stereo::Mono, &moving(), &opts()).unwrap();
        let ok = job.child.wait().unwrap().success(); // ffmpeg is done, but no poll has seen it yet
        job.cancel();
        let st = job.poll();
        let left = (probe(&out).map(|i| i.width).ok(), leftovers(&dir));
        drop(job);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(ok);
        assert_eq!(st, ExportStatus::Done);
        assert_eq!(left, (Some(320), false));
    }
    #[test] fn hard_link_to_input_leaves_input_intact() {
        let Some((dir, src, info)) = setup("h", 1) else { return };
        let out = dir.join("link.mkv");
        std::fs::hard_link(&src, &out).unwrap(); // same data, other name: same_file can't see it
        let before = std::fs::read(&src).unwrap();
        let mut job = ExportJob::start(&src, &out, &info, InputLayout::HalfEquirect180, Stereo::Mono, &moving(), &opts()).unwrap();
        let st = run(&mut job);
        let (after, width) = (std::fs::read(&src).unwrap(), probe(&out).map(|i| i.width).ok());
        drop(job);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(st, ExportStatus::Done);
        assert!(after == before, "input changed");
        assert_eq!(width, Some(320));
    }
    #[test] fn failed_replace_keeps_the_render() {
        let Some((dir, src, info)) = setup("r", 1) else { return };
        let out = dir.join("o.mkv");
        std::fs::create_dir(&out).unwrap(); // a file can't be renamed over a directory
        let mut job = ExportJob::start(&src, &out, &info, InputLayout::HalfEquirect180, Stereo::Mono, &moving(), &opts()).unwrap();
        let st = run(&mut job);
        let kept: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().path()).filter(|p| p.to_string_lossy().contains(".vr2n-partial-")).collect();
        let width = kept.first().map(|p| probe(p).map(|i| i.width).ok());
        drop(job);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(matches!(&st, ExportStatus::Failed(m) if m.contains("kept as")), "{st:?}");
        assert_eq!(width, Some(Some(320)));
    }
    #[test] fn cancel_keeps_existing_output() {
        let Some((dir, src, info)) = setup("c", 20) else { return };
        let out = dir.join("o.mkv");
        std::fs::write(&out, "previous good render").unwrap();
        let mut o = opts();
        (o.out_w, o.out_h, o.preset) = (1920, 1080, "veryslow".into());
        let mut job = ExportJob::start(&src, &out, &info, InputLayout::HalfEquirect180, Stereo::Mono, &moving(), &o).unwrap();
        assert!(matches!(job.poll(), ExportStatus::Running(_)));
        job.cancel();
        job.cancel();
        let st = job.poll();
        let left = (std::fs::read(&out).ok(), leftovers(&dir));
        drop(job);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(st, ExportStatus::Cancelled);
        assert_eq!(left, (Some(b"previous good render".to_vec()), false));
    }
}
