use std::f32::consts::{FRAC_1_SQRT_2, PI, TAU};
use std::time::Instant;

use windows::core::w;
use windows::Foundation::Numerics::Matrix3x2;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_BEZIER_SEGMENT, D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_END_CLOSED, D2D1_GRADIENT_STOP,
    D2D_POINT_2F,
};
use windows::Win32::Graphics::Direct2D::{
    ID2D1DeviceContext5, ID2D1Factory, ID2D1PathGeometry, ID2D1RenderTarget,
    ID2D1SolidColorBrush, D2D1_DRAW_TEXT_OPTIONS_NONE, D2D1_ELLIPSE, D2D1_EXTEND_MODE_CLAMP,
    D2D1_GAMMA_2_2, D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES,
};
use windows::Win32::Graphics::DirectWrite::{
    IDWriteTextFormat, IDWriteTextLayout, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT_BOLD, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_CENTER,
};

use crate::gfx::{rgba, GpuContext};
use crate::physics::{clamp01, lerp};
use crate::settings::SETTINGS_W_DIP;
use crate::xiaoyu::expression::{Expression, ExpressionState};
use crate::xiaoyu::motion::{XiaoyuChatWave, XiaoyuFrame};
use crate::xiaoyu::render::XiaoyuRenderer;
use crate::xiaoyu::rig::{HandTarget, RigPoseTarget, XiaoyuRig};

pub const SPLASH_MAIN_SECS: f32 = 2.00;
pub const SPLASH_FADE_SECS: f32 = 0.20;
pub const SPLASH_TOTAL_SECS: f32 = SPLASH_MAIN_SECS + SPLASH_FADE_SECS;

const LAND_AT_SECS: f32 = SPLASH_MAIN_SECS * 0.40; // 0.80s
const TITLE_IN_END_SECS: f32 = 1.16;
const SHEEN_END_SECS: f32 = 1.88;

const XIAOYU_UNIT_DIP: f32 = 34.0;
const LAND_X: f32 = SETTINGS_W_DIP * 0.5;
const LAND_Y: f32 = 294.0;
const GROUND_Y: f32 = LAND_Y + XIAOYU_UNIT_DIP * 0.96;
const TITLE_Y: f32 = 358.0;
const TITLE_H: f32 = 68.0;

#[inline]
fn ease_out_quad(t: f32) -> f32 {
    let t = clamp01(t);
    1.0 - (1.0 - t) * (1.0 - t)
}

#[inline]
fn ease_out_cubic(t: f32) -> f32 {
    let u = 1.0 - clamp01(t);
    1.0 - u * u * u
}

#[inline]
fn ease_in_out_cubic(t: f32) -> f32 {
    let t = clamp01(t);
    if t < 0.5 {
        4.0 * t * t * t
    } else {
        1.0 - (-2.0 * t + 2.0).powi(3) * 0.5
    }
}

#[inline]
fn ease_out_back(t: f32) -> f32 {
    let t = clamp01(t);
    let c1 = 1.70158;
    let c3 = c1 + 1.0;
    1.0 + c3 * (t - 1.0).powi(3) + c1 * (t - 1.0).powi(2)
}

#[derive(Debug, Clone, Copy)]
struct RecordedSample {
    pose: RigPoseTarget,
    expr: Expression,
    shadow_alpha: f32,
    shadow_scale: f32,
}

fn sample_recorded_greeting(t: f32) -> RecordedSample {
    let mut pose = RigPoseTarget::default();
    let mut expr = Expression::Curious;
    let mut shadow_alpha = 0.0_f32;
    let mut shadow_scale = 0.5_f32;

    if t < 0.34 {
        // Beat 1A: Peek from top-left corner, hands gripping left/top window edges, rapid eye darts.
        let pop = ease_out_back(t / 0.11);
        pose.body_x = lerp(-28.0, 58.0, pop);
        pose.body_y = lerp(-26.0, 52.0, pop);
        pose.body_rot = lerp(0.54, 0.42, clamp01(t / 0.11));
        pose.body_sx = lerp(0.92, 1.02, clamp01(t / 0.11));
        pose.body_sy = lerp(1.08, 0.98, clamp01(t / 0.11));

        // Left hand clings to left window edge; right hand clings to top window edge.
        pose.left_hand = HandTarget {
            dx: -0.06,
            dy: 0.42,
            rot: 0.44,
            sx: 0.86,
            sy: 1.18,
        };
        pose.right_hand = HandTarget {
            dx: -0.44,
            dy: -1.40,
            rot: -0.26,
            sx: 1.18,
            sy: 0.86,
        };

        // Rapid curious eye-darts scanning the window before leaping.
        if t < 0.115 {
            pose.gaze_x = 0.45;
            pose.gaze_y = 0.45;
        } else if t < 0.190 {
            pose.gaze_x = 0.95;
            pose.gaze_y = 0.38;
            pose.body_rot = 0.45;
        } else if t < 0.265 {
            pose.gaze_x = -0.62;
            pose.gaze_y = 0.56;
            pose.body_rot = 0.37;
        } else {
            pose.gaze_x = 0.78;
            pose.gaze_y = 0.74;
            pose.body_rot = 0.44;
        }
    } else if t < 0.41 {
        // Beat 1B-1: Quick Disney anticipation crouch pushing off the top-left corner.
        let u = ease_out_quad((t - 0.34) / 0.07);
        pose.body_x = lerp(58.0, 44.0, u);
        pose.body_y = lerp(52.0, 42.0, u);
        pose.body_rot = lerp(0.44, 0.52, u);
        pose.body_sx = lerp(1.0, 1.18, u);
        pose.body_sy = lerp(1.0, 0.80, u);
        pose.gaze_x = 0.82;
        pose.gaze_y = 0.78;
        pose.left_hand = HandTarget { dx: -0.14, dy: 0.36, rot: 0.36, sx: 0.92, sy: 1.10 };
        pose.right_hand = HandTarget { dx: -0.34, dy: -1.16, rot: -0.18, sx: 1.10, sy: 0.92 };
        expr = Expression::Happy;
    } else if t < 0.62 {
        // Beat 1B-2: Joyful parabolic leap from corner to center landing spot above title.
        let u = clamp01((t - 0.41) / 0.21);
        let arc = (u * PI).sin();
        pose.body_x = lerp(44.0, LAND_X, ease_out_quad(u));
        pose.body_y = lerp(42.0, LAND_Y, u * u) - 122.0 * arc;
        pose.body_rot = lerp(0.48, -0.06, u);
        pose.body_sx = 1.0 - 0.20 * arc;
        pose.body_sy = 1.0 + 0.25 * arc;
        pose.gaze_x = lerp(0.70, 0.0, u);
        pose.gaze_y = lerp(0.55, 0.25, u);
        pose.left_hand = HandTarget {
            dx: -0.24 * arc,
            dy: -0.58 * arc,
            rot: -0.62 * arc,
            ..Default::default()
        };
        pose.right_hand = HandTarget {
            dx: 0.24 * arc,
            dy: -0.58 * arc,
            rot: 0.62 * arc,
            ..Default::default()
        };
        expr = Expression::Playful;
        shadow_alpha = clamp01((u - 0.35) / 0.65) * 0.55;
        shadow_scale = lerp(0.35, 0.88, u);
    } else if t < LAND_AT_SECS {
        // Beat 1C: Juicy Q-bounce landing squash -> elastic rebound -> planted settle at 40%.
        pose.body_x = LAND_X;
        expr = Expression::Happy;
        if t < 0.68 {
            let u = ease_out_quad((t - 0.62) / 0.06);
            pose.body_sx = lerp(1.0, 1.32, u);
            pose.body_sy = lerp(1.0, 0.72, u);
            pose.body_y = LAND_Y + (1.0 - pose.body_sy) * XIAOYU_UNIT_DIP * 0.92;
            pose.body_rot = lerp(-0.05, 0.0, u);
            pose.left_hand = HandTarget { dx: -0.24 * u, dy: 0.30 * u, rot: 0.28 * u, ..Default::default() };
            pose.right_hand = HandTarget { dx: 0.24 * u, dy: 0.30 * u, rot: -0.28 * u, ..Default::default() };
            shadow_alpha = lerp(0.55, 1.0, u);
            shadow_scale = lerp(0.88, 1.24, u);
        } else if t < 0.75 {
            let u = clamp01((t - 0.68) / 0.07);
            let hop = (u * PI).sin();
            pose.body_sx = lerp(1.32, 0.88, ease_out_quad(u));
            pose.body_sy = lerp(0.72, 1.15, ease_out_quad(u));
            pose.body_y = LAND_Y - 12.0 * hop + (1.0 - pose.body_sy) * XIAOYU_UNIT_DIP * 0.55;
            pose.left_hand = HandTarget { dx: -0.10 * hop, dy: -0.22 * hop, rot: -0.20 * hop, ..Default::default() };
            pose.right_hand = HandTarget { dx: 0.10 * hop, dy: -0.22 * hop, rot: 0.20 * hop, ..Default::default() };
            shadow_alpha = 1.0 - 0.28 * hop;
            shadow_scale = lerp(1.24, 0.84, hop);
        } else {
            let u = ease_out_cubic((t - 0.75) / (LAND_AT_SECS - 0.75));
            let cushion = (u * PI).sin() * 0.05;
            pose.body_sx = lerp(0.88, 1.0, u) + cushion;
            pose.body_sy = lerp(1.15, 1.0, u) - cushion;
            pose.body_y = LAND_Y + (1.0 - pose.body_sy) * XIAOYU_UNIT_DIP * 0.85;
            shadow_alpha = 0.92;
            shadow_scale = lerp(0.92, 1.0, u);
        }
    } else {
        // Beat 2 (40%..100%): Raise right hand high with right-side torso stretch, wave twice, return to standing.
        pose.body_x = LAND_X;
        shadow_alpha = 0.92;
        shadow_scale = 1.0;

        if t < 0.96 {
            let r = ease_out_back((t - LAND_AT_SECS) / 0.16);
            let rc = clamp01(r);
            expr = Expression::BigSmile;
            pose.body_y = LAND_Y - 2.6 * rc;
            pose.body_rot = -0.095 * r;
            pose.body_shear_y = -0.135 * r;
            pose.body_sx = 1.0 - 0.045 * rc;
            pose.body_sy = 1.0 + 0.070 * rc;
            pose.gaze_y = -0.05 * rc;
            pose.left_hand = HandTarget {
                dx: -0.13 * rc,
                dy: 0.18 * rc,
                rot: 0.22 * rc,
                ..Default::default()
            };
            pose.right_hand = HandTarget {
                dx: 0.24 * r,
                dy: -1.30 * r,
                rot: -0.52 * r,
                ..Default::default()
            };
        } else if t < 1.72 {
            // Exactly two crisp, lively waves with organic right-side torso stretch & subtle head sway.
            let w = clamp01((t - 0.96) / 0.76);
            let wave = (w * 2.0 * TAU).sin();
            let bob = (w * 2.0 * TAU).cos().abs();
            expr = Expression::BigSmile;
            pose.body_y = LAND_Y - 2.6 - 1.8 * bob;
            pose.body_rot = -0.095 - 0.032 * wave;
            pose.body_shear_y = -0.135 - 0.030 * wave;
            pose.body_sx = 0.955 - 0.015 * wave.abs();
            pose.body_sy = 1.070 + 0.020 * wave.abs();
            pose.gaze_x = 0.14 * wave;
            pose.gaze_y = -0.05;
            pose.left_hand = HandTarget {
                dx: -0.13 - 0.04 * wave,
                dy: 0.18,
                rot: 0.22 - 0.08 * wave,
                ..Default::default()
            };
            pose.right_hand = HandTarget {
                dx: 0.24 + 0.34 * wave,
                dy: -1.30 + 0.12 * wave * wave,
                rot: -0.52 + 0.48 * wave,
                ..Default::default()
            };
        } else {
            // Smoothly lower hand and relax torso stretch back into poised standing stance.
            let ret = ease_in_out_cubic((t - 1.72) / (SPLASH_MAIN_SECS - 1.72));
            let inv = 1.0 - ret;
            expr = if t < 1.82 { Expression::BigSmile } else { Expression::Happy };
            pose.body_y = LAND_Y - 2.6 * inv;
            pose.body_rot = -0.095 * inv;
            pose.body_shear_y = -0.135 * inv;
            pose.body_sx = 1.0 - 0.045 * inv;
            pose.body_sy = 1.0 + 0.070 * inv;
            pose.gaze_y = -0.05 * inv;
            pose.left_hand = HandTarget {
                dx: -0.13 * inv,
                dy: 0.18 * inv,
                rot: 0.22 * inv,
                ..Default::default()
            };
            pose.right_hand = HandTarget {
                dx: 0.24 * inv,
                dy: -1.30 * inv,
                rot: -0.52 * inv,
                ..Default::default()
            };
        }
    }

    RecordedSample {
        pose,
        expr,
        shadow_alpha,
        shadow_scale,
    }
}

pub struct SettingsSplash {
    rig: XiaoyuRig,
    renderer: XiaoyuRenderer,
    expr: ExpressionState,
    sparkle_geo: Option<ID2D1PathGeometry>,
    title_fmt: IDWriteTextFormat,
    title_layout: IDWriteTextLayout,
    title_text_w: f32,
    elapsed: f32,
    last_tick: Option<Instant>,
}

impl SettingsSplash {
    pub fn new(gpu: &GpuContext) -> windows::core::Result<Self> {
        let title_fmt = unsafe {
            let fmt = gpu.dwrite_factory.CreateTextFormat(
                w!("Segoe UI Variable Display"),
                None,
                DWRITE_FONT_WEIGHT_BOLD,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                52.0,
                w!("en-US"),
            )?;
            let _ = fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
            let _ = fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
            fmt
        };
        let title_wide: Vec<u16> = "Wacisland".encode_utf16().collect();
        let title_layout = unsafe {
            gpu.dwrite_factory
                .CreateTextLayout(&title_wide, &title_fmt, SETTINGS_W_DIP, TITLE_H)?
        };
        let mut metrics = Default::default();
        let title_text_w = unsafe {
            if title_layout.GetMetrics(&mut metrics).is_ok() && metrics.width > 1.0 {
                metrics.width
            } else {
                260.0
            }
        };

        let mut rig = XiaoyuRig::new();
        let init = sample_recorded_greeting(0.0);
        rig.snap_to(&init.pose);

        Ok(Self {
            rig,
            renderer: XiaoyuRenderer::new(),
            expr: ExpressionState::new(init.expr),
            sparkle_geo: None,
            title_fmt,
            title_layout,
            title_text_w,
            elapsed: 0.0,
            last_tick: None,
        })
    }

    /// Advances timeline and returns `true` while splash is still active.
    pub fn advance(&mut self, now: Instant) -> bool {
        let dt = match self.last_tick {
            None => 0.006, // First-frame clamp prevents startup spike skipping the corner peek.
            Some(prev) => now.duration_since(prev).as_secs_f32().clamp(0.0005, 0.033),
        };
        self.last_tick = Some(now);
        self.elapsed = (self.elapsed + dt).min(SPLASH_TOTAL_SECS);
        self.step_rig(dt);
        self.elapsed < SPLASH_TOTAL_SECS
    }

    #[cfg(test)]
    pub fn advance_by(&mut self, dt: f32) -> bool {
        let dt = dt.clamp(0.0005, 0.033);
        self.elapsed = (self.elapsed + dt).min(SPLASH_TOTAL_SECS);
        self.step_rig(dt);
        self.elapsed < SPLASH_TOTAL_SECS
    }

    fn step_rig(&mut self, dt: f32) {
        let sample = sample_recorded_greeting(self.elapsed.min(SPLASH_MAIN_SECS));
        self.expr.set(sample.expr);
        self.expr.update(dt, 0.5);
        self.rig
            .step_and_solve(dt, &sample.pose, 0.0, 0.0, XIAOYU_UNIT_DIP);
    }

    /// Opacity of the splash overlay (1.0 during main 1.2s, smoothly fades to 0.0 over 0.2s).
    #[inline]
    pub fn splash_alpha(&self) -> f32 {
        if self.elapsed <= SPLASH_MAIN_SECS {
            1.0
        } else {
            let fade_t = clamp01((self.elapsed - SPLASH_MAIN_SECS) / SPLASH_FADE_SECS);
            1.0 - ease_out_quad(fade_t)
        }
    }

    /// Opacity of the underlying settings content (0.0 during main 1.2s, fades in over 0.2s).
    #[inline]
    pub fn content_alpha(&self) -> f32 {
        1.0 - self.splash_alpha()
    }

    #[inline]
    pub fn is_finished(&self) -> bool {
        self.elapsed >= SPLASH_TOTAL_SECS
    }

    fn ensure_sparkle_geo(&mut self, dc: &ID2D1DeviceContext5) -> Option<&ID2D1PathGeometry> {
        if self.sparkle_geo.is_none() {
            self.sparkle_geo = build_sparkle_geo(dc).ok();
        }
        self.sparkle_geo.as_ref()
    }

    pub fn draw(&mut self, dc: &ID2D1DeviceContext5, is_dark: bool) {
        let alpha = self.splash_alpha();
        if alpha <= 0.005 {
            return;
        }
        let Ok(brush) = (unsafe { dc.CreateSolidColorBrush(&rgba(1.0, 1.0, 1.0, 1.0), None) }) else {
            return;
        };

        let t_main = self.elapsed.min(SPLASH_MAIN_SECS);
        let sample = sample_recorded_greeting(t_main);
        let solved = self.rig.solve_current(
            0.0,
            0.0,
            sample.pose.body_x,
            sample.pose.body_y,
            XIAOYU_UNIT_DIP,
        );

        // 1. Subtle ground contact shadow beneath Xiaoyu during descent, bounce, and wave.
        if sample.shadow_alpha > 0.01 {
            let sa = sample.shadow_alpha * alpha * if is_dark { 0.34 } else { 0.14 };
            unsafe {
                brush.SetColor(&rgba(0.0, 0.0, 0.0, sa));
                dc.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: D2D_POINT_2F {
                            x: solved.body_center.0,
                            y: GROUND_Y + 4.0,
                        },
                        radiusX: 31.0 * sample.shadow_scale,
                        radiusY: 6.2 * sample.shadow_scale.sqrt(),
                    },
                    &brush,
                );
            }
        }

        // 2. Xiaoyu skeletal mascot (reusing full GPU vector renderer & built-in sparkles).
        let frame = XiaoyuFrame {
            visible: true,
            rig: solved,
            expression: self.expr.current,
            eye_openness: if t_main < LAND_AT_SECS { 1.0 } else { self.expr.eye_openness },
            vfx_time: self.expr.vfx_time,
            vfx_pop: self.expr.vfx_pop(),
            greeting: None,
            expanded_greeting: None,
            chat_wave: XiaoyuChatWave::None,
            chat_wave_elapsed: 0.0,
        };
        self.renderer.draw(dc, &brush, &frame, is_dark, alpha);

        // 3. Extra cheerful Disney sparkle stars popping around Xiaoyu while waving.
        if t_main >= LAND_AT_SECS && t_main <= 1.90 {
            self.draw_greeting_sparkles(dc, &brush, t_main, solved.body_center, is_dark, alpha);
        }

        // 4. "Wacisland" big title (enters at 40% with 10px ease-out rise + fade, then 1x 45-deg mirror sheen).
        if t_main >= LAND_AT_SECS {
            self.draw_title_and_sheen(dc, &brush, t_main, is_dark, alpha);
        }
    }

    fn draw_greeting_sparkles(
        &mut self,
        dc: &ID2D1DeviceContext5,
        brush: &ID2D1SolidColorBrush,
        t_main: f32,
        center: (f32, f32),
        is_dark: bool,
        alpha: f32,
    ) {
        let Some(geo) = self.ensure_sparkle_geo(dc) else {
            return;
        };
        let specs: [(f32, f32, f32, f32, f32, bool); 3] = [
            // (start_t, dur, dx, dy, max_r, is_gold)
            (0.84, 0.88, -56.0, -44.0, 9.5, true),
            (1.00, 0.78, 66.0, -64.0, 8.0, false),
            (1.20, 0.66, -40.0, -68.0, 6.2, true),
        ];
        unsafe {
            let mut prev = Matrix3x2::default();
            dc.GetTransform(&mut prev);
            for (start_t, dur, dx, dy, max_r, is_gold) in specs {
                let local = (t_main - start_t) / dur;
                if !(0.0..=1.0).contains(&local) {
                    continue;
                }
                let pop = if local < 0.35 {
                    ease_out_back(local / 0.35)
                } else {
                    1.0 - ease_out_quad((local - 0.35) / 0.65)
                };
                let s = (max_r * pop).max(0.0);
                if s <= 0.2 {
                    continue;
                }
                let rot = (local - 0.5) * 0.7;
                let (sn, cs) = rot.sin_cos();
                let sx = center.0 + dx;
                let sy = center.1 + dy - local * 8.0;
                let m = Matrix3x2 {
                    M11: s * cs,
                    M12: s * sn,
                    M21: -s * sn,
                    M22: s * cs,
                    M31: sx,
                    M32: sy,
                };
                dc.SetTransform(&(m * prev));
                let col = match (is_dark, is_gold) {
                    (true, true) => rgba(1.0, 0.88, 0.42, 0.95 * alpha * clamp01(pop)),
                    (true, false) => rgba(0.68, 0.90, 1.0, 0.90 * alpha * clamp01(pop)),
                    (false, true) => rgba(0.95, 0.66, 0.12, 0.92 * alpha * clamp01(pop)),
                    (false, false) => rgba(0.18, 0.58, 0.95, 0.88 * alpha * clamp01(pop)),
                };
                brush.SetColor(&col);
                dc.FillGeometry(geo, brush, None);
            }
            dc.SetTransform(&prev);
        }
    }

    fn draw_title_and_sheen(
        &self,
        dc: &ID2D1DeviceContext5,
        brush: &ID2D1SolidColorBrush,
        t_main: f32,
        is_dark: bool,
        splash_alpha: f32,
    ) {
        let enter_u = clamp01((t_main - LAND_AT_SECS) / (TITLE_IN_END_SECS - LAND_AT_SECS));
        let enter_ease = ease_out_cubic(enter_u);
        let title_alpha = enter_ease * splash_alpha;
        if title_alpha <= 0.005 {
            return;
        }
        let offset_y = 10.0 * (1.0 - enter_ease);
        let origin = D2D_POINT_2F {
            x: 0.0,
            y: TITLE_Y + offset_y,
        };

        let base_col = if is_dark {
            rgba(0.66, 0.70, 0.78, 0.96 * title_alpha)
        } else {
            rgba(0.10, 0.11, 0.14, 0.97 * title_alpha)
        };
        let _ = &self.title_fmt;
        unsafe {
            brush.SetColor(&base_col);
            ID2D1RenderTarget::DrawTextLayout(
                dc,
                origin,
                &self.title_layout,
                brush,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
            );

            // Single high-intensity 45-degree mirror sheen sweep (wide luminous glow + razor-bright core).
            if t_main >= TITLE_IN_END_SECS && t_main <= SHEEN_END_SECS {
                let s = clamp01((t_main - TITLE_IN_END_SECS) / (SHEEN_END_SECS - TITLE_IN_END_SECS));
                let sweep = ease_in_out_cubic(s);
                let edge_fade = (s * 7.0).min(1.0) * ((1.0 - s) * 7.0).min(1.0);
                let sa = title_alpha * edge_fade;
                if sa > 0.01 {
                    let text_left = (SETTINGS_W_DIP - self.title_text_w) * 0.5;
                    let text_cy = origin.y + TITLE_H * 0.5;
                    let pad = 56.0 + TITLE_H * 0.70;
                    let cx = lerp(text_left - pad, text_left + self.title_text_w + pad, sweep);

                    let passes: [(f32, [D2D1_GRADIENT_STOP; 5]); 2] = [
                        (
                            56.0,
                            [
                                D2D1_GRADIENT_STOP { position: 0.00, color: rgba(1.0, 1.0, 1.0, 0.0) },
                                D2D1_GRADIENT_STOP { position: 0.28, color: rgba(0.92, 0.97, 1.0, 0.34 * sa) },
                                D2D1_GRADIENT_STOP { position: 0.50, color: rgba(1.0, 1.0, 1.0, 0.88 * sa) },
                                D2D1_GRADIENT_STOP { position: 0.72, color: rgba(0.92, 0.97, 1.0, 0.34 * sa) },
                                D2D1_GRADIENT_STOP { position: 1.00, color: rgba(1.0, 1.0, 1.0, 0.0) },
                            ],
                        ),
                        (
                            22.0,
                            [
                                D2D1_GRADIENT_STOP { position: 0.00, color: rgba(1.0, 1.0, 1.0, 0.0) },
                                D2D1_GRADIENT_STOP { position: 0.32, color: rgba(1.0, 1.0, 1.0, 0.92 * sa) },
                                D2D1_GRADIENT_STOP { position: 0.50, color: rgba(1.0, 1.0, 1.0, 1.00 * sa) },
                                D2D1_GRADIENT_STOP { position: 0.68, color: rgba(1.0, 1.0, 1.0, 0.92 * sa) },
                                D2D1_GRADIENT_STOP { position: 1.00, color: rgba(1.0, 1.0, 1.0, 0.0) },
                            ],
                        ),
                    ];
                    for (band_half, stops) in passes {
                        let dx = band_half * FRAC_1_SQRT_2;
                        let dy = band_half * FRAC_1_SQRT_2;
                        if let Ok(sc) = ID2D1RenderTarget::CreateGradientStopCollection(
                            dc,
                            &stops,
                            D2D1_GAMMA_2_2,
                            D2D1_EXTEND_MODE_CLAMP,
                        ) {
                            let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                                startPoint: D2D_POINT_2F { x: cx - dx, y: text_cy - dy },
                                endPoint: D2D_POINT_2F { x: cx + dx, y: text_cy + dy },
                            };
                            if let Ok(sheen_brush) = dc.CreateLinearGradientBrush(&props, None, &sc) {
                                ID2D1RenderTarget::DrawTextLayout(
                                    dc,
                                    origin,
                                    &self.title_layout,
                                    &sheen_brush,
                                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                                );
                            }
                        }
                    }
                }
            }
        }
    }
}

fn build_sparkle_geo(dc: &ID2D1DeviceContext5) -> windows::core::Result<ID2D1PathGeometry> {
    unsafe {
        let factory: ID2D1Factory = dc.GetFactory()?;
        let geo = factory.CreatePathGeometry()?;
        let sink = geo.Open()?;
        sink.BeginFigure(D2D_POINT_2F { x: 0.0, y: -1.0 }, D2D1_FIGURE_BEGIN_FILLED);
        sink.AddBezier(&D2D1_BEZIER_SEGMENT {
            point1: D2D_POINT_2F { x: 0.14, y: -0.24 },
            point2: D2D_POINT_2F { x: 0.24, y: -0.14 },
            point3: D2D_POINT_2F { x: 1.0, y: 0.0 },
        });
        sink.AddBezier(&D2D1_BEZIER_SEGMENT {
            point1: D2D_POINT_2F { x: 0.24, y: 0.14 },
            point2: D2D_POINT_2F { x: 0.14, y: 0.24 },
            point3: D2D_POINT_2F { x: 0.0, y: 1.0 },
        });
        sink.AddBezier(&D2D1_BEZIER_SEGMENT {
            point1: D2D_POINT_2F { x: -0.14, y: 0.24 },
            point2: D2D_POINT_2F { x: -0.24, y: 0.14 },
            point3: D2D_POINT_2F { x: -1.0, y: 0.0 },
        });
        sink.AddBezier(&D2D1_BEZIER_SEGMENT {
            point1: D2D_POINT_2F { x: -0.24, y: -0.14 },
            point2: D2D_POINT_2F { x: -0.14, y: -0.24 },
            point3: D2D_POINT_2F { x: 0.0, y: -1.0 },
        });
        sink.EndFigure(D2D1_FIGURE_END_CLOSED);
        sink.Close()?;
        Ok(geo)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splash_timeline_hits_landing_wave_and_fade_milestones() {
        let peek = sample_recorded_greeting(0.18);
        assert!(peek.pose.body_x < 100.0 && peek.pose.body_y < 100.0);
        assert_eq!(peek.expr, Expression::Curious);

        let squash = sample_recorded_greeting(0.67);
        assert!(squash.pose.body_sx > 1.20 && squash.pose.body_sy < 0.80);

        let landed = sample_recorded_greeting(LAND_AT_SECS);
        assert!((landed.pose.body_x - LAND_X).abs() < 0.1);
        assert!((landed.pose.body_y - LAND_Y).abs() < 0.5);

        let wave = sample_recorded_greeting(1.15);
        assert_eq!(wave.expr, Expression::BigSmile);
        assert!(wave.pose.body_shear_y < -0.08, "expected right-side torso stretch while waving");
        assert!(wave.pose.right_hand.dy < -1.0, "expected raised right hand while waving");

        let end = sample_recorded_greeting(SPLASH_MAIN_SECS);
        assert!(end.pose.body_shear_y.abs() < 0.01);
        assert!(end.pose.right_hand.dy.abs() < 0.01);
    }

    #[test]
    fn splash_gpu_renders_full_sequence_and_fades_out() {
        let gpu = GpuContext::new().expect("GpuContext::new");
        let dc = gpu.create_device_context(96.0).expect("dc");
        let target = gpu.create_offscreen_bitmap(&dc, 960, 704, 96.0).expect("bmp");
        let mut splash = SettingsSplash::new(&gpu).expect("SettingsSplash::new");
        assert!((splash.splash_alpha() - 1.0).abs() < 1e-4);
        assert!((splash.content_alpha()).abs() < 1e-4);
        assert!(!splash.is_finished());

        unsafe { dc.SetTarget(&target); }
        let mut frames = 0;
        while !splash.is_finished() && frames < 200 {
            splash.advance_by(0.016);
            unsafe {
                dc.BeginDraw();
                dc.Clear(Some(&rgba(0.085, 0.085, 0.090, 0.78)));
                splash.draw(&dc, frames % 2 == 0);
                let _ = dc.EndDraw(None, None);
            }
            frames += 1;
        }
        unsafe { dc.SetTarget(None); }
        assert!(splash.is_finished(), "splash must finish within 200 frames");
        assert!(splash.splash_alpha() <= 0.001);
        assert!(splash.content_alpha() >= 0.999);
    }
}
