/// Analytic damped spring for Dynamic Island morphing.
#[derive(Debug, Clone, Copy)]
pub struct Spring {
    pub value: f32,
    pub velocity: f32,
    pub target: f32,
    frequency: f32,
    decay: f32,
    oscillation: f32,
}

impl Spring {
    pub fn new(initial: f32, stiffness: f32, bounce: f32) -> Self {
        let mut spring = Self {
            value: initial,
            velocity: 0.0,
            target: initial,
            frequency: 0.0,
            decay: 0.0,
            oscillation: 0.0,
        };
        spring.set_tuning(stiffness, bounce);
        spring
    }

    pub fn set_tuning(&mut self, stiffness: f32, bounce: f32) {
        // Stiffness controls the natural frequency. Bounce reduces the damping ratio.
        self.frequency = stiffness.sqrt();
        let damping_ratio = 1.0 - bounce;
        self.decay = self.frequency * damping_ratio;
        self.oscillation = self.frequency * (1.0 - damping_ratio * damping_ratio).sqrt();
    }

    pub fn set_target(&mut self, target: f32) {
        self.target = target;
    }

    pub fn snap_to_target(&mut self) {
        self.value = self.target;
        self.velocity = 0.0;
    }

    pub fn is_active(&self, tolerance: f32) -> bool {
        (self.value - self.target).abs() >= tolerance
            || self.velocity.abs() >= tolerance * self.frequency
    }

    /// Evaluates the exact step from the current position and velocity, including after retargets.
    pub fn update(&mut self, dt: f32, tolerance: f32) -> bool {
        if self.is_active(tolerance) {
            let displacement = self.value - self.target;
            let decay = (-self.decay * dt).exp();
            let (sine_over_frequency, cosine) = if self.oscillation > 0.0 {
                let (sine, cosine) = (self.oscillation * dt).sin_cos();
                (sine / self.oscillation, cosine)
            } else {
                (dt, 1.0)
            };
            self.value = self.target
                + decay
                    * (displacement * cosine
                        + (self.velocity + self.decay * displacement) * sine_over_frequency);
            self.velocity = decay
                * (self.velocity * cosine
                    - (self.decay * self.velocity
                        + self.frequency * self.frequency * displacement)
                        * sine_over_frequency);
        }
        let active = self.is_active(tolerance);
        if !active {
            self.snap_to_target();
        }
        active
    }
}

#[inline]
pub fn clamp01(v: f32) -> f32 {
    v.clamp(0.0, 1.0)
}

#[inline]
pub fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

#[inline]
pub fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = clamp01((x - edge0) / (edge1 - edge0));
    t * t * (3.0 - 2.0 * t)
}

#[cfg(test)]
mod tests {
    use super::Spring;

    #[test]
    fn bounce_changes_overshoot_without_changing_the_natural_frequency() {
        let mut smooth = Spring::new(0.0, 290.0, 0.0);
        let mut bouncy = Spring::new(0.0, 290.0, 0.34);
        assert_eq!(smooth.frequency, bouncy.frequency);
        smooth.set_target(1.0);
        bouncy.set_target(1.0);
        let mut peak = 1.0_f32;
        for _ in 0..280 {
            smooth.update(1.0 / 280.0, 0.0001);
            bouncy.update(1.0 / 280.0, 0.0001);
            assert!(smooth.value <= 1.0);
            peak = peak.max(bouncy.value);
        }
        assert!((1.06..1.07).contains(&peak));
        assert_eq!(bouncy.value, 1.0);
        assert_eq!(bouncy.velocity, 0.0);
    }

    #[test]
    fn retarget_keeps_velocity_and_matches_across_frame_rates() {
        let mut coarse = Spring::new(28.0, 290.0, 0.34);
        let mut fine = coarse;
        for target in [142.0, 28.0] {
            let before = (coarse.value, coarse.velocity);
            coarse.set_target(target);
            fine.set_target(target);
            assert_eq!((coarse.value, coarse.velocity), before);
            for _ in 0..6 {
                coarse.update(1.0 / 60.0, 0.05);
                for _ in 0..4 {
                    fine.update(1.0 / 240.0, 0.05);
                }
            }
            assert!((coarse.value - fine.value).abs() < 0.001);
            assert!((coarse.velocity - fine.velocity).abs() < 0.002);
        }
    }
}
