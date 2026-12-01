//! The timeline: ruler, playhead, keyframe diamonds and a yaw/pitch curve strip, plus undo.
use crate::clock::Clock;
use crate::path::{Ease, Keyframe, Path};
use eframe::egui::{self, pos2, Align2, Color32, CursorIcon, DragValue, FontId, PointerButton, Popup, PopupCloseBehavior, Pos2, Rect, Sense, Stroke};
use std::time::{Duration, Instant};

/// Narrowest visible window, in seconds.
const MIN_SPAN: f64 = 0.5;
/// While scrubbing, the decoder (an ffmpeg respawn) restarts at most this often.
const RESTART_EVERY: Duration = Duration::from_millis(150);
const UNDO_STEPS: usize = 100;
const MIN_LABEL_PX: f64 = 80.0;
const RULER_H: f32 = 18.0;
const KEYS_H: f32 = 22.0;
const KEY_R: f32 = 6.0;
const YAW: Color32 = Color32::from_rgb(90, 200, 120);
const PITCH: Color32 = Color32::from_rgb(100, 160, 255);
const PLAYHEAD: Color32 = Color32::from_rgb(255, 200, 40);

/// Closest a key may come to another: safely above `Path::insert`'s 1 ms merge threshold, despite f64 rounding.
const KEY_GAP: f64 = 0.0011;

/// `Key::last` is the t the drag last wrote, to notice the path changing under it.
enum Drag { None, Seek, Key { i: usize, t0: f64, last: f64 }, Pan }

/// The visible window `start..end` (seconds) plus interaction state.
pub struct TimelineView {
    pub start: f64,
    pub end: f64,
    drag: Drag,
    /// When the timeline last asked for a seek (decoder restart).
    last_seek: Option<Instant>,
    /// The keyframe open in the editor popup.
    edit: Option<usize>,
}

pub struct TimelineResponse { pub seeked: bool, pub path_changed: bool }

impl TimelineView {
    pub fn new(duration: f64) -> Self {
        TimelineView { start: 0.0, end: duration.max(0.0), drag: Drag::None, last_seek: None, edit: None }
    }

    pub fn t_to_x(&self, t: f64, rect: Rect) -> f32 {
        rect.left() + ((t - self.start) / (self.end - self.start) * rect.width() as f64) as f32
    }

    pub fn x_to_t(&self, x: f32, rect: Rect) -> f64 {
        self.start + (x - rect.left()) as f64 / rect.width() as f64 * (self.end - self.start)
    }

    /// Zooms in by `factor` (> 1) or out (< 1), keeping `anchor` at the same x.
    pub fn zoom(&mut self, factor: f64, anchor: f64, duration: f64) {
        let d = duration.max(0.0);
        let old = self.end - self.start;
        let span = (old / factor).clamp(MIN_SPAN.min(d), d);
        self.start = anchor - (anchor - self.start) * span / old;
        self.end = self.start + span;
        self.clamp(d);
    }

    pub fn pan(&mut self, dt: f64, duration: f64) {
        self.start += dt;
        self.end += dt;
        self.clamp(duration);
    }

    /// Keeps the window inside `0..duration` and at least `MIN_SPAN` wide (when the video allows).
    fn clamp(&mut self, duration: f64) {
        let d = duration.max(0.0);
        let span = (self.end - self.start).clamp(MIN_SPAN.min(d), d);
        self.start = self.start.clamp(0.0, d - span);
        self.end = self.start + span;
    }

    /// Nearest keyframe diamond within reach of `p`.
    fn key_at(&self, keys: &[Keyframe], p: Pos2, rect: Rect, key_y: f32) -> Option<usize> {
        if (p.y - key_y).abs() > KEYS_H / 2.0 + 2.0 { return None; }
        keys.iter().enumerate()
            .map(|(i, k)| (i, (self.t_to_x(k.t, rect) - p.x).abs()))
            .filter(|&(_, d)| d <= KEY_R + 2.0)
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(i, _)| i)
    }

    pub fn show(&mut self, ui: &mut egui::Ui, path: &mut Path, clock: &mut Clock, selected: &mut Option<usize>) -> TimelineResponse {
        let mut out = TimelineResponse { seeked: false, path_changed: false };
        let (rect, resp) = ui.allocate_exact_size(ui.available_size(), Sense::click_and_drag());
        let painter = ui.painter_at(rect);
        let vis = ui.visuals().clone();
        painter.rect_filled(rect, 2.0, vis.extreme_bg_color);
        if clock.duration <= 0.0 {
            painter.text(rect.center(), Align2::CENTER_CENTER, "No video", FontId::proportional(14.0), vis.weak_text_color());
            return out;
        }
        let dur = clock.duration;
        self.clamp(dur);
        // Keep the playhead in view while playing.
        if clock.playing && matches!(self.drag, Drag::None) && !(self.start..=self.end).contains(&clock.t) {
            self.pan(clock.t - self.start - 0.1 * (self.end - self.start), dur);
        }
        let px_per_s = |v: &Self| rect.width() as f64 / (v.end - v.start);

        // Ctrl+wheel zooms around the cursor, plain wheel pans.
        if let Some(hover) = resp.hover_pos() {
            let (zoom, scroll) = ui.input(|i| (i.zoom_delta(), i.smooth_scroll_delta));
            if zoom != 1.0 { self.zoom(zoom as f64, self.x_to_t(hover.x, rect), dur); }
            let s = scroll.x + scroll.y;
            if s != 0.0 { self.pan(-s as f64 / px_per_s(self), dur); }
        }

        let ruler = Rect::from_min_max(rect.min, pos2(rect.right(), rect.top() + RULER_H));
        let key_y = ruler.bottom() + KEYS_H / 2.0;
        let curves = Rect::from_min_max(pos2(rect.left(), ruler.bottom() + KEYS_H), rect.max);

        // Interaction.
        let pointer = resp.interact_pointer_pos();
        if resp.drag_started_by(PointerButton::Middle) {
            self.drag = Drag::Pan;
        } else if resp.drag_started_by(PointerButton::Primary) {
            let origin = ui.input(|i| i.pointer.press_origin()).unwrap_or(rect.min);
            self.drag = match self.key_at(&path.keys, origin, rect, key_y) {
                Some(i) => { *selected = Some(i); Drag::Key { i, t0: path.keys[i].t, last: path.keys[i].t } }
                // Scrubbing pauses, so REC never samples a jumping clock.
                None => { clock.playing = false; Drag::Seek }
            };
        }
        if let (Some(p), true) = (pointer, resp.dragged()) {
            match self.drag {
                Drag::Pan => self.pan(-resp.drag_delta().x as f64 / px_per_s(self), dur),
                Drag::Seek => {
                    clock.seek(self.x_to_t(p.x, rect));
                    if resp.drag_started() || self.last_seek.is_none_or(|s| s.elapsed() >= RESTART_EVERY) { out.seeked = true; }
                }
                // The path changed under the drag (undo, a recording flush): `i` may be another key now.
                Drag::Key { i, last, .. } if path.keys.get(i).is_none_or(|k| k.t != last) => self.drag = Drag::None,
                Drag::Key { i, t0, .. } => {
                    // Clamped between its neighbours, so the keys stay sorted and `i` stays valid.
                    let lo = if i > 0 { path.keys[i - 1].t + KEY_GAP } else { 0.0 };
                    let hi = path.keys.get(i + 1).map_or(dur, |k| k.t - KEY_GAP);
                    if lo <= hi {
                        let t = self.x_to_t(p.x, rect).clamp(lo, hi);
                        path.keys[i].t = t;
                        self.drag = Drag::Key { i, t0, last: t };
                    }
                }
                _ => {}
            }
        }
        if resp.drag_stopped() {
            match std::mem::replace(&mut self.drag, Drag::None) {
                Drag::Seek => out.seeked = true,
                Drag::Key { i, t0, last } => out.path_changed = last != t0 && path.keys.get(i).is_some_and(|k| k.t == last),
                _ => {}
            }
        }
        if let (Some(p), true) = (pointer, resp.clicked()) {
            match self.key_at(&path.keys, p, rect, key_y) {
                Some(i) => { *selected = Some(i); clock.seek(path.keys[i].t); }
                None => { *selected = None; clock.seek(self.x_to_t(p.x, rect)); }
            }
            out.seeked = true;
        }
        let popup_id = resp.id.with("key_edit");
        if let (Some(p), true) = (pointer, resp.double_clicked()) {
            if let Some(i) = self.key_at(&path.keys, p, rect, key_y) {
                self.edit = Some(i);
                Popup::open_id(ui.ctx(), popup_id);
            }
        }
        if resp.hover_pos().is_some_and(|p| self.key_at(&path.keys, p, rect, key_y).is_some()) {
            ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
        }

        // Ruler: 1-2-5 steps, at least MIN_LABEL_PX apart.
        let step = tick_step(px_per_s(self));
        let decimals = if step >= 1.0 { 0 } else if step >= 0.1 { 1 } else if step >= 0.01 { 2 } else { 3 };
        let grid = Stroke::new(1.0, vis.widgets.noninteractive.bg_stroke.color);
        for n in (self.start / step).ceil() as i64.. {
            let t = n as f64 * step;
            if t > self.end { break; }
            let x = self.t_to_x(t, rect);
            painter.line_segment([pos2(x, ruler.top()), pos2(x, rect.bottom())], grid);
            painter.text(pos2(x + 3.0, ruler.top() + 1.0), Align2::LEFT_TOP, time_label(t, decimals), FontId::proportional(11.0), vis.weak_text_color());
        }
        painter.line_segment([ruler.left_bottom(), ruler.right_bottom()], grid);

        // Curve strip: yaw scaled to ±180°, pitch to ±90°.
        let (mid, half) = (curves.center().y, curves.height() / 2.0 - 3.0);
        painter.line_segment([pos2(curves.left(), mid), pos2(curves.right(), mid)], grid);
        if !path.keys.is_empty() {
            let mut prev: Option<(Pos2, Pos2, f32)> = None;
            let mut x = curves.left();
            while x <= curves.right() {
                let c = path.sample(self.x_to_t(x, rect));
                let (py, pp) = (pos2(x, mid - c.yaw / 180.0 * half), pos2(x, mid - c.pitch / 90.0 * half));
                if let Some((a, b, yaw0)) = prev {
                    // No line across the ±180° yaw wrap.
                    if (c.yaw - yaw0).abs() < 180.0 { painter.line_segment([a, py], Stroke::new(1.5, YAW)); }
                    painter.line_segment([b, pp], Stroke::new(1.5, PITCH));
                }
                prev = Some((py, pp, c.yaw));
                x += 2.0;
            }
        }
        let legend = painter.text(curves.left_top() + egui::vec2(4.0, 2.0), Align2::LEFT_TOP, "yaw ±180°", FontId::proportional(11.0), YAW);
        painter.text(legend.right_top() + egui::vec2(8.0, 0.0), Align2::LEFT_TOP, "pitch ±90°", FontId::proportional(11.0), PITCH);

        // Keyframes: filled = Smooth, hollow = Linear.
        for (i, k) in path.keys.iter().enumerate() {
            let x = self.t_to_x(k.t, rect);
            if x < rect.left() - KEY_R || x > rect.right() + KEY_R { continue; }
            let color = if *selected == Some(i) { vis.selection.bg_fill } else { vis.text_color() };
            let pts = vec![pos2(x, key_y - KEY_R), pos2(x + KEY_R, key_y), pos2(x, key_y + KEY_R), pos2(x - KEY_R, key_y)];
            let fill = if k.ease == Ease::Smooth { color } else { Color32::TRANSPARENT };
            painter.add(egui::Shape::convex_polygon(pts, fill, Stroke::new(1.5, color)));
        }

        let x = self.t_to_x(clock.t, rect);
        painter.line_segment([pos2(x, rect.top()), pos2(x, rect.bottom())], Stroke::new(2.0, PLAYHEAD));

        if let Some(i) = self.edit.filter(|&i| i < path.keys.len()) {
            let anchor = pos2(self.t_to_x(path.keys[i].t, rect), key_y + KEY_R);
            let mut k = path.keys[i].clone();
            let mut commit = false;
            Popup::new(popup_id, ui.ctx().clone(), anchor, ui.layer_id())
                .open_memory(None)
                .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
                .show(|ui| {
                    egui::Grid::new("key_edit_grid").num_columns(2).show(ui, |ui| {
                        commit |= edit_row(ui, "t", DragValue::new(&mut k.t).speed(0.01).range(0.0..=dur).max_decimals(3).suffix(" s"));
                        commit |= edit_row(ui, "yaw", DragValue::new(&mut k.cam.yaw).speed(0.5).max_decimals(2).suffix("°"));
                        commit |= edit_row(ui, "pitch", DragValue::new(&mut k.cam.pitch).speed(0.5).range(-90.0..=90.0).max_decimals(2).suffix("°"));
                        commit |= edit_row(ui, "roll", DragValue::new(&mut k.cam.roll).speed(0.5).max_decimals(2).suffix("°"));
                        commit |= edit_row(ui, "fov", DragValue::new(&mut k.cam.fov).speed(0.5).range(90.0..=150.0).max_decimals(2).suffix("°"));
                        ui.label("ease");
                        ui.horizontal(|ui| {
                            commit |= ui.selectable_value(&mut k.ease, Ease::Smooth, "Smooth").changed();
                            commit |= ui.selectable_value(&mut k.ease, Ease::Linear, "Linear").changed();
                        });
                        ui.end_row();
                    });
                });
            k.cam = k.cam.clamped();
            if k != path.keys[i] {
                let j = apply_edit(path, i, k);
                (*selected, self.edit) = (Some(j), Some(j));
            }
            out.path_changed |= commit;
            if !Popup::is_id_open(ui.ctx(), popup_id) { self.edit = None; }
        } else {
            self.edit = None;
        }

        if out.seeked { self.last_seek = Some(Instant::now()); }
        out
    }
}

/// Applies the editor's `k` to key `i` and returns its new index. Only a real t change re-sorts
/// (remove + insert); a t within `KEY_GAP` of another key is refused, as `Path::insert` would replace that key.
fn apply_edit(path: &mut Path, i: usize, mut k: Keyframe) -> usize {
    let old_t = path.keys[i].t;
    if k.t != old_t && path.keys.iter().enumerate().any(|(j, o)| j != i && (o.t - k.t).abs() < KEY_GAP) { k.t = old_t; }
    if k.t == old_t {
        path.keys[i] = k;
        return i;
    }
    path.remove_at(i);
    path.insert(k.clone());
    path.keys.iter().position(|o| *o == k).unwrap_or(i)
}

/// One `DragValue` row of the key editor; true when an edit is complete (typed in, or a drag released).
fn edit_row(ui: &mut egui::Ui, name: &str, dv: DragValue) -> bool {
    ui.label(name);
    let r = ui.add(dv.update_while_editing(false));
    ui.end_row();
    r.drag_stopped() || (r.changed() && !r.dragged())
}

/// Smallest 1-2-5 step (seconds) whose ticks are at least `MIN_LABEL_PX` apart.
fn tick_step(px_per_s: f64) -> f64 {
    (-3..7).flat_map(|e| [1.0, 2.0, 5.0].map(|m| m * 10f64.powi(e)))
        .find(|s| s * px_per_s >= MIN_LABEL_PX)
        .unwrap_or(1e7)
}

/// `m:ss` with `decimals` fractional digits.
fn time_label(t: f64, decimals: usize) -> String {
    let scale = 10u64.pow(decimals as u32);
    let n = (t.max(0.0) * scale as f64).round() as u64;
    let (m, s) = (n / (60 * scale), (n % (60 * scale)) as f64 / scale as f64);
    let width = if decimals > 0 { decimals + 3 } else { 2 };
    format!("{m}:{s:0width$.decimals$}")
}

/// Snapshots of the path; `pos` is the current one.
pub struct UndoStack { states: Vec<Path>, pos: usize }

impl UndoStack {
    pub fn new(p: &Path) -> Self { UndoStack { states: vec![p.clone()], pos: 0 } }

    /// Records `p` as the current state and drops the redo branch. An unchanged path is not a new step.
    pub fn push(&mut self, p: &Path) {
        if self.states[self.pos].keys == p.keys { return; }
        self.states.truncate(self.pos + 1);
        self.states.push(p.clone());
        if self.states.len() > UNDO_STEPS + 1 { self.states.remove(0); }
        self.pos = self.states.len() - 1;
    }

    pub fn undo(&mut self) -> Option<Path> {
        self.pos = self.pos.checked_sub(1)?;
        Some(self.states[self.pos].clone())
    }

    pub fn redo(&mut self) -> Option<Path> {
        if self.pos + 1 >= self.states.len() { return None; }
        self.pos += 1;
        Some(self.states[self.pos].clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::camera::Camera;

    fn rect() -> Rect { Rect::from_min_max(pos2(37.0, 0.0), pos2(1237.0, 140.0)) }
    fn path(n: usize) -> Path {
        Path { keys: (0..n).map(|i| Keyframe { t: i as f64, cam: Camera::default(), ease: Ease::Linear }).collect() }
    }

    #[test] fn x_t_round_trip() {
        let v = TimelineView { start: 12.5, end: 47.25, ..TimelineView::new(0.0) };
        for t in [12.5, 13.0, 30.123, 47.25, 0.0, 100.0] {
            assert!((v.x_to_t(v.t_to_x(t, rect()), rect()) - t).abs() < 1e-3, "{t}");
        }
        assert_eq!(v.t_to_x(12.5, rect()), 37.0);
        assert_eq!(v.t_to_x(47.25, rect()), 1237.0);
    }

    #[test] fn zoom_keeps_time_under_cursor() {
        let mut v = TimelineView::new(600.0);
        for (factor, x) in [(2.0, 300.3), (1.7, 301.0), (0.6, 299.5), (4.0, 300.0)] {
            let anchor = v.x_to_t(x, rect());
            v.zoom(factor, anchor, 600.0);
            assert!((v.x_to_t(x, rect()) - anchor).abs() < 1e-6, "{factor} {anchor}: {}..{}", v.start, v.end);
        }
        assert!(v.end - v.start < 600.0 / 4.0);
    }

    #[test] fn window_stays_inside_video() {
        let mut v = TimelineView::new(60.0);
        v.zoom(10.0, 1.0, 60.0);
        v.pan(-100.0, 60.0);
        assert_eq!(v.start, 0.0);
        v.pan(1000.0, 60.0);
        assert_eq!(v.end, 60.0);
        v.zoom(0.01, 30.0, 60.0);
        assert_eq!((v.start, v.end), (0.0, 60.0));
        v.zoom(1e9, 59.9, 60.0);
        assert!(v.start >= 0.0 && v.end <= 60.0 && v.end > v.start);
    }

    #[test] fn ruler_labels_keep_80_px_apart() {
        assert_eq!(tick_step(100.0), 1.0);
        assert_eq!(tick_step(79.0), 2.0);
        assert_eq!(tick_step(20.0), 5.0);
        assert_eq!(tick_step(1000.0), 0.1);
        assert_eq!(tick_step(0.5), 200.0);
        assert_eq!(time_label(75.0, 0), "1:15");
        assert_eq!(time_label(59.96, 1), "1:00.0");
        assert_eq!(time_label(3.25, 2), "0:03.25");
    }

    #[test] fn edit_next_to_a_close_neighbour_keeps_it() {
        let mut p = path(2); // keys at 0 and 1
        p.keys.push(Keyframe { t: 1.0 + 0.00099999, cam: Camera::default(), ease: Ease::Linear });
        let k = Keyframe { cam: Camera { yaw: 30.0, ..Camera::default() }, ..p.keys[2].clone() };
        assert_eq!(apply_edit(&mut p, 2, k), 2);
        assert_eq!(p.keys.len(), 3);
        assert_eq!((p.keys[1].t, p.keys[1].cam.yaw), (1.0, 0.0)); // the close neighbour survives
        assert_eq!((p.keys[2].t, p.keys[2].cam.yaw), (1.0 + 0.00099999, 30.0));
        // A key dragged hard against a neighbour (KEY_GAP away) is not merged by a later insert.
        let mut q = path(3);
        q.keys[2].t = 1.0 + KEY_GAP;
        q.insert(q.keys[2].clone());
        assert_eq!((q.keys.len(), q.keys[1].t), (3, 1.0));
    }

    #[test] fn edit_t_resorts_or_is_refused_near_another_key() {
        let mut p = path(3); // keys at 0, 1, 2
        let k = Keyframe { t: 1.5, ease: Ease::Smooth, ..p.keys[0].clone() };
        assert_eq!(apply_edit(&mut p, 0, k), 1);
        assert_eq!(p.keys.iter().map(|k| k.t).collect::<Vec<_>>(), vec![1.0, 1.5, 2.0]);
        assert_eq!(p.keys[1].ease, Ease::Smooth);
        let k = Keyframe { t: 2.0005, ease: Ease::Linear, ..p.keys[1].clone() };
        assert_eq!(apply_edit(&mut p, 1, k), 1);
        assert_eq!(p.keys.iter().map(|k| k.t).collect::<Vec<_>>(), vec![1.0, 1.5, 2.0]);
        assert_eq!(p.keys[1].ease, Ease::Linear); // the rest of the edit still applies
    }

    #[test] fn undo_restores_and_redo_reapplies() {
        let mut u = UndoStack::new(&path(1));
        u.push(&path(2));
        u.push(&path(2)); // no change: not a new step
        u.push(&path(3));
        assert_eq!(u.undo().unwrap().keys.len(), 2);
        assert_eq!(u.undo().unwrap().keys.len(), 1);
        assert!(u.undo().is_none());
        assert_eq!(u.redo().unwrap().keys.len(), 2);
        u.push(&path(5)); // a new edit drops the redo branch
        assert!(u.redo().is_none());
        assert_eq!(u.undo().unwrap().keys.len(), 2);
    }

    #[test] fn undo_is_capped_at_100() {
        let mut u = UndoStack::new(&path(0));
        for n in 1..=150 { u.push(&path(n)); }
        let mut last = None;
        for _ in 0..100 { last = Some(u.undo().expect("100 undo steps")); }
        assert_eq!(last.unwrap().keys.len(), 50);
        assert!(u.undo().is_none());
    }
}
