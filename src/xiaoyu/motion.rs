use std::f32::consts::PI;

use crate::physics::{clamp01, lerp, smoothstep};
use crate::xiaoyu::expression::{Expression, ExpressionState};
use crate::xiaoyu::rig::{HandTarget, RigPoseTarget, SolvedRig, XiaoyuRig};

/// Compact resting pill dimensions for Xiaoyu Assistant (sleek iOS-like 28dp height matching media compact).
pub const XIAOYU_COMPACT_REST_W: f32 = 124.0;
pub const XIAOYU_COMPACT_H: f32 = 28.0;
pub const XIAOYU_COMPACT_UNIT_DIP: f32 = 8.4;
pub const XIAOYU_EXPANDED_UNIT_DIP: f32 = 14.2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnterStyle {
    /// Explosively leaps up from outside the clipped bottom rim with a startled `!`, then beams!
    JumpScare,
    /// Slowly peeks dome & eyes over the bottom edge, looks left & right furtively, then hops in!
    SneakCrawl,
    /// Peeks horizontally from the left or right clipped edge, then scoots happily inside!
    SlidePeek { from_left: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitStyle {
    /// Quick anticipation crouch followed by a joyful parabolic leap right out of the clipped island!
    LeapOut { to_right: bool },
    /// Cute goodbye wave, then smoothly sinks below the clipped bottom rim!
    SneakOut,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ActionKind {
    IdleBreathe,
    Wander { from_x: f32, to_x: f32 },
    WaveGreet { from_x: f32, to_x: f32 },
    JoyJump,
    AngryStomp,
    SadSigh,
    CuriousLook,
    SleepyDoze,
    ShyWiggle,
    SpeechlessFreeze,
    SmugGroove,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum XiaoyuLifecycle {
    Hidden,
    Entering(EnterStyle),
    Active,
    Exiting(ExitStyle),
}

/// Snapshot passed to `IslandRenderer` for zero-allocation GPU drawing.
#[derive(Debug, Clone, Copy)]
pub struct XiaoyuFrame<'a> {
    pub visible: bool,
    pub rig: SolvedRig,
    pub expression: Expression,
    pub eye_openness: f32,
    pub vfx_time: f32,
    pub vfx_pop: f32,
    pub greeting: Option<&'a str>,
    pub greeting_alpha: f32,
    pub greeting_slide_x: f32,
}

/// Deterministic zero-dependency xorshift64 PRNG for rich autonomous behaviors.
struct TinyRng(u64);

impl TinyRng {
    fn new(seed: u64) -> Self {
        Self(if seed == 0 { 0x9E37_79B9_7F4A_7C15 } else { seed })
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    /// Returns a uniform float in `[0.0, 1.0)`.
    fn unit(&mut self) -> f32 {
        ((self.next_u64() >> 40) as f32) / ((1u32 << 24) as f32)
    }

    fn range(&mut self, lo: f32, hi: f32) -> f32 {
        lo + (hi - lo) * self.unit()
    }

    fn index(&mut self, len: usize) -> usize {
        if len <= 1 {
            return 0;
        }
        (self.next_u64() as usize) % len
    }
}

/// Complete autonomous director for Xiaoyu Assistant:
/// - Manages lifecycle (`Hidden` -> `Entering` -> `Active` -> `Exiting` -> `Hidden`)
/// - Drives the 3-node skeletal rig (`XiaoyuRig`) + 14-expression system (`ExpressionState`)
/// - Coordinates time-of-day greetings & periodic cozy remarks
pub struct XiaoyuController {
    lifecycle: XiaoyuLifecycle,
    rig: XiaoyuRig,
    expr: ExpressionState,
    rng: TinyRng,

    // Current body position in pill-local DIPs (`x=0` center, `y=0` vertical center)
    anchor_x: f32,
    body_x: f32,
    body_y: f32,
    phase_elapsed: f32,
    phase_duration: f32,

    // Active behavior choreography
    action: ActionKind,
    last_action_tag: u8,
    idle_clock: f32,

    // Greeting state
    greeting_text: Option<&'static str>,
    greeting_alpha: f32,
    greeting_slide_x: f32,
    greeting_cooldown: f32,
    greeted_since_enter: bool,
    last_greeting_idx: usize,
}

impl XiaoyuController {
    pub fn new(seed: u64) -> Self {
        Self {
            lifecycle: XiaoyuLifecycle::Hidden,
            rig: XiaoyuRig::new(),
            expr: ExpressionState::new(Expression::Neutral),
            rng: TinyRng::new(seed),
            anchor_x: 0.0,
            body_x: 0.0,
            body_y: 26.0,
            phase_elapsed: 0.0,
            phase_duration: 1.0,
            action: ActionKind::IdleBreathe,
            last_action_tag: 0,
            idle_clock: 0.0,
            greeting_text: None,
            greeting_alpha: 0.0,
            greeting_slide_x: 0.0,
            greeting_cooldown: 4.5,
            greeted_since_enter: false,
            last_greeting_idx: usize::MAX,
        }
    }

    #[cfg(test)]
    pub fn lifecycle(&self) -> XiaoyuLifecycle {
        self.lifecycle
    }

    pub fn is_visible(&self) -> bool {
        self.lifecycle != XiaoyuLifecycle::Hidden
    }

    pub fn is_exiting(&self) -> bool {
        matches!(self.lifecycle, XiaoyuLifecycle::Exiting(_))
    }

    #[cfg(test)]
    pub fn current_expression(&self) -> Expression {
        self.expr.current
    }

    pub fn active_greeting(&self) -> Option<&'static str> {
        self.greeting_text
    }

    /// True during snappy movement (enter/exit leap, jumps, wandering, waving) that benefit from native VSync.
    pub fn wants_high_refresh(&self) -> bool {
        match self.lifecycle {
            XiaoyuLifecycle::Hidden => false,
            XiaoyuLifecycle::Entering(_) | XiaoyuLifecycle::Exiting(_) => true,
            XiaoyuLifecycle::Active => matches!(
                self.action,
                ActionKind::Wander { .. }
                    | ActionKind::WaveGreet { .. }
                    | ActionKind::JoyJump
                    | ActionKind::AngryStomp
            ),
        }
    }

    /// Immediately hides Xiaoyu without an exit animation (e.g. when media playback takes over the island).
    pub fn hide_immediately(&mut self) {
        self.lifecycle = XiaoyuLifecycle::Hidden;
        self.greeting_text = None;
        self.greeting_alpha = 0.0;
        self.greeting_slide_x = 0.0;
        self.greeted_since_enter = false;
    }

    /// Starts a fresh entrance into the Dynamic Island (randomly picking JumpScare, SneakCrawl, or SlidePeek).
    pub fn start_enter(&mut self, pill_w: f32) {
        let style = match self.rng.index(3) {
            0 => EnterStyle::JumpScare,
            1 => EnterStyle::SneakCrawl,
            _ => EnterStyle::SlidePeek {
                from_left: self.rng.unit() < 0.5,
            },
        };
        self.start_enter_with_style(style, pill_w);
    }

    pub fn start_enter_with_style(&mut self, style: EnterStyle, pill_w: f32) {
        let half_roam = roam_half_limit(pill_w);
        self.lifecycle = XiaoyuLifecycle::Entering(style);
        self.phase_elapsed = 0.0;
        self.greeting_text = None;
        self.greeting_alpha = 0.0;
        self.greeting_slide_x = 0.0;
        self.greeted_since_enter = false;
        self.greeting_cooldown = 0.9;

        let start_pose = match style {
            EnterStyle::JumpScare => {
                self.phase_duration = 0.96;
                self.anchor_x = self.rng.range(-half_roam * 0.35, half_roam * 0.35);
                self.body_x = self.anchor_x;
                self.body_y = 26.0;
                self.expr.set(Expression::Surprised);
                RigPoseTarget {
                    body_x: self.body_x,
                    body_y: self.body_y,
                    body_sx: 0.84,
                    body_sy: 1.22,
                    left_hand: HandTarget { dx: -0.10, dy: -0.65, rot: -0.4, ..Default::default() },
                    right_hand: HandTarget { dx: 0.10, dy: -0.65, rot: 0.4, ..Default::default() },
                    ..Default::default()
                }
            }
            EnterStyle::SneakCrawl => {
                self.phase_duration = 1.88;
                self.anchor_x = self.rng.range(-half_roam * 0.4, half_roam * 0.4);
                self.body_x = self.anchor_x;
                self.body_y = 25.0;
                self.expr.set(Expression::Curious);
                RigPoseTarget {
                    body_x: self.body_x,
                    body_y: self.body_y,
                    body_sx: 1.05,
                    body_sy: 0.96,
                    left_hand: HandTarget { dx: -0.05, dy: -0.25, ..Default::default() },
                    right_hand: HandTarget { dx: 0.05, dy: -0.25, ..Default::default() },
                    ..Default::default()
                }
            }
            EnterStyle::SlidePeek { from_left } => {
                self.phase_duration = 1.25;
                let dir = if from_left { -1.0 } else { 1.0 };
                let start_x = dir * (pill_w * 0.5 + 22.0);
                self.anchor_x = dir * (half_roam * 0.25);
                self.body_x = start_x;
                self.body_y = 0.0;
                self.expr.set(Expression::Curious);
                RigPoseTarget {
                    body_x: self.body_x,
                    body_y: 0.0,
                    body_rot: -dir * 0.24,
                    gaze_x: -dir * 0.8,
                    ..Default::default()
                }
            }
        };
        self.rig.snap_to(&start_pose);
    }

    /// Starts an exit animation (when user switches idle display mode away from Xiaoyu).
    pub fn start_exit(&mut self) {
        if !self.is_visible() || self.is_exiting() {
            return;
        }
        let style = if self.rng.unit() < 0.55 {
            ExitStyle::LeapOut {
                to_right: self.body_x >= 0.0,
            }
        } else {
            ExitStyle::SneakOut
        };
        self.start_exit_with_style(style);
    }

    pub fn start_exit_with_style(&mut self, style: ExitStyle) {
        self.lifecycle = XiaoyuLifecycle::Exiting(style);
        self.anchor_x = self.body_x;
        self.phase_elapsed = 0.0;
        self.greeting_text = None;
        self.greeting_alpha = 0.0;
        self.greeting_slide_x = 0.0;
        match style {
            ExitStyle::LeapOut { .. } => {
                self.phase_duration = 0.66;
                self.expr.set(Expression::Playful);
            }
            ExitStyle::SneakOut => {
                self.phase_duration = 0.76;
                self.expr.set(Expression::Shy);
            }
        }
    }

    /// Advances choreography, rig springs, expressions, and greetings by `dt` seconds.
    pub fn tick(
        &mut self,
        dt: f32,
        pill_w: f32,
        local_hour: u16,
        local_minute: u16,
        expanded: bool,
    ) {
        if self.lifecycle == XiaoyuLifecycle::Hidden {
            return;
        }
        let dt = dt.clamp(0.0005, 0.05);
        self.idle_clock += dt;
        self.phase_elapsed += dt;

        let rng_u = self.rng.unit();
        self.expr.update(dt, rng_u);

        let pose = match self.lifecycle {
            XiaoyuLifecycle::Hidden => return,
            XiaoyuLifecycle::Entering(style) => self.eval_entering(style, pill_w),
            XiaoyuLifecycle::Active => {
                self.eval_active(dt, pill_w, local_hour, local_minute, expanded)
            }
            XiaoyuLifecycle::Exiting(style) => self.eval_exiting(style, pill_w),
        };

        self.body_x = pose.body_x;
        self.body_y = pose.body_y;

        // Solve rig in pill-local space (origin 0,0); final screen placement is computed in `frame_for_stage`.
        let _ = self.rig.step_and_solve(dt, &pose, 0.0, 0.0, XIAOYU_COMPACT_UNIT_DIP);
    }

    /// Produces a zero-allocation `XiaoyuFrame` positioned inside a specific rendering stage.
    /// - For compact pill: pass `(pill_center_x, pill_center_y, XIAOYU_COMPACT_UNIT_DIP, 1.0)`.
    /// - For expanded idle card: pass `(left_stage_x, left_stage_y, XIAOYU_EXPANDED_UNIT_DIP, 0.28)` so
    ///   Xiaoyu stays comfortably centered in its expanded showcase stage while preserving every bounce & emote!
    pub fn frame_for_stage(
        &self,
        stage_origin_x: f32,
        stage_origin_y: f32,
        unit_dip: f32,
        x_motion_scale: f32,
    ) -> XiaoyuFrame<'_> {
        let y_scale = unit_dip / XIAOYU_COMPACT_UNIT_DIP;
        let solved = self.rig.solve_current(
            stage_origin_x,
            stage_origin_y,
            self.body_x * x_motion_scale,
            self.body_y * y_scale,
            unit_dip,
        );
        XiaoyuFrame {
            visible: self.is_visible(),
            rig: solved,
            expression: self.expr.current,
            eye_openness: self.expr.eye_openness,
            vfx_time: self.expr.vfx_time,
            vfx_pop: self.expr.vfx_pop(),
            greeting: self.greeting_text,
            greeting_alpha: self.greeting_alpha,
            greeting_slide_x: self.greeting_slide_x,
        }
    }

    fn eval_entering(&mut self, style: EnterStyle, pill_w: f32) -> RigPoseTarget {
        let t = clamp01(self.phase_elapsed / self.phase_duration.max(0.01));
        let mut pose = RigPoseTarget::default();

        match style {
            EnterStyle::JumpScare => {
                pose.body_x = self.anchor_x;
                if t < 0.36 {
                    // Explosive jump upward from clipped bottom edge to high apex
                    let u = t / 0.36;
                    let ease = 1.0 - (1.0 - u).powi(3);
                    pose.body_y = lerp(26.0, -4.2, ease);
                    let stretch = (u * PI).sin();
                    pose.body_sx = 1.0 - 0.16 * stretch;
                    pose.body_sy = 1.0 + 0.22 * stretch;
                    pose.left_hand = HandTarget {
                        dx: -0.14 * stretch,
                        dy: -0.78 * ease,
                        rot: -0.45 * ease,
                        ..Default::default()
                    };
                    pose.right_hand = HandTarget {
                        dx: 0.14 * stretch,
                        dy: -0.78 * ease,
                        rot: 0.45 * ease,
                        ..Default::default()
                    };
                    self.expr.set(Expression::Surprised);
                } else if t < 0.62 {
                    // Land with juicy squash bounce
                    let u = (t - 0.36) / 0.26;
                    let land = u * u;
                    pose.body_y = lerp(-4.2, 2.2, land);
                    let impact = smoothstep(0.45, 1.0, u);
                    pose.body_sx = 1.0 + 0.20 * impact;
                    pose.body_sy = 1.0 - 0.18 * impact;
                    pose.left_hand = HandTarget {
                        dx: -0.12 * impact,
                        dy: lerp(-0.78, 0.20, u),
                        rot: lerp(-0.45, 0.15, u),
                        ..Default::default()
                    };
                    pose.right_hand = HandTarget {
                        dx: 0.12 * impact,
                        dy: lerp(-0.78, 0.20, u),
                        rot: lerp(0.45, -0.15, u),
                        ..Default::default()
                    };
                    if u > 0.55 {
                        self.expr.set(Expression::BigSmile);
                    }
                } else {
                    // Rebound joyfully into resting posture
                    let u = (t - 0.62) / 0.38;
                    let settle = (u * PI).sin() * (1.0 - u);
                    pose.body_y = lerp(2.2, 0.0, smoothstep(0.0, 0.7, u)) - settle * 2.2;
                    pose.body_sx = 1.0 - settle * 0.08;
                    pose.body_sy = 1.0 + settle * 0.08;
                    let wiggle = (u * PI * 3.0).sin() * (1.0 - u);
                    pose.left_hand = HandTarget {
                        dx: -0.05,
                        dy: -0.25 * (1.0 - u) + wiggle * 0.15,
                        rot: -0.2 * wiggle,
                        ..Default::default()
                    };
                    pose.right_hand = HandTarget {
                        dx: 0.05,
                        dy: -0.25 * (1.0 - u) - wiggle * 0.15,
                        rot: 0.2 * wiggle,
                        ..Default::default()
                    };
                    self.expr.set(Expression::BigSmile);
                }
            }
            EnterStyle::SneakCrawl => {
                pose.body_x = self.anchor_x;
                if t < 0.34 {
                    // Slowly creep dome & eyes above bottom rim
                    let u = smoothstep(0.0, 1.0, t / 0.34);
                    pose.body_y = lerp(25.0, 9.2, u);
                    pose.body_rot = (t * 20.0).sin() * 0.04;
                    pose.body_sx = 1.04;
                    pose.body_sy = 0.96;
                    pose.left_hand = HandTarget {
                        dx: -0.04,
                        dy: -0.34,
                        rot: 0.15,
                        ..Default::default()
                    };
                    pose.right_hand = HandTarget {
                        dx: 0.04,
                        dy: -0.34,
                        rot: -0.15,
                        ..Default::default()
                    };
                    self.expr.set(Expression::Curious);
                } else if t < 0.68 {
                    // Pause peeking: look left, then look right furtively!
                    let u = (t - 0.34) / 0.34;
                    pose.body_y = 9.2 + (u * PI * 2.0).sin() * 0.5;
                    let look = if u < 0.5 {
                        -smoothstep(0.0, 0.35, u)
                    } else {
                        lerp(-1.0, 1.0, smoothstep(0.5, 0.85, u))
                    };
                    pose.gaze_x = look * 0.85;
                    pose.gaze_y = -0.25;
                    pose.body_rot = look * 0.12;
                    pose.left_hand = HandTarget { dx: -0.05, dy: -0.32, ..Default::default() };
                    pose.right_hand = HandTarget { dx: 0.05, dy: -0.32, ..Default::default() };
                    if u > 0.48 {
                        self.expr.set(Expression::Smug);
                    }
                } else {
                    // Hop cleanly all the way inside!
                    let u = (t - 0.68) / 0.32;
                    let arc = (u * PI).sin();
                    pose.body_y = lerp(9.2, 0.0, smoothstep(0.0, 0.85, u)) - arc * 4.5;
                    pose.body_sx = 1.0 - 0.10 * arc + smoothstep(0.75, 0.92, u) * (1.0 - u) * 0.35;
                    pose.body_sy = 1.0 + 0.12 * arc - smoothstep(0.75, 0.92, u) * (1.0 - u) * 0.35;
                    pose.left_hand = HandTarget {
                        dx: -0.08 * arc,
                        dy: -0.45 * arc,
                        rot: -0.25 * arc,
                        ..Default::default()
                    };
                    pose.right_hand = HandTarget {
                        dx: 0.08 * arc,
                        dy: -0.45 * arc,
                        rot: 0.25 * arc,
                        ..Default::default()
                    };
                    self.expr.set(Expression::Happy);
                }
            }
            EnterStyle::SlidePeek { from_left } => {
                let dir = if from_left { -1.0 } else { 1.0 };
                let start_x = dir * (pill_w * 0.5 + 22.0);
                let peek_x = dir * (pill_w * 0.5 - 8.5);
                if t < 0.42 {
                    // Peek around side edge with playful tilt
                    let u = smoothstep(0.0, 1.0, t / 0.42);
                    pose.body_x = lerp(start_x, peek_x, u);
                    pose.body_y = 0.5;
                    pose.body_rot = -dir * 0.24 * (1.0 - u * 0.2);
                    pose.gaze_x = -dir * 0.85;
                    let wave = (t * 16.0).sin();
                    if from_left {
                        pose.right_hand = HandTarget {
                            dx: 0.15,
                            dy: -0.45 + wave * 0.12,
                            rot: 0.3 * wave,
                            ..Default::default()
                        };
                    } else {
                        pose.left_hand = HandTarget {
                            dx: -0.15,
                            dy: -0.45 + wave * 0.12,
                            rot: -0.3 * wave,
                            ..Default::default()
                        };
                    }
                    self.expr.set(Expression::Curious);
                } else {
                    // Two cheerful little hop-steps into the pill
                    let u = (t - 0.42) / 0.58;
                    let ease = smoothstep(0.0, 1.0, u);
                    pose.body_x = lerp(peek_x, self.anchor_x, ease);
                    let hop = (u * PI * 2.0).sin().abs();
                    pose.body_y = -hop * 3.2;
                    pose.body_rot = -dir * 0.14 * (1.0 - u);
                    pose.gaze_x = -dir * 0.6 * (1.0 - u);
                    pose.body_sx = 1.0 - 0.08 * hop;
                    pose.body_sy = 1.0 + 0.10 * hop;
                    let swing = (u * PI * 2.0).sin();
                    pose.left_hand = HandTarget {
                        dy: -0.25 * hop + swing * 0.14,
                        ..Default::default()
                    };
                    pose.right_hand = HandTarget {
                        dy: -0.25 * hop - swing * 0.14,
                        ..Default::default()
                    };
                    self.expr.set(Expression::Happy);
                }
            }
        }

        if t >= 1.0 {
            self.lifecycle = XiaoyuLifecycle::Active;
            self.anchor_x = pose.body_x.clamp(-roam_half_limit(pill_w), roam_half_limit(pill_w));
            self.action = ActionKind::IdleBreathe;
            self.phase_elapsed = 0.0;
            self.phase_duration = 0.85;
            self.last_action_tag = 0;
        }
        pose
    }

    fn eval_exiting(&mut self, style: ExitStyle, pill_w: f32) -> RigPoseTarget {
        let t = clamp01(self.phase_elapsed / self.phase_duration.max(0.01));
        let mut pose = RigPoseTarget::default();

        match style {
            ExitStyle::LeapOut { to_right } => {
                let dir = if to_right { 1.0 } else { -1.0 };
                if t < 0.30 {
                    // Anticipation squash crouch
                    let u = smoothstep(0.0, 1.0, t / 0.30);
                    pose.body_x = self.anchor_x;
                    pose.body_y = lerp(0.0, 3.2, u);
                    pose.body_sx = lerp(1.0, 1.22, u);
                    pose.body_sy = lerp(1.0, 0.78, u);
                    pose.body_rot = -dir * 0.08 * u;
                    pose.left_hand = HandTarget { dy: 0.24 * u, ..Default::default() };
                    pose.right_hand = HandTarget { dy: 0.24 * u, ..Default::default() };
                } else {
                    // Crisp parabolic leap right out of the top/side of the clipped island
                    let u = (t - 0.30) / 0.70;
                    let ease = u * u;
                    pose.body_x = self.anchor_x + dir * (pill_w * 0.18) * u;
                    pose.body_y = lerp(3.2, -29.0, ease);
                    pose.body_sx = lerp(1.10, 0.82, u);
                    pose.body_sy = lerp(0.88, 1.24, u);
                    pose.body_rot = dir * 0.28 * u;
                    pose.left_hand = HandTarget {
                        dx: -0.10 * u,
                        dy: -0.75 * u,
                        rot: -0.4 * u,
                        ..Default::default()
                    };
                    pose.right_hand = HandTarget {
                        dx: 0.10 * u,
                        dy: -0.75 * u,
                        rot: 0.4 * u,
                        ..Default::default()
                    };
                }
            }
            ExitStyle::SneakOut => {
                pose.body_x = self.anchor_x;
                if t < 0.42 {
                    // Quick sweet goodbye wave
                    let u = t / 0.42;
                    let wave = (u * PI * 4.0).sin();
                    pose.body_y = (u * PI).sin() * -1.0;
                    pose.body_rot = -0.07;
                    pose.right_hand = HandTarget {
                        dx: 0.12 + wave * 0.14,
                        dy: -0.72,
                        rot: 0.4 * wave,
                        ..Default::default()
                    };
                } else {
                    // Smooth ease-in sink below clipped bottom edge
                    let u = (t - 0.42) / 0.58;
                    let ease = u * u;
                    pose.body_y = lerp(0.0, 27.0, ease);
                    pose.body_sx = lerp(1.0, 0.94, u);
                    pose.body_sy = lerp(1.0, 1.06, u);
                    pose.left_hand = HandTarget { dy: -0.35 * u, ..Default::default() };
                    pose.right_hand = HandTarget { dy: -0.35 * u, ..Default::default() };
                }
            }
        }

        if t >= 1.0 {
            self.lifecycle = XiaoyuLifecycle::Hidden;
        }
        pose
    }

    fn eval_active(
        &mut self,
        dt: f32,
        pill_w: f32,
        local_hour: u16,
        local_minute: u16,
        expanded: bool,
    ) -> RigPoseTarget {
        self.greeting_cooldown = (self.greeting_cooldown - dt).max(0.0);

        if self.phase_elapsed >= self.phase_duration {
            self.pick_next_action(pill_w, local_hour, local_minute, expanded);
        }

        let t = clamp01(self.phase_elapsed / self.phase_duration.max(0.01));
        let clk = self.idle_clock;
        let mut pose = RigPoseTarget::default();

        // Keep greeting smoothly faded in/out only during WaveGreet
        if !matches!(self.action, ActionKind::WaveGreet { .. }) {
            self.greeting_text = None;
            self.greeting_alpha = 0.0;
            self.greeting_slide_x = 0.0;
        }

        match self.action {
            ActionKind::IdleBreathe => {
                let half_roam = roam_half_limit(pill_w);
                self.anchor_x = self.anchor_x.clamp(-half_roam, half_roam);
                let breath = (clk * 2.3).sin();
                pose.body_x = self.anchor_x;
                pose.body_y = breath * 1.15;
                pose.body_rot = (clk * 1.15).sin() * 0.04;
                pose.body_sx = 1.0 + breath * 0.025;
                pose.body_sy = 1.0 - breath * 0.025;
                pose.gaze_x = (clk * 0.65).sin() * 0.25;
                pose.left_hand = HandTarget {
                    dx: (clk * 1.6).cos() * 0.06,
                    dy: (clk * 2.3 + 0.9).sin() * 0.14,
                    rot: (clk * 1.6).sin() * 0.10,
                    ..Default::default()
                };
                pose.right_hand = HandTarget {
                    dx: -(clk * 1.6 + 0.5).cos() * 0.06,
                    dy: (clk * 2.3 + 2.1).sin() * 0.14,
                    rot: -(clk * 1.6 + 0.5).sin() * 0.10,
                    ..Default::default()
                };
            }
            ActionKind::Wander { from_x, to_x } => {
                let ease = smoothstep(0.0, 1.0, t);
                let dist = to_x - from_x;
                let dir = if dist >= 0.0 { 1.0 } else { -1.0 };
                let steps = (dist.abs() / 16.0).clamp(2.0, 5.0).round();
                let hop_phase = t * steps * PI;
                let hop = hop_phase.sin().abs();
                let step_alt = (t * steps * PI).sin();

                pose.body_x = lerp(from_x, to_x, ease);
                self.anchor_x = pose.body_x;
                pose.body_y = -hop * 2.9 + 0.5;
                let move_env = (t * PI).sin();
                pose.body_rot = dir * 0.13 * move_env;
                pose.body_sx = 1.0 - 0.07 * hop;
                pose.body_sy = 1.0 + 0.08 * hop;
                pose.gaze_x = dir * 0.72 * move_env;
                pose.left_hand = HandTarget {
                    dx: step_alt * 0.14 * move_env,
                    dy: -0.20 * hop + step_alt * 0.16 * move_env,
                    rot: step_alt * 0.25 * move_env,
                    ..Default::default()
                };
                pose.right_hand = HandTarget {
                    dx: -step_alt * 0.14 * move_env,
                    dy: -0.20 * hop - step_alt * 0.16 * move_env,
                    rot: -step_alt * 0.25 * move_env,
                    ..Default::default()
                };
            }
            ActionKind::WaveGreet { from_x, to_x } => {
                // Smoothly scoot to left greeting slot during first 16% of action, then wave enthusiastically!
                let move_u = smoothstep(0.0, 0.18, t);
                let target_x = if expanded { to_x } else { -(pill_w * 0.5 - 22.5).max(0.0) };
                pose.body_x = lerp(from_x, target_x, move_u);
                self.anchor_x = pose.body_x;

                let wave_env = smoothstep(0.10, 0.22, t) * (1.0 - smoothstep(0.84, 0.96, t));
                let wave = (self.phase_elapsed * 10.5).sin();
                let bounce = (self.phase_elapsed * 5.25).sin().abs();

                pose.body_y = -bounce * 1.45 * wave_env + (clk * 2.2).sin() * 0.5;
                pose.body_rot = -0.08 * wave_env + wave * 0.03 * wave_env;
                pose.body_sx = 1.0 - 0.03 * bounce * wave_env;
                pose.body_sy = 1.0 + 0.04 * bounce * wave_env;
                pose.gaze_x = 0.35 * wave_env;
                pose.left_hand = HandTarget {
                    dx: -0.05 * wave_env,
                    dy: 0.08 * wave_env + (clk * 3.0).sin() * 0.08,
                    ..Default::default()
                };
                pose.right_hand = HandTarget {
                    dx: (0.14 + wave * 0.20) * wave_env,
                    dy: (-0.76 + wave.abs() * 0.08) * wave_env,
                    rot: (0.35 + wave * 0.42) * wave_env,
                    ..Default::default()
                };

                // Greeting text fade & subtle slide-in
                let fade_in = smoothstep(0.10, 0.24, t);
                let fade_out = 1.0 - smoothstep(0.84, 0.98, t);
                self.greeting_alpha = (fade_in * fade_out).clamp(0.0, 1.0);
                self.greeting_slide_x = (1.0 - fade_in) * 5.0;
            }
            ActionKind::JoyJump => {
                // Two energetic joyful hops with hands pumping up!
                let hop_u = (t * 2.0).fract();
                let env = 1.0 - smoothstep(0.88, 1.0, t);
                let (y, sx, sy, hand_y) = if hop_u < 0.22 {
                    let u = hop_u / 0.22;
                    let s = (u * PI).sin();
                    (1.8 * s, 1.0 + 0.16 * s, 1.0 - 0.14 * s, 0.22 * s)
                } else if hop_u < 0.78 {
                    let u = (hop_u - 0.22) / 0.56;
                    let arc = (u * PI).sin();
                    (-4.8 * arc, 1.0 - 0.12 * arc, 1.0 + 0.15 * arc, -0.82 * arc)
                } else {
                    let u = (hop_u - 0.78) / 0.22;
                    let s = (u * PI).sin();
                    (1.6 * s, 1.0 + 0.14 * s, 1.0 - 0.12 * s, 0.16 * s)
                };
                pose.body_x = self.anchor_x;
                pose.body_y = y * env;
                pose.body_rot = (t * PI * 4.0).sin() * 0.07 * env;
                pose.body_sx = lerp(1.0, sx, env);
                pose.body_sy = lerp(1.0, sy, env);
                pose.left_hand = HandTarget {
                    dx: -0.14 * env,
                    dy: hand_y * env,
                    rot: -0.35 * env,
                    ..Default::default()
                };
                pose.right_hand = HandTarget {
                    dx: 0.14 * env,
                    dy: hand_y * env,
                    rot: 0.35 * env,
                    ..Default::default()
                };
            }
            ActionKind::AngryStomp => {
                // Grumpy trembling + two stubby angry stomps + shaking fists!
                let env = smoothstep(0.0, 0.12, t) * (1.0 - smoothstep(0.86, 1.0, t));
                let shake = (self.phase_elapsed * 40.0).sin() * 0.75 * env;
                let stomp = (t * PI * 4.0).sin().abs();
                let fist = (self.phase_elapsed * 16.0).sin();

                pose.body_x = self.anchor_x + shake;
                pose.body_y = -stomp * 1.8 * env + 0.8 * env;
                pose.body_rot = (self.phase_elapsed * 16.0).cos() * 0.06 * env;
                pose.body_sx = 1.0 + 0.08 * (1.0 - stomp) * env;
                pose.body_sy = 1.0 - 0.07 * (1.0 - stomp) * env;
                pose.left_hand = HandTarget {
                    dx: 0.08 * env,
                    dy: (-0.22 + fist * 0.28) * env,
                    rot: 0.25 * fist * env,
                    ..Default::default()
                };
                pose.right_hand = HandTarget {
                    dx: -0.08 * env,
                    dy: (-0.22 - fist * 0.28) * env,
                    rot: -0.25 * fist * env,
                    ..Default::default()
                };
            }
            ActionKind::SadSigh => {
                let env = smoothstep(0.0, 0.18, t) * (1.0 - smoothstep(0.82, 1.0, t));
                let sigh = (t * PI * 2.0).sin();
                pose.body_x = self.anchor_x;
                pose.body_y = (1.7 + sigh * 0.6) * env;
                pose.body_rot = -0.08 * env;
                pose.body_sx = 1.0 + 0.05 * env;
                pose.body_sy = 1.0 - 0.07 * env;
                pose.gaze_y = 0.45 * env;
                pose.left_hand = HandTarget {
                    dx: 0.08 * env,
                    dy: (0.34 + sigh * 0.06) * env,
                    rot: 0.18 * env,
                    ..Default::default()
                };
                pose.right_hand = HandTarget {
                    dx: -0.08 * env,
                    dy: (0.34 + sigh * 0.06) * env,
                    rot: -0.18 * env,
                    ..Default::default()
                };
            }
            ActionKind::CuriousLook => {
                let env = smoothstep(0.0, 0.15, t) * (1.0 - smoothstep(0.85, 1.0, t));
                let look = (t * PI * 2.0).sin();
                pose.body_x = self.anchor_x;
                pose.body_y = (clk * 2.0).sin() * 0.7;
                pose.body_rot = look * 0.17 * env;
                pose.gaze_x = look * 0.80 * env;
                pose.gaze_y = -0.20 * env;
                pose.left_hand = HandTarget {
                    dx: 0.10 * env,
                    dy: -0.12 * env,
                    ..Default::default()
                };
                pose.right_hand = HandTarget {
                    dx: -0.20 * env,
                    dy: -0.26 * env,
                    rot: -0.25 * env,
                    ..Default::default()
                };
            }
            ActionKind::SleepyDoze => {
                let env = smoothstep(0.0, 0.18, t) * (1.0 - smoothstep(0.85, 1.0, t));
                let slow_breath = (self.phase_elapsed * 1.5).sin();
                // Gentle head droop with a tiny cute mid-nap startle recovery around t = 0.62
                let jolt = if (0.58..0.68).contains(&t) {
                    -((t - 0.58) / 0.10 * PI).sin() * 1.8
                } else {
                    0.0
                };
                let droop = smoothstep(0.10, 0.56, t) * (1.0 - smoothstep(0.56, 0.64, t))
                    + smoothstep(0.68, 0.90, t) * 0.6;
                pose.body_x = self.anchor_x;
                pose.body_y = (1.1 + slow_breath * 0.55) * env + jolt;
                pose.body_rot = (0.14 * droop + slow_breath * 0.04) * env;
                pose.body_sx = 1.0 + slow_breath * 0.035 * env;
                pose.body_sy = 1.0 - slow_breath * 0.035 * env;
                pose.left_hand = HandTarget {
                    dy: (0.28 + slow_breath * 0.08) * env,
                    ..Default::default()
                };
                pose.right_hand = HandTarget {
                    dy: (0.28 + slow_breath * 0.08) * env,
                    ..Default::default()
                };
            }
            ActionKind::ShyWiggle => {
                let env = smoothstep(0.0, 0.16, t) * (1.0 - smoothstep(0.84, 1.0, t));
                let wiggle = (self.phase_elapsed * 4.8).sin();
                pose.body_x = self.anchor_x + wiggle * 1.2 * env;
                pose.body_y = wiggle.abs() * 0.55 * env;
                pose.body_rot = wiggle * 0.12 * env;
                pose.gaze_x = 0.55 * env;
                pose.gaze_y = 0.15 * env;
                pose.left_hand = HandTarget {
                    dx: 0.22 * env,
                    dy: (-0.16 + wiggle * 0.09) * env,
                    ..Default::default()
                };
                pose.right_hand = HandTarget {
                    dx: -0.22 * env,
                    dy: (-0.16 - wiggle * 0.09) * env,
                    ..Default::default()
                };
            }
            ActionKind::SpeechlessFreeze => {
                let env = smoothstep(0.0, 0.14, t) * (1.0 - smoothstep(0.86, 1.0, t));
                pose.body_x = self.anchor_x;
                pose.body_y = 0.8 * env;
                pose.body_rot = -0.06 * env;
                pose.body_sx = 1.02 * env + (1.0 - env);
                pose.body_sy = 0.98 * env + (1.0 - env);
                pose.gaze_x = -0.35 * env;
                pose.left_hand = HandTarget { dy: 0.22 * env, ..Default::default() };
                pose.right_hand = HandTarget { dy: 0.22 * env, ..Default::default() };
            }
            ActionKind::SmugGroove => {
                let env = smoothstep(0.0, 0.15, t) * (1.0 - smoothstep(0.85, 1.0, t));
                let groove = (self.phase_elapsed * 5.2).sin();
                let beat = (self.phase_elapsed * 5.2).cos().abs();
                pose.body_x = self.anchor_x + groove * 2.2 * env;
                pose.body_y = -beat * 1.2 * env;
                pose.body_rot = groove * 0.11 * env;
                pose.gaze_x = -groove * 0.35 * env;
                pose.left_hand = HandTarget {
                    dx: -0.06 * env,
                    dy: (-0.15 + groove * 0.26) * env,
                    rot: groove * 0.25 * env,
                    ..Default::default()
                };
                pose.right_hand = HandTarget {
                    dx: 0.06 * env,
                    dy: (-0.15 - groove * 0.26) * env,
                    rot: -groove * 0.25 * env,
                    ..Default::default()
                };
            }
        }

        pose
    }

    fn pick_next_action(
        &mut self,
        pill_w: f32,
        local_hour: u16,
        local_minute: u16,
        expanded: bool,
    ) {
        self.phase_elapsed = 0.0;
        let half_roam = roam_half_limit(pill_w);

        // Greet promptly once right after entering, then periodically (~32..58s)
        let should_greet = !self.greeted_since_enter || self.greeting_cooldown <= 0.0;
        if should_greet {
            self.greeted_since_enter = true;
            self.greeting_cooldown = self.rng.range(34.0, 58.0);
            let greeting = self.pick_greeting(local_hour, local_minute);
            self.greeting_text = Some(greeting);
            self.greeting_alpha = 0.0;
            self.greeting_slide_x = 5.0;
            let to_x = if expanded { 0.0 } else { -(pill_w * 0.5 - 22.5).max(0.0) };
            self.action = ActionKind::WaveGreet {
                from_x: self.anchor_x,
                to_x,
            };
            self.phase_duration = 3.7;
            self.last_action_tag = 2;
            let greet_expr = match self.rng.index(3) {
                0 => Expression::Happy,
                1 => Expression::BigSmile,
                _ => Expression::Sparkle,
            };
            self.expr.set(greet_expr);
            return;
        }

        // Choose a varied next action (avoid repeating the exact previous action tag)
        let mut choice = self.rng.index(11) as u8;
        if choice == self.last_action_tag || choice == 2 {
            choice = (choice + 1 + (self.rng.index(3) as u8)) % 11;
            if choice == 2 {
                choice = 1;
            }
        }
        self.last_action_tag = choice;

        match choice {
            // Calm breathing / standard prototype or cozy resting face
            0 => {
                self.action = ActionKind::IdleBreathe;
                self.phase_duration = self.rng.range(2.2, 3.8);
                let expr = match self.rng.index(4) {
                    0 | 1 => Expression::Neutral,
                    2 => Expression::Happy,
                    _ => Expression::Smug,
                };
                self.expr.set(expr);
            }
            // Roam left/right inside the pill! (weighted nicely so Xiaoyu moves around often)
            1 | 10 => {
                let mut target_x = self.rng.range(-half_roam, half_roam);
                if (target_x - self.anchor_x).abs() < 16.0 {
                    target_x = if self.anchor_x >= 0.0 {
                        -half_roam * self.rng.range(0.45, 0.95)
                    } else {
                        half_roam * self.rng.range(0.45, 0.95)
                    };
                }
                let dist = (target_x - self.anchor_x).abs();
                self.action = ActionKind::Wander {
                    from_x: self.anchor_x,
                    to_x: target_x,
                };
                self.phase_duration = (0.85 + dist / 38.0).clamp(1.0, 2.2);
                let expr = match self.rng.index(4) {
                    0 => Expression::Neutral,
                    1 => Expression::Happy,
                    2 => Expression::Smug,
                    _ => Expression::Curious,
                };
                self.expr.set(expr);
            }
            3 => {
                self.action = ActionKind::JoyJump;
                self.phase_duration = 2.1;
                let expr = match self.rng.index(3) {
                    0 => Expression::BigSmile,
                    1 => Expression::Sparkle,
                    _ => Expression::Playful,
                };
                self.expr.set(expr);
            }
            4 => {
                self.action = ActionKind::AngryStomp;
                self.phase_duration = 2.5;
                self.expr.set(Expression::Angry);
            }
            5 => {
                self.action = ActionKind::SadSigh;
                self.phase_duration = 3.2;
                self.expr.set(Expression::Sad);
            }
            6 => {
                self.action = ActionKind::CuriousLook;
                self.phase_duration = 2.7;
                self.expr.set(Expression::Curious);
            }
            7 => {
                self.action = ActionKind::SleepyDoze;
                self.phase_duration = 3.8;
                self.expr.set(Expression::Sleepy);
            }
            8 => {
                self.action = ActionKind::ShyWiggle;
                self.phase_duration = 2.6;
                let expr = if self.rng.unit() < 0.55 {
                    Expression::Shy
                } else {
                    Expression::Love
                };
                self.expr.set(expr);
            }
            9 => {
                self.action = ActionKind::SpeechlessFreeze;
                self.phase_duration = 2.5;
                self.expr.set(Expression::Speechless);
            }
            _ => {
                self.action = ActionKind::SmugGroove;
                self.phase_duration = 2.5;
                self.expr.set(Expression::Smug);
            }
        }
    }

    fn pick_greeting(&mut self, hour: u16, minute: u16) -> &'static str {
        let mins = hour * 60 + minute;
        let pool: &[&'static str] = if (5 * 60..9 * 60).contains(&mins) {
            &[
                "早上好呀~",
                "早安，元气满满！",
                "新的一天加油哦~",
                "嗨，小雨来陪你啦",
            ]
        } else if (9 * 60..11 * 60 + 30).contains(&mins) {
            &[
                "上午好呀~",
                "今天也要开心哦",
                "嗨~ 小雨在这里",
                "忙碌也要记得喝水~",
            ]
        } else if (11 * 60 + 30..13 * 60 + 30).contains(&mins) {
            &[
                "中午好，记得吃饭~",
                "午休一下吧~",
                "干饭时间到啦！",
                "小雨陪你午休~",
            ]
        } else if (13 * 60 + 30..18 * 60).contains(&mins) {
            &[
                "下午好呀~",
                "喝口水休息一下吧",
                "加油，小雨在呢~",
                "稍微伸个懒腰吧~",
            ]
        } else if (18 * 60..22 * 60).contains(&mins) {
            &[
                "晚上好呀~",
                "辛苦一天啦~",
                "放松一下吧~",
                "小雨给你比心~",
            ]
        } else {
            &[
                "夜深啦，早点休息~",
                "别熬太晚哦~",
                "晚安，祝你好梦~",
                "小雨陪你守夜呢~",
            ]
        };

        let mut idx = self.rng.index(pool.len());
        if idx == self.last_greeting_idx && pool.len() > 1 {
            idx = (idx + 1) % pool.len();
        }
        self.last_greeting_idx = idx;
        pool[idx]
    }
}

/// Computes the maximum safe horizontal roam half-width inside a pill of width `pill_w`
/// so both floating hands remain cleanly visible inside the capsule curve.
#[inline]
pub fn roam_half_limit(pill_w: f32) -> f32 {
    (pill_w * 0.5 - 23.0).max(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jump_scare_and_sneak_crawl_enter_from_clipped_outside_and_become_active() {
        for style in [
            EnterStyle::JumpScare,
            EnterStyle::SneakCrawl,
            EnterStyle::SlidePeek { from_left: true },
            EnterStyle::SlidePeek { from_left: false },
        ] {
            let mut ctrl = XiaoyuController::new(42);
            ctrl.start_enter_with_style(style, XIAOYU_COMPACT_REST_W);
            assert!(matches!(ctrl.lifecycle(), XiaoyuLifecycle::Entering(_)));

            for _ in 0..160 {
                ctrl.tick(1.0 / 60.0, XIAOYU_COMPACT_REST_W, 10, 0, false);
            }
            assert_eq!(ctrl.lifecycle(), XiaoyuLifecycle::Active);
            let limit = roam_half_limit(XIAOYU_COMPACT_REST_W) + 1.0;
            assert!(
                ctrl.body_x.abs() <= limit,
                "after entering with {:?}, body_x={} exceeded roam limit {}",
                style,
                ctrl.body_x,
                limit
            );
        }
    }

    #[test]
    fn exit_animations_finish_cleanly_to_hidden() {
        for style in [ExitStyle::LeapOut { to_right: true }, ExitStyle::SneakOut] {
            let mut ctrl = XiaoyuController::new(99);
            ctrl.start_enter_with_style(EnterStyle::JumpScare, XIAOYU_COMPACT_REST_W);
            for _ in 0..80 {
                ctrl.tick(1.0 / 60.0, XIAOYU_COMPACT_REST_W, 14, 30, false);
            }
            ctrl.start_exit_with_style(style);
            assert!(ctrl.is_exiting());

            for _ in 0..80 {
                ctrl.tick(1.0 / 60.0, XIAOYU_COMPACT_REST_W, 14, 30, false);
            }
            assert_eq!(ctrl.lifecycle(), XiaoyuLifecycle::Hidden);
            assert!(!ctrl.is_visible());
        }
    }

    #[test]
    fn active_director_triggers_greeting_and_cycles_diverse_expressions() {
        let mut ctrl = XiaoyuController::new(123456);
        ctrl.start_enter_with_style(EnterStyle::JumpScare, XIAOYU_COMPACT_REST_W);

        let mut saw_greeting = false;
        let mut seen_exprs = std::collections::HashSet::new();
        for _ in 0..(60 * 40) {
            ctrl.tick(1.0 / 60.0, XIAOYU_COMPACT_REST_W, 8, 15, false);
            if ctrl.active_greeting().is_some() {
                saw_greeting = true;
            }
            seen_exprs.insert(ctrl.current_expression());
        }
        assert!(saw_greeting, "Xiaoyu should greet the user after entering");
        assert!(
            seen_exprs.len() >= 5,
            "expected rich expression variety over 40s, saw only {:?}",
            seen_exprs
        );
    }
}
