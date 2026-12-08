use std::f32::consts::PI;

use crate::physics::{clamp01, lerp, smoothstep};
use crate::xiaoyu::expression::{Expression, ExpressionState};
use crate::xiaoyu::rig::{HandTarget, RigPoseTarget, SolvedRig, XiaoyuRig};

/// Compact resting pill dimensions for Xiaoyu Assistant (sleek 28dp height matching media compact).
pub const XIAOYU_COMPACT_REST_W: f32 = 124.0;
pub const XIAOYU_COMPACT_H: f32 = crate::island::COMPACT_PILL_H;
pub const XIAOYU_EXPANDED_H: f32 = 72.0;
pub const XIAOYU_COMPACT_UNIT_DIP: f32 = 8.4;
pub const XIAOYU_EXPANDED_UNIT_DIP: f32 = 13.4;

/// Seconds of no user interaction with the Dynamic Island before Xiaoyu curls up to sleep.
pub const INACTIVITY_SLEEP_SECS: f32 = 60.0;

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PetMood {
    Calm,
    Cheerful,
    Curious,
    Playful,
    Pouty,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WakeFollowUp {
    None,
    StretchThenChat,
    ChatNow,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ActionKind {
    IdleBreathe,
    Wander { from_x: f32, to_x: f32 },
    WaveGreet { from_x: f32 },
    JoyJump,
    AngryStomp,
    SadSigh,
    CuriousLook,
    DeepSleep,
    WakeYawn,
    Stretch,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum XiaoyuChatWave {
    None,
    /// Per-character spring wave rising in (`elapsed` in seconds from wave start).
    Entering,
    /// Fully settled crisp reading hold.
    Holding,
    /// Per-character C1 wave peeling upward out (`elapsed` in seconds from exit start).
    Exiting,
}

/// Snapshot passed to `IslandRenderer` for zero-allocation GPU drawing.
/// Represents ONE single continuous Xiaoyu across compact, morphing, and expanded states.
#[derive(Debug, Clone, Copy)]
pub struct XiaoyuFrame<'a> {
    pub visible: bool,
    pub rig: SolvedRig,
    pub expression: Expression,
    pub eye_openness: f32,
    pub vfx_time: f32,
    pub vfx_pop: f32,
    pub greeting: Option<&'a str>,
    pub expanded_greeting: Option<&'a str>,
    pub chat_wave: XiaoyuChatWave,
    pub chat_wave_elapsed: f32,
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
/// - Drives the 3-node skeletal rig (`XiaoyuRig`) + 15-expression system (`ExpressionState`)
/// - Simulates organic mood inertia, 1-minute inactivity sleep -> wake yawn -> stretch -> chat
/// - Coordinates time-of-day greetings & continuous periodic companionship chatting
pub struct XiaoyuController {
    agent: super::agent::OfflineAgent,
    context_text: String,
    context_active: bool,
    context_expanded: String,
    context_requested: bool,
    context_checked_chat: bool,
    lifecycle: XiaoyuLifecycle,
    rig: XiaoyuRig,
    expr: ExpressionState,
    rng: TinyRng,

    // Current body position in COMPACT pill-local DIPs (`x=0` center, `y=0` vertical center)
    anchor_x: f32,
    body_x: f32,
    body_y: f32,
    phase_elapsed: f32,
    phase_duration: f32,

    // Active behavior choreography + organic mood inertia
    action: ActionKind,
    mood: PetMood,
    mood_timer: f32,
    consecutive_active_emotes: u8,
    last_emote_tag: u8,
    idle_clock: f32,
    glance_target: f32,
    glance_timer: f32,

    // 1-minute inactivity sleep & wake-up sequence
    no_interaction_secs: f32,
    wake_follow_up: WakeFollowUp,
    woke_from_sleep_chat: bool,

    // Greeting & continuous chat state (synchronized with pill width & per-character wave)
    greeting_text: Option<&'static str>,
    expanded_greeting_text: Option<&'static str>,
    last_expanded_idx: usize,
    chat_wave: XiaoyuChatWave,
    chat_wave_elapsed: f32,
    pill_wants_chat_width: bool,
    chat_left_pin: f32,
    chat_cooldown: f32,
    greeted_since_enter: bool,
    last_chat_hash: u64,
}

impl XiaoyuController {
    pub fn new(seed: u64) -> Self {
        Self {
            agent: super::agent::OfflineAgent::default(),
            context_text:String::new(), context_active:false,
            context_expanded:String::new(),context_requested:false,context_checked_chat:false,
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
            mood: PetMood::Calm,
            mood_timer: 28.0,
            consecutive_active_emotes: 0,
            last_emote_tag: 0,
            idle_clock: 0.0,
            glance_target: 0.0,
            glance_timer: 2.5,
            no_interaction_secs: 0.0,
            wake_follow_up: WakeFollowUp::None,
            woke_from_sleep_chat: false,
            greeting_text: None,
            expanded_greeting_text: None,
            last_expanded_idx: usize::MAX,
            chat_wave: XiaoyuChatWave::None,
            chat_wave_elapsed: 0.0,
            pill_wants_chat_width: false,
            chat_left_pin: 0.0,
            chat_cooldown: 1.2,
            greeted_since_enter: false,
            last_chat_hash: 0,
        }
    }

    #[cfg(test)]
    pub fn lifecycle(&self) -> XiaoyuLifecycle {
        self.lifecycle
    }

    #[cfg(test)]
    pub fn current_action(&self) -> ActionKind {
        self.action
    }

    pub fn is_visible(&self) -> bool {
        self.lifecycle != XiaoyuLifecycle::Hidden
    }

    pub fn is_exiting(&self) -> bool {
        matches!(self.lifecycle, XiaoyuLifecycle::Exiting(_))
    }

    pub fn current_expression(&self) -> Expression {
        self.expr.current
    }

    pub fn active_greeting(&self) -> Option<&str> {
        self.greeting_text.map(|text| if self.context_active { self.context_text.as_str() } else { text })
    }

    pub fn expanded_greeting(&self) -> Option<&str> {
        if !self.context_expanded.is_empty() { return Some(&self.context_expanded); }
        self.expanded_greeting_text
    }

    /// Called when the user expands or collapses the Dynamic Island while Xiaoyu is active.
    /// Picks a fresh personal greeting when expanded ("Hi~ 还忙吗？", "你总算来看我啦~", etc.).
    pub fn on_expanded_changed(&mut self, expanded: bool) {
        self.notify_user_activity();
        self.context_expanded.clear();
        self.context_requested=expanded;
        if !expanded {
            self.expanded_greeting_text = None;
        self.context_expanded.clear();
        self.context_requested=false;
            return;
        }
        if !self.is_visible() || self.is_exiting() {
            return;
        }
        const EXPANDED_GREET_POOL: &[(&str, Expression)] = &[
            ("Hi~ 还忙吗？", Expression::Happy),
            ("你总算来看我啦~", Expression::BigSmile),
            ("嘿嘿，近距离看看小雨嘛~", Expression::Sparkle),
            ("嗨呀~ 找小雨有什么事吗？", Expression::Curious),
            ("终于点开我啦，想你了呢~", Expression::Love),
            ("Hi~ 累了就歇一会儿吧", Expression::Happy),
            ("哇，见到你真开心！", Expression::BigSmile),
            ("小雨一直在等你展开呢~", Expression::Shy),
            ("嗨~ 今天过得顺心吗？", Expression::Curious),
            ("来啦来啦，小雨随时待命~", Expression::Playful),
        ];
        let mut idx = self.rng.index(EXPANDED_GREET_POOL.len());
        if idx == self.last_expanded_idx && EXPANDED_GREET_POOL.len() > 1 {
            idx = (idx + 1) % EXPANDED_GREET_POOL.len();
        }
        self.last_expanded_idx = idx;
        let (msg, expr) = EXPANDED_GREET_POOL[idx];
        self.expanded_greeting_text = Some(msg);
        if self.lifecycle == XiaoyuLifecycle::Active && self.action != ActionKind::WakeYawn {
            self.expr.set(expr);
        }
    }

    /// Invoked from the existing animation tick, but decisions run only at a chat
    /// boundary or in response to expansion. No per-frame fact clones/allocations.
    pub fn offer_context(&mut self, context:&super::agent::AgentContext<'_>) {
        use super::agent::{DecisionProvider,Trigger};
        if self.lifecycle!=XiaoyuLifecycle::Active {return;}
        let asked=self.context_requested;
        let ready= !matches!(self.action,ActionKind::DeepSleep|ActionKind::WakeYawn|ActionKind::Stretch|ActionKind::WaveGreet{..})
            && self.wake_follow_up==WakeFollowUp::None
            && (self.chat_cooldown<=0.0 || !self.greeted_since_enter)
            && self.action==ActionKind::IdleBreathe && self.phase_elapsed>=1.5;
        if !asked && (!ready || self.context_checked_chat) {return;}
        if !asked { self.context_checked_chat=true; }
        self.context_requested=false;
        if let Some(reply)=self.agent.decide(context,if asked {Trigger::Asked}else{Trigger::Ambient}) {
            if asked {
                self.context_expanded=reply.text;
                self.expr.set(reply.expression);
            } else {
                self.start_chat("",reply.expression);
                self.context_text=reply.text;
                self.phase_duration=(2.4+self.context_text.chars().count() as f32*0.13).clamp(4.65,7.5);
                self.context_active=true;
                self.chat_cooldown=self.rng.range(20.0,30.0);
                self.greeted_since_enter=true;
            }
        }
    }

    /// Greeting phrase that should currently hold the compact pill widened.
    /// Releases slightly after wave-out begins so pill contraction and character peel stay in sync.
    pub fn compact_width_greeting(&self) -> Option<&str> {
        if self.pill_wants_chat_width {
            self.active_greeting()
        } else {
            None
        }
    }

    /// True during snappy enter/exit leaps, brief per-character subtitle wave transitions,
    /// and left-rim pin glides so high-refresh monitors stay butter-smooth while settled
    /// states run on low-CPU 60/30 FPS timers.
    pub fn wants_high_refresh(&self, compact_speech_visible: bool) -> bool {
        match self.lifecycle {
            XiaoyuLifecycle::Entering(_) | XiaoyuLifecycle::Exiting(_) => true,
            XiaoyuLifecycle::Active => {
                compact_speech_visible && (matches!(
                    self.chat_wave,
                    XiaoyuChatWave::Entering | XiaoyuChatWave::Exiting
                ) || (self.chat_left_pin > 0.005 && self.chat_left_pin < 0.995))
            }
            XiaoyuLifecycle::Hidden => false,
        }
    }

    /// Notifies Xiaoyu that the user interacted with the island (hover, click, expand, collapse).
    /// Resets the 1-minute sleep timer and gently wakes Xiaoyu up if it was deep sleeping!
    pub fn notify_user_activity(&mut self) {
        self.no_interaction_secs = 0.0;
        if self.lifecycle == XiaoyuLifecycle::Active && self.action == ActionKind::DeepSleep {
            self.action = ActionKind::WakeYawn;
            self.phase_elapsed = 0.0;
            self.phase_duration = 2.0;
            self.wake_follow_up = WakeFollowUp::ChatNow;
            self.woke_from_sleep_chat = true;
            self.expr.set(Expression::Yawn);
        }
    }

    /// Immediately hides Xiaoyu without an exit animation (e.g. when media playback takes over the island).
    pub fn hide_immediately(&mut self) {
        self.lifecycle = XiaoyuLifecycle::Hidden;
        self.greeting_text = None;
        self.expanded_greeting_text = None;
        self.context_expanded.clear();
        self.context_requested=false;
        self.chat_wave = XiaoyuChatWave::None;
        self.chat_wave_elapsed = 0.0;
        self.pill_wants_chat_width = false;
        self.chat_left_pin = 0.0;
        self.greeted_since_enter = false;
        self.wake_follow_up = WakeFollowUp::None;
        self.woke_from_sleep_chat = false;
        self.no_interaction_secs = 0.0;
    }

    /// Starts a fresh entrance into the Dynamic Island (randomly picking JumpScare, SneakCrawl, or SlidePeek).
    pub fn start_enter(&mut self, compact_pill_w: f32) {
        let style = match self.rng.index(3) {
            0 => EnterStyle::JumpScare,
            1 => EnterStyle::SneakCrawl,
            _ => EnterStyle::SlidePeek {
                from_left: self.rng.unit() < 0.5,
            },
        };
        self.start_enter_with_style(style, compact_pill_w);
    }

    pub fn start_enter_with_style(&mut self, style: EnterStyle, compact_pill_w: f32) {
        let safe_w = compact_pill_w.clamp(XIAOYU_COMPACT_REST_W, 240.0);
        let half_roam = roam_half_limit(safe_w);
        self.lifecycle = XiaoyuLifecycle::Entering(style);
        self.phase_elapsed = 0.0;
        self.greeting_text = None;
        self.expanded_greeting_text = None;
        self.context_expanded.clear();
        self.context_requested=false;
        self.chat_wave = XiaoyuChatWave::None;
        self.chat_wave_elapsed = 0.0;
        self.pill_wants_chat_width = false;
        self.chat_left_pin = 0.0;
        self.greeted_since_enter = false;
        self.chat_cooldown = 1.0;
        self.no_interaction_secs = 0.0;
        self.wake_follow_up = WakeFollowUp::None;
        self.woke_from_sleep_chat = false;
        self.consecutive_active_emotes = 0;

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
                let start_x = dir * (safe_w * 0.5 + 22.0);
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
        self.anchor_x = self.body_x.clamp(
            -roam_half_limit(XIAOYU_COMPACT_REST_W),
            roam_half_limit(XIAOYU_COMPACT_REST_W),
        );
        self.phase_elapsed = 0.0;
        self.greeting_text = None;
        self.expanded_greeting_text = None;
        self.context_expanded.clear();
        self.context_requested=false;
        self.chat_wave = XiaoyuChatWave::None;
        self.chat_wave_elapsed = 0.0;
        self.pill_wants_chat_width = false;
        self.chat_left_pin = 0.0;
        self.wake_follow_up = WakeFollowUp::None;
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

    /// Advances choreography, rig springs, expressions, sleep cycle, and chatting by `dt` seconds.
    /// `compact_pill_w` MUST always be the COMPACT pill width (never expanded width!) so Xiaoyu
    /// never wanders outside the compact capsule on repeated expand/collapse.
    pub fn tick(
        &mut self,
        dt: f32,
        compact_pill_w: f32,
        local_hour: u16,
        local_minute: u16,
        expanded: bool,
    ) {
        if self.lifecycle == XiaoyuLifecycle::Hidden {
            return;
        }
        let dt = dt.clamp(0.0005, 0.05);
        let safe_compact_w = compact_pill_w.clamp(XIAOYU_COMPACT_REST_W, 260.0);
        self.idle_clock += dt;
        self.phase_elapsed += dt;

        // Track inactivity while island is un-expanded and Xiaoyu is awake
        if expanded {
            self.no_interaction_secs = 0.0;
        } else if self.lifecycle == XiaoyuLifecycle::Active
            && !matches!(
                self.action,
                ActionKind::DeepSleep | ActionKind::WakeYawn | ActionKind::Stretch
            )
        {
            self.no_interaction_secs += dt;
        }

        let rng_u = self.rng.unit();
        self.expr.update(dt, rng_u);

        let pose = match self.lifecycle {
            XiaoyuLifecycle::Hidden => return,
            XiaoyuLifecycle::Entering(style) => self.eval_entering(style, safe_compact_w),
            XiaoyuLifecycle::Active => {
                self.eval_active(dt, safe_compact_w, local_hour, local_minute, expanded)
            }
            XiaoyuLifecycle::Exiting(style) => self.eval_exiting(style, safe_compact_w),
        };

        self.body_x = pose.body_x;
        self.body_y = pose.body_y;

        let _ = self.rig.step_and_solve(dt, &pose, 0.0, 0.0, XIAOYU_COMPACT_UNIT_DIP);
    }

    /// Produces ONE unified, zero-allocation `XiaoyuFrame` smoothly interpolated across compact (`morph_t=0`)
    /// and expanded (`morph_t=1`) stages, strictly clamped inside the live pill during `Active` so repeated
    /// expand/collapse can never cause center flashing or edge clipping.
    #[allow(clippy::too_many_arguments)]
    pub fn frame_for_unified_morph(
        &self,
        pill_x: f32,
        pill_y: f32,
        pill_w: f32,
        pill_h: f32,
        morph_t: f32,
        side_stage: Option<(f32, bool)>,
    ) -> XiaoyuFrame<'_> {
        let p = smoothstep(0.0, 1.0, clamp01(morph_t));
        let unit_dip = if side_stage.is_some() {
            XIAOYU_COMPACT_UNIT_DIP
        } else {
            lerp(XIAOYU_COMPACT_UNIT_DIP, XIAOYU_EXPANDED_UNIT_DIP, p)
        };
        let y_scale = unit_dip / XIAOYU_COMPACT_UNIT_DIP;

        // Compact X strictly clamped to the live pill width during `Active` (Entering/Exiting
        // intentionally cross the clipped outer edge!).
        let compact_x = if self.lifecycle == XiaoyuLifecycle::Active {
            let live_limit = roam_half_limit(if side_stage.is_some() {
                XIAOYU_COMPACT_REST_W
            } else {
                pill_w
            });
            self.body_x.clamp(-live_limit, live_limit)
        } else {
            self.body_x
        };

        let (compact_center, compact_x) = if let Some((size, right)) = side_stage {
            let half = size.min(pill_w) * 0.5;
            let center = pill_x + if right { pill_w - half } else { half };
            // Map the compact stage into the square, preserving the distance
            // traveled offstage so entrances and exits still clear the clip.
            let rest_half = XIAOYU_COMPACT_REST_W * 0.5;
            let distance = compact_x.abs();
            let x = compact_x.signum()
                * (distance.min(rest_half) * (half / rest_half) + (distance - rest_half).max(0.0));
            (center, x)
        } else {
            (pill_x + pill_w * 0.5, compact_x)
        };
        let cx_roam = compact_center + compact_x;
        // During chat, smoothly pin Xiaoyu to the live left rim (`pill_x + 22.5`) so it rides
        // the pill width spring with zero jitter or edge-clamp fighting on entry and exit!
        let cx_left_pin = pill_x + 22.5;
        let chat_pin = if side_stage.is_some() {
            0.0
        } else {
            clamp01(self.chat_left_pin)
        };
        let cx_compact = lerp(cx_roam, cx_left_pin, chat_pin);
        let cy_compact = pill_y + pill_h * 0.5 + 0.5;

        // Expanded showcase stage on left of expanded idle card (40dp from left edge, generous room for hands+VFX)
        let stage_center = if side_stage.is_some() { 23.0 } else { 40.0 };
        let cx_expanded =
            pill_x + stage_center + compact_x * 0.08 * (1.0 - clamp01(self.chat_left_pin));
        let cy_expanded = pill_y + pill_h * 0.5 + 1.0;

        let origin_x = lerp(cx_compact, cx_expanded, p);
        let origin_y = lerp(cy_compact, cy_expanded, p);

        // Gently soften vertical offset slightly in expanded stage so tall leaps/stretches stay unclipped
        let body_y_scaled = if self.lifecycle == XiaoyuLifecycle::Active {
            (self.body_y * y_scale).clamp(-pill_h * 0.22, pill_h * 0.22)
        } else {
            self.body_y * y_scale
        };

        let solved = self.rig.solve_current(origin_x, origin_y, 0.0, body_y_scaled, unit_dip);
        XiaoyuFrame {
            visible: self.is_visible(),
            rig: solved,
            expression: self.expr.current,
            eye_openness: self.expr.eye_openness,
            vfx_time: self.expr.vfx_time,
            vfx_pop: self.expr.vfx_pop(),
            greeting: self.active_greeting(),
            expanded_greeting: self.expanded_greeting(),
            chat_wave: self.chat_wave,
            chat_wave_elapsed: self.chat_wave_elapsed,
        }
    }

    /// Stage-positioned frame helper used by unit tests and hardware GPU benchmark.
    #[cfg(test)]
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
            greeting: self.active_greeting(),
            expanded_greeting: self.expanded_greeting(),
            chat_wave: self.chat_wave,
            chat_wave_elapsed: self.chat_wave_elapsed,
        }
    }

    fn eval_entering(&mut self, style: EnterStyle, pill_w: f32) -> RigPoseTarget {
        let t = clamp01(self.phase_elapsed / self.phase_duration.max(0.01));
        let mut pose = RigPoseTarget::default();

        match style {
            EnterStyle::JumpScare => {
                pose.body_x = self.anchor_x;
                if t < 0.36 {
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
                    let u = smoothstep(0.0, 1.0, t / 0.34);
                    pose.body_y = lerp(25.0, 9.2, u);
                    pose.body_rot = (t * 20.0).sin() * 0.04;
                    pose.body_sx = 1.04;
                    pose.body_sy = 0.96;
                    pose.left_hand = HandTarget { dx: -0.04, dy: -0.34, rot: 0.15, ..Default::default() };
                    pose.right_hand = HandTarget { dx: 0.04, dy: -0.34, rot: -0.15, ..Default::default() };
                    self.expr.set(Expression::Curious);
                } else if t < 0.68 {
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
                    let u = (t - 0.68) / 0.32;
                    let arc = (u * PI).sin();
                    pose.body_y = lerp(9.2, 0.0, smoothstep(0.0, 0.85, u)) - arc * 4.5;
                    pose.body_sx = 1.0 - 0.10 * arc + smoothstep(0.75, 0.92, u) * (1.0 - u) * 0.35;
                    pose.body_sy = 1.0 + 0.12 * arc - smoothstep(0.75, 0.92, u) * (1.0 - u) * 0.35;
                    pose.left_hand = HandTarget { dx: -0.08 * arc, dy: -0.45 * arc, rot: -0.25 * arc, ..Default::default() };
                    pose.right_hand = HandTarget { dx: 0.08 * arc, dy: -0.45 * arc, rot: 0.25 * arc, ..Default::default() };
                    self.expr.set(Expression::Happy);
                }
            }
            EnterStyle::SlidePeek { from_left } => {
                let dir = if from_left { -1.0 } else { 1.0 };
                let start_x = dir * (pill_w * 0.5 + 22.0);
                let peek_x = dir * (pill_w * 0.5 - 8.5);
                if t < 0.42 {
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
                    pose.left_hand = HandTarget { dy: -0.25 * hop + swing * 0.14, ..Default::default() };
                    pose.right_hand = HandTarget { dy: -0.25 * hop - swing * 0.14, ..Default::default() };
                    self.expr.set(Expression::Happy);
                }
            }
        }

        if t >= 1.0 {
            self.lifecycle = XiaoyuLifecycle::Active;
            let limit = roam_half_limit(XIAOYU_COMPACT_REST_W);
            self.anchor_x = pose.body_x.clamp(-limit, limit);
            self.action = ActionKind::IdleBreathe;
            self.phase_elapsed = 0.0;
            self.phase_duration = 0.9;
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
                    let u = smoothstep(0.0, 1.0, t / 0.30);
                    pose.body_x = self.anchor_x;
                    pose.body_y = lerp(0.0, 3.2, u);
                    pose.body_sx = lerp(1.0, 1.22, u);
                    pose.body_sy = lerp(1.0, 0.78, u);
                    pose.body_rot = -dir * 0.08 * u;
                    pose.left_hand = HandTarget { dy: 0.24 * u, ..Default::default() };
                    pose.right_hand = HandTarget { dy: 0.24 * u, ..Default::default() };
                } else {
                    let u = (t - 0.30) / 0.70;
                    let ease = u * u;
                    pose.body_x = self.anchor_x + dir * (pill_w * 0.18) * u;
                    pose.body_y = lerp(3.2, -29.0, ease);
                    pose.body_sx = lerp(1.10, 0.82, u);
                    pose.body_sy = lerp(0.88, 1.24, u);
                    pose.body_rot = dir * 0.28 * u;
                    pose.left_hand = HandTarget { dx: -0.10 * u, dy: -0.75 * u, rot: -0.4 * u, ..Default::default() };
                    pose.right_hand = HandTarget { dx: 0.10 * u, dy: -0.75 * u, rot: 0.4 * u, ..Default::default() };
                }
            }
            ExitStyle::SneakOut => {
                pose.body_x = self.anchor_x;
                if t < 0.42 {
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
        _compact_pill_w: f32,
        local_hour: u16,
        local_minute: u16,
        expanded: bool,
    ) -> RigPoseTarget {
        // Slowly drift mood over 22..48s for believable human-like emotional continuity
        self.mood_timer -= dt;
        if self.mood_timer <= 0.0 {
            self.mood_timer = self.rng.range(24.0, 48.0);
            self.mood = match self.rng.index(10) {
                0..=3 => PetMood::Calm,
                4..=5 => PetMood::Cheerful,
                6..=7 => PetMood::Curious,
                8 => PetMood::Playful,
                _ => PetMood::Pouty,
            };
        }

        // Countdown chat cooldown while awake (pauses while sleeping)
        if !matches!(self.action, ActionKind::DeepSleep) {
            self.chat_cooldown = (self.chat_cooldown - dt).max(0.0);
        }

        // Subtle organic gaze wander during calm breathing
        self.glance_timer -= dt;
        if self.glance_timer <= 0.0 {
            self.glance_timer = self.rng.range(1.6, 4.2);
            let r = self.rng.unit();
            self.glance_target = if r < 0.45 {
                0.0
            } else if r < 0.72 {
                self.rng.range(-0.68, -0.22)
            } else {
                self.rng.range(0.22, 0.68)
            };
        }

        // Trigger 1-minute inactivity sleep gracefully once current action settles
        if self.no_interaction_secs >= INACTIVITY_SLEEP_SECS
            && !expanded
            && self.action == ActionKind::IdleBreathe
            && self.phase_elapsed >= 1.5
        {
            self.enter_deep_sleep();
        } else if self.phase_elapsed >= self.phase_duration {
            self.pick_next_action(_compact_pill_w, local_hour, local_minute, expanded);
        }

        let t = clamp01(self.phase_elapsed / self.phase_duration.max(0.01));
        let clk = self.idle_clock;
        let rest_limit = roam_half_limit(XIAOYU_COMPACT_REST_W);
        let mut pose = RigPoseTarget::default();

        if !matches!(self.action, ActionKind::WaveGreet { .. }) {
            self.greeting_text = None;
            self.chat_wave = XiaoyuChatWave::None;
            self.chat_wave_elapsed = 0.0;
            self.pill_wants_chat_width = false;
            self.chat_left_pin = 0.0;
        }

        match self.action {
            ActionKind::IdleBreathe => {
                self.anchor_x = self.anchor_x.clamp(-rest_limit, rest_limit);
                let breath = (clk * 1.9).sin();
                pose.body_x = self.anchor_x;
                pose.body_y = breath * 0.95;
                pose.body_rot = (clk * 0.85).sin() * 0.032 + self.glance_target * 0.04;
                pose.body_sx = 1.0 + breath * 0.022;
                pose.body_sy = 1.0 - breath * 0.022;
                pose.gaze_x = self.glance_target;
                pose.left_hand = HandTarget {
                    dx: (clk * 1.35).cos() * 0.05,
                    dy: (clk * 1.9 + 0.9).sin() * 0.12,
                    rot: (clk * 1.35).sin() * 0.08,
                    ..Default::default()
                };
                pose.right_hand = HandTarget {
                    dx: -(clk * 1.35 + 0.5).cos() * 0.05,
                    dy: (clk * 1.9 + 2.1).sin() * 0.12,
                    rot: -(clk * 1.35 + 0.5).sin() * 0.08,
                    ..Default::default()
                };
            }
            ActionKind::Wander { from_x, to_x } => {
                let ease = smoothstep(0.0, 1.0, t);
                let dist = to_x - from_x;
                let dir = if dist >= 0.0 { 1.0 } else { -1.0 };
                let steps = (dist.abs() / 16.0).clamp(2.0, 4.0).round();
                let hop_phase = t * steps * PI;
                let hop = hop_phase.sin().abs();
                let step_alt = (t * steps * PI).sin();

                pose.body_x = lerp(from_x, to_x, ease).clamp(-rest_limit, rest_limit);
                self.anchor_x = pose.body_x;
                pose.body_y = -hop * 2.5 + 0.4;
                let move_env = (t * PI).sin();
                pose.body_rot = dir * 0.12 * move_env;
                pose.body_sx = 1.0 - 0.06 * hop;
                pose.body_sy = 1.0 + 0.07 * hop;
                pose.gaze_x = dir * 0.68 * move_env;
                pose.left_hand = HandTarget {
                    dx: step_alt * 0.13 * move_env,
                    dy: -0.18 * hop + step_alt * 0.14 * move_env,
                    rot: step_alt * 0.22 * move_env,
                    ..Default::default()
                };
                pose.right_hand = HandTarget {
                    dx: -step_alt * 0.13 * move_env,
                    dy: -0.18 * hop - step_alt * 0.14 * move_env,
                    rot: -step_alt * 0.22 * move_env,
                    ..Default::default()
                };
            }
            ActionKind::WaveGreet { from_x } => {
                // Choreographed timeline (total ~4.65s):
                // 0.00..0.28s: pill springs open & Xiaoyu glides onto left rim (`chat_left_pin: 0 -> 1`)
                // 0.08..0.82s: per-character spring wave rises in left-to-right (`XiaoyuChatWave::Entering`)
                // 0.82..3.75s: crisp reading hold (`XiaoyuChatWave::Holding`) while Xiaoyu waves
                // 3.75..4.20s: per-character wave peels upward out (`XiaoyuChatWave::Exiting`)
                // 3.92..4.65s: pill contracts smoothly back to 124dp in sync while `chat_left_pin: 1 -> 0`
                //              glides Xiaoyu cleanly into its resting `anchor_x` (ZERO jump or stutter!)
                let e = self.phase_elapsed;
                let dur = self.phase_duration;
                let exit_start = (dur - 0.90).max(2.4);
                let shrink_start = exit_start + 0.16;

                let pin_in = smoothstep(0.0, 0.42, e);
                let pin_out = 1.0 - smoothstep(shrink_start, dur, e);
                self.chat_left_pin = (pin_in * pin_out).clamp(0.0, 1.0);
                self.pill_wants_chat_width = e < shrink_start;

                // Keep resting `body_x` gently moving from `from_x` to a cozy centered return spot
                let return_x = (from_x * 0.45).clamp(-rest_limit * 0.65, rest_limit * 0.65);
                pose.body_x = lerp(from_x, return_x, smoothstep(0.0, dur, e));
                self.anchor_x = pose.body_x;

                // Drive per-character wave phase cleanly
                const WAVE_IN_START: f32 = 0.08;
                const WAVE_IN_SETTLE: f32 = 0.84;
                const WAVE_OUT_DUR: f32 = 0.44;
                if e < WAVE_IN_START {
                    self.chat_wave = XiaoyuChatWave::Entering;
                    self.chat_wave_elapsed = 0.0;
                } else if e < WAVE_IN_SETTLE {
                    self.chat_wave = XiaoyuChatWave::Entering;
                    self.chat_wave_elapsed = e - WAVE_IN_START;
                } else if e < exit_start {
                    self.chat_wave = XiaoyuChatWave::Holding;
                    self.chat_wave_elapsed = 1.0;
                } else if e < exit_start + WAVE_OUT_DUR {
                    self.chat_wave = XiaoyuChatWave::Exiting;
                    self.chat_wave_elapsed = e - exit_start;
                } else {
                    self.chat_wave = XiaoyuChatWave::None;
                    self.chat_wave_elapsed = WAVE_OUT_DUR;
                    self.greeting_text = None;
                }

                let wave_env = smoothstep(0.10, 0.26, e) * (1.0 - smoothstep(exit_start, shrink_start + 0.25, e));
                let wave = (e * 9.5).sin();
                let bounce = (e * 4.75).sin().abs();

                pose.body_y = -bounce * 1.20 * wave_env + (clk * 2.0).sin() * 0.45;
                pose.body_rot = -0.07 * wave_env + wave * 0.025 * wave_env;
                pose.body_sx = 1.0 - 0.025 * bounce * wave_env;
                pose.body_sy = 1.0 + 0.035 * bounce * wave_env;
                pose.gaze_x = 0.38 * wave_env;
                pose.left_hand = HandTarget {
                    dx: -0.05 * wave_env,
                    dy: 0.08 * wave_env + (clk * 2.6).sin() * 0.07,
                    ..Default::default()
                };
                pose.right_hand = HandTarget {
                    dx: (0.14 + wave * 0.18) * wave_env,
                    dy: (-0.74 + wave.abs() * 0.08) * wave_env,
                    rot: (0.34 + wave * 0.38) * wave_env,
                    ..Default::default()
                };
            }
            ActionKind::DeepSleep => {
                // Cozy deep breathing sleep after 1 minute of inactivity
                self.anchor_x = self.anchor_x.clamp(-rest_limit, rest_limit);
                let enter_env = smoothstep(0.0, 0.06, t);
                let slow_breath = (self.phase_elapsed * 1.15).sin();
                let gentle_nod = (self.phase_elapsed * 0.55).sin() * 0.05;
                pose.body_x = self.anchor_x;
                pose.body_y = (1.55 + slow_breath * 0.65) * enter_env;
                pose.body_rot = (0.10 + gentle_nod) * enter_env;
                pose.body_sx = 1.0 + (0.04 + slow_breath * 0.038) * enter_env;
                pose.body_sy = 1.0 - (0.04 + slow_breath * 0.038) * enter_env;
                pose.left_hand = HandTarget {
                    dx: 0.06 * enter_env,
                    dy: (0.32 + slow_breath * 0.07) * enter_env,
                    rot: 0.12 * enter_env,
                    ..Default::default()
                };
                pose.right_hand = HandTarget {
                    dx: -0.06 * enter_env,
                    dy: (0.32 + slow_breath * 0.07) * enter_env,
                    rot: -0.12 * enter_env,
                    ..Default::default()
                };
            }
            ActionKind::WakeYawn => {
                // Adorable waking yawn: gentle tilt back, tall soft stretch, right hand rises near face!
                self.anchor_x = self.anchor_x.clamp(-rest_limit, rest_limit);
                let env = smoothstep(0.0, 0.18, t) * (1.0 - smoothstep(0.82, 1.0, t));
                let peak = (t * PI).sin();
                pose.body_x = self.anchor_x;
                pose.body_y = lerp(1.0, -1.2, peak) * env;
                pose.body_rot = -0.12 * peak * env;
                pose.body_sx = 1.0 - 0.09 * peak * env;
                pose.body_sy = 1.0 + 0.13 * peak * env;
                pose.gaze_y = -0.25 * peak * env;
                pose.left_hand = HandTarget {
                    dx: -0.08 * peak * env,
                    dy: (-0.18 * peak + 0.15 * (1.0 - peak)) * env,
                    rot: -0.2 * peak * env,
                    ..Default::default()
                };
                pose.right_hand = HandTarget {
                    dx: -0.34 * peak * env,
                    dy: -0.14 * peak * env,
                    rot: -0.32 * peak * env,
                    ..Default::default()
                };
            }
            ActionKind::Stretch => {
                // Big satisfying overhead stretch! Both hands reach way up & wide, swaying left then right!
                self.anchor_x = self.anchor_x.clamp(-rest_limit, rest_limit);
                let stretch_env = smoothstep(0.0, 0.22, t) * (1.0 - smoothstep(0.76, 0.94, t));
                let relax_drop = smoothstep(0.76, 0.90, t) * (1.0 - smoothstep(0.90, 1.0, t));
                let sway = (t * PI * 2.0).sin() * stretch_env;
                pose.body_x = self.anchor_x + sway * 1.4;
                pose.body_y = -2.2 * stretch_env + 1.5 * relax_drop;
                pose.body_rot = sway * 0.16;
                pose.body_sx = 1.0 - 0.12 * stretch_env + 0.12 * relax_drop;
                pose.body_sy = 1.0 + 0.17 * stretch_env - 0.10 * relax_drop;
                pose.gaze_y = -0.30 * stretch_env;
                pose.left_hand = HandTarget {
                    dx: -0.24 * stretch_env,
                    dy: -0.88 * stretch_env + 0.18 * relax_drop,
                    rot: -0.45 * stretch_env,
                    ..Default::default()
                };
                pose.right_hand = HandTarget {
                    dx: 0.24 * stretch_env,
                    dy: -0.88 * stretch_env + 0.18 * relax_drop,
                    rot: 0.45 * stretch_env,
                    ..Default::default()
                };
            }
            ActionKind::JoyJump => {
                self.anchor_x = self.anchor_x.clamp(-rest_limit, rest_limit);
                let hop_u = (t * 2.0).fract();
                let env = 1.0 - smoothstep(0.88, 1.0, t);
                let (y, sx, sy, hand_y) = if hop_u < 0.22 {
                    let u = hop_u / 0.22;
                    let s = (u * PI).sin();
                    (1.6 * s, 1.0 + 0.15 * s, 1.0 - 0.13 * s, 0.20 * s)
                } else if hop_u < 0.78 {
                    let u = (hop_u - 0.22) / 0.56;
                    let arc = (u * PI).sin();
                    (-4.2 * arc, 1.0 - 0.11 * arc, 1.0 + 0.14 * arc, -0.78 * arc)
                } else {
                    let u = (hop_u - 0.78) / 0.22;
                    let s = (u * PI).sin();
                    (1.4 * s, 1.0 + 0.13 * s, 1.0 - 0.11 * s, 0.15 * s)
                };
                pose.body_x = self.anchor_x;
                pose.body_y = y * env;
                pose.body_rot = (t * PI * 4.0).sin() * 0.065 * env;
                pose.body_sx = lerp(1.0, sx, env);
                pose.body_sy = lerp(1.0, sy, env);
                pose.left_hand = HandTarget { dx: -0.14 * env, dy: hand_y * env, rot: -0.35 * env, ..Default::default() };
                pose.right_hand = HandTarget { dx: 0.14 * env, dy: hand_y * env, rot: 0.35 * env, ..Default::default() };
            }
            ActionKind::AngryStomp => {
                self.anchor_x = self.anchor_x.clamp(-rest_limit, rest_limit);
                let env = smoothstep(0.0, 0.12, t) * (1.0 - smoothstep(0.86, 1.0, t));
                let shake = (self.phase_elapsed * 38.0).sin() * 0.70 * env;
                let stomp = (t * PI * 4.0).sin().abs();
                let fist = (self.phase_elapsed * 15.0).sin();

                pose.body_x = (self.anchor_x + shake).clamp(-rest_limit, rest_limit);
                pose.body_y = -stomp * 1.7 * env + 0.7 * env;
                pose.body_rot = (self.phase_elapsed * 15.0).cos() * 0.055 * env;
                pose.body_sx = 1.0 + 0.07 * (1.0 - stomp) * env;
                pose.body_sy = 1.0 - 0.06 * (1.0 - stomp) * env;
                pose.left_hand = HandTarget { dx: 0.08 * env, dy: (-0.22 + fist * 0.26) * env, rot: 0.22 * fist * env, ..Default::default() };
                pose.right_hand = HandTarget { dx: -0.08 * env, dy: (-0.22 - fist * 0.26) * env, rot: -0.22 * fist * env, ..Default::default() };
            }
            ActionKind::SadSigh => {
                self.anchor_x = self.anchor_x.clamp(-rest_limit, rest_limit);
                let env = smoothstep(0.0, 0.18, t) * (1.0 - smoothstep(0.82, 1.0, t));
                let sigh = (t * PI * 2.0).sin();
                pose.body_x = self.anchor_x;
                pose.body_y = (1.6 + sigh * 0.55) * env;
                pose.body_rot = -0.08 * env;
                pose.body_sx = 1.0 + 0.05 * env;
                pose.body_sy = 1.0 - 0.07 * env;
                pose.gaze_y = 0.45 * env;
                pose.left_hand = HandTarget { dx: 0.08 * env, dy: (0.34 + sigh * 0.06) * env, rot: 0.18 * env, ..Default::default() };
                pose.right_hand = HandTarget { dx: -0.08 * env, dy: (0.34 + sigh * 0.06) * env, rot: -0.18 * env, ..Default::default() };
            }
            ActionKind::CuriousLook => {
                self.anchor_x = self.anchor_x.clamp(-rest_limit, rest_limit);
                let env = smoothstep(0.0, 0.15, t) * (1.0 - smoothstep(0.85, 1.0, t));
                let look = (t * PI * 2.0).sin();
                pose.body_x = self.anchor_x;
                pose.body_y = (clk * 1.9).sin() * 0.65;
                pose.body_rot = look * 0.16 * env;
                pose.gaze_x = look * 0.78 * env;
                pose.gaze_y = -0.18 * env;
                pose.left_hand = HandTarget { dx: 0.10 * env, dy: -0.12 * env, ..Default::default() };
                pose.right_hand = HandTarget { dx: -0.20 * env, dy: -0.25 * env, rot: -0.24 * env, ..Default::default() };
            }
            ActionKind::ShyWiggle => {
                self.anchor_x = self.anchor_x.clamp(-rest_limit, rest_limit);
                let env = smoothstep(0.0, 0.16, t) * (1.0 - smoothstep(0.84, 1.0, t));
                let wiggle = (self.phase_elapsed * 4.4).sin();
                pose.body_x = (self.anchor_x + wiggle * 1.1 * env).clamp(-rest_limit, rest_limit);
                pose.body_y = wiggle.abs() * 0.50 * env;
                pose.body_rot = wiggle * 0.11 * env;
                pose.gaze_x = 0.55 * env;
                pose.gaze_y = 0.15 * env;
                pose.left_hand = HandTarget { dx: 0.22 * env, dy: (-0.16 + wiggle * 0.08) * env, ..Default::default() };
                pose.right_hand = HandTarget { dx: -0.22 * env, dy: (-0.16 - wiggle * 0.08) * env, ..Default::default() };
            }
            ActionKind::SpeechlessFreeze => {
                self.anchor_x = self.anchor_x.clamp(-rest_limit, rest_limit);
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
                self.anchor_x = self.anchor_x.clamp(-rest_limit, rest_limit);
                let env = smoothstep(0.0, 0.15, t) * (1.0 - smoothstep(0.85, 1.0, t));
                let groove = (self.phase_elapsed * 4.8).sin();
                let beat = (self.phase_elapsed * 4.8).cos().abs();
                pose.body_x = (self.anchor_x + groove * 2.0 * env).clamp(-rest_limit, rest_limit);
                pose.body_y = -beat * 1.1 * env;
                pose.body_rot = groove * 0.10 * env;
                pose.gaze_x = -groove * 0.35 * env;
                pose.left_hand = HandTarget { dx: -0.06 * env, dy: (-0.14 + groove * 0.24) * env, rot: groove * 0.22 * env, ..Default::default() };
                pose.right_hand = HandTarget { dx: 0.06 * env, dy: (-0.14 - groove * 0.24) * env, rot: -groove * 0.22 * env, ..Default::default() };
            }
        }

        pose
    }

    fn enter_deep_sleep(&mut self) {
        self.action = ActionKind::DeepSleep;
        self.phase_elapsed = 0.0;
        self.phase_duration = self.rng.range(42.0, 75.0);
        self.greeting_text = None;
        self.chat_wave = XiaoyuChatWave::None;
        self.chat_wave_elapsed = 0.0;
        self.pill_wants_chat_width = false;
        self.chat_left_pin = 0.0;
        self.wake_follow_up = WakeFollowUp::None;
        self.expr.set(Expression::Sleepy);
    }

    fn start_chat(&mut self, text: &'static str, expr: Expression) {
        self.context_active=false;
        self.context_checked_chat=false;
        self.greeting_text = Some(text);
        self.chat_wave = XiaoyuChatWave::Entering;
        self.chat_wave_elapsed = 0.0;
        self.pill_wants_chat_width = true;
        self.chat_left_pin = 0.0;
        self.action = ActionKind::WaveGreet { from_x: self.anchor_x };
        self.phase_elapsed = 0.0;
        self.phase_duration = 4.65;
        self.expr.set(expr);
    }

    fn pick_next_action(
        &mut self,
        _compact_pill_w: f32,
        local_hour: u16,
        local_minute: u16,
        expanded: bool,
    ) {
        self.phase_elapsed = 0.0;
        let rest_limit = roam_half_limit(XIAOYU_COMPACT_REST_W);

        // 1. Handle multi-stage wake-up routine: DeepSleep -> WakeYawn -> Stretch -> Post-Nap Chat!
        if self.action == ActionKind::DeepSleep {
            self.no_interaction_secs = 0.0;
            self.action = ActionKind::WakeYawn;
            self.phase_duration = 2.5;
            self.wake_follow_up = WakeFollowUp::StretchThenChat;
            self.woke_from_sleep_chat = true;
            self.expr.set(Expression::Yawn);
            return;
        }
        match self.wake_follow_up {
            WakeFollowUp::StretchThenChat => {
                self.wake_follow_up = WakeFollowUp::ChatNow;
                self.action = ActionKind::Stretch;
                self.phase_duration = 2.6;
                self.expr.set(if self.rng.unit() < 0.5 {
                    Expression::BigSmile
                } else {
                    Expression::Playful
                });
                return;
            }
            WakeFollowUp::ChatNow => {
                self.wake_follow_up = WakeFollowUp::None;
                let (text, expr) = if self.woke_from_sleep_chat {
                    self.woke_from_sleep_chat = false;
                    self.pick_post_sleep_chat()
                } else {
                    self.pick_companionship_chat(local_hour, local_minute)
                };
                self.chat_cooldown = self.rng.range(18.0, 30.0);
                self.start_chat(text, expr);
                return;
            }
            WakeFollowUp::None => {}
        }

        // 2. If 1 minute of inactivity has elapsed, curl up to sleep!
        if self.no_interaction_secs >= INACTIVITY_SLEEP_SECS && !expanded {
            self.enter_deep_sleep();
            return;
        }

        // 3. Startup self-introduction + greeting OR periodic companionship chatting (every ~16..28s)!
        if !self.greeted_since_enter {
            self.greeted_since_enter = true;
            self.chat_cooldown = self.rng.range(16.0, 26.0);
            let (text, expr) = self.pick_startup_intro(local_hour, local_minute);
            self.start_chat(text, expr);
            return;
        }
        if self.chat_cooldown <= 0.0 {
            self.chat_cooldown = self.rng.range(17.0, 29.0);
            let (text, expr) = self.pick_companionship_chat(local_hour, local_minute);
            self.consecutive_active_emotes = 0;
            self.start_chat(text, expr);
            return;
        }

        // 4. Organic human-like pacing: after an expressive emote, naturally settle back into calm
        //    resting or a leisurely stroll rather than whiplash-cycling emotions every 2 seconds!
        let r = self.rng.unit();
        if self.consecutive_active_emotes >= 1 || r < 0.46 {
            self.consecutive_active_emotes = 0;
            if r < 0.24 {
                // Leisurely stroll across the compact capsule
                let mut target_x = self.rng.range(-rest_limit, rest_limit);
                if (target_x - self.anchor_x).abs() < 15.0 {
                    target_x = if self.anchor_x >= 0.0 {
                        -rest_limit * self.rng.range(0.40, 0.92)
                    } else {
                        rest_limit * self.rng.range(0.40, 0.92)
                    };
                }
                let dist = (target_x - self.anchor_x).abs();
                self.action = ActionKind::Wander {
                    from_x: self.anchor_x,
                    to_x: target_x,
                };
                self.phase_duration = (1.0 + dist / 34.0).clamp(1.15, 2.4);
                let walk_expr = match self.mood {
                    PetMood::Cheerful | PetMood::Playful if self.rng.unit() < 0.45 => Expression::Happy,
                    PetMood::Curious if self.rng.unit() < 0.35 => Expression::Curious,
                    _ => Expression::Neutral,
                };
                self.expr.set(walk_expr);
            } else {
                // Peaceful natural breathing / looking around (irregular 4.2..8.4s dwell!)
                self.action = ActionKind::IdleBreathe;
                self.phase_duration = self.rng.range(4.2, 8.4);
                let rest_expr = match self.mood {
                    PetMood::Calm => Expression::Neutral,
                    PetMood::Cheerful => {
                        if self.rng.unit() < 0.60 { Expression::Neutral } else { Expression::Happy }
                    }
                    PetMood::Curious => {
                        if self.rng.unit() < 0.68 { Expression::Neutral } else { Expression::Smug }
                    }
                    PetMood::Playful => {
                        if self.rng.unit() < 0.55 { Expression::Neutral } else { Expression::Smug }
                    }
                    PetMood::Pouty => Expression::Neutral,
                };
                self.expr.set(rest_expr);
            }
            return;
        }

        // 5. Pick a mood-coherent expressive moment (lasting a natural 3.0..4.8s, never repeating back-to-back)
        self.consecutive_active_emotes += 1;
        let pool: &[u8] = match self.mood {
            PetMood::Calm => &[1, 6, 8, 10, 11],       // Wander, Curious, Shy, Stretch, Yawn
            PetMood::Cheerful => &[3, 8, 10, 1, 9],    // JoyJump, Shy/Love, Stretch, Wander, SmugGroove
            PetMood::Curious => &[6, 1, 7, 9, 10],     // Curious, Wander, Speechless, SmugGroove, Stretch
            PetMood::Playful => &[3, 9, 1, 10, 6],     // JoyJump, SmugGroove, Wander, Stretch, Curious
            PetMood::Pouty => &[4, 5, 7, 11, 1],       // Angry, Sad, Speechless, Yawn, Wander
        };
        let mut tag = pool[self.rng.index(pool.len())];
        if tag == self.last_emote_tag {
            tag = pool[(self.rng.index(pool.len()) + 1) % pool.len()];
        }
        self.last_emote_tag = tag;

        match tag {
            1 => {
                let target_x = self.rng.range(-rest_limit, rest_limit);
                let dist = (target_x - self.anchor_x).abs();
                self.action = ActionKind::Wander { from_x: self.anchor_x, to_x: target_x };
                self.phase_duration = (1.0 + dist / 34.0).clamp(1.15, 2.4);
                self.expr.set(if self.rng.unit() < 0.5 { Expression::Neutral } else { Expression::Happy });
            }
            3 => {
                self.action = ActionKind::JoyJump;
                self.phase_duration = self.rng.range(2.4, 3.1);
                let expr = match self.rng.index(3) {
                    0 => Expression::BigSmile,
                    1 => Expression::Sparkle,
                    _ => Expression::Playful,
                };
                self.expr.set(expr);
            }
            4 => {
                self.action = ActionKind::AngryStomp;
                self.phase_duration = self.rng.range(2.8, 3.6);
                self.expr.set(Expression::Angry);
            }
            5 => {
                self.action = ActionKind::SadSigh;
                self.phase_duration = self.rng.range(3.6, 4.6);
                self.expr.set(Expression::Sad);
            }
            6 => {
                self.action = ActionKind::CuriousLook;
                self.phase_duration = self.rng.range(3.0, 4.2);
                self.expr.set(Expression::Curious);
            }
            7 => {
                self.action = ActionKind::SpeechlessFreeze;
                self.phase_duration = self.rng.range(3.0, 3.9);
                self.expr.set(Expression::Speechless);
            }
            8 => {
                self.action = ActionKind::ShyWiggle;
                self.phase_duration = self.rng.range(3.0, 4.0);
                self.expr.set(if self.rng.unit() < 0.52 { Expression::Shy } else { Expression::Love });
            }
            9 => {
                self.action = ActionKind::SmugGroove;
                self.phase_duration = self.rng.range(3.0, 4.0);
                self.expr.set(Expression::Smug);
            }
            10 => {
                self.action = ActionKind::Stretch;
                self.phase_duration = 2.6;
                self.expr.set(Expression::BigSmile);
            }
            _ => {
                self.action = ActionKind::WakeYawn;
                self.phase_duration = 2.4;
                self.expr.set(Expression::Yawn);
            }
        }
    }

    fn pick_from_pairs(&mut self, pool: &[(&'static str, Expression)]) -> (&'static str, Expression) {
        let mut idx = self.rng.index(pool.len());
        let hash = |s: &str| {
            let mut h = 0xcbf2_9ce4_8422_2325_u64;
            for b in s.bytes() {
                h ^= u64::from(b);
                h = h.wrapping_mul(0x1000_0000_01b3);
            }
            h
        };
        if hash(pool[idx].0) == self.last_chat_hash && pool.len() > 1 {
            idx = (idx + 1) % pool.len();
        }
        self.last_chat_hash = hash(pool[idx].0);
        pool[idx]
    }

    fn pick_startup_intro(&mut self, hour: u16, minute: u16) -> (&'static str, Expression) {
        let mins = hour * 60 + minute;
        let pool: &[(&'static str, Expression)] = if (5 * 60..11 * 60 + 30).contains(&mins) {
            &[
                ("早安！我是小雨，今天也来陪你啦~", Expression::BigSmile),
                ("嗨~ 我是小雨助手，新的一天请多关照！", Expression::Happy),
                ("你好呀，我是你的灵动岛小搭档小雨~", Expression::Sparkle),
                ("锵锵~ 小雨报到！早起也要元气满满哦", Expression::BigSmile),
            ]
        } else if (11 * 60 + 30..18 * 60).contains(&mins) {
            &[
                ("嗨~ 我是小雨，初次见面请多关照！", Expression::BigSmile),
                ("你好呀！我是灵动岛的小雨助手~", Expression::Happy),
                ("哈喽！我是小雨，今天来陪你摸鱼啦~", Expression::Sparkle),
                ("你好呀，我是你的桌面小搭档小雨~", Expression::Love),
            ]
        } else if (18 * 60..22 * 60).contains(&mins) {
            &[
                ("晚上好呀！我是小雨，来陪你放松啦~", Expression::Happy),
                ("嗨~ 我是灵动岛的小雨助手，辛苦一天啦！", Expression::Love),
                ("哈喽！我是小雨，晚上也由我陪着你哦~", Expression::BigSmile),
                ("你好呀，我是小雨，很高兴在岛上见到你~", Expression::Sparkle),
            ]
        } else {
            &[
                ("嗨~ 我是小雨，夜深了也来陪你守夜哦~", Expression::Sparkle),
                ("你好呀，我是小雨助手，别熬太晚啦~", Expression::Love),
                ("哈喽！我是你的灵动岛小搭档小雨~", Expression::Happy),
                ("小雨报到~ 深夜有我陪着你不会孤单哦", Expression::Shy),
            ]
        };
        self.pick_from_pairs(pool)
    }

    fn pick_time_greeting(&mut self, hour: u16, minute: u16) -> (&'static str, Expression) {
        let mins = hour * 60 + minute;
        let pool: &[(&'static str, Expression)] = if (5 * 60..9 * 60).contains(&mins) {
            &[
                ("早上好呀~", Expression::Happy),
                ("早安，元气满满！", Expression::BigSmile),
                ("新的一天加油哦~", Expression::Sparkle),
                ("嗨，小雨来陪你啦", Expression::Happy),
            ]
        } else if (9 * 60..11 * 60 + 30).contains(&mins) {
            &[
                ("上午好呀~", Expression::Happy),
                ("今天也要开心哦", Expression::BigSmile),
                ("嗨~ 小雨在这里", Expression::Sparkle),
                ("忙碌也要记得喝水~", Expression::Happy),
            ]
        } else if (11 * 60 + 30..13 * 60 + 30).contains(&mins) {
            &[
                ("中午好，记得吃饭~", Expression::Happy),
                ("午休一下吧~", Expression::Smug),
                ("干饭时间到啦！", Expression::BigSmile),
                ("小雨陪你午休~", Expression::Love),
            ]
        } else if (13 * 60 + 30..18 * 60).contains(&mins) {
            &[
                ("下午好呀~", Expression::Happy),
                ("喝口水休息一下吧", Expression::Happy),
                ("加油，小雨在呢~", Expression::Sparkle),
                ("稍微伸个懒腰吧~", Expression::BigSmile),
            ]
        } else if (18 * 60..22 * 60).contains(&mins) {
            &[
                ("晚上好呀~", Expression::Happy),
                ("辛苦一天啦~", Expression::Love),
                ("放松一下吧~", Expression::Smug),
                ("小雨给你比心~", Expression::Love),
            ]
        } else {
            &[
                ("夜深啦，早点休息~", Expression::Shy),
                ("别熬太晚哦~", Expression::Happy),
                ("晚安，祝你好梦~", Expression::Love),
                ("小雨陪你守夜呢~", Expression::Sparkle),
            ]
        };
        self.pick_from_pairs(pool)
    }

    fn pick_companionship_chat(&mut self, hour: u16, minute: u16) -> (&'static str, Expression) {
        // Occasionally weave a time-aware remark into ongoing chat (~25%)
        if self.rng.unit() < 0.25 {
            return self.pick_time_greeting(hour, minute);
        }
        const CHAT_POOL: &[(&str, Expression)] = &[
            ("今天过得怎么样呀？", Expression::Curious),
            ("你在忙什么好玩的事呀？", Expression::Curious),
            ("偷偷瞄你一眼~", Expression::Smug),
            ("我在这里陪你呢~", Expression::Happy),
            ("别一直盯着屏幕啦，眨眨眼~", Expression::Happy),
            ("喝口水润润嗓子吧~", Expression::Sparkle),
            ("摸鱼被小雨发现啦~", Expression::Smug),
            ("哼哼，我可是灵动岛常驻嘉宾", Expression::Smug),
            ("要不要听点音乐放松下？", Expression::Curious),
            ("能陪着你真好呀~", Expression::Love),
            ("给你一点点小能量！", Expression::Sparkle),
            ("辛苦啦，摸摸头~", Expression::Love),
            ("稍微活动下肩膀吧~", Expression::BigSmile),
            ("今天天气怎么样呢？", Expression::Curious),
            ("嗯...突然想和你聊两句~", Expression::Shy),
            ("小雨随时都在岛上等你哦", Expression::Happy),
            ("专注的时候你超酷的！", Expression::Sparkle),
            ("累了就停下来歇两分钟吧", Expression::Love),
            ("嘿嘿，猜猜我现在什么心情？", Expression::Playful),
            ("有没有想好下一顿吃什么呀？", Expression::Curious),
        ];
        self.pick_from_pairs(CHAT_POOL)
    }

    fn pick_post_sleep_chat(&mut self) -> (&'static str, Expression) {
        const WAKE_POOL: &[(&str, Expression)] = &[
            ("呼~ 睡得好香呀", Expression::Happy),
            ("唔...伸个大懒腰，满血复活！", Expression::BigSmile),
            ("发呆好久啦，你在忙什么呢？", Expression::Curious),
            ("偷偷睡了一觉，没被发现吧~", Expression::Shy),
            ("唔...刚刚眯了一小会儿~", Expression::Happy),
            ("醒啦醒啦，继续陪你呀！", Expression::Sparkle),
        ];
        self.pick_from_pairs(WAKE_POOL)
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
    fn ongoing_chat_continues_beyond_initial_greeting_with_natural_rhythm() {
        let mut ctrl = XiaoyuController::new(123456);
        ctrl.start_enter_with_style(EnterStyle::JumpScare, XIAOYU_COMPACT_REST_W);

        let mut distinct_chats = std::collections::HashSet::new();
        for _ in 0..(60 * 55) {
            // Keep awake with periodic activity
            ctrl.tick(1.0 / 60.0, XIAOYU_COMPACT_REST_W, 14, 15, false);
            if let Some(msg) = ctrl.active_greeting() {
                distinct_chats.insert(msg.to_owned());
            }
        }
        assert!(
            distinct_chats.len() >= 2,
            "expected Xiaoyu to chat again after initial greeting, only saw {:?}",
            distinct_chats
        );
    }

    #[test]
    fn offline_context_reaches_compact_and_expanded_speech_without_leaking_old_text() {
        use crate::xiaoyu::agent::AgentContext;
        let now=std::time::Instant::now();
        let mut cfg=crate::config::AppConfig::default();cfg.weather_widget_enabled=true;
        let mut widgets=crate::widgets::WidgetSnapshot::default();
        widgets.weather=crate::weather::WeatherData{valid:true,fetched_at:Some(now),city:"屯昌".into(),
            icon:crate::weather::WeatherIcon::Rain,temp_c:24.0,feels_like_c:24.0,humidity:65,..Default::default()};
        let media=crate::smtc::MediaSnapshot::default();
        let mut ctrl=XiaoyuController::new(789);
        ctrl.start_enter_with_style(EnterStyle::JumpScare,XIAOYU_COMPACT_REST_W);
        let mut spoke=false;
        for i in 0..3600 {
            ctrl.offer_context(&AgentContext{now:now+std::time::Duration::from_secs_f32(i as f32/60.0),day:20261208,
                hour:9,minute:30,config:&cfg,widgets:&widgets,media:&media});
            ctrl.tick(1.0/60.0,XIAOYU_COMPACT_REST_W,9,30,false);
            spoke|=ctrl.active_greeting().is_some_and(|s|s.contains("屯昌"));
        }
        assert!(spoke,"weather reply must flow through the actual chat scheduler");
        ctrl.on_expanded_changed(true);
        ctrl.offer_context(&AgentContext{now:now+std::time::Duration::from_secs(180),day:20261208,
            hour:9,minute:33,config:&cfg,widgets:&widgets,media:&media});
        assert!(ctrl.expanded_greeting().unwrap().contains("屯昌"));
        ctrl.on_expanded_changed(false);
        assert!(ctrl.expanded_greeting().is_none());
        ctrl.hide_immediately();
        assert!(ctrl.active_greeting().is_none());
    }

    #[test]
    fn inactivity_for_one_minute_triggers_sleep_then_wake_yawn_stretch_and_chat() {
        let mut ctrl = XiaoyuController::new(777);
        ctrl.start_enter_with_style(EnterStyle::JumpScare, XIAOYU_COMPACT_REST_W);

        let mut saw_sleep = false;
        let mut saw_yawn = false;
        let mut saw_stretch = false;
        let mut saw_post_sleep_chat = false;

        // Simulate 160 seconds with zero user interaction
        for _ in 0..(60 * 160) {
            ctrl.tick(1.0 / 60.0, XIAOYU_COMPACT_REST_W, 15, 0, false);
            match ctrl.current_action() {
                ActionKind::DeepSleep => saw_sleep = true,
                ActionKind::WakeYawn if saw_sleep => saw_yawn = true,
                ActionKind::Stretch if saw_yawn => saw_stretch = true,
                ActionKind::WaveGreet { .. } if saw_stretch && ctrl.active_greeting().is_some() => {
                    saw_post_sleep_chat = true;
                }
                _ => {}
            }
        }
        assert!(saw_sleep, "Xiaoyu should fall asleep after 1 minute of inactivity");
        assert!(saw_yawn, "Xiaoyu should wake up with a yawn after sleeping");
        assert!(saw_stretch, "Xiaoyu should stretch after yawning");
        assert!(saw_post_sleep_chat, "Xiaoyu should chat with the user after waking & stretching");
    }

    #[test]
    fn repeated_expand_and_collapse_never_overflows_compact_pill_bounds() {
        let mut ctrl = XiaoyuController::new(2026);
        ctrl.start_enter_with_style(EnterStyle::JumpScare, XIAOYU_COMPACT_REST_W);
        for _ in 0..80 {
            ctrl.tick(1.0 / 60.0, XIAOYU_COMPACT_REST_W, 11, 0, false);
        }

        let pill_x = 278.0_f32;
        let pill_y = 10.0_f32;
        for step in 0..600 {
            let expanded = (step / 25) % 2 == 1;
            let morph_t = if expanded { 1.0 } else { 0.0 };
            let pill_w = if expanded { 320.0 } else { XIAOYU_COMPACT_REST_W };
            let pill_h = if expanded { XIAOYU_EXPANDED_H } else { XIAOYU_COMPACT_H };
            ctrl.tick(1.0 / 60.0, XIAOYU_COMPACT_REST_W, 11, 0, expanded);
            let frame = ctrl.frame_for_unified_morph(pill_x, pill_y, pill_w, pill_h, morph_t, None);
            let (cx, _) = frame.rig.body_center;
            assert!(
                cx >= pill_x + 20.0 && cx <= pill_x + pill_w - 20.0,
                "step {step} (expanded={expanded}): Xiaoyu center {cx:.1} overflowed pill [{:.1}, {:.1}]",
                pill_x,
                pill_x + pill_w
            );
        }
    }

    #[test]
    fn speech_wave_exits_and_contracts_pill_smoothly_without_position_jump() {
        let mut ctrl = XiaoyuController::new(20261204);
        ctrl.start_enter_with_style(EnterStyle::JumpScare, XIAOYU_COMPACT_REST_W);
        // Advance until first WaveGreet begins
        let mut started = false;
        for _ in 0..300 {
            ctrl.tick(1.0 / 60.0, XIAOYU_COMPACT_REST_W, 12, 0, false);
            if matches!(ctrl.current_action(), ActionKind::WaveGreet { .. }) {
                started = true;
                break;
            }
        }
        assert!(started, "expected WaveGreet to start after entering");

        let mut saw_entering = false;
        let mut saw_holding = false;
        let mut saw_exiting = false;
        let mut saw_shrink_during_exit = false;
        let mut prev_local_x: Option<f32> = None;
        let mut max_local_dx = 0.0_f32;
        let mut pill_w_spring = crate::physics::Spring::new(XIAOYU_COMPACT_REST_W, 290.0, 0.28);

        for _ in 0..340 {
            let target_w = if ctrl.compact_width_greeting().is_some() {
                200.0
            } else {
                XIAOYU_COMPACT_REST_W
            };
            pill_w_spring.set_target(target_w);
            pill_w_spring.update(1.0 / 60.0, 0.05);
            let pill_w = pill_w_spring.value;
            let pill_x = (680.0 - pill_w) * 0.5;

            ctrl.tick(1.0 / 60.0, target_w, 12, 0, false);
            let frame =
                ctrl.frame_for_unified_morph(pill_x, 10.0, pill_w, XIAOYU_COMPACT_H, 0.0, None);
            match frame.chat_wave {
                XiaoyuChatWave::Entering => saw_entering = true,
                XiaoyuChatWave::Holding => saw_holding = true,
                XiaoyuChatWave::Exiting => {
                    saw_exiting = true;
                    if ctrl.compact_width_greeting().is_none() {
                        saw_shrink_during_exit = true;
                    }
                }
                XiaoyuChatWave::None => {}
            }
            let local_x = frame.rig.body_center.0 - pill_x;
            if let Some(prev) = prev_local_x {
                max_local_dx = max_local_dx.max((local_x - prev).abs());
            }
            prev_local_x = Some(local_x);
        }

        assert!(saw_entering && saw_holding && saw_exiting, "expected full Entering -> Holding -> Exiting wave cycle");
        assert!(saw_shrink_during_exit, "pill should start contracting cleanly during wave exit");
        assert!(
            max_local_dx < 4.5,
            "Xiaoyu should glide smoothly relative to pill rim with zero jump on chat enter/exit, max_local_dx={max_local_dx:.2}"
        );
    }
}
