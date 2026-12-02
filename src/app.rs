use crate::camera::Camera;
use crate::clock::{hold_for_decoder, Clock};
use crate::decode::{Decoder, Frame};
use crate::export::{default_output, export_timing, ActiveExport, Codec, ExportOptions, ExportProgress, ExportStatus};
use crate::path::{Ease, Keyframe, Path as CamPath};
use crate::probe::{guess_layout, probe, VideoInfo};
use crate::project::{default_project_path, Project};
use crate::record::{Recorder, DEFAULT_TOL};
use crate::render::PreviewRenderer;
use crate::sendcmd::{InputLayout, Stereo};
use crate::timeline::{TimelineView, UndoStack};
use eframe::egui::{self, Key, Modifiers};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const PREVIEW_WIDTH: u32 = 2880;
const SPEEDS: [f64; 4] = [0.25, 0.5, 1.0, 2.0];
const NO_FRAME_TIMEOUT: Duration = Duration::from_secs(3);
const NO_FRAME: &str = "Can't decode video at this position";
const RESOLUTIONS: [(u32, u32); 4] = [(1280, 720), (1920, 1080), (2560, 1440), (3840, 2160)];
const PRESETS: [&str; 9] = ["ultrafast", "superfast", "veryfast", "faster", "fast", "medium", "slow", "slower", "veryslow"];
const UNSAVED: &str = "Unsaved changes. Quit anyway?";
const DISCARD: &str = "Unsaved changes. Discard and open another file?";
const EXPORTING: &str = "An export is running. Stop it and quit?";

struct Video { file: PathBuf, info: VideoInfo }

/// A running decoder started at `seek_t`, the pts of the last frame shown, and a frame pulled too early to show.
struct Decoding { dec: Decoder, started: Instant, seek_t: f64, last_pts: Option<f64>, held: Option<Frame> }

/// An export waiting for the running one: a snapshot, so the editor can move on to other projects.
struct Queued { project: Project, info: VideoInfo, output: PathBuf }

/// The Export panel. `status` is the last poll of `job`, or a start error.
struct ExportUi {
    open: bool, output: String, ask_overwrite: bool, job: Option<ActiveExport>, status: Option<ExportStatus>, target: PathBuf, started: Instant, elapsed: f64,
    queue: std::collections::VecDeque<Queued>,
    /// Finished exports this session, oldest first.
    finished: Vec<(PathBuf, ExportStatus)>,
}

pub struct App {
    renderer: PreviewRenderer,
    video: Option<Video>,
    layout: InputLayout,
    stereo: Stereo,
    right_eye: bool,
    path: CamPath,
    /// Index into `path.keys` of the keyframe selected on the timeline.
    selected: Option<usize>,
    undo: UndoStack,
    timeline: TimelineView,
    export: ExportOptions,
    project_file: Option<PathBuf>,
    clock: Clock,
    cam: Camera,
    /// The user moved the camera; it no longer follows `path`.
    user_cam: bool,
    dragging: bool,
    /// `Some` while REC is armed.
    recorder: Option<Recorder>,
    decoding: Option<Decoding>,
    last_t: f64,
    status: String,
    /// Unsaved changes since the last save or open.
    dirty: bool,
    title: String,
    exp: ExportUi,
    /// The quit confirmation being asked.
    quit_ask: Option<&'static str>,
    quit_after_export: bool,
    #[cfg(windows)]
    updates: crate::update::Updates,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, open: Option<PathBuf>) -> anyhow::Result<App> {
        cc.egui_ctx.set_theme(egui::Theme::Dark);
        let rs = cc.wgpu_render_state.as_ref().ok_or_else(|| anyhow::anyhow!("the wgpu renderer is not available"))?;
        let mut app = App {
            renderer: PreviewRenderer::new(rs),
            video: None,
            layout: InputLayout::HalfEquirect180,
            stereo: Stereo::SideBySide,
            right_eye: false,
            path: CamPath::default(),
            selected: None,
            undo: UndoStack::new(&CamPath::default()),
            timeline: TimelineView::new(0.0),
            export: ExportOptions::default(),
            project_file: None,
            clock: Clock { t: 0.0, playing: false, speed: 1.0, duration: 0.0, fps: 30.0 },
            cam: Camera::default(),
            user_cam: false,
            dragging: false,
            recorder: None,
            decoding: None,
            last_t: 0.0,
            status: String::new(),
            dirty: false,
            title: crate::APP_NAME.into(),
            exp: ExportUi { open: false, output: String::new(), ask_overwrite: false, job: None, status: None, target: PathBuf::new(), started: Instant::now(), elapsed: 0.0, queue: Default::default(), finished: Vec::new() },
            quit_ask: None,
            quit_after_export: false,
            #[cfg(windows)]
            updates: crate::update::Updates::new(&cc.egui_ctx),
        };
        if let Some(f) = open { app.open_video(f); }
        Ok(app)
    }

    fn open_video(&mut self, file: PathBuf) {
        match probe(&file) {
            Ok(info) => {
                (self.layout, self.stereo) = guess_layout(info.width, info.height);
                self.load(file, info, CamPath::default());
                self.project_file = None;
            }
            Err(e) => self.status = format!("Can't open video: {e:#}"),
        }
    }

    fn open_project(&mut self, file: PathBuf) {
        match Project::load(&file).and_then(|p| Ok((probe(&p.video)?, p))) {
            Ok((info, p)) => {
                (self.layout, self.stereo, self.right_eye, self.export) = (p.layout, p.stereo, p.right_eye, p.export);
                self.load(p.video, info, p.path);
                self.project_file = Some(file);
            }
            Err(e) => self.status = format!("Can't open project: {e:#}"),
        }
    }

    fn load(&mut self, file: PathBuf, info: VideoInfo, path: CamPath) {
        self.clock = Clock { t: 0.0, playing: false, speed: self.clock.speed, duration: info.duration, fps: info.fps };
        self.path = path;
        self.selected = None;
        self.undo = UndoStack::new(&self.path);
        self.timeline = TimelineView::new(info.duration);
        self.recorder = None;
        self.status.clear();
        self.dirty = false;
        (self.exp.output, self.exp.ask_overwrite) = (default_output(&file).display().to_string(), false);
        self.video = Some(Video { file, info });
        self.seek(0.0);
    }

    /// Writes to the open project file; asks for a file on Save As or when there is none yet.
    fn save_project(&mut self, save_as: bool) {
        let Some(v) = &self.video else { return };
        let file = match (&self.project_file, save_as) {
            (Some(f), false) => f.clone(),
            _ => {
                let default = self.project_file.clone().unwrap_or_else(|| default_project_path(&v.file));
                let mut dlg = rfd::FileDialog::new().add_filter("FrameSteer VR project", &["json"]);
                if let Some(dir) = default.parent() { dlg = dlg.set_directory(dir); }
                if let Some(name) = default.file_name() { dlg = dlg.set_file_name(name.to_string_lossy()); }
                let Some(f) = dlg.save_file() else { return };
                f
            }
        };
        let Some(p) = self.project() else { return };
        match p.save(&file) {
            Ok(()) => { self.status = format!("Saved {}", file.display()); self.project_file = Some(file); self.dirty = false; }
            Err(e) => self.status = format!("Can't save project: {e:#}"),
        }
    }

    /// Before replacing the open video or project: keeps a REC pass, and asks before dropping unsaved changes.
    fn may_discard(&mut self) -> bool {
        self.flush_recording();
        !self.dirty || rfd::MessageDialog::new().set_title(crate::APP_NAME).set_description(DISCARD)
            .set_buttons(rfd::MessageButtons::YesNo).show() == rfd::MessageDialogResult::Yes
    }

    /// The current state as a project, with any recording flushed into the path.
    fn project(&mut self) -> Option<Project> {
        self.flush_recording();
        let v = self.video.as_ref()?;
        Some(Project { version: 1, video: v.file.clone(), layout: self.layout, stereo: self.stereo, right_eye: self.right_eye, path: self.path.clone(), export: self.export.clone() })
    }

    /// Records a path edit for undo; the project now has unsaved changes.
    fn path_edited(&mut self) {
        self.undo.push(&self.path);
        self.dirty = true;
    }

    fn exporting(&self) -> bool { matches!(self.exp.status, Some(ExportStatus::Running(_))) }

    /// Starts the export now, or queues it behind the running one.
    fn start_export(&mut self) {
        let Some(project) = self.project() else { return };
        let Some(v) = &self.video else { return };
        let output = PathBuf::from(self.exp.output.trim());
        let output = std::path::absolute(&output).unwrap_or(output);
        let item = Queued { project, info: v.info.clone(), output };
        if self.exporting() { self.exp.queue.push_back(item); } else { self.launch(item); }
    }

    /// Starts `item`; on a start failure, records it and moves on down the queue.
    fn launch(&mut self, mut item: Queued) {
        loop {
            self.exp.job = None; // the previous, finished job
            self.exp.target = item.output.clone();
            match ActiveExport::start(item.project, item.info, item.output) {
                Ok(j) => {
                    self.exp.job = Some(j);
                    self.exp.status = Some(ExportStatus::Running(ExportProgress::default()));
                    (self.exp.started, self.exp.elapsed) = (Instant::now(), 0.0);
                    return;
                }
                Err(e) => {
                    let st = ExportStatus::Failed(format!("{e:#}"));
                    self.exp.finished.push((self.exp.target.clone(), st.clone()));
                    self.exp.status = Some(st);
                }
            }
            let Some(next) = self.exp.queue.pop_front() else { return };
            item = next;
        }
    }

    fn poll_export(&mut self) {
        let Some(j) = self.exp.job.as_ref() else { return };
        let st = j.poll();
        if matches!(st, ExportStatus::Running(_)) { self.exp.elapsed = self.exp.started.elapsed().as_secs_f64(); }
        else if self.exporting() {
            self.exp.finished.push((self.exp.target.clone(), st.clone()));
            if let Some(next) = self.exp.queue.pop_front() { return self.launch(next); }
            self.exp.open = true; // the queue is done: show the result even if the panel was closed
        }
        self.exp.status = Some(st);
    }

    /// Whether `output` is already the target of the running or a queued export.
    fn output_taken(&self, output: &Path) -> bool {
        let output = std::path::absolute(output).unwrap_or_else(|_| output.to_path_buf());
        (self.exporting() && self.exp.target == output) || self.exp.queue.iter().any(|q| q.output == output)
    }

    fn cancel_export(&mut self) {
        if let Some(j) = self.exp.job.as_ref() { j.cancel(); }
    }

    /// Turns the samples recorded so far into keyframes; REC stays armed.
    fn flush_recording(&mut self) {
        let Some(r) = self.recorder.as_mut().filter(|r| !r.is_empty()) else { return };
        let sel_t = self.selected.and_then(|i| self.path.keys.get(i)).map(|k| k.t);
        let before = self.path.keys.clone();
        std::mem::take(r).finish(&mut self.path, DEFAULT_TOL);
        self.select_at(sel_t);
        if self.path.keys != before { self.path_edited(); }
    }

    /// Selects the keyframe at time `t`, if there is one (indices shift when keys come and go).
    fn select_at(&mut self, t: Option<f64>) {
        self.selected = t.and_then(|t| self.path.keys.iter().position(|k| k.t == t));
    }

    fn undo_redo(&mut self, redo: bool) {
        self.flush_recording();
        if let Some(p) = if redo { self.undo.redo() } else { self.undo.undo() } {
            self.path = p;
            self.selected = None;
            self.dirty = true;
        }
    }

    fn seek(&mut self, t: f64) {
        self.flush_recording();
        self.clock.seek(t);
        self.jumped();
    }

    fn step(&mut self, frames: i64) {
        self.flush_recording();
        self.clock.step_frames(frames);
        self.jumped();
    }

    /// After a time jump: follow the path again (unless recording) and decode from the new time.
    fn jumped(&mut self) {
        if self.recorder.is_none() { self.user_cam = false; }
        self.last_t = self.clock.t;
        self.decoding = None;
        let Some(v) = &self.video else { return };
        // ffmpeg yields nothing when seeking to the very end, so show the last frame there.
        let from = self.clock.t.min(v.info.duration - 1.0 / v.info.fps).max(0.0);
        match Decoder::start(&v.file, &v.info, from, PREVIEW_WIDTH) {
            Ok(dec) => self.decoding = Some(Decoding { dec, started: Instant::now(), seek_t: self.clock.t, last_pts: None, held: None }),
            Err(e) => self.status = format!("Can't start decoder: {e:#}"),
        }
    }

    fn set_playing(&mut self, on: bool) {
        if !on { self.flush_recording(); }
        if on && self.clock.t >= self.clock.duration { self.seek(0.0); }
        self.clock.playing = on;
    }

    fn change_speed(&mut self, dir: i32) {
        let i = SPEEDS.iter().position(|&s| s == self.clock.speed).unwrap_or(2) as i32;
        self.clock.speed = SPEEDS[(i + dir).clamp(0, SPEEDS.len() as i32 - 1) as usize];
    }

    fn toggle_rec(&mut self) {
        if self.recorder.is_some() {
            self.flush_recording();
            self.recorder = None;
        } else {
            self.recorder = Some(Recorder::new());
            self.user_cam = false; // record the path until the user first drags
        }
    }

    fn keys(&mut self, ctx: &egui::Context) {
        if ctx.text_edit_focused() || egui::Popup::is_any_open(ctx) { return; }
        // Consumed up front so a focused button doesn't also react to Space/arrows.
        let k = |m, key| ctx.input_mut(|i| i.consume_key(m, key));
        let (none, shift) = (Modifiers::NONE, Modifiers::SHIFT);
        if k(none, Key::Space) { self.set_playing(!self.clock.playing); }
        if k(none, Key::J) { self.change_speed(-1); }
        if k(none, Key::L) { self.change_speed(1); }
        if k(none, Key::K) {
            self.path.insert(Keyframe { t: self.clock.t, cam: self.cam.clamped(), ease: Ease::Smooth });
            self.select_at(Some(self.clock.t));
            self.path_edited();
        }
        if k(none, Key::Delete) {
            if let Some(i) = self.selected.take() { self.path.remove_at(i); self.path_edited(); }
        }
        // Ctrl+Shift+Z first: consume_key ignores extra Shift.
        if k(Modifiers::COMMAND | shift, Key::Z) || k(Modifiers::COMMAND, Key::Y) { self.undo_redo(true); }
        if k(Modifiers::COMMAND, Key::Z) { self.undo_redo(false); }
        if k(Modifiers::COMMAND, Key::S) { self.save_project(false); }
        if k(none, Key::R) { self.toggle_rec(); }
        // Shift first: consume_key ignores extra Shift.
        if k(shift, Key::ArrowLeft) { self.seek(self.clock.t - 1.0); }
        if k(shift, Key::ArrowRight) { self.seek(self.clock.t + 1.0); }
        if k(none, Key::ArrowLeft) { self.step(-1); }
        if k(none, Key::ArrowRight) { self.step(1); }
        if k(none, Key::Home) { self.seek(0.0); }
        if k(none, Key::End) { self.seek(self.clock.duration); }
    }

    /// Pulls decoded frames and uploads the one to show now.
    /// While playing, the clock waits for a slow decoder, so samples stay aligned with the picture.
    fn pump_frames(&mut self) {
        if (self.clock.t - self.last_t).abs() > 0.5 { self.jumped(); }
        let Some(d) = self.decoding.as_mut() else { self.last_t = self.clock.t; return };
        let mut show = None;
        if self.clock.playing {
            let half_frame = 0.5 / self.clock.fps;
            while let Some(f) = d.held.take().or_else(|| d.dec.try_next()) {
                if f.pts <= self.clock.t + half_frame { show = Some(f); } else { d.held = Some(f); break; }
            }
        } else if d.last_pts.is_none() {
            show = d.dec.try_next();
        }
        if let Some(f) = show {
            d.last_pts = Some(f.pts);
            self.renderer.upload(f);
            if self.status == NO_FRAME { self.status.clear(); }
        } else if d.last_pts.is_none() && d.started.elapsed() > NO_FRAME_TIMEOUT {
            self.status = NO_FRAME.into();
        }
        if self.clock.playing {
            self.clock.t = hold_for_decoder(self.clock.t, d.seek_t, d.last_pts, self.clock.fps, d.dec.ended());
        }
        self.last_t = self.clock.t;
    }

    fn top_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if ui.button("Open video…").clicked() && self.may_discard() {
                if let Some(f) = rfd::FileDialog::new().add_filter("Video", &["mp4", "mkv", "mov", "m4v", "avi", "webm", "ts"]).pick_file() { self.open_video(f); }
            }
            if ui.button("Open project…").clicked() && self.may_discard() {
                if let Some(f) = rfd::FileDialog::new().add_filter("FrameSteer VR project", &["json"]).pick_file() { self.open_project(f); }
            }
            if ui.add_enabled(self.video.is_some(), egui::Button::new("Save project")).clicked() { self.save_project(false); }
            if ui.add_enabled(self.video.is_some(), egui::Button::new("Save as…")).clicked() { self.save_project(true); }
            ui.separator();
            let before = (self.layout, self.stereo);
            egui::ComboBox::from_id_salt("layout").selected_text(layout_name(self.layout)).show_ui(ui, |ui| {
                for l in [InputLayout::HalfEquirect180, InputLayout::Equirect360, InputLayout::Fisheye180] {
                    ui.selectable_value(&mut self.layout, l, layout_name(l));
                }
            });
            egui::ComboBox::from_id_salt("stereo").selected_text(stereo_name(self.stereo)).show_ui(ui, |ui| {
                for s in [Stereo::SideBySide, Stereo::TopBottom, Stereo::Mono] {
                    ui.selectable_value(&mut self.stereo, s, stereo_name(s));
                }
            });
            if (self.layout, self.stereo) != before { self.dirty = true; }
            ui.separator();
            if ui.add_enabled(self.video.is_some(), egui::Button::new("Export")).clicked() { self.exp.open = !self.exp.open; }
            if let (Some(ExportStatus::Running(progress)), false) = (&self.exp.status, self.exp.open) {
                let queued = match self.exp.queue.len() { 0 => String::new(), n => format!(" (+{n} queued)") };
                if ui.button(format!("Exporting {:.2}%{queued}", progress.fraction * 100.0)).clicked() { self.exp.open = true; }
            }
            #[cfg(windows)]
            self.updates.button(ui);
            if let Some(v) = &self.video { ui.label(v.file.file_name().unwrap_or_default().to_string_lossy()); }
        });
    }

    fn export_panel(&mut self, ui: &mut egui::Ui) {
        let (running, before) = (self.exporting(), self.export.clone());
        let (mut start, mut cancel) = (false, false);
        ui.horizontal(|ui| {
            ui.heading("Export");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("✕").on_hover_text("Hide the export panel").clicked() { self.exp.open = false; }
            });
        });
        ui.separator();
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.scope(|ui| {
                egui::Grid::new("export_opts").num_columns(2).show(ui, |ui| {
                    ui.label("Output");
                    ui.horizontal(|ui| {
                        if ui.add(egui::TextEdit::singleline(&mut self.exp.output).desired_width(180.0)).changed() { self.exp.ask_overwrite = false; }
                        if ui.button("Browse…").clicked() {
                            let cur = PathBuf::from(self.exp.output.trim());
                            let mut dlg = rfd::FileDialog::new().add_filter("Video", &["mkv", "mp4"]);
                            if let Some(dir) = cur.parent().filter(|d| d.is_dir()) { dlg = dlg.set_directory(dir); }
                            if let Some(name) = cur.file_name() { dlg = dlg.set_file_name(name.to_string_lossy()); }
                            if let Some(f) = dlg.save_file() { (self.exp.output, self.exp.ask_overwrite) = (f.display().to_string(), false); }
                        }
                    });
                    ui.end_row();
                    let e = &mut self.export;
                    ui.label("Resolution");
                    egui::ComboBox::from_id_salt("res").selected_text(format!("{}×{}", e.out_w, e.out_h)).show_ui(ui, |ui| {
                        for (w, h) in RESOLUTIONS {
                            if ui.selectable_label((e.out_w, e.out_h) == (w, h), format!("{w}×{h}")).clicked() { (e.out_w, e.out_h) = (w, h); }
                        }
                    });
                    ui.end_row();
                    ui.label("Codec");
                    egui::ComboBox::from_id_salt("codec").selected_text(codec_name(e.codec)).show_ui(ui, |ui| {
                        for c in [Codec::X265, Codec::X264] { ui.selectable_value(&mut e.codec, c, codec_name(c)); }
                    });
                    ui.end_row();
                    ui.label("Encoder");
                    ui.checkbox(&mut e.amd_hardware, "AMD GPU (AMF)");
                    ui.end_row();
                    if !e.amd_hardware {
                        ui.label("Preset");
                        egui::ComboBox::from_id_salt("preset").selected_text(e.preset.as_str()).show_ui(ui, |ui| {
                            for p in PRESETS { ui.selectable_value(&mut e.preset, p.to_string(), p); }
                        });
                        ui.end_row();
                    }
                    ui.label(if e.amd_hardware { "QP" } else { "CRF" });
                    ui.add(egui::Slider::new(&mut e.crf, 0..=51)).on_hover_text("Lower values favor quality.");
                    ui.end_row();
                    ui.label("Projection");
                    let interpolations = [
                        (crate::gpu_export::GPU_BILINEAR, "Bilinear (GPU)"),
                        ("linear", "Bilinear (fast CPU)"), ("cubic", "Bicubic"), ("lanczos", "Lanczos"),
                    ];
                    let label = interpolations.iter().find(|(key, _)| *key == e.interp).map_or(e.interp.as_str(), |(_, label)| *label);
                    egui::ComboBox::from_id_salt("interp").selected_text(label).show_ui(ui, |ui| {
                        for (key, label) in interpolations { ui.selectable_value(&mut e.interp, key.to_owned(), label); }
                    }).response.on_hover_text("GPU projection supports 8-bit SDR 4:2:0 footage and renders at a constant frame rate.");
                    ui.end_row();
                    ui.label("Audio");
                    ui.checkbox(&mut e.audio_copy, "Copy audio");
                    ui.end_row();
                });
                if self.exp.ask_overwrite {
                    ui.horizontal(|ui| {
                        ui.label("The output file exists. Overwrite?");
                        if ui.button("Yes").clicked() { (start, self.exp.ask_overwrite) = (true, false); }
                        if ui.button("No").clicked() { self.exp.ask_overwrite = false; }
                    });
                } else if ui.add_enabled(self.video.is_some(), egui::Button::new(if running { "Add to queue" } else { "Start" })).clicked() {
                    let output = Path::new(self.exp.output.trim());
                    if self.output_taken(output) { self.status = "That output file is already being exported or queued.".into(); }
                    else if output.exists() { self.exp.ask_overwrite = true; } else { start = true; }
                }
            });
            ui.separator();
            match &self.exp.status {
                Some(ExportStatus::Running(progress)) => {
                    let f = progress.fraction;
                    ui.add(egui::ProgressBar::new(f).text(format!("{:.2}%", f * 100.0)));
                    ui.horizontal(|ui| {
                        if self.exp.job.as_ref().is_some_and(ActiveExport::cancelling) {
                            ui.label("Cancelling export…");
                        } else {
                            cancel = ui.button("Cancel").clicked();
                            ui.monospace(export_timing(*progress, self.exp.elapsed));
                        }
                    });
                }
                Some(ExportStatus::Done) => {
                    ui.label(format!("Done: {}", self.exp.target.display()));
                    if ui.button("Open folder").clicked() {
                        use std::os::windows::process::CommandExt;
                        // raw: explorer misparses the arg when Rust quotes it whole ("/select,C:\a b.mkv").
                        let arg = format!("/select,\"{}\"", self.exp.target.display());
                        if let Err(e) = std::process::Command::new("explorer").raw_arg(arg).spawn() { self.status = format!("Can't open folder: {e}"); }
                    }
                }
                Some(ExportStatus::Failed(msg)) => {
                    ui.colored_label(egui::Color32::LIGHT_RED, "Export failed");
                    egui::ScrollArea::vertical().max_height(180.0).show(ui, |ui| ui.monospace(msg));
                    if ui.button("Copy").clicked() { ui.ctx().copy_text(msg.clone()); }
                }
                Some(ExportStatus::Cancelled) => { ui.label("Cancelled"); }
                None => {}
            }
            let name = |p: &Path| p.file_name().unwrap_or_default().to_string_lossy().into_owned();
            if !self.exp.queue.is_empty() {
                ui.separator();
                ui.label(format!("Queued ({})", self.exp.queue.len()));
                let mut remove = None;
                for (i, q) in self.exp.queue.iter().enumerate() {
                    ui.horizontal(|ui| {
                        if ui.small_button("✕").on_hover_text("Remove from the queue").clicked() { remove = Some(i); }
                        ui.label(format!("{}. {}", i + 1, name(&q.output))).on_hover_text(q.output.display().to_string());
                    });
                }
                if let Some(i) = remove { self.exp.queue.remove(i); }
            }
            if self.exp.finished.len() > 1 || (self.exp.finished.len() == 1 && running) {
                ui.separator();
                ui.label("Finished");
                for (path, st) in self.exp.finished.iter().rev() {
                    let (mark, detail) = match st {
                        ExportStatus::Done => ("✔", path.display().to_string()),
                        ExportStatus::Failed(msg) => ("✖", msg.clone()),
                        _ => ("–", "Cancelled".into()),
                    };
                    ui.label(format!("{mark} {}", name(path))).on_hover_text(detail);
                }
            }
        });
        if self.export != before { self.dirty = true; }
        if cancel { self.cancel_export(); }
        if start { self.start_export(); }
    }

    /// Asks before quitting with unsaved changes or a running export.
    fn quit_dialog(&mut self, ctx: &egui::Context) {
        if self.quit_after_export {
            if self.exporting() {
                if ctx.input(|i| i.viewport().close_requested()) {
                    ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                }
                return;
            }
            self.quit_after_export = false;
            self.quit_ask = quit_prompt(self.dirty, false);
            if self.quit_ask.is_none() {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                return;
            }
        }
        if ctx.input(|i| i.viewport().close_requested()) {
            self.flush_recording(); // a REC pass counts as unsaved work
            if let Some(m) = quit_prompt(self.dirty, self.exporting()) {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.quit_ask = Some(m);
            }
        }
        let Some(m) = self.quit_ask else { return };
        let (mut yes, mut no) = (false, false);
        egui::Modal::new(egui::Id::unique("quit")).show(ctx, |ui| {
            ui.label(m);
            ui.horizontal(|ui| { yes = ui.button("Yes").clicked(); no = ui.button("No").clicked(); });
        });
        if no { self.quit_ask = None; }
        if yes {
            self.quit_ask = None;
            if m == EXPORTING {
                self.exp.queue.clear();
                self.cancel_export();
                self.quit_after_export = true;
            } else {
                self.dirty = false;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
    }

    fn status_row(&self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.monospace(format!("{} / {}", hms(self.clock.t), hms(self.clock.duration)));
            ui.monospace(format!("{}x", self.clock.speed));
            if self.recorder.is_some() { ui.colored_label(egui::Color32::RED, "● REC"); }
            let c = self.cam;
            ui.monospace(format!("yaw {:7.2}  pitch {:6.2}  roll {:7.2}  fov {:6.2}", c.yaw, c.pitch, c.roll, c.fov));
            if !self.status.is_empty() { ui.colored_label(egui::Color32::LIGHT_RED, &self.status); }
        });
        ui.weak("Space play · J/L speed · K keyframe · Del delete key · Ctrl+Z/Y undo/redo · Ctrl+S save · R rec · ←/→ frame · Shift+←/→ 1 s · drag look · Ctrl+drag roll · wheel FOV");
    }

    fn preview(&mut self, ui: &mut egui::Ui) {
        let avail = ui.available_rect_before_wrap();
        let aspect = self.export.out_w as f32 / self.export.out_h.max(1) as f32;
        let size = if avail.width() > avail.height() * aspect { egui::vec2(avail.height() * aspect, avail.height()) }
                   else { egui::vec2(avail.width(), avail.width() / aspect) };
        let rect = egui::Rect::from_center_size(avail.center(), size);
        let resp = ui.allocate_rect(rect, egui::Sense::drag());
        ui.painter().rect_filled(rect, 0.0, egui::Color32::BLACK);
        if self.video.is_none() {
            ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, "Open a video to start", egui::FontId::proportional(20.0), egui::Color32::GRAY);
            return;
        }
        self.dragging = resp.dragged();
        if self.dragging {
            let d = resp.drag_delta();
            self.cam = steer(self.cam, d.x, d.y, ui.input(|i| i.modifiers.ctrl), rect.width(), rect.height());
            self.user_cam = true;
        }
        let scroll = if resp.hovered() { ui.input(|i| i.smooth_scroll_delta.y) } else { 0.0 };
        if scroll != 0.0 {
            self.cam = Camera { fov: self.cam.fov - scroll * 0.05, ..self.cam }.clamped();
            self.user_cam = true;
        }
        self.renderer.paint(ui, rect, self.cam, self.layout, self.stereo);
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let was_playing = self.clock.playing;
        self.clock.tick(ctx.input(|i| i.unstable_dt).min(0.1) as f64);
        if was_playing && !self.clock.playing { self.flush_recording(); }
        if self.quit_ask.is_none() { self.keys(&ctx); }
        self.pump_frames();
        self.poll_export();
        // Playback is a sample-driven change: back to the path unless REC or a drag holds the camera.
        if self.clock.playing && self.recorder.is_none() && !self.dragging { self.user_cam = false; }
        if !self.user_cam { self.cam = self.path.sample(self.clock.t).clamped(); }

        egui::Panel::top("top").show(ui, |ui| self.top_bar(ui));
        egui::Panel::bottom("timeline").exact_size(140.0).show(ui, |ui| {
            let t0 = self.clock.t;
            let r = self.timeline.show(ui, &mut self.path, &mut self.clock, &mut self.selected);
            if r.seeked { self.seek(self.clock.t); }
            // A live scrub between decoder restarts: not a jump for pump_frames.
            else if self.clock.t != t0 { self.last_t = self.clock.t; }
            if r.path_changed { self.path_edited(); }
        });
        egui::Panel::bottom("status").show(ui, |ui| self.status_row(ui));
        if self.exp.open { egui::Panel::right("export").resizable(true).default_size(340.0).show(ui, |ui| self.export_panel(ui)); }
        egui::CentralPanel::default_margins().show(ui, |ui| self.preview(ui));
        #[cfg(windows)]
        {
            let can_install = !self.dirty && self.recorder.is_none() && !self.exporting() && self.quit_ask.is_none();
            self.updates.show(&ctx, can_install);
        }
        self.quit_dialog(&ctx);

        let name = self.project_file.as_deref().or(self.video.as_ref().map(|v| v.file.as_path()));
        let title = window_title(name, self.dirty);
        if title != self.title { ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone())); self.title = title; }
        if self.exporting() { ctx.request_repaint_after(Duration::from_millis(250)); }

        if let (Some(r), true) = (self.recorder.as_mut(), self.clock.playing) { r.push(self.clock.t, self.cam.clamped()); }
        if self.clock.playing || self.decoding.as_ref().is_some_and(|d| d.last_pts.is_none()) { ctx.request_repaint(); }
    }
}

fn layout_name(l: InputLayout) -> &'static str {
    match l { InputLayout::HalfEquirect180 => "180° equirect", InputLayout::Equirect360 => "360° equirect", InputLayout::Fisheye180 => "180° fisheye" }
}

fn stereo_name(s: Stereo) -> &'static str {
    match s { Stereo::SideBySide => "Side by side", Stereo::TopBottom => "Top/bottom", Stereo::Mono => "Mono" }
}

fn codec_name(c: Codec) -> &'static str {
    match c { Codec::X265 => "x265", Codec::X264 => "x264" }
}

/// The app name and file name, with ` *` when there are unsaved changes.
fn window_title(file: Option<&Path>, dirty: bool) -> String {
    let Some(f) = file else { return crate::APP_NAME.into() };
    format!("{} — {}{}", crate::APP_NAME, f.file_name().unwrap_or_default().to_string_lossy(), if dirty { " *" } else { "" })
}

/// The confirmation to ask before quitting, if any. The export is asked about first.
fn quit_prompt(dirty: bool, exporting: bool) -> Option<&'static str> {
    if exporting { Some(EXPORTING) } else if dirty { Some(UNSAVED) } else { None }
}

/// `hh:mm:ss.mmm`
fn hms(t: f64) -> String {
    let ms = (t.max(0.0) * 1000.0).round() as u64;
    format!("{:02}:{:02}:{:02}.{:03}", ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000)
}

/// Drag on the preview by (dx, dy) points over a `width` x `height` preview. The image follows the
/// cursor: in v360 math +yaw moves content left and +pitch moves it down (see tests), hence the signs.
/// Exact at the view center for the rectilinear projection, where fov is the diagonal FOV.
pub fn steer(cam: Camera, dx: f32, dy: f32, roll: bool, width: f32, height: f32) -> Camera {
    let (w, h) = (width.max(1.0), height.max(1.0));
    let k = 2.0 * (cam.fov.min(359.0).to_radians() / 2.0).tan() / w.hypot(h);
    let c = if roll { Camera { roll: cam.roll + dx * 0.25, ..cam } }
            else { Camera { yaw: cam.yaw - (dx * k).atan().to_degrees(), pitch: cam.pitch + (dy * k).atan().to_degrees(), ..cam } };
    c.clamped()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::projection::source_uv;
    use crate::sendcmd::{InputLayout, Stereo};

    /// Screen x (of 1600) where the source point `u` is seen, by scanning the center row.
    fn screen_x_of(u: f32, cam: Camera) -> f32 {
        (0..1600).map(|x| x as f32 + 0.5)
            .min_by(|a, b| {
                let d = |x: f32| (source_uv(x, 450.0, 1600.0, 900.0, cam, InputLayout::Equirect360, Stereo::Mono).unwrap().0 - u).abs();
                d(*a).total_cmp(&d(*b))
            }).unwrap()
    }
    fn screen_y_of(v: f32, cam: Camera) -> f32 {
        (0..900).map(|y| y as f32 + 0.5)
            .min_by(|a, b| {
                let d = |y: f32| (source_uv(800.0, y, 1600.0, 900.0, cam, InputLayout::Equirect360, Stereo::Mono).unwrap().1 - v).abs();
                d(*a).total_cmp(&d(*b))
            }).unwrap()
    }

    #[test] fn positive_yaw_moves_content_left_and_positive_pitch_moves_it_down() {
        let cam = Camera::default();
        let (u0, v0) = source_uv(800.0, 450.0, 1600.0, 900.0, cam, InputLayout::Equirect360, Stereo::Mono).unwrap();
        assert!(screen_x_of(u0, Camera { yaw: 10.0, ..cam }) < 700.0);
        assert!(screen_y_of(v0, Camera { pitch: 10.0, ..cam }) > 500.0);
    }

    #[test] fn drag_follows_cursor() {
        // Drags of 100 px right or 80 px down: the point under the cursor goes with it, at any FOV.
        for fov in [100.0, 150.0] {
            let cam = Camera { fov, ..Default::default() };
            let (u0, v0) = source_uv(800.0, 450.0, 1600.0, 900.0, cam, InputLayout::Equirect360, Stereo::Mono).unwrap();
            let c = steer(cam, 100.0, 0.0, false, 1600.0, 900.0);
            let (x, y) = (screen_x_of(u0, c), screen_y_of(v0, c));
            assert!((x - 900.0).abs() <= 3.0 && (y - 450.0).abs() <= 3.0, "fov {fov}: ({x}, {y})");
            let c = steer(cam, 0.0, 80.0, false, 1600.0, 900.0);
            let (x, y) = (screen_x_of(u0, c), screen_y_of(v0, c));
            assert!((x - 800.0).abs() <= 3.0 && (y - 530.0).abs() <= 3.0, "fov {fov}: ({x}, {y})");
        }
        let r = steer(Camera::default(), 100.0, 0.0, true, 1600.0, 900.0);
        assert_eq!((r.yaw, r.pitch, r.roll), (0.0, 0.0, 25.0));
    }

    #[test] fn title() {
        assert_eq!(window_title(None, false), "FrameSteer VR");
        assert_eq!(window_title(Some(Path::new(r"C:\v\a b.mp4")), false), "FrameSteer VR — a b.mp4");
        assert_eq!(window_title(Some(Path::new(r"C:\v\a.vr2n.json")), true), "FrameSteer VR — a.vr2n.json *");
    }
    #[test] fn quit() {
        assert_eq!(quit_prompt(false, false), None);
        assert_eq!(quit_prompt(true, false), Some(UNSAVED));
        assert_eq!(quit_prompt(false, true), Some(EXPORTING));
        assert_eq!(quit_prompt(true, true), Some(EXPORTING)); // the export first; then unsaved changes
    }
}
