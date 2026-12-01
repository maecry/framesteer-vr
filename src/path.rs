use crate::camera::{wrap180, Camera};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum Ease {
    Linear,
    Smooth,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Keyframe {
    pub t: f64,
    pub cam: Camera,
    pub ease: Ease,
}

/// Keys are kept sorted by `t`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Path {
    pub keys: Vec<Keyframe>,
}

impl Path {
    pub fn insert(&mut self, k: Keyframe) {
        if let Some(e) = self.keys.iter_mut().find(|e| (e.t - k.t).abs() < 0.001) {
            *e = k;
            return;
        }
        let i = self.keys.partition_point(|e| e.t < k.t);
        self.keys.insert(i, k);
    }

    pub fn remove_at(&mut self, idx: usize) {
        if idx < self.keys.len() {
            self.keys.remove(idx);
        }
    }

    pub fn remove_range(&mut self, t0: f64, t1: f64) {
        self.keys.retain(|k| k.t < t0 || k.t > t1);
    }

    pub fn sample(&self, t: f64) -> Camera {
        let (Some(first), Some(last)) = (self.keys.first(), self.keys.last()) else {
            return Camera::default();
        };
        if t <= first.t {
            return first.cam;
        }
        if t >= last.t {
            return last.cam;
        }
        let i = self.keys.partition_point(|k| k.t <= t);
        let (a, b) = (&self.keys[i - 1], &self.keys[i]);
        let mut u = ((t - a.t) / (b.t - a.t)) as f32;
        if b.ease == Ease::Smooth {
            u = u * u * (3.0 - 2.0 * u);
        }
        let (ac, bc) = (a.cam, b.cam);
        Camera {
            yaw: wrap180(ac.yaw + wrap180(bc.yaw - ac.yaw) * u),
            pitch: ac.pitch + (bc.pitch - ac.pitch) * u,
            roll: wrap180(ac.roll + wrap180(bc.roll - ac.roll) * u),
            fov: ac.fov + (bc.fov - ac.fov) * u,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn empty_path_is_default() { assert_eq!(Path::default().sample(5.0), Camera::default()); }
    #[test] fn linear_midpoint() {
        let mut p = Path::default();
        p.insert(Keyframe{ t:0.0, cam:Camera{yaw:0.0,pitch:0.0,roll:0.0,fov:100.0}, ease:Ease::Linear });
        p.insert(Keyframe{ t:2.0, cam:Camera{yaw:40.0,pitch:-20.0,roll:10.0,fov:120.0}, ease:Ease::Linear });
        let c = p.sample(1.0);
        assert!((c.yaw-20.0).abs()<1e-4 && (c.pitch+10.0).abs()<1e-4 && (c.roll-5.0).abs()<1e-4 && (c.fov-110.0).abs()<1e-4);
    }
    #[test] fn yaw_takes_short_way_across_180() {
        let mut p = Path::default();
        p.insert(Keyframe{ t:0.0, cam:Camera{yaw:170.0,..Default::default()}, ease:Ease::Linear });
        p.insert(Keyframe{ t:1.0, cam:Camera{yaw:-170.0,..Default::default()}, ease:Ease::Linear });
        let y = p.sample(0.5).yaw;
        assert!((y.abs()-180.0).abs()<1e-3, "got {y}");
        let y = p.sample(0.75).yaw; assert!((y+175.0).abs()<1e-3, "got {y}");
    }
    #[test] fn smooth_is_eased() {
        let mut p = Path::default();
        p.insert(Keyframe{ t:0.0, cam:Camera::default(), ease:Ease::Linear });
        p.insert(Keyframe{ t:1.0, cam:Camera{yaw:100.0,..Default::default()}, ease:Ease::Smooth });
        assert!((p.sample(0.25).yaw - 15.625).abs() < 1e-3);
    }
    #[test] fn clamps_outside_and_insert_keeps_sorted() {
        let mut p = Path::default();
        p.insert(Keyframe{ t:5.0, cam:Camera{yaw:10.0,..Default::default()}, ease:Ease::Linear });
        p.insert(Keyframe{ t:1.0, cam:Camera{yaw:-10.0,..Default::default()}, ease:Ease::Linear });
        assert_eq!(p.keys[0].t, 1.0);
        assert_eq!(p.sample(-3.0).yaw, -10.0);
        assert_eq!(p.sample(99.0).yaw, 10.0);
    }
    #[test] fn remove_and_replace() {
        let k = |t| Keyframe{ t, cam: Camera::default(), ease: Ease::Linear };
        let mut p = Path::default();
        for t in [0.0, 1.0, 2.0, 3.0] { p.insert(k(t)); }
        p.insert(k(1.0005));
        assert_eq!(p.keys.len(), 4);
        p.remove_range(1.0, 2.0);
        assert_eq!(p.keys.len(), 2);
        p.remove_at(0);
        assert_eq!(p.keys[0].t, 3.0);
    }
}
