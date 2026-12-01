use crate::camera::{wrap180, Camera};
use crate::path::{Ease, Keyframe, Path};

pub const DEFAULT_TOL: f32 = 1.5;

#[derive(Default)]
pub struct Recorder {
    samples: Vec<(f64, Camera)>,
}

impl Recorder {
    pub fn new() -> Self { Self::default() }
    pub fn push(&mut self, t: f64, cam: Camera) { self.samples.push((t, cam)); }
    pub fn is_empty(&self) -> bool { self.samples.is_empty() }
    pub fn finish(self, path: &mut Path, tol: f32) {
        let (Some(first), Some(last)) = (self.samples.first(), self.samples.last()) else { return };
        path.remove_range(first.0, last.0);
        for (t, cam) in simplify(&self.samples, tol) {
            path.insert(Keyframe { t, cam, ease: Ease::Linear });
        }
    }
}

/// Max channel error of `c` against the line a->b at time `t`.
fn err(a: &(f64, Camera), b: &(f64, Camera), t: f64, c: &Camera) -> f32 {
    let span = b.0 - a.0;
    let u = if span > 0.0 { ((t - a.0) / span) as f32 } else { 0.0 };
    let d = |x: f32, y: f32, z: f32| wrap180(z - (x + wrap180(y - x) * u)).abs();
    let (p, q) = (&a.1, &b.1);
    d(p.yaw, q.yaw, c.yaw)
        .max(d(p.roll, q.roll, c.roll))
        .max((c.pitch - (p.pitch + (q.pitch - p.pitch) * u)).abs())
        .max((c.fov - (p.fov + (q.fov - p.fov) * u)).abs())
}

/// Ramer-Douglas-Peucker over time, iterative (explicit stack).
pub fn simplify(samples: &[(f64, Camera)], tol: f32) -> Vec<(f64, Camera)> {
    let n = samples.len();
    if n < 3 {
        return samples.to_vec();
    }
    let mut keep = vec![false; n];
    keep[0] = true;
    keep[n - 1] = true;
    let mut stack = vec![(0, n - 1)];
    while let Some((lo, hi)) = stack.pop() {
        let mut worst = (0.0f32, 0);
        for i in lo + 1..hi {
            let e = err(&samples[lo], &samples[hi], samples[i].0, &samples[i].1);
            if e > worst.0 { worst = (e, i); }
        }
        if worst.0 > tol {
            keep[worst.1] = true;
            stack.push((lo, worst.1));
            stack.push((worst.1, hi));
        }
    }
    samples.iter().zip(keep).filter(|(_, k)| *k).map(|(s, _)| *s).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    fn cam(yaw: f32) -> Camera { Camera{ yaw, ..Default::default() } }
    #[test] fn straight_line_collapses_to_endpoints() {
        let s: Vec<_> = (0..=100).map(|i| (i as f64 * 0.01, cam(i as f32))).collect();
        let out = simplify(&s, 0.5);
        assert_eq!(out.len(), 2); assert_eq!(out[1].1.yaw, 100.0);
    }
    #[test] fn corner_is_kept() {
        let mut s: Vec<_> = (0..=50).map(|i| (i as f64*0.02, cam(i as f32))).collect();
        s.extend((51..=100).map(|i| (i as f64*0.02, cam((100-i) as f32))));
        let out = simplify(&s, 0.5);
        assert_eq!(out.len(), 3); assert!((out[1].0 - 1.0).abs() < 1e-9);
    }
    #[test] fn pan_through_180_is_one_segment() {
        let s: Vec<_> = (0..=40).map(|i| (i as f64*0.05, cam(wrap180(160.0 + i as f32)))).collect();
        assert_eq!(simplify(&s, 0.5).len(), 2);
    }
    #[test] fn rerecord_replaces_only_its_span() {
        let mut p = Path::default();
        for t in [0.0, 5.0, 10.0, 20.0] { p.insert(Keyframe{ t, cam: cam(1.0), ease: Ease::Smooth }); }
        let mut r = Recorder::new();
        for i in 0..=20 { r.push(4.0 + i as f64 * 0.5, cam(50.0)); } // 4.0..=14.0
        r.finish(&mut p, DEFAULT_TOL);
        let ts: Vec<f64> = p.keys.iter().map(|k| k.t).collect();
        assert_eq!(ts, vec![0.0, 4.0, 14.0, 20.0]);
    }
    #[test] fn huge_recording_does_not_overflow() {
        let s: Vec<_> = (0..200_000).map(|i| (i as f64/60.0, cam(((i as f32)*0.37).sin()*90.0))).collect();
        let _ = simplify(&s, DEFAULT_TOL);
    }
}
