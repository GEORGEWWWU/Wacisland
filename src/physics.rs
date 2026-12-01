/// Underdamped / critically-damped spring solver for buttery-smooth Dynamic Island morphing.
#[derive(Debug, Clone, Copy)]
pub struct Spring {
    pub value: f32,
    pub velocity: f32,
    pub target: f32,
    pub stiffness: f32,
    pub damping: f32,
}

impl Spring {
    pub fn new(initial: f32, stiffness: f32, damping_ratio: f32) -> Self {
        let damping = 2.0 * damping_ratio * stiffness.sqrt();
        Self {
            value: initial,
            velocity: 0.0,
            target: initial,
            stiffness,
            damping,
        }
    }

    pub fn set_tuning(&mut self, stiffness: f32, damping_ratio: f32) {
        self.stiffness = stiffness;
        self.damping = 2.0 * damping_ratio * stiffness.sqrt();
    }

    pub fn set_target(&mut self, target: f32) {
        self.target = target;
    }

    /// Advances the spring using semi-implicit Euler integration with sub-stepping for stability.
    pub fn update(&mut self, dt: f32) -> bool {
        let dt = dt.clamp(0.001, 0.05);
        let substeps = 2;
        let h = dt / (substeps as f32);
        for _ in 0..substeps {
            let force = -self.stiffness * (self.value - self.target) - self.damping * self.velocity;
            self.velocity += force * h;
            self.value += self.velocity * h;
        }
        if (self.value - self.target).abs() < 0.05 && self.velocity.abs() < 0.25 {
            self.value = self.target;
            self.velocity = 0.0;
            false
        } else {
            true
        }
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
