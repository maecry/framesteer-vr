use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Camera {
    pub yaw: f32,
    pub pitch: f32,
    pub roll: f32,
    pub fov: f32,
}

impl Default for Camera {
    fn default() -> Self {
        Camera { yaw: 0.0, pitch: 0.0, roll: 0.0, fov: 100.0 }
    }
}

/// Wrap degrees into [-180, 180).
pub fn wrap180(deg: f32) -> f32 {
    (deg + 180.0).rem_euclid(360.0) - 180.0
}

impl Camera {
    pub fn clamped(self) -> Camera {
        Camera {
            yaw: wrap180(self.yaw),
            pitch: self.pitch.clamp(-90.0, 90.0),
            roll: wrap180(self.roll),
            fov: self.fov.clamp(90.0, 150.0),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn wrap() {
        assert_eq!(wrap180(190.0), -170.0);
        assert_eq!(wrap180(-180.0), -180.0);
        assert_eq!(wrap180(540.0), -180.0);
    }
    #[test]
    fn clamp() {
        let c = Camera { pitch: 120.0, fov: 10.0, ..Default::default() }.clamped();
        assert_eq!((c.pitch, c.fov), (90.0, 90.0));
    }
}
