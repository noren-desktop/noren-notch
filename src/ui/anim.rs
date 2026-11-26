//! Spring physics and frame-rate independent easing helpers,
//! adapted from Astraeus (`source/Astraeus-main/src/anim.h`, GPL-3.0).

#[inline]
pub fn clamp01(v: f32) -> f32 {
    v.clamp(0.0, 1.0)
}

/// Frame-rate independent exponential ease toward `target`.
/// Returns `true` while still moving, `false` once snapped within `eps`.
#[inline]
pub fn approach(value: &mut f32, target: f32, rate: f32, dt: f32, eps: f32) -> bool {
    *value += (target - *value) * (1.0 - (-rate * dt).exp());
    if (target - *value).abs() < eps {
        *value = target;
        false
    } else {
        true
    }
}

/// Damped Hooke spring integrated with 240 Hz fixed substeps for stability across
/// variable monitor refresh rates (60–240 Hz).
#[derive(Clone, Copy, Debug)]
pub struct Spring {
    pub value: f32,
    pub vel: f32,
    pub target: f32,
    pub stiff: f32,
    /// Damping ratio (`< 1.0` gives a subtle elastic settle; `~0.92` retracts crisply).
    pub damp: f32,
}

impl Spring {
    pub const fn new(initial: f32, stiff: f32, damp: f32) -> Self {
        Self {
            value: initial,
            vel: 0.0,
            target: initial,
            stiff,
            damp,
        }
    }

    pub fn set_target(&mut self, target: f32, stiff: f32, damp: f32) {
        self.target = target;
        self.stiff = stiff;
        self.damp = damp;
    }

    pub fn snap(&mut self, v: f32) {
        self.value = v;
        self.target = v;
        self.vel = 0.0;
    }

    /// Advances the spring by `dt` seconds. Returns `true` while still in motion.
    pub fn step(&mut self, mut dt: f32) -> bool {
        const SUB: f32 = 1.0 / 240.0;
        let c = 2.0 * self.damp * self.stiff.sqrt();
        while dt > 0.0 {
            let s = dt.min(SUB);
            self.vel += (self.stiff * (self.target - self.value) - c * self.vel) * s;
            self.value += self.vel * s;
            dt -= s;
        }
        if (self.target - self.value).abs() < 0.25 && self.vel.abs() < 2.5 {
            self.value = self.target;
            self.vel = 0.0;
            false
        } else {
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spring_converges_to_target() {
        let mut s = Spring::new(0.0, 340.0, 0.78);
        s.target = 344.0;
        let mut moving = true;
        for _ in 0..180 {
            moving = s.step(1.0 / 60.0);
            if !moving {
                break;
            }
        }
        assert!(!moving);
        assert_eq!(s.value, 344.0);
        assert_eq!(s.vel, 0.0);
    }

    #[test]
    fn approach_converges_smoothly() {
        let mut v = 0.0f32;
        for _ in 0..120 {
            if !approach(&mut v, 1.0, 14.0, 1.0 / 60.0, 0.001) {
                break;
            }
        }
        assert_eq!(v, 1.0);
        assert_eq!(clamp01(1.5), 1.0);
    }
}
