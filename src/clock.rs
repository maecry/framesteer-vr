/// Playback position. Pure logic; the App drives it with real frame time.
#[derive(Clone, Debug, PartialEq)]
pub struct Clock {
    pub t: f64,
    pub playing: bool,
    pub speed: f64,
    pub duration: f64,
    pub fps: f64,
}

impl Clock {
    /// Advances by `dt * speed` while playing; stops at the end.
    pub fn tick(&mut self, dt: f64) {
        if !self.playing { return; }
        self.seek(self.t + dt * self.speed);
        if self.t >= self.duration { self.playing = false; }
    }

    /// Moves `n` frames from the nearest frame boundary.
    pub fn step_frames(&mut self, n: i64) {
        self.seek(((self.t * self.fps).round() + n as f64) / self.fps);
    }

    pub fn seek(&mut self, t: f64) { self.t = t.clamp(0.0, self.duration.max(0.0)); }
}

/// While playing, keeps `t` from running ahead of the picture: held at `seek_t` until the first
/// frame, then at most 2 frames past the last shown pts. Not applied once the decoder has ended.
pub fn hold_for_decoder(t: f64, seek_t: f64, last_pts: Option<f64>, fps: f64, ended: bool) -> f64 {
    if ended { return t; }
    t.min(last_pts.map_or(seek_t, |p| p + 2.0 / fps))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn clock() -> Clock { Clock { t: 0.0, playing: true, speed: 1.0, duration: 10.0, fps: 59.94 } }

    #[test] fn tick_uses_speed() {
        let mut c = Clock { speed: 0.5, ..clock() };
        c.tick(1.0);
        assert!((c.t - 0.5).abs() < 1e-12);
    }
    #[test] fn tick_paused_does_nothing() {
        let mut c = Clock { playing: false, ..clock() };
        c.tick(1.0);
        assert_eq!(c.t, 0.0);
    }
    #[test] fn step_one_frame() {
        let mut c = clock();
        c.step_frames(1);
        assert!((c.t - 1.0 / 59.94).abs() < 1e-9, "{}", c.t);
        c.step_frames(-5);
        assert_eq!(c.t, 0.0);
    }
    #[test] fn seek_clamps() {
        let mut c = clock();
        c.seek(-5.0);
        assert_eq!(c.t, 0.0);
        c.seek(1e9);
        assert_eq!(c.t, 10.0);
    }
    #[test] fn tick_stops_at_end() {
        let mut c = Clock { t: 9.9, ..clock() };
        c.tick(1.0);
        assert_eq!((c.t, c.playing), (10.0, false));
    }
    #[test] fn lagging_decoder_holds_clock() {
        assert!((hold_for_decoder(5.0, 1.0, Some(3.0), 50.0, false) - 3.04).abs() < 1e-12);
        assert_eq!(hold_for_decoder(3.01, 1.0, Some(3.0), 50.0, false), 3.01);
    }
    #[test] fn no_frame_yet_holds_at_seek_time() {
        assert_eq!(hold_for_decoder(1.3, 1.0, None, 50.0, false), 1.0);
    }
    #[test] fn ended_decoder_does_not_hold() {
        assert_eq!(hold_for_decoder(9.9, 1.0, Some(3.0), 50.0, true), 9.9);
        assert_eq!(hold_for_decoder(1.3, 1.0, None, 50.0, true), 1.3);
    }
}
