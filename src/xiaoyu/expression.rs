/// Rich expression catalog for Xiaoyu Assistant.
/// Combines the exact prototype (`Neutral`), all 6 minimalist facial expressions from the reference sheet,
/// and expressive emotional states paired with external SVG/vector accent props that never alter Xiaoyu's silhouette.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Expression {
    /// Exact prototype look: classic vertical dark capsule eyes + natural periodic blinking.
    Neutral,
    /// Reference #2: friendly vertical pill eyes + gentle small curved smile.
    Happy,
    /// Reference #3: cheerful wide beaming smile + lively eyes + soft sparkles.
    BigSmile,
    /// Reference #1 & #4: relaxed / slightly smug half-lidded flat-top eyes + tiny `u` smile.
    Smug,
    /// Reference #6: big wide glossy gleaming eyes with white highlight rings + tiny smile + twinkling stars.
    Sparkle,
    /// Furrowed slanted brows + narrowed eyes + small frown + pulsing coral-red anger vein at upper-right.
    Angry,
    /// Reference #5: droopy downcast half-lidded eyes + upside-down frown arc + falling sky-blue raindrops.
    Sad,
    /// Flat deadpan horizontal/half-lidded eyes + tiny flat line mouth + sliding sweat drop at upper-right.
    Speechless,
    /// Tall wide O-eyes + tiny `o` mouth + crisp popping `!` exclamation mark (great for jump-scare entrance!).
    Surprised,
    /// Gently closed curved eyelids (`︶ ︶`) + rising fading `Z z` letters.
    Sleepy,
    /// Waking up yawn: squeezed sleepy eyelids + smoothly opening/closing wide oval yawn mouth.
    Yawn,
    /// Cute glancing half-squint eyes + tiny smile + rosy cheek blushes + rising mini heart.
    Shy,
    /// Asymmetric curious eyes (one slightly wider/raised) + subtle tilt + bobbing `?` mark at upper-right.
    Curious,
    /// Beaming crescent happy eyes (`◠ ◠`) + rosy cheeks + floating twin hearts.
    Love,
    /// Energetic squeezed `> <` eyes + cheerful grin + playful sparkle burst.
    Playful,
}

/// External decorative prop drawn around Xiaoyu's head without modifying its body or hand silhouette.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccentVfx {
    None,
    /// Classic anime anger vein mark (`💢`) pulsing at top-right of head.
    AngerVein,
    /// Gentle blue raindrops falling from above inside the Dynamic Island.
    Raindrops,
    /// Twinkling 4-point sparkle stars around upper-right / upper-left.
    Sparkles,
    /// Translucent cyan sweat drop sliding gently down near upper-right temple.
    SweatDrop,
    /// Crisp exclamation mark (`!`) popping at top-right.
    Exclamation,
    /// Curious question mark (`?`) bobbing gently at top-right.
    QuestionMark,
    /// Rising & fading `Z z` letters above head.
    SleepyZzz,
    /// Soft pink floating mini heart(s) drifting upward.
    FloatingHearts,
}

impl Expression {
    pub fn accent_vfx(self) -> AccentVfx {
        match self {
            Self::Neutral | Self::Happy | Self::Smug | Self::Yawn => AccentVfx::None,
            Self::BigSmile | Self::Sparkle | Self::Playful => AccentVfx::Sparkles,
            Self::Angry => AccentVfx::AngerVein,
            Self::Sad => AccentVfx::Raindrops,
            Self::Speechless => AccentVfx::SweatDrop,
            Self::Surprised => AccentVfx::Exclamation,
            Self::Sleepy => AccentVfx::SleepyZzz,
            Self::Shy | Self::Love => AccentVfx::FloatingHearts,
            Self::Curious => AccentVfx::QuestionMark,
        }
    }

    pub fn has_cheek_blush(self) -> bool {
        matches!(self, Self::Happy | Self::BigSmile | Self::Shy | Self::Love | Self::Playful)
    }

    pub fn supports_natural_blink(self) -> bool {
        matches!(
            self,
            Self::Neutral
                | Self::Happy
                | Self::BigSmile
                | Self::Smug
                | Self::Sparkle
                | Self::Angry
                | Self::Sad
                | Self::Speechless
                | Self::Shy
                | Self::Curious
        )
    }

    /// Short cozy status title shown in the expanded idle card when Xiaoyu is active (zero allocation).
    pub fn expanded_title_zh(self) -> &'static str {
        match self {
            Self::Neutral => "小雨助手 · 静静发呆中",
            Self::Happy => "小雨助手 · 心情不错呀",
            Self::BigSmile => "小雨助手 · 超级开心！",
            Self::Smug => "小雨助手 · 有点小得意",
            Self::Sparkle => "小雨助手 · 两眼放光中",
            Self::Angry => "小雨助手 · 哼，有点生气",
            Self::Sad => "小雨助手 · 下起小雨啦",
            Self::Speechless => "小雨助手 · 无语住了...",
            Self::Surprised => "小雨助手 · 吓你一跳！",
            Self::Sleepy => "小雨助手 · 呼呼大睡中",
            Self::Yawn => "小雨助手 · 打了个大哈欠",
            Self::Shy => "小雨助手 · 有点小害羞",
            Self::Curious => "小雨助手 · 好奇观察中",
            Self::Love => "小雨助手 · 给你比个心",
            Self::Playful => "小雨助手 · 俏皮蹦跶中",
        }
    }
}

/// Runtime expression & blink driver (zero heap allocations).
#[derive(Debug, Clone)]
pub struct ExpressionState {
    pub current: Expression,
    /// Seconds elapsed since switching to `current`.
    pub age: f32,
    /// Continuous phase for VFX animations (raindrops, sparkles, pulse, Zzz, sweat).
    pub vfx_time: f32,
    /// Eye openness multiplier in `[0.08, 1.0]` driven by natural blinks + expression transitions.
    pub eye_openness: f32,
    blink_cooldown: f32,
    blink_elapsed: f32,
    blinking: bool,
    double_blink_pending: bool,
}

impl ExpressionState {
    pub fn new(initial: Expression) -> Self {
        Self {
            current: initial,
            age: 0.0,
            vfx_time: 0.0,
            eye_openness: 1.0,
            blink_cooldown: 2.2,
            blink_elapsed: 0.0,
            blinking: false,
            double_blink_pending: false,
        }
    }

    pub fn set(&mut self, expr: Expression) {
        if self.current != expr {
            self.current = expr;
            self.age = 0.0;
        }
    }

    /// Advances blink cycle, transition squash, and VFX phase.
    pub fn update(&mut self, dt: f32, rng_unit: f32) {
        let dt = dt.clamp(0.0005, 0.05);
        self.age += dt;
        self.vfx_time += dt;

        // Subtle organic blink-squash right when changing expressions (0..0.11s)
        let transition_open = if self.age < 0.055 {
            1.0 - (self.age / 0.055) * 0.45
        } else if self.age < 0.12 {
            0.55 + ((self.age - 0.055) / 0.065) * 0.45
        } else {
            1.0
        };

        // Natural blinking timer
        let mut blink_open = 1.0_f32;
        if self.current.supports_natural_blink() {
            if self.blinking {
                self.blink_elapsed += dt;
                const BLINK_DUR: f32 = 0.145;
                if self.blink_elapsed >= BLINK_DUR {
                    self.blinking = false;
                    self.blink_elapsed = 0.0;
                    if self.double_blink_pending {
                        self.double_blink_pending = false;
                        self.blink_cooldown = 0.13;
                    } else {
                        self.blink_cooldown = 2.1 + rng_unit * 3.4;
                    }
                } else {
                    // Smooth symmetric close-open curve
                    let t = self.blink_elapsed / BLINK_DUR;
                    let close = (t * std::f32::consts::PI).sin();
                    blink_open = (1.0 - close * 0.92).max(0.08);
                }
            } else {
                self.blink_cooldown -= dt;
                if self.blink_cooldown <= 0.0 {
                    self.blinking = true;
                    self.blink_elapsed = 0.0;
                    self.double_blink_pending = rng_unit < 0.22;
                }
            }
        } else {
            self.blinking = false;
            self.blink_elapsed = 0.0;
        }

        self.eye_openness = transition_open.min(blink_open).clamp(0.08, 1.0);
    }

    /// Pop-in entrance factor `0..1` for the current expression's accent VFX.
    #[inline]
    pub fn vfx_pop(&self) -> f32 {
        let t = (self.age / 0.22).clamp(0.0, 1.0);
        // Overshooting ease-out back curve for snappy cute prop pop-in
        let u = t - 1.0;
        let back = 1.0 + 2.4 * u * u * u + 1.4 * u * u;
        back.clamp(0.0, 1.15)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn natural_blink_closes_and_reopens_smoothly() {
        let mut state = ExpressionState::new(Expression::Neutral);
        let mut min_open = 1.0_f32;
        for i in 0..240 {
            state.update(1.0 / 60.0, ((i * 37) % 100) as f32 / 100.0);
            min_open = min_open.min(state.eye_openness);
        }
        assert!(min_open < 0.25, "expected at least one blink within 4 seconds, min_open={min_open}");
        assert!(state.eye_openness <= 1.0 && state.eye_openness >= 0.08);
    }

    #[test]
    fn anger_and_sad_expressions_map_to_expected_vfx() {
        assert_eq!(Expression::Angry.accent_vfx(), AccentVfx::AngerVein);
        assert_eq!(Expression::Sad.accent_vfx(), AccentVfx::Raindrops);
        assert_eq!(Expression::Speechless.accent_vfx(), AccentVfx::SweatDrop);
        assert_eq!(Expression::Sparkle.accent_vfx(), AccentVfx::Sparkles);
        assert_eq!(Expression::Sleepy.accent_vfx(), AccentVfx::SleepyZzz);
    }
}
