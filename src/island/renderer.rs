use std::time::Instant;
use windows::Foundation::Numerics::Matrix3x2;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_BORDER_MODE_HARD, D2D1_BORDER_MODE_SOFT, D2D1_COLOR_F, D2D1_COMPOSITE_MODE_SOURCE_OVER,
    D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_END_CLOSED, D2D1_GRADIENT_STOP, D2D_POINT_2F, D2D_RECT_F,
};
use windows::Win32::Graphics::Direct2D::{
    ID2D1Bitmap1, ID2D1Brush, ID2D1DeviceContext5, ID2D1Effect, ID2D1Geometry,
    ID2D1RadialGradientBrush, ID2D1RenderTarget, ID2D1SolidColorBrush,
    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_DRAW_TEXT_OPTIONS_CLIP,
    D2D1_DRAW_TEXT_OPTIONS_NO_SNAP, D2D1_ELLIPSE, D2D1_EXTEND_MODE_CLAMP, D2D1_GAMMA_2_2,
    D2D1_GAUSSIANBLUR_OPTIMIZATION_BALANCED, D2D1_GAUSSIANBLUR_OPTIMIZATION_SPEED,
    D2D1_GAUSSIANBLUR_PROP_BORDER_MODE, D2D1_GAUSSIANBLUR_PROP_OPTIMIZATION,
    D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION, D2D1_INTERPOLATION_MODE_LINEAR,
    D2D1_LAYER_OPTIONS1_NONE, D2D1_LAYER_PARAMETERS1, D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES,
    D2D1_ROUNDED_RECT, D2D1_TEXT_ANTIALIAS_MODE_DEFAULT,
};
use windows::Win32::Graphics::DirectWrite::{
    IDWriteTextFormat, DWRITE_CLUSTER_METRICS, DWRITE_FONT_WEIGHT_BOLD, DWRITE_FONT_WEIGHT_MEDIUM,
    DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_MEASURING_MODE_NATURAL,
    DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING,
    DWRITE_TEXT_ALIGNMENT_TRAILING,
};
use windows::Win32::System::SystemInformation::GetLocalTime;

use crate::audio::SPECTRUM_BANDS;
use crate::config::{AppConfig, GlassMaterial, IdleContent, LyricTransition};
use crate::gfx::svg::{IconKind, SvgIconCache};
use crate::gfx::{rgba, GpuContext};
use crate::physics::{clamp01, lerp, smoothstep};
use crate::smtc::MediaSnapshot;
use crate::power::{PowerBanner, PowerBannerKind};
use crate::system_events::{Banner, NoticeKind, SystemNotice};

pub const IDLE_WIDGET_RIGHT_TRIM: f32 = 5.0;
use crate::toast::ToastNotification;
use crate::xiaoyu::{XiaoyuChatWave, XiaoyuFrame, XiaoyuRenderer};

use super::side::{Side, SideShape, MINI_MEDIA_H, MINI_SIZE};
use super::COMPACT_PILL_H;

pub const MIN_CANVAS_W_DIP: f32 = 680.0;
pub const MAX_LYRIC_CANVAS_W_DIP: f32 = 4096.0;
pub const CANVAS_H_DIP: f32 = 224.0;
pub const LYRIC_COUNTDOWN_CONTENT_W: f32 = 38.0;
pub const DUAL_LYRIC_COMPACT_H: f32 = 36.0;
pub const LYRIC_GAP_LEFT: f32 = 5.5;
pub const LYRIC_GAP_RIGHT_VIZ: f32 = 6.0;
pub const LYRIC_GAP_RIGHT_PLAIN: f32 = 8.5;
/// Visual optical-center compensation for Microsoft YaHei UI CJK/Latin metrics inside compact pill.
const LYRIC_TEXT_OPTICAL_Y_OFFSET: f32 = -0.35;
const NEUTRAL_ACCENT: [f32; 3] = [0.34, 0.74, 1.0];
const LYRIC_BLUR_PAD_X: f32 = 10.0;
const LYRIC_BLUR_LANE_H: f32 = COMPACT_PILL_H;
const COMPACT_ART_SIZE: f32 = 18.0;
const COMPACT_ART_RADIUS: f32 = 6.5;
const COMPACT_VIZ_W: f32 = 19.0;
const COMPACT_VIZ_H: f32 = 12.0;
const SIDE_ITEM_INSET: f32 = 12.0;
const SIDE_ROW_H: f32 = MINI_MEDIA_H * 0.5;
const SIDE_BUTTON_W: f32 = 24.0;
const SIDE_BUTTON_GROUP_W: f32 = 4.0 * SIDE_BUTTON_W;
const SIDE_TIME_LANE: f32 = 40.0;
const SIDE_NO_TIMELINE_LANE: f32 = 65.0;
const SIDE_MEDIA_MIN_W: f32 =
    2.0 * (SIDE_ITEM_INSET + SIDE_TIME_LANE) + SIDE_BUTTON_GROUP_W + 40.0;
const LYRIC_SLIDE_DISTANCE: f32 = 13.0;
const LYRIC_SLIDE_BLUR_SIGMA: f32 = 3.2;
const LYRIC_PURE_BLUR_SIGMA: f32 = 3.6;
const WAVE_SLIDE_DISTANCE: f32 = 13.5;
const WAVE_BLUR_SIGMA: f32 = 3.0;
const WAVE_INCOMING_LEAD_SECS: f32 = 0.055;
const WAVE_OUT_PER_CHAR_SECS: f32 = 0.015;
const WAVE_OUT_MAX_SPREAD_SECS: f32 = 0.18;
const WAVE_IN_PER_CHAR_SECS: f32 = 0.018;
const WAVE_IN_MAX_SPREAD_SECS: f32 = 0.24;

#[derive(Debug, Clone)]
struct WaveCluster {
    utf16_start: usize,
    utf16_end: usize,
    x_offset: f32,
    width: f32,
    is_whitespace: bool,
    layout: Option<windows::Win32::Graphics::DirectWrite::IDWriteTextLayout>,
}

#[derive(Default)]
struct CachedWaveLayout {
    text: String,
    wide: Vec<u16>,
    clusters: Vec<WaveCluster>,
    line_layout: Option<windows::Win32::Graphics::DirectWrite::IDWriteTextLayout>,
    total_width: f32,
}

impl CachedWaveLayout {
    fn sync(&mut self, gpu: &GpuContext, fmt_leading: &IDWriteTextFormat, text: &str) {
        if self.text == text {
            return;
        }
        self.text.clear();
        self.text.push_str(text);
        self.wide.clear();
        self.wide.extend(text.encode_utf16());
        self.clusters.clear();
        self.line_layout = None;
        self.total_width = 0.0;
        if self.wide.is_empty() {
            return;
        }
        unsafe {
            let Ok(layout) =
                gpu.dwrite_factory
                    .CreateTextLayout(&self.wide, fmt_leading, 20000.0, 17.0)
            else {
                return;
            };
            let mut metrics =
                windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_METRICS::default();
            if layout.GetMetrics(&mut metrics).is_ok() {
                self.total_width = metrics.widthIncludingTrailingWhitespace;
            }
            let mut count = 0u32;
            let _ = layout.GetClusterMetrics(None, &mut count);
            if count == 0 {
                self.line_layout = Some(layout);
                return;
            }
            let mut raw = vec![DWRITE_CLUSTER_METRICS::default(); count as usize];
            if layout.GetClusterMetrics(Some(&mut raw), &mut count).is_ok() {
                let mut x = 0.0_f32;
                let mut u16_pos = 0usize;
                for c in raw.into_iter().take(count as usize) {
                    let len = c.length as usize;
                    let end = (u16_pos + len).min(self.wide.len());
                    if end > u16_pos {
                        let slice = &self.wide[u16_pos..end];
                        let is_whitespace = slice.iter().all(|&u| u == b' ' as u16 || u == 0x3000);
                        let char_layout = if is_whitespace {
                            None
                        } else {
                            gpu.dwrite_factory
                                .CreateTextLayout(slice, fmt_leading, c.width + 8.0, 17.0)
                                .ok()
                        };
                        self.clusters.push(WaveCluster {
                            utf16_start: u16_pos,
                            utf16_end: end,
                            x_offset: x,
                            width: c.width,
                            is_whitespace,
                            layout: char_layout,
                        });
                    }
                    x += c.width;
                    u16_pos = end;
                }
                if self.total_width <= 0.0 {
                    self.total_width = x;
                }
            }
            self.line_layout = Some(layout);
        }
    }

    /// Maps a UTF-16 word scan `(utf16_start, utf16_end, frac)` to an exact pixel X offset
    /// in `0.0..=self.total_width` using DirectWrite cluster metrics.
    fn x_for_utf16_scan(&self, utf16_start: usize, utf16_end: usize, frac: f32) -> f32 {
        if self.clusters.is_empty() || self.total_width <= 0.0 {
            return 0.0;
        }
        let x_at = |u16_idx: usize| -> f32 {
            if u16_idx == 0 {
                return 0.0;
            }
            for c in &self.clusters {
                if u16_idx <= c.utf16_start {
                    return c.x_offset;
                }
                if u16_idx < c.utf16_end {
                    let span = (c.utf16_end - c.utf16_start).max(1) as f32;
                    let sub = (u16_idx - c.utf16_start) as f32 / span;
                    return c.x_offset + c.width * sub;
                }
            }
            self.total_width
        };
        let x0 = x_at(utf16_start);
        if utf16_end <= utf16_start {
            return x0;
        }
        let x1 = x_at(utf16_end);
        lerp(x0, x1, clamp01(frac))
    }
}

/// Exact closed-form unit damped harmonic spring response (0 -> 1) at time `t >= 0`.
/// Gives every staggered character genuine nonlinear spring physics with zero per-char state.
fn eval_unit_spring(t: f32, stiffness: f32, bounce: f32) -> f32 {
    if t <= 0.0 {
        return 0.0;
    }
    let freq = stiffness.sqrt();
    let damping_ratio = (1.0 - bounce).clamp(0.01, 1.0);
    let decay = freq * damping_ratio;
    let osc = freq * (1.0 - damping_ratio * damping_ratio).sqrt();
    let env = (-decay * t).exp();
    let (s, c) = if osc > 1e-4 {
        let (sin, cos) = (osc * t).sin_cos();
        (sin / osc, cos)
    } else {
        (t, 1.0)
    };
    1.0 - env * (c + decay * s)
}

#[inline]
fn wave_stagger_secs(count: usize, max_spread: f32, per_char: f32) -> f32 {
    if count <= 1 {
        0.0
    } else {
        (max_spread / (count - 1) as f32).min(per_char)
    }
}

/// Computes exact completion duration for `SlideWave` so the last character's spring fully settles.
pub fn wave_transition_duration_secs(out_chars: usize, in_chars: usize) -> f32 {
    let out_spread = if out_chars > 1 {
        wave_stagger_secs(out_chars, WAVE_OUT_MAX_SPREAD_SECS, WAVE_OUT_PER_CHAR_SECS)
            * (out_chars - 1) as f32
    } else {
        0.0
    };
    let in_spread = if in_chars > 1 {
        wave_stagger_secs(in_chars, WAVE_IN_MAX_SPREAD_SECS, WAVE_IN_PER_CHAR_SECS)
            * (in_chars - 1) as f32
    } else {
        0.0
    };
    (WAVE_INCOMING_LEAD_SECS + in_spread + 0.45).max(out_spread + 0.24)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WaveBlurPass {
    /// Draw full alpha directly (used by `SlideWave`).
    All,
    /// Draw crisp portion `(1 - blur_weight)` directly on main target (used by `SlideWaveBlur`).
    CrispOnly,
    /// Draw soft blurred portion `blur_weight` into offscreen blur bitmap (used by `SlideWaveBlur`).
    BlurOnly,
}

/// Fast O(1) check whether any character/dot in a wave pass currently has non-zero blur weight,
/// avoiding wasted offscreen render-target switches & GPU blur dispatches on fully crisp/invisible frames.
fn wave_has_any_blur(elapsed: f32, count: usize, is_outgoing: bool) -> bool {
    if count == 0 {
        return false;
    }
    if is_outgoing {
        let spread = if count > 1 {
            wave_stagger_secs(count, WAVE_OUT_MAX_SPREAD_SECS, WAVE_OUT_PER_CHAR_SECS)
                * (count - 1) as f32
        } else {
            0.0
        };
        elapsed > 0.015 && elapsed < spread + 0.205
    } else {
        let spread = if count > 1 {
            wave_stagger_secs(count, WAVE_IN_MAX_SPREAD_SECS, WAVE_IN_PER_CHAR_SECS)
                * (count - 1) as f32
        } else {
            0.0
        };
        elapsed > WAVE_INCOMING_LEAD_SECS && elapsed < WAVE_INCOMING_LEAD_SECS + spread + 0.245
    }
}

/// Returns `(dy, alpha, blur_weight)` for outgoing character `idx` in `SlideWave` / `SlideWaveBlur`.
fn wave_char_outgoing(elapsed: f32, idx: usize, count: usize) -> (f32, f32, f32) {
    let stagger = wave_stagger_secs(count, WAVE_OUT_MAX_SPREAD_SECS, WAVE_OUT_PER_CHAR_SECS);
    let u = (elapsed - idx as f32 * stagger).max(0.0);
    if u <= 0.0 {
        return (0.0, 1.0, 0.0);
    }
    let p = clamp01(u / 0.21);
    let curve = p * p * (3.0 - 2.0 * p);
    let dy = -WAVE_SLIDE_DISTANCE * curve;
    let alpha = 1.0 - smoothstep(0.03, 0.20, u);
    let blur_w = smoothstep(0.015, 0.10, u);
    (dy, alpha, blur_w)
}

/// Returns `(dy, alpha, blur_weight)` for incoming character `idx` in `SlideWave` / `SlideWaveBlur`.
fn wave_char_incoming(elapsed: f32, idx: usize, count: usize) -> (f32, f32, f32) {
    let stagger = wave_stagger_secs(count, WAVE_IN_MAX_SPREAD_SECS, WAVE_IN_PER_CHAR_SECS);
    let u = elapsed - (WAVE_INCOMING_LEAD_SECS + idx as f32 * stagger);
    if u <= 0.0 {
        return (WAVE_SLIDE_DISTANCE, 0.0, 1.0);
    }
    let spring = eval_unit_spring(u, 260.0, 0.0);
    let dy = WAVE_SLIDE_DISTANCE * (1.0 - spring);
    let alpha = smoothstep(0.0, 0.13, u);
    let blur_w = 1.0 - smoothstep(0.07, 0.24, u);
    (dy, alpha, blur_w)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LyricContent<'a> {
    Empty,
    Text(&'a str),
    Countdown,
}

impl LyricContent<'_> {
    pub fn is_empty(self) -> bool {
        matches!(self, Self::Empty)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct LyricRenderState<'a> {
    pub current: LyricContent<'a>,
    pub outgoing: LyricContent<'a>,
    pub transitioning: bool,
    /// Nonlinear damped spring value (starts at 0.0, springs organically to 1.0).
    pub spring_value: f32,
    /// Monotonic transition elapsed seconds (for strictly non-reversing opacity & blur).
    pub elapsed_secs: f32,
    pub transition_mode: LyricTransition,
    /// Countdown remaining seconds in `(0.0, COUNTDOWN_WINDOW_SECS]` when showing KTV dots.
    pub countdown_remaining: f32,
    pub horizontal_offset: f32,
    /// Optional word-by-word Karaoke scan `(utf16_start, utf16_end, frac)` for `current` line.
    pub karaoke_scan: Option<(usize, usize, f32)>,
    /// Optional second line (translation or upcoming next line) when dual-line lyrics are active.
    pub secondary: Option<&'a str>,
    pub outgoing_secondary: Option<&'a str>,
    pub dual_active: bool,
}

impl Default for LyricRenderState<'_> {
    fn default() -> Self {
        Self {
            current: LyricContent::Empty,
            outgoing: LyricContent::Empty,
            transitioning: false,
            spring_value: 1.0,
            elapsed_secs: 1.0,
            transition_mode: LyricTransition::SlideBlur,
            countdown_remaining: 0.0,
            horizontal_offset: 0.0,
            karaoke_scan: None,
            secondary: None,
            outgoing_secondary: None,
            dual_active: false,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct LyricLayerKinematics {
    dy: f32,
    alpha: f32,
    blur_sigma: f32,
}

fn lyric_transition_kinematics(
    spring_val: f32,
    elapsed: f32,
    mode: LyricTransition,
    allow_blur: bool,
) -> (LyricLayerKinematics, LyricLayerKinematics) {
    let t = elapsed.max(0.0);
    let use_slide = matches!(mode, LyricTransition::SlideBlur | LyricTransition::Slide);
    let use_blur = allow_blur && matches!(mode, LyricTransition::SlideBlur | LyricTransition::Blur);

    // Outgoing glides upward along a crisp nonlinear exponential curve (never reverses).
    let out_dy = if use_slide {
        -LYRIC_SLIDE_DISTANCE * (1.0 - (-8.5 * t).exp())
    } else {
        0.0
    };
    // Incoming rises along the real nonlinear damped harmonic spring (organic velocity + subtle settle).
    let in_dy = if use_slide {
        LYRIC_SLIDE_DISTANCE * (1.0 - spring_val)
    } else {
        0.0
    };

    let (out_alpha, in_alpha) = match mode {
        LyricTransition::Blur => (
            1.0 - smoothstep(0.0, 0.24, t),
            smoothstep(0.09, 0.34, t),
        ),
        LyricTransition::Slide
        | LyricTransition::SlideWave
        | LyricTransition::SlideWaveBlur
        | LyricTransition::LineCarousel => (
            1.0 - smoothstep(0.0, 0.22, t),
            smoothstep(0.05, 0.26, t),
        ),
        LyricTransition::SlideBlur => (
            1.0 - smoothstep(0.0, 0.23, t),
            smoothstep(0.05, 0.28, t),
        ),
    };

    let (out_sigma, in_sigma) = if use_blur {
        let peak = if mode == LyricTransition::Blur {
            LYRIC_PURE_BLUR_SIGMA
        } else {
            LYRIC_SLIDE_BLUR_SIGMA
        };
        let s_out = peak * (1.0 - (-10.5 * t).exp());
        let s_in = if mode == LyricTransition::Blur {
            peak * (1.0 - smoothstep(0.09, 0.40, t))
        } else {
            peak * (1.0 - smoothstep(0.05, 0.36, t))
        };
        (s_out, s_in)
    } else {
        (0.0, 0.0)
    };

    (
        LyricLayerKinematics {
            dy: out_dy,
            alpha: out_alpha,
            blur_sigma: out_sigma,
        },
        LyricLayerKinematics {
            dy: in_dy,
            alpha: in_alpha,
            blur_sigma: in_sigma,
        },
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HitTarget {
    None,
    PillBody,
    BtnPrev,
    BtnPlayPause,
    BtnNext,
    BtnSettings,
    ProgressBar,
    PrevSession,
    NextSession,
    AlbumArt,
    Clipboard(crate::widgets::ClipboardHit),
    Calendar(crate::widgets::CalendarHit),
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub fn contains(&self, px: f32, py: f32) -> bool {
        self.w > 0.0
            && self.h > 0.0
            && px >= self.x
            && px <= self.x + self.w
            && py >= self.y
            && py <= self.y + self.h
    }

    pub fn contains_rounded(&self, x: f32, y: f32, radius: f32, padding: f32) -> bool {
        if self.w <= 0.0 || self.h <= 0.0 {
            return false;
        }
        let half_w = self.w * 0.5;
        let half_h = self.h * 0.5;
        let r = radius.min(half_w).min(half_h);
        let dx = ((x - (self.x + half_w)).abs() - (half_w - r)).max(0.0);
        let dy = ((y - (self.y + half_h)).abs() - (half_h - r)).max(0.0);
        dx * dx + dy * dy <= (r + padding).powi(2)
    }

    pub fn d2d(&self) -> D2D_RECT_F {
        D2D_RECT_F {
            left: self.x,
            top: self.y,
            right: self.x + self.w,
            bottom: self.y + self.h,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct IslandLayout {
    pub pill: Rect,
    pub corner_radius: f32,
    pub btn_prev: Rect,
    pub btn_play: Rect,
    pub btn_next: Rect,
    pub btn_settings: Rect,
    pub progress_hit: Rect,
    pub progress_bar: Rect,
    pub btn_page_prev: Rect,
    pub btn_page_next: Rect,
    pub art_hit: Rect,
    pub widget_hits: [Rect; crate::widgets::WidgetKind::COUNT],
    pub clipboard_layout: crate::widgets::ClipboardCardLayout,
    pub calendar_layout: crate::widgets::CalendarCardLayout,
    panel_opacity: f32,
    side_shape: Option<SideShape>,
}

impl IslandLayout {
    fn layout_side_media_controls(&mut self, side: Side, media: &MediaSnapshot) {
        let row_y = self.pill.y + self.pill.h * 0.5;
        let left = self.pill.x + SIDE_ITEM_INSET;
        let right = self.pill.x + self.pill.w - SIDE_ITEM_INSET;
        let (settings_x, transport_x, timeline_left, timeline_right) = match side {
            Side::Left => (left, left + SIDE_BUTTON_W, left + SIDE_BUTTON_GROUP_W, right),
            Side::Right => {
                let transport_x = right - SIDE_BUTTON_GROUP_W;
                (right - SIDE_BUTTON_W, transport_x, left, transport_x)
            }
        };
        let button = |x| Rect {
            x,
            y: row_y,
            w: SIDE_BUTTON_W,
            h: SIDE_ROW_H,
        };
        // Settings hugs the screen edge. Transport always reads previous, play, next.
        self.btn_settings = button(settings_x);
        self.btn_prev = button(transport_x);
        self.btn_play = button(transport_x + SIDE_BUTTON_W);
        self.btn_next = button(transport_x + 2.0 * SIDE_BUTTON_W);

        let has_timeline = media.has_timeline();
        let (left_label, right_label) = if has_timeline {
            (SIDE_TIME_LANE, SIDE_TIME_LANE)
        } else {
            (SIDE_NO_TIMELINE_LANE, 4.0)
        };
        let bar_x = timeline_left + left_label;
        let bar_w = (timeline_right - right_label - bar_x).max(0.0);
        self.progress_bar = Rect {
            x: bar_x,
            y: row_y + (SIDE_ROW_H - 4.0) * 0.5,
            w: bar_w,
            h: 4.0,
        };
        self.progress_hit = if has_timeline && media.can_seek {
            Rect {
                x: bar_x - 4.0,
                y: row_y,
                w: bar_w + 8.0,
                h: SIDE_ROW_H,
            }
        } else {
            Rect::default()
        };
    }

    pub(super) fn contains(&self, x: f32, y: f32, padding: f32) -> bool {
        if let Some(shape) = self.side_shape {
            shape.contains(x, y, padding)
        } else {
            self.pill
                .contains_rounded(x, y, self.corner_radius, padding)
        }
    }

    pub(super) fn outline_bounds(&self) -> Rect {
        self.side_shape.map_or(self.pill, SideShape::bounds)
    }

    pub(super) fn widget_at(&self, x: f32, y: f32) -> Option<crate::widgets::WidgetKind> {
        for kind in crate::widgets::WidgetKind::ALL {
            let r = self.widget_hits[kind.index()];
            if r.w > 1.0 && r.h > 1.0 && r.contains(x, y) {
                return Some(kind);
            }
        }
        None
    }
}

struct SideMediaHeader {
    art: Rect,
    viz: Rect,
    lyric: Rect,
    lyric_clip: Rect,
    progress: f32,
}

pub(super) fn side_content_reserve(show_visualizer: bool) -> f32 {
    let left = SIDE_ITEM_INSET + COMPACT_ART_SIZE + LYRIC_GAP_LEFT;
    let right = if show_visualizer {
        SIDE_ITEM_INSET + COMPACT_VIZ_W + LYRIC_GAP_RIGHT_VIZ
    } else {
        SIDE_ITEM_INSET
    };
    left + right
}

pub(super) fn side_media_width(content_width: f32, show_visualizer: bool) -> f32 {
    // Leave a small optical margin for glyph overhangs, just as on the horizontal island.
    (content_width + side_content_reserve(show_visualizer) + 2.0).max(SIDE_MEDIA_MIN_W)
}

impl SideMediaHeader {
    fn new(pill: Rect, side: Side, morph: f32, show_visualizer: bool) -> Self {
        let progress = smoothstep(0.08, 0.93, morph);
        let cy = pill.y + pill.h * 0.5;
        // Keep both rows centered as one group while the height spring settles.
        let first_row_y = cy - SIDE_ROW_H;
        let first_row_cy = first_row_y + SIDE_ROW_H * 0.5;
        let mini_half = MINI_SIZE * 0.5;
        let compact_cx = match side {
            Side::Left => pill.x + mini_half,
            Side::Right => pill.x + pill.w - mini_half,
        };
        let compact_art_cy = if show_visualizer {
            pill.y + pill.h * 0.25
        } else {
            cy
        };
        let art = Rect {
            x: lerp(
                compact_cx - COMPACT_ART_SIZE * 0.5,
                pill.x + SIDE_ITEM_INSET,
                progress,
            ),
            y: lerp(compact_art_cy, first_row_cy, progress) - COMPACT_ART_SIZE * 0.5,
            w: COMPACT_ART_SIZE,
            h: COMPACT_ART_SIZE,
        };
        let viz = Rect {
            x: lerp(
                compact_cx - COMPACT_VIZ_W * 0.5,
                pill.x + pill.w - SIDE_ITEM_INSET - COMPACT_VIZ_W,
                progress,
            ),
            y: lerp(pill.y + pill.h * 0.75, first_row_cy, progress),
            w: COMPACT_VIZ_W,
            h: COMPACT_VIZ_H,
        };
        let lane_left = art.x + art.w + LYRIC_GAP_LEFT;
        let lane_right = if show_visualizer {
            viz.x - LYRIC_GAP_RIGHT_VIZ
        } else {
            pill.x + pill.w - SIDE_ITEM_INSET
        };
        let lyric = Rect {
            x: lane_left,
            y: first_row_cy - LYRIC_BLUR_LANE_H * 0.5,
            w: (lane_right - lane_left).max(0.0),
            h: LYRIC_BLUR_LANE_H,
        };
        let lyric_clip = Rect {
            y: first_row_y,
            h: SIDE_ROW_H,
            ..lyric
        };
        Self {
            art,
            viz,
            lyric,
            lyric_clip,
            progress,
        }
    }
}

struct MediaHeader {
    art: Rect,
    art_radius: f32,
    title: Rect,
    title_scale: f32,
    /// Constant final DirectWrite width for expanded title & artist (immune to spring overshoot!).
    expanded_title_lane: f32,
    visualizer: Rect,
    progress: f32,
}

impl MediaHeader {
    fn new(
        pill: Rect,
        compact_width: f32,
        expanded_width: f32,
        show_visualizer: bool,
        has_metadata: bool,
    ) -> Self {
        // Keep the compact layout fixed around the spring's final crossing (above 36dp dual-line height).
        let t = smoothstep(38.0, 142.0, pill.h);
        // Only apply gentle rebound inset on small collapse undershoots (<= 6dp),
        // never on large compact-to-compact lyric width changes.
        let undershoot = compact_width - pill.w;
        let inset = if undershoot > 0.0 && undershoot <= 6.0 {
            undershoot * 0.5 * (1.0 - t)
        } else {
            0.0
        };
        let compact_h_clamped = pill.h.clamp(28.0, DUAL_LYRIC_COMPACT_H);
        let compact_cy = compact_h_clamped * 0.5;
        // Scale compact album cover smoothly from 18dp (single-line 28dp pill) to 26dp (dual-line 36dp pill)
        // for optical balance with stacked dual-line lyrics while keeping identical 5dp top/bottom margins.
        let dual_t = clamp01((compact_h_clamped - 28.0) / (DUAL_LYRIC_COMPACT_H - 28.0));
        let compact_art_size = lerp(COMPACT_ART_SIZE, 26.0, dual_t);
        let compact_art_radius = lerp(COMPACT_ART_RADIUS, 9.0, dual_t);
        let art_size = lerp(compact_art_size, 50.0, t);
        let art_radius = lerp(compact_art_radius, 16.0, t);
        let art = Rect {
            x: pill.x + lerp(6.0, 16.0, t) - inset,
            y: pill.y + lerp(compact_cy - compact_art_size * 0.5, 15.0, t),
            w: art_size,
            h: art_size,
        };
        let title_x = art.x + art.w + lerp(7.0, 12.0, t);
        let title_scale = lerp(1.0, 1.2, t);
        let title_h = 17.0 * title_scale;
        let compact_reserve = if show_visualizer { 32.0 } else { 8.0 };
        let reserve = lerp(compact_reserve, 44.0, t) - inset;
        let compact_lane = (compact_width - 31.0 - compact_reserve).max(1.0);
        let expanded_title_lane = (expanded_width - 78.0 - 44.0).max(40.0);
        let title_lane = lerp(compact_lane, pill.w.max(compact_lane), t) * title_scale;
        let compact_title_y = pill.y + compact_cy - 17.0 * 0.5;
        let expanded_title_y =
            pill.y + 15.0 + 25.0 - if has_metadata { 8.0 } else { 0.0 } - (17.0 * 1.2) * 0.5;
        let title = Rect {
            x: title_x,
            y: lerp(compact_title_y, expanded_title_y, t),
            w: (pill.x + pill.w - reserve - title_x).clamp(0.0, title_lane),
            h: title_h,
        };
        let visualizer = Rect {
            x: pill.x + pill.w - lerp(27.0, 36.0, t) + inset,
            y: pill.y + lerp(compact_cy, 56.0, t),
            w: lerp(COMPACT_VIZ_W, 22.0, t),
            h: 0.0,
        };
        Self {
            art,
            art_radius,
            title,
            title_scale,
            expanded_title_lane,
            visualizer,
            progress: t,
        }
    }

    fn cover_opacity(&self, playing: bool, transition: f32) -> f32 {
        lerp(if playing { 1.0 } else { 0.65 }, 1.0, self.progress) * (1.0 - 0.25 * transition)
    }
}

fn transition_blur_sigma(enabled: bool, morph: f32, track_pulse: f32) -> f32 {
    if !enabled {
        return 0.0;
    }
    let compact_sigma = (morph * 11.0).min(9.0);
    let expanded_sigma = (1.0 - morph) * 12.0;
    let shape_sigma = lerp(compact_sigma, expanded_sigma, smoothstep(0.30, 0.68, morph));
    let sigma = (shape_sigma + track_pulse * 6.5).min(12.0);
    if sigma > 0.35 {
        sigma
    } else {
        0.0
    }
}

fn square_crop(width: f32, height: f32) -> D2D_RECT_F {
    let size = width.min(height);
    let left = (width - size) * 0.5;
    let top = (height - size) * 0.5;
    D2D_RECT_F {
        left,
        top,
        right: left + size,
        bottom: top + size,
    }
}

#[cfg(test)]
mod tests {
    use super::{
        side_media_width, square_crop, transition_blur_sigma, IslandLayout, MediaHeader, Rect,
        Side, SideMediaHeader, MINI_MEDIA_H, MINI_SIZE, SIDE_ITEM_INSET, SIDE_ROW_H,
    };
    use crate::island::soften_undershoot;
    use crate::physics::Spring;
    use crate::smtc::MediaSnapshot;

    #[test]
    fn side_header_reserves_the_whole_lyric_in_one_row() {
        for show_visualizer in [false, true] {
            for width in [30.0, 400.0, 1200.0, 3200.0] {
                let w = side_media_width(width, show_visualizer);
                let pill = Rect {
                    x: 8.0,
                    y: 11.0,
                    w,
                    h: MINI_MEDIA_H,
                };
                for side in [Side::Left, Side::Right] {
                    let header = SideMediaHeader::new(pill, side, 1.0, show_visualizer);
                    assert!(header.lyric.w >= width);
                    assert_eq!(header.lyric_clip.y, pill.y);
                    assert_eq!(header.lyric_clip.h, SIDE_ROW_H);
                    assert_eq!(SIDE_ROW_H, MINI_SIZE);
                    assert!(header.art.y + header.art.h <= pill.y + SIDE_ROW_H);
                    if show_visualizer {
                        assert!(header.viz.x > header.lyric.x + header.lyric.w);
                        assert!(header.viz.y + header.viz.h * 0.5 <= pill.y + SIDE_ROW_H);
                    }
                }
            }
        }
    }

    #[test]
    fn side_media_controls_stay_at_the_seam_and_keep_transport_order() {
        for duration_secs in [0.0, 180.0] {
            let media = MediaSnapshot {
                has_session: true,
                can_seek: true,
                duration_secs,
                ..Default::default()
            };
            for content_width in [30.0, 600.0, 1400.0] {
                let pill = Rect {
                    x: 24.0,
                    y: 8.0,
                    w: side_media_width(content_width, true),
                    h: MINI_MEDIA_H,
                };
                let mut left = IslandLayout {
                    pill,
                    ..Default::default()
                };
                let mut right = left.clone();
                left.layout_side_media_controls(Side::Left, &media);
                right.layout_side_media_controls(Side::Right, &media);
                assert_eq!(left.btn_settings.x - pill.x, SIDE_ITEM_INSET);
                assert_eq!(
                    pill.x + pill.w - (right.btn_settings.x + right.btn_settings.w),
                    SIDE_ITEM_INSET
                );
                assert_eq!(left.btn_prev.x, left.btn_settings.x + left.btn_settings.w);
                assert_eq!(right.btn_settings.x, right.btn_next.x + right.btn_next.w);
                for layout in [&left, &right] {
                    assert_eq!(layout.btn_play.x, layout.btn_prev.x + layout.btn_prev.w);
                    assert_eq!(layout.btn_next.x, layout.btn_play.x + layout.btn_play.w);
                }
                assert!(left.progress_bar.x >= left.btn_next.x + left.btn_next.w);
                assert!(right.progress_bar.x + right.progress_bar.w <= right.btn_prev.x);
                assert_eq!(left.progress_bar.w, right.progress_bar.w);
                if media.has_timeline() {
                    assert!(left.progress_hit.x >= left.btn_next.x + left.btn_next.w);
                    assert!(right.progress_hit.x + right.progress_hit.w <= right.btn_prev.x);
                } else {
                    assert_eq!(left.progress_hit, Rect::default());
                    assert_eq!(right.progress_hit, Rect::default());
                }
            }
        }
    }

    #[test]
    fn blur_applies_only_to_enabled_transitions() {
        assert_eq!(transition_blur_sigma(false, 0.5, 1.0), 0.0);
        assert_eq!(transition_blur_sigma(true, 0.0, 0.0), 0.0);
        assert_eq!(transition_blur_sigma(true, 1.0, 0.0), 0.0);
        assert!(transition_blur_sigma(true, 0.45, 0.0) > 4.0);
        assert_eq!(transition_blur_sigma(true, 0.0, 1.0), 6.5);
        assert_eq!(transition_blur_sigma(true, 1.0, 1.0), 6.5);
    }

    #[test]
    fn compact_title_keeps_its_lane_during_rebound() {
        for fps in [30, 60, 120, 144, 280] {
            for bounce in [0.0, 0.34, 0.40] {
                for (compact, visualizer) in [(150.0, true), (126.0, false), (480.0, true)] {
                    let mut width = Spring::new(326.0, 290.0, bounce);
                    let mut height = Spring::new(142.0, 290.0, bounce);
                    width.set_target(compact);
                    height.set_target(28.0);
                    let settled = MediaHeader::new(
                        Rect {
                            x: 0.0,
                            y: 10.0,
                            w: compact,
                            h: 28.0,
                        },
                        compact,
                        326.0,
                        visualizer,
                        true,
                    );
                    let dt = 1.0 / fps as f32;
                    for _ in 0..fps {
                        width.update(dt, 0.05);
                        height.update(dt, 0.05);
                        let w = soften_undershoot(width.value, compact.min(326.0), 5.0);
                        let h = soften_undershoot(height.value, 28.0, 3.0);
                        let header = MediaHeader::new(
                            Rect {
                                x: 0.0,
                                y: 10.0,
                                w,
                                h,
                            },
                            compact,
                            326.0,
                            visualizer,
                            true,
                        );
                        if height.value <= 28.0 && compact <= 326.0 {
                            assert!((header.title.w - settled.title.w).abs() < 0.001);
                        }
                        // Expanded title layout lane stays strictly invariant to pill.w spring bounce
                        assert_eq!(header.expanded_title_lane, settled.expanded_title_lane);
                        assert!(header.art.y >= 10.0);
                        assert!(header.art.y + header.art.h <= 10.0 + h);
                    }
                }
            }
        }
    }

    #[test]
    fn crops_wide_and_tall_art_to_center_without_stretching() {
        let wide = square_crop(150.0, 50.0);
        assert_eq!(
            (wide.left, wide.top, wide.right, wide.bottom),
            (50.0, 0.0, 100.0, 50.0)
        );
        let tall = square_crop(50.0, 150.0);
        assert_eq!(
            (tall.left, tall.top, tall.right, tall.bottom),
            (0.0, 50.0, 50.0, 100.0)
        );
    }

    #[test]
    fn rounded_hit_area_rejects_its_transparent_corners() {
        let pill = Rect {
            x: 22.1,
            y: 10.0,
            w: 150.0,
            h: 28.0,
        };
        assert!(!pill.contains_rounded(22.1, 10.0, 14.0, 0.0));
        assert!(pill.contains_rounded(97.1, 24.0, 14.0, 0.0));
        assert!(!pill.contains_rounded(97.1, 39.0, 14.0, 0.0));
        assert!(pill.contains_rounded(97.1, 39.0, 14.0, 3.0));
    }

    #[test]
    fn lyric_kinematics_use_nonlinear_spring_and_visible_blur() {
        use super::{lyric_transition_kinematics, LyricTransition, LYRIC_SLIDE_BLUR_SIGMA};
        // Mid-transition with nonlinear spring rising cleanly
        let (out_mid, in_mid) =
            lyric_transition_kinematics(0.75, 0.14, LyricTransition::SlideBlur, true);
        assert!(out_mid.dy < -8.0);
        assert!(in_mid.dy > 2.0 && in_mid.dy < 4.5);
        assert!(out_mid.blur_sigma > 2.2 && out_mid.blur_sigma <= LYRIC_SLIDE_BLUR_SIGMA);
        assert!(in_mid.blur_sigma > 1.8 && in_mid.blur_sigma <= LYRIC_SLIDE_BLUR_SIGMA);

        // Nonlinear spring overshoot moves incoming slightly past 0 then settles cleanly
        let (_, in_over) =
            lyric_transition_kinematics(1.04, 0.28, LyricTransition::SlideBlur, true);
        assert!(in_over.dy < 0.0);

        // Slide-only / performance mode disables blur completely
        let (out_slide, in_slide) =
            lyric_transition_kinematics(0.6, 0.12, LyricTransition::Slide, true);
        assert_eq!(out_slide.blur_sigma, 0.0);
        assert_eq!(in_slide.blur_sigma, 0.0);
        assert!(out_slide.dy < 0.0 && in_slide.dy > 0.0);

        // Blur-only disables vertical slide and provides visible optical blur
        let (out_blur, in_blur) =
            lyric_transition_kinematics(0.5, 0.16, LyricTransition::Blur, true);
        assert_eq!(out_blur.dy, 0.0);
        assert_eq!(in_blur.dy, 0.0);
        assert!(out_blur.blur_sigma > 2.5);
        assert!(in_blur.blur_sigma > 2.0);
    }

    #[test]
    fn wave_slide_staggers_characters_in_a_continuous_spring_ribbon() {
        use super::{wave_char_incoming, wave_char_outgoing, wave_transition_duration_secs};
        let n = 10;
        // Outgoing: earlier characters peel upward and soften into blur ahead of later characters
        let (dy0, a0, bw0) = wave_char_outgoing(0.10, 0, n);
        let (dy4, a4, bw4) = wave_char_outgoing(0.10, 4, n);
        let (dy9, a9, bw9) = wave_char_outgoing(0.10, 9, n);
        assert!(dy0 < dy4 && dy4 < dy9);
        assert!(a0 < a4 && a9 == 1.0);
        assert!(bw0 > bw4 && bw9 == 0.0);

        // Incoming: earlier characters rise and sharpen into focus ahead of later characters
        let (idy0, ia0, ibw0) = wave_char_incoming(0.18, 0, n);
        let (idy4, ia4, ibw4) = wave_char_incoming(0.18, 4, n);
        let (_, ia9, _) = wave_char_incoming(0.18, 9, n);
        assert!(idy0 < idy4);
        assert!(ia0 > ia4 && ia9 == 0.0);
        assert!(ibw0 < ibw4);

        // After computed transition duration, last character has cleanly settled crisp at dy ~ 0, alpha = 1
        // and critically-damped spring never overshoots upward (dy >= 0 throughout).
        let dur = wave_transition_duration_secs(n, n);
        for step in 0..=40 {
            let t = dur * (step as f32 / 40.0);
            let (dy, _, _) = wave_char_incoming(t, 0, n);
            assert!(dy >= -0.01, "unexpected upward overshoot dy={dy} at t={t}");
        }
        let (end_dy, end_a, end_bw) = wave_char_incoming(dur, n - 1, n);
        assert!(end_dy.abs() < 0.25);
        assert_eq!(end_a, 1.0);
        assert_eq!(end_bw, 0.0);
    }
}

pub struct IslandRenderer {
    fmt_compact_title: IDWriteTextFormat,
    fmt_compact_lyric: IDWriteTextFormat,
    fmt_compact_lyric_leading: IDWriteTextFormat,
    fmt_dual_lyric_primary: IDWriteTextFormat,
    fmt_dual_lyric_secondary: IDWriteTextFormat,
    fmt_idle_time: IDWriteTextFormat,
    fmt_idle_sub: IDWriteTextFormat,
    fmt_exp_title: IDWriteTextFormat,
    fmt_exp_artist: IDWriteTextFormat,
    fmt_time_left: IDWriteTextFormat,
    fmt_time_right: IDWriteTextFormat,
    fmt_timeline_unavailable: IDWriteTextFormat,
    fmt_toast_title: IDWriteTextFormat,
    fmt_toast_body: IDWriteTextFormat,
    fmt_toast_app: IDWriteTextFormat,
    fmt_toast_time: IDWriteTextFormat,

    dpi: f32,
    blur_effect: Option<ID2D1Effect>,
    lyric_blur_effect_out: Option<ID2D1Effect>,
    lyric_blur_effect_in: Option<ID2D1Effect>,
    offscreen_content: Option<ID2D1Bitmap1>,
    offscreen_px_size: (u32, u32),
    lyric_blur_out: Option<ID2D1Bitmap1>,
    lyric_blur_in: Option<ID2D1Bitmap1>,
    lyric_blur_px_size: (u32, u32),
    morph_blur_last_used_at: Instant,
    lyric_blur_last_used_at: Instant,
    solid_brush: ID2D1SolidColorBrush,
    cached_clip_key: (u32, u32, u32, u32, u32),
    cached_clip_geo: Option<windows::Win32::Graphics::Direct2D::ID2D1RoundedRectangleGeometry>,
    cached_art_clip_key: (i32, i32, i32, i32, i32),
    cached_art_clip_geo: Option<windows::Win32::Graphics::Direct2D::ID2D1RoundedRectangleGeometry>,
    svg: SvgIconCache,
    notice_text: String,
    notice_text_width:f32,

    album_art: Option<ID2D1Bitmap1>,
    album_art_key: Option<(u64, u64)>,
    toast_art_id: u64,
    toast_avatar: Option<ID2D1Bitmap1>,
    toast_app_icon: Option<ID2D1Bitmap1>,
    toast_measure_id: u64,
    toast_measured_w: f32,
    toast_measured_right_w: f32,
    idle_clock_measure_text: String,
    idle_clock_measured_w: f32,
    accent_rgb: [f32; 3],
    cover_glow_transition: f32,
    background_glow: Option<([u32; 4], ID2D1RadialGradientBrush)>,
    target_accent_rgb: [f32; 3],
    cached_title_text: String,
    cached_title_width: f32,
    cached_lyric_text: String,
    cached_lyric_utf16: Vec<u16>,
    cached_lyric_width: f32,
    cached_xiaoyu_greeting: String,
    cached_xiaoyu_greeting_utf16: Vec<u16>,
    cached_xiaoyu_greeting_width: f32,
    cached_xiaoyu_exp_headline: String,
    cached_xiaoyu_exp_subline: String,
    cached_xiaoyu_exp_width: f32,
    xiaoyu_wave_cache: CachedWaveLayout,
    xiaoyu_renderer: XiaoyuRenderer,
    widget_renderer: crate::widgets::WidgetRenderer,
    wave_out_cache: CachedWaveLayout,
    wave_in_cache: CachedWaveLayout,

    pub layout: IslandLayout,
}

impl IslandRenderer {
    pub fn new(
        gpu: &GpuContext,
        dc: &ID2D1DeviceContext5,
        dpi: f32,
    ) -> windows::core::Result<Self> {
        let font = "Microsoft YaHei UI";
        let text_font = crate::gfx::windows_version().ui_text_font();
        let fmt_compact_title = gpu.create_text_format(
            font,
            11.5,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            true,
        )?;
        let fmt_compact_lyric = gpu.create_text_format(
            font,
            11.5,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_TEXT_ALIGNMENT_CENTER,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
        )?;
        let fmt_compact_lyric_leading = gpu.create_text_format(
            font,
            11.5,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
        )?;
        let fmt_dual_lyric_primary = gpu.create_text_format(
            font,
            11.2,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_TEXT_ALIGNMENT_CENTER,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
        )?;
        let fmt_dual_lyric_secondary = gpu.create_text_format(
            font,
            8.6,
            DWRITE_FONT_WEIGHT_MEDIUM,
            DWRITE_TEXT_ALIGNMENT_CENTER,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
        )?;
        let fmt_idle_time = gpu.create_text_format(
            font,
            11.6,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_TEXT_ALIGNMENT_CENTER,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
        )?;
        let fmt_idle_sub = gpu.create_text_format(
            font,
            11.2,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            true,
        )?;
        let fmt_exp_title = gpu.create_text_format(
            font,
            13.8,
            DWRITE_FONT_WEIGHT_BOLD,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            true,
        )?;
        let fmt_exp_artist = gpu.create_text_format(
            font,
            11.4,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            true,
        )?;
        let fmt_time_left = gpu.create_text_format(
            text_font,
            10.2,
            DWRITE_FONT_WEIGHT_MEDIUM,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
        )?;
        let fmt_time_right = gpu.create_text_format(
            text_font,
            10.2,
            DWRITE_FONT_WEIGHT_MEDIUM,
            DWRITE_TEXT_ALIGNMENT_TRAILING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
        )?;
        let fmt_timeline_unavailable = gpu.create_text_format(
            font,
            8.5,
            DWRITE_FONT_WEIGHT_MEDIUM,
            DWRITE_TEXT_ALIGNMENT_TRAILING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
        )?;
        let fmt_toast_title = gpu.create_text_format(
            font,
            13.2,
            DWRITE_FONT_WEIGHT_BOLD,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            true,
        )?;
        let fmt_toast_body = gpu.create_text_format(
            font,
            11.4,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_TEXT_ALIGNMENT_LEADING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            true,
        )?;
        let fmt_toast_app = gpu.create_text_format(
            font,
            11.0,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_TEXT_ALIGNMENT_TRAILING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            true,
        )?;
        let fmt_toast_time = gpu.create_text_format(
            text_font,
            10.5,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_TEXT_ALIGNMENT_TRAILING,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            true,
        )?;

        let solid_brush = unsafe { dc.CreateSolidColorBrush(&rgba(1.0, 1.0, 1.0, 1.0), None)? };

        Ok(Self {
            fmt_compact_title,
            fmt_compact_lyric,
            fmt_compact_lyric_leading,
            fmt_dual_lyric_primary,
            fmt_dual_lyric_secondary,
            fmt_idle_time,
            fmt_idle_sub,
            fmt_exp_title,
            fmt_exp_artist,
            fmt_time_left,
            fmt_time_right,
            fmt_timeline_unavailable,
            fmt_toast_title,
            fmt_toast_body,
            fmt_toast_app,
            fmt_toast_time,
            dpi,
            blur_effect: None,
            lyric_blur_effect_out: None,
            lyric_blur_effect_in: None,
            offscreen_content: None,
            offscreen_px_size: (0, 0),
            lyric_blur_out: None,
            lyric_blur_in: None,
            lyric_blur_px_size: (0, 0),
            morph_blur_last_used_at: Instant::now(),
            lyric_blur_last_used_at: Instant::now(),
            solid_brush,
            cached_clip_key: (0, 0, 0, 0, 0),
            cached_clip_geo: None,
            cached_art_clip_key: (-1, -1, -1, -1, -1),
            cached_art_clip_geo: None,
            svg: SvgIconCache::new(),
            notice_text:String::new(),
            notice_text_width:0.0,
            album_art: None,
            album_art_key: None,
            toast_art_id: 0,
            toast_avatar: None,
            toast_app_icon: None,
            toast_measure_id: 0,
            toast_measured_w: 230.0,
            toast_measured_right_w: 44.0,
            idle_clock_measure_text: String::new(),
            idle_clock_measured_w: 0.0,
            accent_rgb: NEUTRAL_ACCENT,
            cover_glow_transition: 0.0,
            background_glow: None,
            target_accent_rgb: NEUTRAL_ACCENT,
            cached_title_text: String::new(),
            cached_title_width: 0.0,
            cached_lyric_text: String::new(),
            cached_lyric_utf16: Vec::new(),
            cached_lyric_width: 0.0,
            cached_xiaoyu_greeting: String::new(),
            cached_xiaoyu_greeting_utf16: Vec::new(),
            cached_xiaoyu_greeting_width: 0.0,
            cached_xiaoyu_exp_headline: String::new(),
            cached_xiaoyu_exp_subline: String::new(),
            cached_xiaoyu_exp_width: 312.0,
            xiaoyu_wave_cache: CachedWaveLayout::default(),
            xiaoyu_renderer: XiaoyuRenderer::new(),
            widget_renderer: crate::widgets::WidgetRenderer::new(gpu, dc)?,
            wave_out_cache: CachedWaveLayout::default(),
            wave_in_cache: CachedWaveLayout::default(),
            layout: IslandLayout::default(),
        })
    }

    pub fn set_canvas_dpi(&mut self, dpi: f32) {
        self.dpi = dpi;
        self.release_transient_blur_surfaces();
    }

    fn measure_text_width_with_format(
        gpu: &GpuContext,
        fmt: &IDWriteTextFormat,
        text: &str,
    ) -> f32 {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return 0.0;
        }
        unsafe {
            let wide: Vec<u16> = trimmed.encode_utf16().collect();
            if let Ok(layout) = gpu.dwrite_factory.CreateTextLayout(&wide, fmt, 10000.0, 28.0) {
                let mut metrics =
                    windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_METRICS::default();
                if layout.GetMetrics(&mut metrics).is_ok() {
                    return metrics.widthIncludingTrailingWhitespace.ceil();
                }
            }
        }
        0.0
    }

    pub fn measure_idle_clock_width(&mut self, gpu: &GpuContext, cfg: &AppConfig) -> f32 {
        let (clock, _) = current_local_time_strings(cfg.use_24h_time, cfg.idle_time_style);
        if self.idle_clock_measure_text == clock && self.idle_clock_measured_w > 0.0 {
            return self.idle_clock_measured_w;
        }
        let text_w = Self::measure_text_width_with_format(gpu, &self.fmt_idle_time, &clock);
        let pill_w = (text_w.ceil() + 24.0).max(56.0);
        self.idle_clock_measure_text = clock;
        self.idle_clock_measured_w = pill_w;
        pill_w
    }

    pub fn measure_toast_width(&mut self, gpu: &GpuContext, notif: &ToastNotification) -> f32 {
        if self.toast_measure_id == notif.id {
            return self.toast_measured_w;
        }
        let title_w = Self::measure_text_width_with_format(gpu, &self.fmt_toast_title, &notif.title);
        let body_w = Self::measure_text_width_with_format(gpu, &self.fmt_toast_body, &notif.body).min(460.0);
        let app_w = Self::measure_text_width_with_format(gpu, &self.fmt_toast_app, &notif.app_name)
            .clamp(32.0, 110.0);
        let time_w = Self::measure_text_width_with_format(gpu, &self.fmt_toast_time, &notif.time_label)
            .max(32.0);
        // Add a small 2dp safety margin so trailing-aligned text never ellipsizes due to subpixel rounding.
        let right_w = (app_w.max(time_w) + 2.0).clamp(36.0, 110.0);
        let center_w = title_w.max(body_w).clamp(96.0, 480.0);
        // Left pad(10) + avatar(36) + gap(11) + center + gap(14) + right + right pad(18)
        let total_w = 10.0 + 36.0 + 11.0 + center_w + 14.0 + right_w + 18.0;
        self.toast_measure_id = notif.id;
        self.toast_measured_w = total_w;
        self.toast_measured_right_w = right_w;
        total_w
    }

    fn sync_toast_bitmaps(&mut self, dc: &ID2D1DeviceContext5, toast: Option<&ToastNotification>) {
        let Some(notif) = toast else {
            if self.toast_art_id != 0 {
                self.toast_art_id = 0;
                self.toast_avatar = None;
                self.toast_app_icon = None;
            }
            return;
        };
        if self.toast_art_id == notif.id {
            return;
        }
        self.toast_art_id = notif.id;
        self.toast_avatar = notif.avatar.as_ref().and_then(|a| a.upload(dc).ok());
        self.toast_app_icon = notif.app_icon.as_ref().and_then(|a| a.upload(dc).ok());
    }

    fn draw_rounded_bitmap(
        &self,
        dc: &ID2D1DeviceContext5,
        bitmap: &ID2D1Bitmap1,
        rect: Rect,
        radius: f32,
    ) {
        unsafe {
            if let Ok(geo) = build_rounded_rect_geometry(dc, rect, radius) {
                let mut params = rounded_clip(rect, &geo, 1.0);
                dc.PushLayer(&params, None);
                dc.DrawBitmap(
                    bitmap,
                    Some(&D2D_RECT_F {
                        left: rect.x,
                        top: rect.y,
                        right: rect.x + rect.w,
                        bottom: rect.y + rect.h,
                    }),
                    1.0,
                    windows::Win32::Graphics::Direct2D::D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC,
                    None,
                    None,
                );
                dc.PopLayer();
                std::mem::ManuallyDrop::drop(&mut params.geometricMask);
            }
        }
    }

    pub fn system_notice_min_width(&self, gpu:&GpuContext, notice:&SystemNotice)->f32 {
        let minimum=match notice.kind {
            NoticeKind::Input=>160.0, NoticeKind::Volume=>228.0,
            NoticeKind::UsbInserted|NoticeKind::UsbRemoved=>220.0,
            NoticeKind::NetworkConnected|NoticeKind::NetworkDisconnected=>200.0,
        };
        if notice.kind==NoticeKind::Volume { return minimum; }
        (Self::measure_text_width_with_format(gpu,&self.fmt_compact_lyric_leading,&notice.text)+48.0).clamp(minimum,440.0)
    }

    fn draw_system_notice_content(&mut self, dc: &ID2D1DeviceContext5, cfg: &AppConfig, notice: &SystemNotice, pill: Rect, gpu:&GpuContext) {
        let dark = cfg.is_dark_effective();
        let tone = if dark { 0.96 } else { 0.10 };
        let cy = pill.y + pill.h * 0.5;
        if self.notice_text != notice.text {
            self.notice_text.clone_from(&notice.text);
            self.notice_text_width=Self::measure_text_width_with_format(gpu,&self.fmt_compact_lyric_leading,&notice.text);
        }
        let desired = if notice.kind == NoticeKind::Volume { 220.0 } else { self.notice_text_width + 24.0 };
        let width = desired.min((pill.w-16.0).max(32.0));
        let pill = Rect { x: pill.x+(pill.w-width-16.0)*0.5,w:width+16.0,..pill };
        self.svg.draw(dc, notice.icon(), pill.x + 16.0, cy, 19.0, if dark { 0xF5F5F7 } else { 0x19191B }, 0.96);
        unsafe { self.solid_brush.SetColor(&rgba(tone, tone, tone, 0.96)); }
        if notice.kind == NoticeKind::Volume {
            let x = pill.x + 34.0;
            let w = (pill.w - 92.0).max(4.0);
            let rect = |width| D2D1_ROUNDED_RECT { rect: D2D_RECT_F { left: x, top: cy - 3.0, right: x + width, bottom: cy + 3.0 }, radiusX: 3.0, radiusY: 3.0 };
            unsafe {
                self.solid_brush.SetColor(&rgba(tone, tone, tone, if dark { 0.20 } else { 0.14 }));
                dc.FillRoundedRectangle(&rect(w), &self.solid_brush);
                let amount = if notice.muted { 0.0 } else { f32::from(notice.percent) / 100.0 };
                if amount > 0.0 {
                    self.solid_brush.SetColor(&rgba(tone, tone, tone, 0.96));
                    dc.FillRoundedRectangle(&rect((w * amount).max(2.0)), &self.solid_brush);
                }
            }
            unsafe { self.solid_brush.SetColor(&rgba(tone,tone,tone,0.96)); }
            draw_text(dc,&format!("{}%",notice.percent),&self.fmt_toast_app,Rect{x:pill.x+pill.w-50.0,y:pill.y-0.3,w:38.0,h:pill.h}.d2d(),&self.solid_brush);
        } else {
            draw_text(dc, &notice.text, &self.fmt_compact_lyric_leading,
                Rect { x: pill.x + 32.0, y: pill.y - 0.3, w: (pill.w - 40.0).max(0.0), h: pill.h }.d2d(), &self.solid_brush);
        }
    }

    fn draw_power_banner_content(
        &mut self,
        dc: &ID2D1DeviceContext5,
        cfg: &AppConfig,
        banner: PowerBanner,
        pill: Rect,
    ) {
        let width=pill.w.min(228.0);
        let pill=Rect{x:pill.x+(pill.w-width)*0.5,w:width,..pill};
        let is_dark = cfg.is_dark_effective();
        let primary = if is_dark {
            rgba(0.98, 0.98, 1.0, 0.98)
        } else {
            rgba(0.07, 0.07, 0.10, 0.96)
        };
        let (accent, halo, battery_fill, outline) = match banner.kind {
            PowerBannerKind::Charging => {
                let green = if is_dark {
                    rgba(0.188, 0.820, 0.345, 1.0)
                } else {
                    rgba(0.141, 0.541, 0.239, 1.0)
                };
                (
                    green,
                    rgba(0.188, 0.820, 0.345, if is_dark { 0.18 } else { 0.14 }),
                    green,
                    if is_dark {
                        rgba(0.55, 0.95, 0.65, 0.52)
                    } else {
                        rgba(0.141, 0.541, 0.239, 0.45)
                    },
                )
            }
            PowerBannerKind::LowBattery => {
                let red = if is_dark {
                    rgba(1.0, 0.271, 0.227, 1.0)
                } else {
                    rgba(0.843, 0.0, 0.082, 1.0)
                };
                (
                    red,
                    rgba(1.0, 0.271, 0.227, if is_dark { 0.18 } else { 0.13 }),
                    red,
                    if is_dark {
                        rgba(1.0, 0.55, 0.52, 0.55)
                    } else {
                        rgba(0.843, 0.0, 0.082, 0.45)
                    },
                )
            }
            PowerBannerKind::Unplugged => {
                let low = banner.percent <= 20;
                let col = if low {
                    if is_dark {
                        rgba(1.0, 0.624, 0.039, 1.0)
                    } else {
                        rgba(0.78, 0.44, 0.0, 1.0)
                    }
                } else if is_dark {
                    rgba(0.92, 0.93, 0.96, 0.92)
                } else {
                    rgba(0.15, 0.16, 0.20, 0.90)
                };
                (
                    col,
                    if is_dark {
                        rgba(1.0, 1.0, 1.0, 0.10)
                    } else {
                        rgba(0.0, 0.0, 0.0, 0.07)
                    },
                    col,
                    if is_dark {
                        rgba(1.0, 1.0, 1.0, 0.42)
                    } else {
                        rgba(0.0, 0.0, 0.0, 0.34)
                    },
                )
            }
        };

        // Left circular icon badge (iOS Dynamic Island style)
        let badge_r = 10.5;
        let badge_cx = pill.x + 12.0 + badge_r;
        let badge_cy = pill.y + pill.h * 0.5;
        unsafe {
            self.solid_brush.SetColor(&halo);
            dc.FillEllipse(
                &D2D1_ELLIPSE {
                    point: D2D_POINT_2F { x: badge_cx, y: badge_cy },
                    radiusX: badge_r,
                    radiusY: badge_r,
                },
                &self.solid_brush,
            );
        }
        match banner.kind {
            PowerBannerKind::Charging => {
                self.draw_ios_cable_icon(dc, badge_cx, badge_cy, accent, false, is_dark);
            }
            PowerBannerKind::Unplugged => {
                self.draw_ios_cable_icon(dc, badge_cx, badge_cy, accent, true, is_dark);
            }
            PowerBannerKind::LowBattery => {
                // Crisp iOS exclamation glyph inside red soft badge
                unsafe {
                    self.solid_brush.SetColor(&accent);
                    dc.FillRoundedRectangle(
                        &D2D1_ROUNDED_RECT {
                            rect: D2D_RECT_F {
                                left: badge_cx - 1.05,
                                top: badge_cy - 5.2,
                                right: badge_cx + 1.05,
                                bottom: badge_cy + 1.4,
                            },
                            radiusX: 1.05,
                            radiusY: 1.05,
                        },
                        &self.solid_brush,
                    );
                    dc.FillEllipse(
                        &D2D1_ELLIPSE {
                            point: D2D_POINT_2F { x: badge_cx, y: badge_cy + 4.1 },
                            radiusX: 1.2,
                            radiusY: 1.2,
                        },
                        &self.solid_brush,
                    );
                }
            }
        }

        // Right iOS horizontal battery icon
        let bat_w = 26.0;
        let bat_h = 12.8;
        let nub_gap = 1.1;
        let nub_w = 1.8;
        let bat_x = pill.x + pill.w - 13.0 - nub_w - nub_gap - bat_w;
        let bat_y = pill.y + (pill.h - bat_h) * 0.5;
        self.draw_ios_battery_icon(
            dc,
            bat_x,
            bat_y,
            bat_w,
            bat_h,
            banner.percent,
            banner.kind == PowerBannerKind::Charging,
            outline,
            battery_fill,
            is_dark,
        );

        // Percentage text right next to battery
        let pct_w = 40.0;
        let pct_x = bat_x - 5.5 - pct_w;
        let pct_text = format!("{}%", banner.percent);
        unsafe { self.solid_brush.SetColor(&accent); }
        draw_text(
            dc,
            &pct_text,
            &self.fmt_toast_app,
            Rect {
                x: pct_x,
                y: pill.y,
                w: pct_w,
                h: pill.h,
            }
            .d2d(),
            &self.solid_brush,
        );

        // Left status label
        let label_x = badge_cx + badge_r + 7.5;
        let label_w = (pct_x - label_x - 2.0).max(20.0);
        unsafe { self.solid_brush.SetColor(&primary); }
        draw_text(
            dc,
            banner.kind.label_zh(),
            &self.fmt_compact_lyric_leading,
            Rect {
                x: label_x,
                y: pill.y - 0.3,
                w: label_w,
                h: pill.h,
            }
            .d2d(),
            &self.solid_brush,
        );
    }

    fn draw_ios_cable_icon(
        &self,
        dc: &ID2D1DeviceContext5,
        cx: f32,
        cy: f32,
        color: D2D1_COLOR_F,
        slashed: bool,
        is_dark: bool,
    ) {
        unsafe {
            self.solid_brush.SetColor(&color);
            // Two precision prongs at top
            for dx in [-1.85_f32, 1.85_f32] {
                dc.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F {
                            left: cx + dx - 0.65,
                            top: cy - 6.0,
                            right: cx + dx + 0.65,
                            bottom: cy - 2.5,
                        },
                        radiusX: 0.65,
                        radiusY: 0.65,
                    },
                    &self.solid_brush,
                );
            }
            // Plug housing (SF Symbols powerplug proportions)
            dc.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: cx - 3.6,
                        top: cy - 3.0,
                        right: cx + 3.6,
                        bottom: cy + 2.1,
                    },
                    radiusX: 1.9,
                    radiusY: 1.9,
                },
                &self.solid_brush,
            );
            // Strain-relief collar
            dc.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: cx - 1.5,
                        top: cy + 1.5,
                        right: cx + 1.5,
                        bottom: cy + 3.6,
                    },
                    radiusX: 0.8,
                    radiusY: 0.8,
                },
                &self.solid_brush,
            );
            // Cord stem
            dc.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: cx - 0.75,
                        top: cy + 3.0,
                        right: cx + 0.75,
                        bottom: cy + 6.2,
                    },
                    radiusX: 0.75,
                    radiusY: 0.75,
                },
                &self.solid_brush,
            );
            if slashed {
                // Subtle knockout line behind diagonal slash for SF Symbols clarity
                let cut = if is_dark {
                    rgba(0.08, 0.08, 0.11, 0.90)
                } else {
                    rgba(0.95, 0.96, 0.98, 0.90)
                };
                self.solid_brush.SetColor(&cut);
                dc.DrawLine(
                    D2D_POINT_2F { x: cx - 5.2, y: cy - 5.2 },
                    D2D_POINT_2F { x: cx + 5.2, y: cy + 5.2 },
                    &self.solid_brush,
                    2.6,
                    None,
                );
                self.solid_brush.SetColor(&color);
                dc.DrawLine(
                    D2D_POINT_2F { x: cx - 5.0, y: cy - 5.0 },
                    D2D_POINT_2F { x: cx + 5.0, y: cy + 5.0 },
                    &self.solid_brush,
                    1.35,
                    None,
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_ios_battery_icon(
        &self,
        dc: &ID2D1DeviceContext5,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        percent: u8,
        charging: bool,
        outline: D2D1_COLOR_F,
        fill: D2D1_COLOR_F,
        is_dark: bool,
    ) {
        unsafe {
            // Outer rounded capsule body
            self.solid_brush.SetColor(&outline);
            dc.DrawRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: x + 0.6,
                        top: y + 0.6,
                        right: x + w - 0.6,
                        bottom: y + h - 0.6,
                    },
                    radiusX: 3.4,
                    radiusY: 3.4,
                },
                &self.solid_brush,
                1.2,
                None,
            );
            // Positive terminal nub on right
            let nub_h = 4.6;
            let nub_y = y + (h - nub_h) * 0.5;
            dc.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: x + w + 1.1,
                        top: nub_y,
                        right: x + w + 2.9,
                        bottom: nub_y + nub_h,
                    },
                    radiusX: 0.9,
                    radiusY: 0.9,
                },
                &self.solid_brush,
            );

            // Inner charge fill bar
            let inset = 2.1;
            let max_fill_w = (w - inset * 2.0).max(2.0);
            let frac = (percent.min(100) as f32) / 100.0;
            let fill_w = if percent == 0 {
                0.0
            } else {
                (max_fill_w * frac).max(3.0).min(max_fill_w)
            };
            if fill_w > 0.1 {
                self.solid_brush.SetColor(&fill);
                dc.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F {
                            left: x + inset,
                            top: y + inset,
                            right: x + inset + fill_w,
                            bottom: y + h - inset,
                        },
                        radiusX: 1.7,
                        radiusY: 1.7,
                    },
                    &self.solid_brush,
                );
            }

            // Crisp Apple SF-Symbols lightning bolt centered on battery when charging
            if charging {
                if let Ok(factory) = dc.GetFactory() {
                    if let Ok(path) = factory.CreatePathGeometry() {
                        if let Ok(sink) = path.Open() {
                            let bx = x + w * 0.5;
                            let by = y + h * 0.5;
                            let pts = [
                                D2D_POINT_2F { x: bx + 0.9, y: by - 4.7 },
                                D2D_POINT_2F { x: bx - 2.7, y: by + 0.45 },
                                D2D_POINT_2F { x: bx - 0.15, y: by + 0.45 },
                                D2D_POINT_2F { x: bx - 0.9, y: by + 4.7 },
                                D2D_POINT_2F { x: bx + 2.7, y: by - 0.45 },
                                D2D_POINT_2F { x: bx + 0.15, y: by - 0.45 },
                            ];
                            sink.BeginFigure(pts[0], D2D1_FIGURE_BEGIN_FILLED);
                            sink.AddLines(&pts[1..]);
                            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                            if sink.Close().is_ok() {
                                let bolt_outline = if is_dark {
                                    rgba(0.05, 0.08, 0.06, 0.55)
                                } else {
                                    rgba(0.06, 0.25, 0.10, 0.45)
                                };
                                self.solid_brush.SetColor(&bolt_outline);
                                dc.DrawGeometry(&path, &self.solid_brush, 1.3, None);
                                self.solid_brush.SetColor(&rgba(1.0, 1.0, 1.0, 0.99));
                                dc.FillGeometry(&path, &self.solid_brush, None);
                            }
                        }
                    }
                }
            }
        }
    }

    fn draw_toast_content(
        &mut self,
        dc: &ID2D1DeviceContext5,
        cfg: &AppConfig,
        notif: &ToastNotification,
        pill: Rect,
    ) {
        let is_dark = cfg.is_dark_effective();
        let icon_size = 36.0;
        let icon_rect = Rect {
            x: pill.x + 10.0,
            y: pill.y + (pill.h - icon_size) * 0.5,
            w: icon_size,
            h: icon_size,
        };
        let primary = if is_dark {
            rgba(0.98, 0.98, 1.0, 0.99)
        } else {
            rgba(0.07, 0.07, 0.10, 0.98)
        };
        let secondary = if is_dark {
            rgba(0.78, 0.80, 0.86, 0.88)
        } else {
            rgba(0.32, 0.34, 0.40, 0.90)
        };
        let muted = if is_dark {
            rgba(0.62, 0.65, 0.72, 0.76)
        } else {
            rgba(0.42, 0.44, 0.50, 0.80)
        };
        let ring_color = if is_dark {
            rgba(1.0, 1.0, 1.0, 0.16)
        } else {
            rgba(0.0, 0.0, 0.0, 0.12)
        };

        // Left slot: real sender avatar (circular) + optional bottom-right app icon badge
        if let Some(avatar_bmp) = self.toast_avatar.clone() {
            let r = if notif.avatar_circle { icon_size * 0.5 } else { 10.0 };
            self.draw_rounded_bitmap(dc, &avatar_bmp, icon_rect, r);
            unsafe {
                self.solid_brush.SetColor(&ring_color);
                dc.DrawRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F {
                            left: icon_rect.x + 0.35,
                            top: icon_rect.y + 0.35,
                            right: icon_rect.x + icon_rect.w - 0.35,
                            bottom: icon_rect.y + icon_rect.h - 0.35,
                        },
                        radiusX: r,
                        radiusY: r,
                    },
                    &self.solid_brush,
                    0.7,
                    None,
                );
            }
            if let Some(app_bmp) = self.toast_app_icon.clone() {
                let badge = Rect {
                    x: icon_rect.x + icon_rect.w - 13.0,
                    y: icon_rect.y + icon_rect.h - 13.0,
                    w: 15.0,
                    h: 15.0,
                };
                let cutout = if is_dark { rgba(0.07, 0.07, 0.09, 1.0) } else { rgba(0.95, 0.95, 0.97, 1.0) };
                unsafe {
                    self.solid_brush.SetColor(&cutout);
                    dc.FillRoundedRectangle(
                        &D2D1_ROUNDED_RECT {
                            rect: D2D_RECT_F {
                                left: badge.x - 1.5,
                                top: badge.y - 1.5,
                                right: badge.x + badge.w + 1.5,
                                bottom: badge.y + badge.h + 1.5,
                            },
                            radiusX: 9.0,
                            radiusY: 9.0,
                        },
                        &self.solid_brush,
                    );
                }
                self.draw_rounded_bitmap(dc, &app_bmp, badge, 7.5);
            }
        } else if let Some(app_bmp) = self.toast_app_icon.clone() {
            self.draw_rounded_bitmap(dc, &app_bmp, icon_rect, 10.0);
        } else {
            let icon_bg = if is_dark {
                rgba(1.0, 1.0, 1.0, 0.12)
            } else {
                rgba(0.0, 0.0, 0.0, 0.08)
            };
            unsafe {
                self.solid_brush.SetColor(&icon_bg);
                dc.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F {
                            left: icon_rect.x,
                            top: icon_rect.y,
                            right: icon_rect.x + icon_rect.w,
                            bottom: icon_rect.y + icon_rect.h,
                        },
                        radiusX: icon_size * 0.5,
                        radiusY: icon_size * 0.5,
                    },
                    &self.solid_brush,
                );
            }
            // Centered SVG glyph (draw() takes center cx, cy!)
            self.svg.draw(
                dc,
                IconKind::Sparkles,
                icon_rect.x + icon_rect.w * 0.5,
                icon_rect.y + icon_rect.h * 0.5,
                17.0,
                if is_dark { 0xF4F4F5 } else { 0x18181B },
                0.92,
            );
        }

        let right_pad = 18.0;
        let right_w = self.toast_measured_right_w.clamp(36.0, (pill.w * 0.30).max(36.0));
        let right_x = pill.x + pill.w - right_pad - right_w;
        let center_x = icon_rect.x + icon_rect.w + 11.0;
        let center_w = (right_x - center_x - 14.0).max(40.0);
        let top_y = pill.y + (pill.h - 34.0) * 0.5;

        // Center top: Bold Sender / Title
        unsafe { self.solid_brush.SetColor(&primary); }
        draw_text(
            dc,
            &notif.title,
            &self.fmt_toast_title,
            D2D_RECT_F {
                left: center_x,
                top: top_y - 1.0,
                right: center_x + center_w,
                bottom: top_y + 17.0,
            },
            &self.solid_brush,
        );

        // Center bottom: Message body
        unsafe { self.solid_brush.SetColor(&secondary); }
        draw_text(
            dc,
            &notif.body,
            &self.fmt_toast_body,
            D2D_RECT_F {
                left: center_x,
                top: top_y + 17.0,
                right: center_x + center_w,
                bottom: top_y + 34.0,
            },
            &self.solid_brush,
        );

        // Right top: AppName (strictly right-aligned)
        unsafe { self.solid_brush.SetColor(&primary); }
        draw_text(
            dc,
            &notif.app_name,
            &self.fmt_toast_app,
            D2D_RECT_F {
                left: right_x,
                top: top_y,
                right: right_x + right_w,
                bottom: top_y + 16.0,
            },
            &self.solid_brush,
        );

        // Right bottom: Time (strictly right-aligned)
        unsafe { self.solid_brush.SetColor(&muted); }
        draw_text(
            dc,
            &notif.time_label,
            &self.fmt_toast_time,
            D2D_RECT_F {
                left: right_x,
                top: top_y + 18.0,
                right: right_x + right_w,
                bottom: top_y + 33.0,
            },
            &self.solid_brush,
        );
    }

    pub fn measure_compact_title_width(&mut self, gpu: &GpuContext, title: &str) -> f32 {
        let trimmed = title.trim();
        if trimmed.is_empty() {
            return 0.0;
        }
        if self.cached_title_text == trimmed {
            return self.cached_title_width;
        }
        let w = unsafe {
            let wide: Vec<u16> = trimmed.encode_utf16().collect();
            if let Ok(layout) =
                gpu.dwrite_factory
                    .CreateTextLayout(&wide, &self.fmt_compact_title, 10000.0, 28.0)
            {
                let mut metrics =
                    windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_METRICS::default();
                if layout.GetMetrics(&mut metrics).is_ok() {
                    metrics.widthIncludingTrailingWhitespace.ceil()
                } else {
                    (trimmed.chars().count() as f32) * 11.0
                }
            } else {
                (trimmed.chars().count() as f32) * 11.0
            }
        };
        self.cached_title_text.clear();
        self.cached_title_text.push_str(trimmed);
        self.cached_title_width = w;
        w
    }

    /// Measures exact horizontal width (in DIPs) of a compact lyric line without ellipsis or width cap.
    pub fn measure_compact_lyric_width(&mut self, gpu: &GpuContext, lyric: &str) -> f32 {
        let trimmed = lyric.trim();
        if trimmed.is_empty() {
            return 0.0;
        }
        if self.cached_lyric_text == trimmed {
            return self.cached_lyric_width;
        }
        self.cached_lyric_utf16.clear();
        self.cached_lyric_utf16.extend(trimmed.encode_utf16());
        let w = unsafe {
            if let Ok(layout) =
                gpu.dwrite_factory
                    .CreateTextLayout(&self.cached_lyric_utf16, &self.fmt_compact_lyric, 20000.0, 28.0)
            {
                let mut metrics =
                    windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_METRICS::default();
                if layout.GetMetrics(&mut metrics).is_ok() {
                    metrics.widthIncludingTrailingWhitespace.ceil()
                } else {
                    (trimmed.chars().count() as f32) * 11.5
                }
            } else {
                (trimmed.chars().count() as f32) * 11.5
            }
        };
        self.cached_lyric_text.clear();
        self.cached_lyric_text.push_str(trimmed);
        self.cached_lyric_width = w;
        w
    }

    /// Measures and caches the horizontal width (in DIPs) and UTF-16 buffer of a Xiaoyu greeting phrase.
    pub fn measure_xiaoyu_greeting_width(&mut self, gpu: &GpuContext, text: &str) -> f32 {
        if text.is_empty() {
            return 0.0;
        }
        if self.cached_xiaoyu_greeting == text {
            return self.cached_xiaoyu_greeting_width;
        }
        self.cached_xiaoyu_greeting_utf16.clear();
        self.cached_xiaoyu_greeting_utf16.extend(text.encode_utf16());
        let w = unsafe {
            if let Ok(layout) = gpu.dwrite_factory.CreateTextLayout(
                &self.cached_xiaoyu_greeting_utf16,
                &self.fmt_compact_lyric_leading,
                500.0,
                28.0,
            ) {
                let mut metrics =
                    windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_METRICS::default();
                if layout.GetMetrics(&mut metrics).is_ok() {
                    metrics.widthIncludingTrailingWhitespace.ceil()
                } else {
                    (text.chars().count() as f32) * 11.5
                }
            } else {
                (text.chars().count() as f32) * 11.5
            }
        };
        self.cached_xiaoyu_greeting.clear(); self.cached_xiaoyu_greeting.push_str(text);
        self.cached_xiaoyu_greeting_width = w;
        w
    }

    /// Measures and caches the expanded card width needed to display Xiaoyu + both text lines
    /// + settings gear completely without clipping or `...` ellipsis truncation.
    pub fn measure_xiaoyu_expanded_width(
        &mut self,
        gpu: &GpuContext,
        headline: &str,
        subline: &str,
    ) -> f32 {
        if self.cached_xiaoyu_exp_headline == headline
            && self.cached_xiaoyu_exp_subline == subline
        {
            return self.cached_xiaoyu_exp_width;
        }
        let measure = |text: &str, fmt: &IDWriteTextFormat, fallback_px: f32| -> f32 {
            let wide: Vec<u16> = text.encode_utf16().collect();
            unsafe {
                if let Ok(layout) = gpu.dwrite_factory.CreateTextLayout(&wide, fmt, 1000.0, 28.0) {
                    let mut metrics =
                        windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_METRICS::default();
                    if layout.GetMetrics(&mut metrics).is_ok() {
                        return metrics.widthIncludingTrailingWhitespace.ceil();
                    }
                }
            }
            (text.chars().count() as f32) * fallback_px
        };
        let hw = measure(headline, &self.fmt_exp_title, 14.0);
        let sw = measure(subline, &self.fmt_idle_sub, 10.5);
        // Left Xiaoyu showcase lane (78dp) + full text width + 14dp breathing + right gear lane (46dp)
        let needed = (78.0 + hw.max(sw) + 60.0).clamp(306.0, 580.0);
        self.cached_xiaoyu_exp_headline.clear(); self.cached_xiaoyu_exp_headline.push_str(headline);
        self.cached_xiaoyu_exp_subline.clear();
        self.cached_xiaoyu_exp_subline.push_str(subline);
        self.cached_xiaoyu_exp_width = needed;
        needed
    }

    /// Releases cached Xiaoyu vector geometries & buffers immediately when Xiaoyu becomes dormant.
    pub fn release_xiaoyu_resources(&mut self) {
        self.xiaoyu_renderer.clear();
        self.cached_xiaoyu_greeting.clear();
        self.cached_xiaoyu_greeting_utf16.clear();
        self.cached_xiaoyu_greeting_utf16.shrink_to_fit();
        self.cached_xiaoyu_greeting_width = 0.0;
        self.cached_xiaoyu_exp_headline.clear();
        self.cached_xiaoyu_exp_subline.clear();
        self.cached_xiaoyu_exp_subline.shrink_to_fit();
        self.cached_xiaoyu_exp_width = 312.0;
        self.xiaoyu_wave_cache = CachedWaveLayout::default();
    }

    pub fn sync_album_art(
        &mut self,
        dc: &ID2D1DeviceContext5,
        media: &MediaSnapshot,
    ) -> bool {
        let art_key = media
            .art
            .as_ref()
            .filter(|_| media.has_session)
            .map(|_| (media.track_revision, media.art_revision));
        if art_key == self.album_art_key {
            return false;
        }
        self.album_art_key = art_key;
        self.album_art = None;
        if let Some(art) = media.art.as_ref().filter(|_| art_key.is_some()) {
            if let Ok(bitmap) = art.upload(dc) {
                self.album_art = Some(bitmap);
                self.target_accent_rgb = art.accent;
                return true;
            }
        }
        self.target_accent_rgb = NEUTRAL_ACCENT;
        false
    }

    pub fn hit_test(&self, x: f32, y: f32) -> HitTarget {
        let layout = &self.layout;
        if !layout.contains(x, y, 0.0) {
            return HitTarget::None;
        }
        if layout.panel_opacity > 0.01 {
            for (area, target) in [
                (layout.btn_settings, HitTarget::BtnSettings),
                (layout.btn_play, HitTarget::BtnPlayPause),
                (layout.btn_prev, HitTarget::BtnPrev),
                (layout.btn_next, HitTarget::BtnNext),
                (layout.progress_hit, HitTarget::ProgressBar),
                (layout.btn_page_prev, HitTarget::PrevSession),
                (layout.btn_page_next, HitTarget::NextSession),
            ] {
                if area.contains(x, y) {
                    return if layout.panel_opacity >= 0.65 {
                        target
                    } else {
                        HitTarget::None
                    };
                }
            }
            let clip_hit = layout.clipboard_layout.hit_test(x, y);
            if clip_hit != crate::widgets::ClipboardHit::None {
                return if layout.panel_opacity >= 0.65 {
                    HitTarget::Clipboard(clip_hit)
                } else {
                    HitTarget::None
                };
            }
            let cal_hit = layout.calendar_layout.hit_test(x, y);
            if cal_hit != crate::widgets::CalendarHit::None {
                return if layout.panel_opacity >= 0.65 {
                    HitTarget::Calendar(cal_hit)
                } else {
                    HitTarget::None
                };
            }
        }
        if layout.art_hit.contains(x, y) {
            return HitTarget::AlbumArt;
        }
        HitTarget::PillBody
    }

    pub fn release_morph_blur_surface(&mut self) {
        if self.offscreen_content.is_some() || self.blur_effect.is_some() {
            unsafe {
                if let Some(effect) = self.blur_effect.take() {
                    effect.SetInput(0, None, true);
                }
            }
            self.offscreen_content = None;
            self.offscreen_px_size = (0, 0);
        }
    }

    pub fn release_lyric_blur_surfaces(&mut self) {
        if self.lyric_blur_out.is_some()
            || self.lyric_blur_in.is_some()
            || self.lyric_blur_effect_out.is_some()
            || self.lyric_blur_effect_in.is_some()
        {
            unsafe {
                if let Some(effect) = self.lyric_blur_effect_out.take() {
                    effect.SetInput(0, None, true);
                }
                if let Some(effect) = self.lyric_blur_effect_in.take() {
                    effect.SetInput(0, None, true);
                }
            }
            self.lyric_blur_out = None;
            self.lyric_blur_in = None;
            self.lyric_blur_px_size = (0, 0);
        }
    }

    pub fn release_transient_blur_surfaces(&mut self) {
        self.release_morph_blur_surface();
        self.release_lyric_blur_surfaces();
        self.widget_renderer.release_cache();
    }

    pub fn release_clipboard_thumbs(&self) {
        self.widget_renderer.release_clipboard_thumbs();
    }

    pub fn expire_blur_surface(&mut self) {
        if (self.offscreen_content.is_some() || self.blur_effect.is_some())
            && self.morph_blur_last_used_at.elapsed().as_millis() >= 1500
        {
            self.release_morph_blur_surface();
        }
        if (self.lyric_blur_out.is_some()
            || self.lyric_blur_in.is_some()
            || self.lyric_blur_effect_out.is_some()
            || self.lyric_blur_effect_in.is_some())
            && self.lyric_blur_last_used_at.elapsed().as_secs() >= 3
        {
            self.release_lyric_blur_surfaces();
        }
    }

    pub fn release_hidden_surfaces(&mut self) {
        self.release_transient_blur_surfaces();
        self.release_xiaoyu_resources();
        self.wave_out_cache = CachedWaveLayout::default();
        self.wave_in_cache = CachedWaveLayout::default();
        self.cached_clip_geo = None;
        self.cached_art_clip_geo = None;
        self.background_glow = None;
        self.svg.clear();
        self.album_art = None;
        self.album_art_key = None;
    }

    pub fn release_cold_caches(&mut self) {
        self.expire_blur_surface();
        if self.album_art.is_none() {
            self.background_glow = None;
            self.cached_art_clip_geo = None;
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn render(
        &mut self,
        gpu: &GpuContext,
        dc: &ID2D1DeviceContext5,
        main_target: &ID2D1Bitmap1,
        compositor_clips_pill: bool,
        acrylic_available: bool,
        cfg: &AppConfig,
        media: &MediaSnapshot,
        spectrum_levels: [f32; SPECTRUM_BANDS],
        pill: Rect,
        corner_r: f32,
        morph_t: f32,
        compact_width: f32,
        widget_snapshot: &crate::widgets::WidgetSnapshot,
        widget_anim: crate::widgets::WidgetAnimFrame,
        standalone_widgets: bool,
        expanded_target: crate::widgets::ExpandedTarget,
        pager_nav: (bool, bool),
        clip_filter: crate::clipboard::ClipboardFilter,
        clip_cat_slider_pos: f32,
        clip_cat_slider_alpha: f32,
        clip_scroll: usize,
        battery_scroll: usize,
        cal_view_mode: crate::calendar::CalendarViewMode,
        cal_view_ym: (i32, u8),
        cal_selected_ymd: (i32, u8, u8),
        cal_scroll: usize,
        weather_vfx_time: f32,
        cover_transition: f32,
        track_blur_pulse: f32,
        allow_blur: bool,
        hover_target: HitTarget,
        pressed_target: HitTarget,
        seek_preview: Option<f32>,
        toast: Option<&ToastNotification>,
        toast_comet_progress: Option<f32>,
        power_banner: Option<&Banner>,
        page_slide_x: f32,
        page_opacity: f32,
        page_blur_pulse: f32,
        lyrics: LyricRenderState<'_>,
        xiaoyu: Option<&XiaoyuFrame>,
        idle_expanded_width: f32,
        side_shape: Option<SideShape>,
        side_geometry: Option<&ID2D1Geometry>,
        liquid_glass_prepass: bool,
    ) {
        self.sync_toast_bitmaps(dc, toast);
        self.cover_glow_transition = cover_transition;
        let accent_reveal = if media.has_session {
            1.0 - cover_transition
        } else {
            0.0
        };
        self.accent_rgb = std::array::from_fn(|i| {
            lerp(NEUTRAL_ACCENT[i], self.target_accent_rgb[i], accent_reveal)
        });

        self.layout.pill = pill;
        self.layout.corner_radius = corner_r;
        self.layout.side_shape = side_shape;
        let side_mode = side_shape.is_some();
        let expanded_widget = if side_mode {
            None
        } else {
            match expanded_target {
                crate::widgets::ExpandedTarget::Widget(k) => Some(k),
                crate::widgets::ExpandedTarget::Base => None,
            }
        };

        // Compute interactive hit rects for expanded state (iOS compact-proportioned card)
        let (show_page_prev, show_page_next) = if toast.is_none() && power_banner.is_none() {
            pager_nav
        } else {
            (false, false)
        };
        if expanded_widget.is_some() {
            self.layout.btn_settings = Rect {
                x: pill.x + pill.w - 36.0,
                y: pill.y + 12.0,
                w: 24.0,
                h: 24.0,
            };
            self.layout.btn_play = Rect::default();
            self.layout.btn_prev = Rect::default();
            self.layout.btn_next = Rect::default();
            self.layout.progress_hit = Rect::default();
            self.layout.progress_bar = Rect::default();
        } else if media.has_session {
            self.layout.btn_settings = Rect {
                x: pill.x + pill.w - 36.0,
                y: pill.y + 12.0,
                w: 24.0,
                h: 24.0,
            };
            self.layout.progress_bar = Rect {
                x: pill.x + 16.0,
                y: pill.y + 76.0,
                w: (pill.w - 32.0).max(40.0),
                h: 4.0,
            };
            self.layout.progress_hit = if media.has_timeline() && media.can_seek {
                Rect {
                    x: pill.x + 12.0,
                    y: pill.y + 67.0,
                    w: (pill.w - 24.0).max(40.0),
                    h: 22.0,
                }
            } else {
                Rect::default()
            };
            let cx = pill.x + pill.w * 0.5;
            let cy = pill.y + (pill.h - 21.0).min(116.0);
            self.layout.btn_play = Rect {
                x: cx - 19.0,
                y: cy - 19.0,
                w: 38.0,
                h: 38.0,
            };
            self.layout.btn_prev = Rect {
                x: cx - 64.0,
                y: cy - 16.0,
                w: 32.0,
                h: 32.0,
            };
            self.layout.btn_next = Rect {
                x: cx + 32.0,
                y: cy - 16.0,
                w: 32.0,
                h: 32.0,
            };
        } else {
            // Compact icon-only settings button on right of idle expanded card
            // Nudge slightly left when the right pager bar is active so they never touch.
            let right_inset = if !side_mode && show_page_next { 46.0 } else { 40.0 };
            self.layout.btn_settings = Rect {
                x: pill.x + pill.w - right_inset,
                y: pill.y + pill.h * 0.5 - 14.0,
                w: 28.0,
                h: 28.0,
            };
            self.layout.btn_play = Rect::default();
            self.layout.btn_prev = Rect::default();
            self.layout.btn_next = Rect::default();
            self.layout.progress_hit = Rect::default();
            self.layout.progress_bar = Rect::default();
        }

        if show_page_prev || show_page_next {
            let hit_h = if side_mode {
                pill.h
            } else {
                (pill.h - 18.0).clamp(24.0, 34.0)
            };
            let tab_w = if side_mode { 10.0 } else { 14.0 };
            let hit_y = pill.y + (pill.h - hit_h) * 0.5;
            self.layout.btn_page_prev = if show_page_prev {
                Rect {
                    x: pill.x + 1.0,
                    y: hit_y,
                    w: tab_w,
                    h: hit_h,
                }
            } else {
                Rect::default()
            };
            self.layout.btn_page_next = if show_page_next {
                Rect {
                    x: pill.x + pill.w - 1.0 - tab_w,
                    y: hit_y,
                    w: tab_w,
                    h: hit_h,
                }
            } else {
                Rect::default()
            };
        } else {
            self.layout.btn_page_prev = Rect::default();
            self.layout.btn_page_next = Rect::default();
        }

        if let Some(shape) = side_shape.filter(|_| media.has_session) {
            self.layout.layout_side_media_controls(shape.side, media);
        } else if side_mode {
            self.layout.btn_settings = Rect {
                x: pill.x + pill.w - 32.0,
                y: pill.y + (pill.h - 18.0) * 0.5,
                w: 18.0,
                h: 18.0,
            };
        }

        let panel_opacity = if side_mode {
            let min_width_fade = if !media.has_session && xiaoyu.is_none() {
                smoothstep(38.0, 52.0, pill.w)
            } else if !media.has_session {
                smoothstep(74.0, 104.0, pill.w)
            } else {
                smoothstep(SIDE_MEDIA_MIN_W - 54.0, SIDE_MEDIA_MIN_W - 12.0, pill.w)
                    * smoothstep(MINI_MEDIA_H - 12.0, MINI_MEDIA_H - 2.0, pill.h)
            };
            smoothstep(0.46, 0.92, morph_t) * min_width_fade
        } else if expanded_widget.is_some() {
            smoothstep(118.0, 140.0, pill.h) * smoothstep(0.50, 0.90, morph_t)
        } else if media.has_session {
            smoothstep(121.0, 141.0, pill.h) * smoothstep(0.54, 0.92, morph_t)
        } else {
            smoothstep(48.0, 64.0, pill.h) * smoothstep(0.42, 0.90, morph_t)
        };
        self.layout.panel_opacity = panel_opacity;
        let interactions_ready = panel_opacity >= 0.65;
        let hover_target = if interactions_ready {
            hover_target
        } else {
            HitTarget::None
        };
        let pressed_target = if interactions_ready {
            pressed_target
        } else {
            HitTarget::None
        };
        // Isolate media track-change blur strictly to the media view so switching songs
        // in the background never blurs other expanded widgets, Toasts, or Banners.
        let media_track_blur =
            if expanded_widget.is_some() || toast.is_some() || power_banner.is_some() {
                0.0
            } else {
                track_blur_pulse
            };
        let combined_blur_pulse = media_track_blur.max(page_blur_pulse);
        let sigma = transition_blur_sigma(allow_blur, morph_t, combined_blur_pulse);
        let metadata = media.artist_or_album();
        let slide_pill = if page_slide_x.abs() > 0.05 && toast.is_none() {
            Rect { x: pill.x + page_slide_x, ..pill }
        } else {
            pill
        };
        self.layout.clipboard_layout.clear();
        self.layout.calendar_layout.clear();
        let clip_hover = match hover_target {
            HitTarget::Clipboard(ch) => ch,
            _ => crate::widgets::ClipboardHit::None,
        };
        let show_widgets = !side_mode
            && toast.is_none()
            && power_banner.is_none()
            && widget_anim.opacity.iter().any(|&o| o > 0.01);
        self.layout.widget_hits = [Rect::default(); crate::widgets::WidgetKind::COUNT];
        if show_widgets && morph_t < 0.25 {
            for (kind, r) in
                crate::widgets::compute_widget_hit_rects(widget_anim, pill, standalone_widgets)
            {
                self.layout.widget_hits[kind.index()] = r;
            }
        }
        let media_pill = if !side_mode && widget_anim.ext_width > 0.1 {
            let cw = (slide_pill.w - widget_anim.ext_width).max(72.0);
            Rect {
                w: lerp(cw, slide_pill.w, morph_t),
                ..slide_pill
            }
        } else {
            slide_pill
        };
        let suppress_base_for_widget = expanded_widget.is_some() && morph_t > 0.24;
        let header = (media.has_session && !side_mode && !suppress_base_for_widget).then(|| {
            let header_pill = if expanded_widget.is_some() {
                Rect {
                    y: media_pill.y + (media_pill.h - 28.0) * 0.5,
                    h: 28.0,
                    ..media_pill
                }
            } else {
                media_pill
            };
            MediaHeader::new(
                header_pill,
                compact_width,
                cfg.expanded_width,
                cfg.show_visualizer,
                !metadata.is_empty(),
            )
        });
        let side_header = side_shape.filter(|_| media.has_session).map(|shape| {
            SideMediaHeader::new(
                slide_pill,
                shape.side,
                morph_t,
                cfg.show_visualizer,
            )
        });
        // Bind AlbumArt click zone strictly when a media session with AUMID is displayed (never in idle, Toast, or widget card)
        self.layout.art_hit = if toast.is_none()
            && expanded_widget.is_none()
            && media.has_session
            && !media.app_id.trim().is_empty()
        {
            if side_mode {
                side_header.as_ref().filter(|_| interactions_ready).map_or(Rect::default(), |h| h.art)
            } else {
                header.as_ref().map_or(Rect::default(), |h| h.art)
            }
        } else {
            Rect::default()
        };

        // Pre-render subtle lyric blur surfaces onto TWO independent ID2D1Effects BEFORE main SwapChain BeginDraw
        // so outgoing & incoming never overwrite each other in Direct2D's deferred command buffer,
        // and album cover & visualizer remain 100% crisp.
        let lyric_allow_blur = allow_blur && !cfg.performance_mode;
        let (kin_out, kin_in) = lyric_transition_kinematics(
            lyrics.spring_value,
            lyrics.elapsed_secs,
            lyrics.transition_mode,
            lyric_allow_blur,
        );
        let has_lyric = toast.is_none()
            && media.has_session
            && (!lyrics.current.is_empty() || (lyrics.transitioning && !lyrics.outgoing.is_empty()));
        let lyric_alpha = if side_mode {
            panel_opacity
        } else {
            header
                .as_ref()
                .map_or(0.0, |h| 1.0 - smoothstep(0.04, 0.36, h.progress))
        };
        let side_lyric_lane = side_header.as_ref().map(|header| header.lyric);
        let is_wave_mode = matches!(
            lyrics.transition_mode,
            LyricTransition::SlideWave | LyricTransition::SlideWaveBlur
        );
        // Pre-sync cached per-character DirectWrite cluster metrics for wave modes AND Karaoke scan (zero per-frame alloc).
        // When the previous `current` line becomes `outgoing`, swap caches in O(1) to avoid rebuilding its DirectWrite layout on frame 0!
        if has_lyric && lyric_alpha > 0.01 {
            if lyrics.transitioning && is_wave_mode {
                if let LyricContent::Text(out_txt) = lyrics.outgoing {
                    if self.wave_out_cache.text != out_txt && self.wave_in_cache.text == out_txt {
                        std::mem::swap(&mut self.wave_out_cache, &mut self.wave_in_cache);
                    }
                    self.wave_out_cache
                        .sync(gpu, &self.fmt_compact_lyric_leading, out_txt);
                }
            }
            if (lyrics.transitioning && is_wave_mode) || lyrics.karaoke_scan.is_some() {
                if let LyricContent::Text(in_txt) = lyrics.current {
                    self.wave_in_cache
                        .sync(gpu, &self.fmt_compact_lyric_leading, in_txt);
                }
            }
            if !lyrics.transitioning && !self.wave_out_cache.clusters.is_empty() {
                self.wave_out_cache = CachedWaveLayout::default();
            }
        } else {
            if !self.wave_out_cache.clusters.is_empty() {
                self.wave_out_cache = CachedWaveLayout::default();
            }
            if !has_lyric && !self.wave_in_cache.clusters.is_empty() {
                self.wave_in_cache = CachedWaveLayout::default();
            }
        }

        let wave_blur_active =
            lyrics.transition_mode == LyricTransition::SlideWaveBlur && lyric_allow_blur;
        let wave_out_count = match lyrics.outgoing {
            LyricContent::Text(_) => self.wave_out_cache.clusters.len(),
            LyricContent::Countdown => 3,
            LyricContent::Empty => 0,
        };
        let wave_in_count = match lyrics.current {
            LyricContent::Text(_) => self.wave_in_cache.clusters.len(),
            LyricContent::Countdown => 3,
            LyricContent::Empty => 0,
        };
        let pre_blur_out = sigma == 0.0
            && has_lyric
            && lyric_alpha > 0.01
            && lyrics.transitioning
            && !lyrics.outgoing.is_empty()
            && if wave_blur_active {
                wave_has_any_blur(lyrics.elapsed_secs, wave_out_count, true)
            } else {
                kin_out.alpha > 0.01 && kin_out.blur_sigma > 0.06
            };
        let pre_blur_in = sigma == 0.0
            && has_lyric
            && lyric_alpha > 0.01
            && lyrics.transitioning
            && !lyrics.current.is_empty()
            && if wave_blur_active {
                wave_has_any_blur(lyrics.elapsed_secs, wave_in_count, false)
            } else {
                kin_in.alpha > 0.01 && kin_in.blur_sigma > 0.06
            };

        let mut prepared_lyric_out: Option<(ID2D1Bitmap1, f32, f32)> = None;
        let mut prepared_lyric_in: Option<(ID2D1Bitmap1, f32, f32)> = None;

        if pre_blur_out || pre_blur_in {
            let live_lane_w = if let Some(lane) = side_lyric_lane {
                lane.w
            } else if let Some(hdr) = &header {
                let lane_left = hdr.art.x + hdr.art.w + LYRIC_GAP_LEFT;
                let lane_right = if cfg.show_visualizer {
                    hdr.visualizer.x - LYRIC_GAP_RIGHT_VIZ
                } else {
                    media_pill.x + media_pill.w - LYRIC_GAP_RIGHT_PLAIN
                };
                lane_right - lane_left
            } else {
                0.0
            }
            .max(32.0);
            let lyric_bmp_w_dip = live_lane_w + LYRIC_BLUR_PAD_X * 2.0;
            let scale = self.dpi / 96.0;
            let px_w = ((lyric_bmp_w_dip * scale).ceil() as u32).clamp(32, 12288);
            let px_h = ((LYRIC_BLUR_LANE_H * scale).ceil() as u32).clamp(16, 256);

            if self.lyric_blur_effect_out.is_none() {
                self.lyric_blur_effect_out = gpu.create_gaussian_blur_effect(dc).ok();
            }
            if self.lyric_blur_effect_in.is_none() {
                self.lyric_blur_effect_in = gpu.create_gaussian_blur_effect(dc).ok();
            }
            if self.lyric_blur_effect_out.is_some() && self.lyric_blur_effect_in.is_some() {
                // Reuse existing tiny lyric bitmaps if large enough; grow only when needed.
                let need_realloc = self.lyric_blur_out.is_none()
                    || self.lyric_blur_in.is_none()
                    || px_w > self.lyric_blur_px_size.0
                    || px_h != self.lyric_blur_px_size.1;
                if need_realloc {
                    let alloc_w = ((px_w.max(self.lyric_blur_px_size.0) + 255) & !255)
                        .clamp(256, 12288);
                    self.lyric_blur_out = gpu.create_offscreen_bitmap(dc, alloc_w, px_h, self.dpi).ok();
                    self.lyric_blur_in = gpu.create_offscreen_bitmap(dc, alloc_w, px_h, self.dpi).ok();
                    if self.lyric_blur_out.is_some() && self.lyric_blur_in.is_some() {
                        self.lyric_blur_px_size = (alloc_w, px_h);
                    } else {
                        self.lyric_blur_px_size = (0, 0);
                    }
                }

                let tone = if cfg.is_dark_effective() { 0.97 } else { 0.09 };
                let center_x = lyric_bmp_w_dip * 0.5;
                if pre_blur_out {
                    if let Some(bmp) = self.lyric_blur_out.clone() {
                        if wave_blur_active {
                            if self.render_lyric_wave_to_offscreen(
                                dc,
                                &bmp,
                                lyrics.outgoing,
                                &self.wave_out_cache,
                                true,
                                lyrics.elapsed_secs,
                                tone,
                                0.97 * lyric_alpha,
                                center_x,
                                LYRIC_BLUR_LANE_H * 0.5,
                                lyrics.countdown_remaining,
                                None,
                            ) {
                                prepared_lyric_out = Some((bmp, WAVE_BLUR_SIGMA, lyric_bmp_w_dip));
                            }
                        } else if self.render_lyric_slot_to_offscreen(
                            dc,
                            &bmp,
                            lyrics.outgoing,
                            tone,
                            0.97 * lyric_alpha * kin_out.alpha,
                            center_x,
                            LYRIC_BLUR_LANE_H * 0.5 + kin_out.dy,
                            lyrics.countdown_remaining,
                            None,
                        ) {
                            prepared_lyric_out = Some((bmp, kin_out.blur_sigma, lyric_bmp_w_dip));
                        }
                    }
                }
                if pre_blur_in {
                    if let Some(bmp) = self.lyric_blur_in.clone() {
                        if wave_blur_active {
                            if self.render_lyric_wave_to_offscreen(
                                dc,
                                &bmp,
                                lyrics.current,
                                &self.wave_in_cache,
                                false,
                                lyrics.elapsed_secs,
                                tone,
                                0.97 * lyric_alpha,
                                center_x + lyrics.horizontal_offset,
                                LYRIC_BLUR_LANE_H * 0.5,
                                lyrics.countdown_remaining,
                                lyrics.karaoke_scan,
                            ) {
                                prepared_lyric_in = Some((bmp, WAVE_BLUR_SIGMA, lyric_bmp_w_dip));
                            }
                        } else if self.render_lyric_slot_to_offscreen(
                            dc,
                            &bmp,
                            lyrics.current,
                            tone,
                            0.97 * lyric_alpha * kin_in.alpha,
                            center_x + lyrics.horizontal_offset,
                            LYRIC_BLUR_LANE_H * 0.5 + kin_in.dy,
                            lyrics.countdown_remaining,
                            lyrics.karaoke_scan,
                        ) {
                            prepared_lyric_in = Some((bmp, kin_in.blur_sigma, lyric_bmp_w_dip));
                        }
                    }
                }
            }
        }

        // Pre-render soft blur layer for Xiaoyu's per-character speech wave (reuses lyric_blur_in
        // which is completely idle when no media is playing — zero extra VRAM, auto-expires after 5s).
        let mut prepared_xiaoyu_blur: Option<(ID2D1Bitmap1, f32, f32)> = None;
        let xiaoyu_compact_text_alpha = if side_mode {
            0.0
        } else {
            1.0 - smoothstep(0.05, 0.34, morph_t)
        };
        if toast.is_none() && !media.has_session && xiaoyu_compact_text_alpha > 0.01 {
            if let Some(xy) = xiaoyu {
                if let Some(greeting) = xy.greeting {
                    self.xiaoyu_wave_cache
                        .sync(gpu, &self.fmt_compact_lyric_leading, greeting);
                    let is_wave_anim = matches!(
                        xy.chat_wave,
                        XiaoyuChatWave::Entering | XiaoyuChatWave::Exiting
                    );
                    let is_outgoing = xy.chat_wave == XiaoyuChatWave::Exiting;
                    let char_count = self.xiaoyu_wave_cache.clusters.len();
                    if sigma == 0.0
                        && allow_blur
                        && !cfg.performance_mode
                        && is_wave_anim
                        && wave_has_any_blur(xy.chat_wave_elapsed, char_count, is_outgoing)
                    {
                        let bmp_w_dip =
                            self.xiaoyu_wave_cache.total_width.max(32.0) + LYRIC_BLUR_PAD_X * 2.0;
                        let scale = self.dpi / 96.0;
                        let px_w = ((bmp_w_dip * scale).ceil() as u32).clamp(32, 4096);
                        let px_h = ((LYRIC_BLUR_LANE_H * scale).ceil() as u32).clamp(16, 256);
                        if self.lyric_blur_effect_in.is_none() {
                            self.lyric_blur_effect_in = gpu.create_gaussian_blur_effect(dc).ok();
                        }
                        if self.lyric_blur_effect_in.is_some() {
                            let need_realloc = self.lyric_blur_in.is_none()
                                || px_w > self.lyric_blur_px_size.0
                                || px_h != self.lyric_blur_px_size.1;
                            if need_realloc {
                                let alloc_w = ((px_w.max(self.lyric_blur_px_size.0) + 127) & !127)
                                    .clamp(128, 4096);
                                self.lyric_blur_in =
                                    gpu.create_offscreen_bitmap(dc, alloc_w, px_h, self.dpi).ok();
                                if self.lyric_blur_in.is_some() {
                                    self.lyric_blur_px_size = (alloc_w, px_h);
                                }
                            }
                            if let Some(bmp) = self.lyric_blur_in.clone() {
                                let tone = if cfg.is_dark_effective() { 0.96 } else { 0.09 };
                                let center_x =
                                    LYRIC_BLUR_PAD_X + self.xiaoyu_wave_cache.total_width * 0.5;
                                if self.render_lyric_wave_to_offscreen(
                                    dc,
                                    &bmp,
                                    LyricContent::Text(greeting),
                                    &self.xiaoyu_wave_cache,
                                    is_outgoing,
                                    xy.chat_wave_elapsed,
                                    tone,
                                    0.95 * xiaoyu_compact_text_alpha,
                                    center_x,
                                    LYRIC_BLUR_LANE_H * 0.5,
                                    0.0,
                                    None,
                                ) {
                                    prepared_xiaoyu_blur =
                                        Some((bmp, WAVE_BLUR_SIGMA, bmp_w_dip));
                                }
                            }
                        }
                    }
                } else if !self.xiaoyu_wave_cache.clusters.is_empty() {
                    self.xiaoyu_wave_cache = CachedWaveLayout::default();
                }
            }
        } else if !self.xiaoyu_wave_cache.clusters.is_empty() {
            self.xiaoyu_wave_cache = CachedWaveLayout::default();
        }

        // Pre-render functional widgets into a tiny 1Hz cached bitmap BEFORE main BeginDraw
        // so 60Hz/280Hz playback & lyric frames cost only 1 hardware DrawBitmap (~0.0% GPU)!
        let widget_alpha = (1.0 - panel_opacity) * (1.0 - smoothstep(0.06, 0.38, morph_t));
        self.widget_renderer.prepare_cache(
            gpu,
            dc,
            &self.solid_brush,
            cfg,
            widget_snapshot,
            widget_anim,
            pill.h,
            self.dpi,
            show_widgets && widget_alpha > 0.01,
        );

        // Draw the same layout in both modes. Only the enabled mode sends the content through
        // the blur effect, so it keeps the shared header and stable title measurement.
        let paint_content = |renderer: &mut Self| {
            if let Some(banner) = power_banner {
                match banner {
                    Banner::Power(power) => {
                        let scale=(pill.w/228.0).min(1.0);
                        let cx=pill.x+pill.w*0.5; let cy=pill.y+pill.h*0.5;
                        let mut previous=Matrix3x2::default();
                        unsafe { dc.GetTransform(&mut previous); dc.SetTransform(&(Matrix3x2{M11:scale,M12:0.0,M21:0.0,M22:scale,M31:cx*(1.0-scale),M32:cy*(1.0-scale)}*previous)); }
                        renderer.draw_power_banner_content(dc,cfg,*power,Rect{x:cx-114.0,w:228.0,..pill});
                        unsafe { dc.SetTransform(&previous); }
                    },
                    Banner::System(notice) => renderer.draw_system_notice_content(dc, cfg, notice, pill, gpu),
                }
                return;
            }
            if let Some(notif) = toast {
                renderer.draw_toast_content(dc, cfg, notif, pill);
                return;
            }
            if let Some(ref header) = side_header {
                renderer.draw_side_media_header(
                    dc,
                    cfg,
                    media,
                    spectrum_levels,
                    header,
                    panel_opacity,
                    cover_transition,
                    has_lyric,
                );
                if let Some(lane) =
                    side_lyric_lane.filter(|lane| lane.w >= 32.0 && has_lyric && lyric_alpha > 0.01)
                {
                    let tone = if cfg.is_dark_effective() { 0.97 } else { 0.09 };
                    let clip = header.lyric_clip.d2d();
                    renderer.draw_lyric_lane(
                        dc,
                        lyrics,
                        kin_out,
                        kin_in,
                        prepared_lyric_out.as_ref(),
                        prepared_lyric_in.as_ref(),
                        lane,
                        clip,
                        tone,
                        lyric_alpha,
                    );
                }
            } else if let Some(ref header) = header {
                renderer.draw_media_header(
                    dc,
                    cfg,
                    media,
                    spectrum_levels,
                    header,
                    media_pill,
                    metadata,
                    cover_transition,
                    lyrics,
                    kin_out,
                    kin_in,
                    prepared_lyric_out.as_ref(),
                    prepared_lyric_in.as_ref(),
                );
            } else if let Some(xy) = xiaoyu {
                // Single continuous Xiaoyu glides & scales seamlessly across compact <-> expanded
                // inside `paint_content` so Gaussian transition blur wraps it uniformly with zero flash!
                let xy_alpha = if expanded_widget.is_some() {
                    1.0 - smoothstep(0.05, 0.30, morph_t)
                } else {
                    1.0
                };
                if xy_alpha > 0.01 {
                    let is_dark = cfg.is_dark_effective();
                    renderer
                        .xiaoyu_renderer
                        .draw(dc, &renderer.solid_brush, xy, is_dark, xy_alpha);
                    let compact_text_alpha = xiaoyu_compact_text_alpha * xy_alpha;
                    if compact_text_alpha > 0.01 {
                        let xy_pill = if widget_anim.ext_width > 0.1 {
                            Rect {
                                w: (pill.w - widget_anim.ext_width + IDLE_WIDGET_RIGHT_TRIM).max(60.0),
                                ..pill
                            }
                        } else {
                            pill
                        };
                        renderer.draw_xiaoyu_compact_greeting(
                            dc,
                            cfg,
                            xy_pill,
                            xy,
                            compact_text_alpha,
                            prepared_xiaoyu_blur.as_ref(),
                        );
                    }
                }
            } else {
                let compact_alpha = if expanded_widget.is_some() {
                    1.0 - smoothstep(0.05, 0.30, morph_t)
                } else {
                    (1.0 - panel_opacity) * (1.0 - smoothstep(0.38, 0.82, morph_t))
                };
                if !side_mode && compact_alpha > 0.01 && cfg.idle_content == IdleContent::Time {
                    let clock_pill = if widget_anim.ext_width > 0.1 {
                        Rect {
                            w: (pill.w - widget_anim.ext_width + IDLE_WIDGET_RIGHT_TRIM).max(60.0),
                            ..pill
                        }
                    } else {
                        pill
                    };
                    renderer.draw_idle_clock(dc, cfg, clock_pill, compact_alpha);
                }
            }
            if show_widgets && widget_alpha > 0.01 {
                renderer.widget_renderer.draw_cached_strip(
                    dc,
                    widget_anim,
                    pill,
                    standalone_widgets,
                    widget_alpha,
                );
            }
            if panel_opacity > 0.01 {
                if let Some(wkind) = expanded_widget {
                    renderer.widget_renderer.draw_expanded_card(
                        gpu,
                        dc,
                        &renderer.solid_brush,
                        cfg,
                        wkind,
                        widget_snapshot,
                        slide_pill,
                        panel_opacity,
                        weather_vfx_time,
                        clip_filter,
                        clip_cat_slider_pos,
                        clip_cat_slider_alpha,
                        clip_scroll,
                        battery_scroll,
                        cal_view_mode,
                        cal_view_ym,
                        cal_selected_ymd,
                        cal_scroll,
                        clip_hover,
                        match hover_target {
                            HitTarget::Calendar(ch) => ch,
                            _ => crate::widgets::CalendarHit::None,
                        },
                        &mut renderer.layout.clipboard_layout,
                        &mut renderer.layout.calendar_layout,
                    );
                    renderer.draw_widget_card_settings_btn(
                        dc,
                        cfg,
                        slide_pill.x - pill.x,
                        panel_opacity,
                        hover_target,
                        pressed_target,
                    );
                } else {
                    renderer.draw_expanded_content(
                        dc,
                        cfg,
                        media,
                        slide_pill,
                        panel_opacity,
                        hover_target,
                        pressed_target,
                        seek_preview,
                        xiaoyu,
                        idle_expanded_width,
                    );
                }
                renderer.draw_session_pager_bars(
                    dc,
                    cfg,
                    slide_pill,
                    panel_opacity,
                    hover_target,
                    pressed_target,
                );
            }
        };

        unsafe {
            let mut blurred_source: Option<(ID2D1Bitmap1, f32, f32, f32, f32)> = None;
            if sigma > 0.0
                && (power_banner.is_some() || media.has_session
                    || (!side_mode && cfg.idle_content == IdleContent::Time)
                    || xiaoyu.is_some()
                    || show_widgets
                    || panel_opacity > 0.01)
            {
                if self.blur_effect.is_none() {
                    self.blur_effect = gpu.create_gaussian_blur_effect(dc).ok();
                }
                if self.blur_effect.is_some() {
                    // Tightly crop offscreen morph blur surface to active pill + slide bounds + blur halo
                    // instead of allocating full SwapChain size (cuts 5-15 MB transient GPU/D2D spikes!).
                    let target_px = main_target.GetPixelSize();
                    let scale = (self.dpi / 96.0).max(0.5);
                    let target_w_dip = target_px.width as f32 / scale;
                    let target_h_dip = target_px.height as f32 / scale;
                    let outline = self.layout.outline_bounds();
                    let pad = (sigma * 3.0 + 6.0).ceil();
                    let min_x = (outline.x.min(slide_pill.x) - pad).max(0.0);
                    let min_y = (outline.y.min(slide_pill.y) - pad).max(0.0);
                    let max_x = ((outline.x + outline.w).max(slide_pill.x + slide_pill.w) + pad)
                        .min(target_w_dip);
                    let max_y = ((outline.y + outline.h).max(slide_pill.y + slide_pill.h) + pad)
                        .min(target_h_dip);
                    // Snap origin to whole physical pixels so text & cover stay crisp inside the offscreen target.
                    let origin_px_x = (min_x * scale).floor().max(0.0);
                    let origin_px_y = (min_y * scale).floor().max(0.0);
                    let origin_x = origin_px_x / scale;
                    let origin_y = origin_px_y / scale;
                    let req_px_w = ((max_x * scale).ceil() - origin_px_x)
                        .max(16.0)
                        .min(target_px.width as f32) as u32;
                    let req_px_h = ((max_y * scale).ceil() - origin_px_y)
                        .max(16.0)
                        .min(target_px.height as f32) as u32;
                    let req_w_dip = req_px_w as f32 / scale;
                    let req_h_dip = req_px_h as f32 / scale;

                    let need_realloc = self.offscreen_content.is_none()
                        || req_px_w > self.offscreen_px_size.0
                        || req_px_h > self.offscreen_px_size.1;
                    if need_realloc {
                        let alloc_w = ((req_px_w + 127) & !127).clamp(128, target_px.width.max(128));
                        let alloc_h = ((req_px_h + 63) & !63).clamp(64, target_px.height.max(64));
                        self.offscreen_content = gpu
                            .create_offscreen_bitmap(dc, alloc_w, alloc_h, self.dpi)
                            .ok();
                        self.offscreen_px_size = if self.offscreen_content.is_some() {
                            (alloc_w, alloc_h)
                        } else {
                            (0, 0)
                        };
                    }
                    if let Some(bitmap) = self.offscreen_content.clone() {
                        dc.SetTarget(&bitmap);
                        dc.BeginDraw();
                        dc.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
                        dc.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_DEFAULT);
                        dc.Clear(Some(&rgba(0.0, 0.0, 0.0, 0.0)));
                        let shift = Matrix3x2::translation(-origin_x, -origin_y);
                        dc.SetTransform(&shift);
                        paint_content(self);
                        dc.SetTransform(&Matrix3x2::identity());
                        if dc.EndDraw(None, None).is_ok() {
                            blurred_source =
                                Some((bitmap, origin_x, origin_y, req_w_dip, req_h_dip));
                        }
                    }
                }
            }

            // Pre-record Toast cosmic comet GPU command list BEFORE main BeginDraw
            let prepared_comet = if let Some(progress) = toast_comet_progress {
                if toast.is_some() && !side_mode && progress < 1.0 {
                    self.prepare_toast_comet(dc, pill, corner_r, progress, !cfg.performance_mode)
                } else {
                    None
                }
            } else {
                None
            };

            // Main SwapChain Pass
            dc.SetTarget(main_target);
            dc.BeginDraw();
            dc.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            dc.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_DEFAULT);
            if !liquid_glass_prepass {
                dc.Clear(Some(&rgba(0.0, 0.0, 0.0, 0.0)));
            }

            // Let the compositor apply one antialiased silhouette to the completed
            // backdrop and swap chain. The Direct2D fallback uses the same shape.
            let padding = 2.0 * 96.0 / self.dpi;
            let outline_bounds = self.layout.outline_bounds();
            let fill = D2D_RECT_F {
                left: outline_bounds.x - padding,
                top: outline_bounds.y - padding,
                right: outline_bounds.x + outline_bounds.w + padding,
                bottom: outline_bounds.y + outline_bounds.h + padding,
            };
            let mut clip = None;
            if !compositor_clips_pill {
                let key = (
                    pill.x.to_bits(),
                    pill.y.to_bits(),
                    pill.w.to_bits(),
                    pill.h.to_bits(),
                    corner_r.to_bits(),
                );
                let geometry = if side_mode {
                    side_geometry.cloned()
                } else {
                    if key != self.cached_clip_key || self.cached_clip_geo.is_none() {
                        self.cached_clip_geo = build_rounded_rect_geometry(dc, pill, corner_r).ok();
                        self.cached_clip_key = key;
                    }
                    self.cached_clip_geo.clone().map(Into::into)
                };
                if let Some(geometry) = geometry {
                    let params = geometry_clip(fill, geometry, 1.0);
                    dc.PushLayer(&params, None);
                    clip = Some(params);
                }
            }

            self.draw_pill_shell(
                dc,
                cfg,
                effective_material(cfg.material, acrylic_available),
                pill,
                corner_r,
                fill,
                clip.is_some() || compositor_clips_pill,
                liquid_glass_prepass,
                media.has_session
                    && !suppress_base_for_widget
                    && toast.is_none()
                    && power_banner.is_none(),
                side_header.as_ref().map(|header| D2D_POINT_2F {
                    x: header.art.x + header.art.w * 0.5,
                    y: header.art.y + header.art.h * 0.5,
                }),
            );

            if page_opacity > 0.005 {
                let pushed_opacity = page_opacity < 0.995;
                if pushed_opacity {
                    let params = D2D1_LAYER_PARAMETERS1 {
                        contentBounds: fill,
                        opacity: page_opacity.clamp(0.0, 1.0),
                        ..Default::default()
                    };
                    dc.PushLayer(&params, None);
                }
                let drew_blur = blurred_source.as_ref().is_some_and(
                    |(source, ox, oy, bw, bh)| {
                        self.composite_blurred_bitmap(dc, source, sigma, *ox, *oy, *bw, *bh)
                    },
                );
                if !drew_blur {
                    paint_content(self);
                }
                if pushed_opacity {
                    dc.PopLayer();
                }
                if drew_blur {
                    self.morph_blur_last_used_at = Instant::now();
                }
                if prepared_lyric_out.is_some()
                    || prepared_lyric_in.is_some()
                    || prepared_xiaoyu_blur.is_some()
                {
                    self.lyric_blur_last_used_at = Instant::now();
                }
            }

            if effective_material(cfg.material, acrylic_available) == GlassMaterial::Acrylic
                && cfg.acrylic_border
                && cfg.acrylic_border_opacity_percent > 0
            {
                // Direct2D centers the stroke on its path. Keep its outer edge on
                // the pill silhouette shared by the compositor and HWND region.
                let width = 1.25 * 96.0 / self.dpi;
                let inset = width * 0.5;
                let radius = (corner_r.min(pill.w * 0.5).min(pill.h * 0.5) - inset).max(0.0);
                let outline = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: pill.x + inset,
                        top: pill.y + inset,
                        right: pill.x + pill.w - inset,
                        bottom: pill.y + pill.h - inset,
                    },
                    radiusX: radius,
                    radiusY: radius,
                };
                let opacity = cfg.acrylic_border_opacity_percent as f32 / 100.0;
                self.solid_brush.SetColor(&rgba(1.0, 1.0, 1.0, opacity));
                if let Some(geometry) = side_geometry {
                    // The silhouette clip keeps only the inner half of this stroke.
                    dc.DrawGeometry(geometry, &self.solid_brush, width * 2.0, None);
                } else if !side_mode {
                    dc.DrawRoundedRectangle(&outline, &self.solid_brush, width, None);
                }
            }

            if let Some(mut params) = clip {
                dc.PopLayer();
                std::mem::ManuallyDrop::drop(&mut params.geometricMask);
            }

            // Draw Toast cosmic comet border strictly OUTSIDE the pill silhouette clip
            // so it orbits around the exterior of the island without being clipped or
            // affecting interactive hit-testing.
            if let Some(ref comet) = prepared_comet {
                self.draw_prepared_comet(dc, comet);
            }

            let _ = dc.EndDraw(None, None);
        }
    }

    /// Builds the continuous solid comet snake geometry + pre-records the flared wake
    /// into an `ID2D1CommandList` BEFORE main `BeginDraw` for GPU hardware `GaussianBlur`.
    fn prepare_toast_comet(
        &self,
        dc: &ID2D1DeviceContext5,
        pill: Rect,
        corner_r: f32,
        progress: f32,
        gpu_bloom: bool,
    ) -> Option<PreparedToastComet> {
        let t = progress.clamp(0.0, 1.0);
        let fade_in = smoothstep(0.0, 0.08, t);
        let fade_out = 1.0 - smoothstep(0.90, 1.0, t);
        let env = fade_in * fade_out;
        if env <= 0.002 || pill.w < 24.0 || pill.h < 16.0 {
            return None;
        }

        let (head_pos, speed_norm) = cubic_bezier_single_hump(t);
        let target_trail = 0.28 * smoothstep(0.0, 0.14, t) * (1.0 + 0.16 * speed_norm);
        let trail_frac = target_trail.min(head_pos.max(0.006));

        // Orbit strictly OUTSIDE the pill border (centerline 2.1dp outside -> inner edge 0.3dp outside)
        let outset = 2.1;
        let path_rect = Rect {
            x: pill.x - outset,
            y: pill.y - outset,
            w: pill.w + outset * 2.0,
            h: pill.h + outset * 2.0,
        };
        let path_r = corner_r.min(pill.w * 0.5).min(pill.h * 0.5) + outset;
        let perim = rounded_rect_perimeter(path_rect, path_r);

        const N: usize = 56;
        let mut pts = [D2D_POINT_2F { x: 0.0, y: 0.0 }; N + 1];
        let mut normals = [D2D_POINT_2F { x: 0.0, y: -1.0 }; N + 1];
        for i in 0..=N {
            let k = i as f32 / N as f32;
            let u = head_pos - trail_frac * (1.0 - k);
            let (p, n) = sample_rounded_rect_cw_with_normal(path_rect, path_r, u);
            pts[i] = p;
            normals[i] = n;
        }

        let factory = unsafe { dc.GetFactory().ok()? };
        let snake_geo = build_comet_ribbon_geometry(&factory, &pts, &normals, |_| 1.8)?;
        let head = pts[N];
        let tail = pts[0];
        let chord_len = ((head.x - tail.x).hypot(head.y - tail.y)).max(24.0);
        let grad_r = (trail_frac * perim * 0.92).max(chord_len * 0.98).max(28.0);

        unsafe {
            let core_stops = [
                D2D1_GRADIENT_STOP { position: 0.00, color: rgba(1.0, 1.0, 1.0, 0.94 * env) },
                D2D1_GRADIENT_STOP { position: 0.22, color: rgba(1.0, 1.0, 1.0, 0.78 * env) },
                D2D1_GRADIENT_STOP { position: 0.55, color: rgba(1.0, 1.0, 1.0, 0.42 * env) },
                D2D1_GRADIENT_STOP { position: 0.85, color: rgba(1.0, 1.0, 1.0, 0.12 * env) },
                D2D1_GRADIENT_STOP { position: 1.00, color: rgba(1.0, 1.0, 1.0, 0.00) },
            ];
            let core_stop_col = ID2D1RenderTarget::CreateGradientStopCollection(
                dc,
                &core_stops,
                D2D1_GAMMA_2_2,
                D2D1_EXTEND_MODE_CLAMP,
            )
            .ok()?;
            let core_brush = dc
                .CreateRadialGradientBrush(
                    &D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES {
                        center: head,
                        gradientOriginOffset: D2D_POINT_2F { x: 0.0, y: 0.0 },
                        radiusX: grad_r,
                        radiusY: grad_r,
                    },
                    None,
                    &core_stop_col,
                )
                .ok()?;

            let wake_cmd = if gpu_bloom && self.blur_effect.is_some() {
                if let (Some(wake_geo), Ok(cmd_list)) = (
                    build_comet_ribbon_geometry(&factory, &pts, &normals, |k| {
                        // Real comet wake: tight bright coma at head (k=1), flares outward behind head, tapers to tail
                        let flare = (1.0 - k).powf(0.65) * k.powf(0.45) * 2.2;
                        2.0 + 4.4 * flare
                    }),
                    dc.CreateCommandList(),
                ) {
                    let wake_stops = [
                        D2D1_GRADIENT_STOP { position: 0.00, color: rgba(1.0, 1.0, 1.0, 0.88 * env) },
                        D2D1_GRADIENT_STOP { position: 0.28, color: rgba(1.0, 1.0, 1.0, 0.54 * env) },
                        D2D1_GRADIENT_STOP { position: 0.68, color: rgba(1.0, 1.0, 1.0, 0.18 * env) },
                        D2D1_GRADIENT_STOP { position: 1.00, color: rgba(1.0, 1.0, 1.0, 0.00) },
                    ];
                    if let Ok(wake_col) = ID2D1RenderTarget::CreateGradientStopCollection(
                        dc,
                        &wake_stops,
                        D2D1_GAMMA_2_2,
                        D2D1_EXTEND_MODE_CLAMP,
                    ) {
                        if let Ok(wake_brush) = dc.CreateRadialGradientBrush(
                            &D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES {
                                center: head,
                                gradientOriginOffset: D2D_POINT_2F { x: 0.0, y: 0.0 },
                                radiusX: grad_r * 1.05,
                                radiusY: grad_r * 1.05,
                            },
                            None,
                            &wake_col,
                        ) {
                            dc.SetTarget(&cmd_list);
                            dc.BeginDraw();
                            dc.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
                            dc.FillGeometry(&wake_geo, &wake_brush, None);
                            self.solid_brush.SetColor(&rgba(1.0, 1.0, 1.0, 0.94 * env));
                            dc.FillEllipse(
                                &D2D1_ELLIPSE {
                                    point: head,
                                    radiusX: 3.4,
                                    radiusY: 3.4,
                                },
                                &self.solid_brush,
                            );
                            if dc.EndDraw(None, None).is_ok() && cmd_list.Close().is_ok() {
                                Some(cmd_list)
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                None
            };

            Some(PreparedToastComet {
                snake_geo,
                core_brush,
                wake_cmd,
                head,
                env,
            })
        }
    }

    fn draw_prepared_comet(&self, dc: &ID2D1DeviceContext5, comet: &PreparedToastComet) {
        unsafe {
            // Pass 1: GPU hardware Gaussian blur cosmic radiation halo & flared wake
            if let (Some(blur), Some(ref cmd_list)) = (&self.blur_effect, &comet.wake_cmd) {
                blur.SetInput(0, cmd_list, true);
                let _ = set_effect_u32(
                    blur,
                    D2D1_GAUSSIANBLUR_PROP_OPTIMIZATION.0 as u32,
                    D2D1_GAUSSIANBLUR_OPTIMIZATION_BALANCED.0 as u32,
                );
                let _ = set_effect_u32(
                    blur,
                    D2D1_GAUSSIANBLUR_PROP_BORDER_MODE.0 as u32,
                    D2D1_BORDER_MODE_SOFT.0 as u32,
                );
                let _ = set_effect_f32(
                    blur,
                    D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION.0 as u32,
                    6.8,
                );
                if let Ok(out_wide) = blur.GetOutput() {
                    dc.DrawImage(
                        &out_wide,
                        None,
                        None,
                        D2D1_INTERPOLATION_MODE_LINEAR,
                        D2D1_COMPOSITE_MODE_SOURCE_OVER,
                    );
                }
                let _ = set_effect_f32(
                    blur,
                    D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION.0 as u32,
                    2.4,
                );
                if let Ok(out_tight) = blur.GetOutput() {
                    dc.DrawImage(
                        &out_tight,
                        None,
                        None,
                        D2D1_INTERPOLATION_MODE_LINEAR,
                        D2D1_COMPOSITE_MODE_SOURCE_OVER,
                    );
                }
            }

            // Pass 2: 100% solid continuous 3.6dp semi-transparent white snake body (zero dots!)
            dc.FillGeometry(&comet.snake_geo, &comet.core_brush, None);

            // Pass 3: Soft radial comet head light source
            let head_stops = [
                D2D1_GRADIENT_STOP { position: 0.0, color: rgba(1.0, 1.0, 1.0, 0.96 * comet.env) },
                D2D1_GRADIENT_STOP { position: 0.45, color: rgba(1.0, 1.0, 1.0, 0.52 * comet.env) },
                D2D1_GRADIENT_STOP { position: 1.0, color: rgba(1.0, 1.0, 1.0, 0.0) },
            ];
            if let Ok(hc) = ID2D1RenderTarget::CreateGradientStopCollection(
                dc,
                &head_stops,
                D2D1_GAMMA_2_2,
                D2D1_EXTEND_MODE_CLAMP,
            ) {
                if let Ok(hb) = dc.CreateRadialGradientBrush(
                    &D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES {
                        center: comet.head,
                        gradientOriginOffset: D2D_POINT_2F { x: 0.0, y: 0.0 },
                        radiusX: 7.5,
                        radiusY: 7.5,
                    },
                    None,
                    &hc,
                ) {
                    dc.FillEllipse(
                        &D2D1_ELLIPSE {
                            point: comet.head,
                            radiusX: 7.5,
                            radiusY: 7.5,
                        },
                        &hb,
                    );
                }
            }
        }
    }

    /// Composites a pre-rendered tightly-cropped offscreen GPU bitmap through the Gaussian blur effect.
    #[allow(clippy::too_many_arguments)]
    fn composite_blurred_bitmap(
        &self,
        dc: &ID2D1DeviceContext5,
        source: &ID2D1Bitmap1,
        sigma: f32,
        origin_x: f32,
        origin_y: f32,
        width_dip: f32,
        height_dip: f32,
    ) -> bool {
        unsafe {
            let Some(effect) = &self.blur_effect else { return false };
            effect.SetInput(0, source, true);
            let _ = set_effect_f32(
                effect,
                D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION.0 as u32,
                sigma,
            );
            let _ = set_effect_u32(
                effect,
                D2D1_GAUSSIANBLUR_PROP_OPTIMIZATION.0 as u32,
                D2D1_GAUSSIANBLUR_OPTIMIZATION_BALANCED.0 as u32,
            );
            let _ = set_effect_u32(
                effect,
                D2D1_GAUSSIANBLUR_PROP_BORDER_MODE.0 as u32,
                D2D1_BORDER_MODE_SOFT.0 as u32,
            );

            let Ok(output) = effect.GetOutput() else {
                return false;
            };
            let target_offset = D2D_POINT_2F {
                x: origin_x,
                y: origin_y,
            };
            let src_rect = D2D_RECT_F {
                left: 0.0,
                top: 0.0,
                right: width_dip,
                bottom: height_dip,
            };
            dc.DrawImage(
                &output,
                Some(&target_offset),
                Some(&src_rect),
                D2D1_INTERPOLATION_MODE_LINEAR,
                D2D1_COMPOSITE_MODE_SOURCE_OVER,
            );
            true
        }
    }

    /// Paints the themed pill surface and optional album-cover glow.
    #[allow(clippy::too_many_arguments)]
    fn draw_pill_shell(
        &mut self,
        dc: &ID2D1DeviceContext5,
        cfg: &AppConfig,
        material: GlassMaterial,
        pill: Rect,
        radius: f32,
        fill: D2D_RECT_F,
        clipped: bool,
        liquid_glass_prepass: bool,
        has_media: bool,
        side_cover_center: Option<D2D_POINT_2F>,
    ) {
        let is_dark = cfg.is_dark_effective();
        unsafe {
            let fill_shell = |brush: &ID2D1Brush| {
                if clipped {
                    dc.FillRectangle(&fill, brush);
                } else {
                    dc.FillRoundedRectangle(
                        &D2D1_ROUNDED_RECT {
                            rect: pill.d2d(),
                            radiusX: radius,
                            radiusY: radius,
                        },
                        brush,
                    );
                }
            };

            match material {
                GlassMaterial::Solid => {
                    let solid_a = cfg.solid_opacity.clamp(0.05, 1.0);
                    if is_dark {
                        self.solid_brush.SetColor(&rgba(0.055, 0.055, 0.065, solid_a));
                    } else {
                        self.solid_brush.SetColor(&rgba(0.955, 0.955, 0.965, solid_a));
                    }
                    fill_shell(&self.solid_brush);
                }
                GlassMaterial::Acrylic => {
                    let base_a = (cfg.glass_opacity * 0.80).clamp(0.30, 0.90);
                    if is_dark {
                        self.solid_brush
                            .SetColor(&rgba(0.065, 0.065, 0.078, base_a));
                    } else {
                        self.solid_brush
                            .SetColor(&rgba(0.955, 0.960, 0.970, base_a));
                    }
                    fill_shell(&self.solid_brush);
                }
                GlassMaterial::LiquidGlass => {
                    if !liquid_glass_prepass {
                        let a = if cfg.liquid_glass_bg_enabled {
                            cfg.liquid_glass_bg_opacity.max(0.24)
                        } else {
                            0.18
                        };
                        if is_dark {
                            self.solid_brush.SetColor(&rgba(0.04, 0.045, 0.055, a));
                        } else {
                            self.solid_brush.SetColor(&rgba(0.96, 0.97, 0.99, a));
                        }
                        fill_shell(&self.solid_brush);
                    }
                }
            }

            // Optional subtle album cover ambient glow inside the pill
            if has_media && cfg.accent_from_cover && !cfg.performance_mode {
                let [ar, ag, ab] = self.target_accent_rgb;
                let glow_alpha = if is_dark {
                    match material {
                        GlassMaterial::Acrylic => 0.16,
                        GlassMaterial::Solid => 0.13,
                        GlassMaterial::LiquidGlass => 0.11,
                    }
                } else {
                    0.12
                };
                let key = [ar, ag, ab, glow_alpha].map(f32::to_bits);
                if self.background_glow.as_ref().is_none_or(|(cached, _)| *cached != key) {
                    let stops = [
                        D2D1_GRADIENT_STOP { position: 0.0, color: rgba(ar, ag, ab, glow_alpha) },
                        D2D1_GRADIENT_STOP { position: 1.0, color: rgba(ar, ag, ab, 0.0) },
                    ];
                    self.background_glow = make_radial_brush(
                        dc, 0.0, 0.0, 1.0, 1.0, &stops,
                    ).ok().map(|brush| (key, brush));
                }
                if let Some((_, brush)) = &self.background_glow {
                    brush.SetOpacity(1.0 - self.cover_glow_transition);
                    brush.SetCenter(side_cover_center.unwrap_or(D2D_POINT_2F {
                        x: pill.x + 48.0,
                        y: pill.y + pill.h * 0.45,
                    }));
                    brush.SetRadiusX(pill.w * 0.50);
                    brush.SetRadiusY(pill.h * 0.90);
                    fill_shell(brush);
                }
            } else {
                self.background_glow = None;
            }
        }
    }
    fn draw_idle_clock(&self, dc: &ID2D1DeviceContext5, cfg: &AppConfig, pill: Rect, alpha: f32) {
        let (clock, _) = current_local_time_strings(cfg.use_24h_time, cfg.idle_time_style);
        let tone = if cfg.is_dark_effective() { 0.96 } else { 0.09 };
        let center_x = pill.x + pill.w * 0.5;
        unsafe {
            self.solid_brush
                .SetColor(&rgba(tone, tone, tone, 0.95 * alpha));
        }
        draw_text(
            dc,
            &clock,
            &self.fmt_idle_time,
            D2D_RECT_F {
                left: center_x - 500.0,
                top: pill.y,
                right: center_x + 500.0,
                bottom: pill.y + pill.h,
            },
            &self.solid_brush,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_xiaoyu_compact_greeting(
        &mut self,
        dc: &ID2D1DeviceContext5,
        cfg: &AppConfig,
        pill: Rect,
        frame: &XiaoyuFrame,
        alpha: f32,
        prepared_blur: Option<&(ID2D1Bitmap1, f32, f32)>,
    ) {
        let Some(greeting) = frame.greeting else {
            return;
        };
        if frame.chat_wave == XiaoyuChatWave::None || alpha <= 0.01 {
            return;
        }
        let is_dark = cfg.is_dark_effective();
        let tone = if is_dark { 0.96 } else { 0.09 };
        let start_x = pill.x + 42.0;
        let lane_right = (pill.x + pill.w - 8.0).max(start_x + 1.0);
        let center_y = pill.y + pill.h * 0.5;

        unsafe {
            dc.PushAxisAlignedClip(
                &D2D_RECT_F {
                    left: pill.x + 36.0,
                    top: pill.y,
                    right: lane_right,
                    bottom: pill.y + pill.h,
                },
                D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
            );
        }

        match frame.chat_wave {
            XiaoyuChatWave::None => {}
            XiaoyuChatWave::Holding => {
                unsafe {
                    self.solid_brush
                        .SetColor(&rgba(tone, tone, tone, 0.95 * alpha));
                }
                if self.cached_xiaoyu_greeting != greeting {
                    self.cached_xiaoyu_greeting.clear(); self.cached_xiaoyu_greeting.push_str(greeting);
                    self.cached_xiaoyu_greeting_utf16.clear();
                    self.cached_xiaoyu_greeting_utf16
                        .extend(greeting.encode_utf16());
                }
                draw_text_utf16_no_snap(
                    dc,
                    &self.cached_xiaoyu_greeting_utf16,
                    &self.fmt_compact_lyric_leading,
                    D2D_RECT_F {
                        left: start_x,
                        top: pill.y + LYRIC_TEXT_OPTICAL_Y_OFFSET,
                        right: start_x + 2000.0,
                        bottom: pill.y + pill.h + LYRIC_TEXT_OPTICAL_Y_OFFSET,
                    },
                    &self.solid_brush,
                );
            }
            XiaoyuChatWave::Entering | XiaoyuChatWave::Exiting => {
                let is_outgoing = frame.chat_wave == XiaoyuChatWave::Exiting;
                let center_x = start_x + self.xiaoyu_wave_cache.total_width * 0.5;
                let drew_blur = if let Some((bmp, blur_sigma, bmp_w_dip)) = prepared_blur {
                    Self::composite_lyric_blurred(
                        self.lyric_blur_effect_in.as_ref(),
                        dc,
                        bmp,
                        *blur_sigma,
                        *bmp_w_dip,
                        start_x - LYRIC_BLUR_PAD_X,
                        center_y - LYRIC_BLUR_LANE_H * 0.5,
                    )
                } else {
                    false
                };
                let pass = if drew_blur {
                    WaveBlurPass::CrispOnly
                } else {
                    WaveBlurPass::All
                };
                self.draw_lyric_wave_slot(
                    dc,
                    LyricContent::Text(greeting),
                    &self.xiaoyu_wave_cache,
                    is_outgoing,
                    frame.chat_wave_elapsed,
                    tone,
                    0.95 * alpha,
                    center_x,
                    center_y,
                    0.0,
                    pass,
                    None,
                );
            }
        }

        unsafe {
            dc.PopAxisAlignedClip();
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_lyric_slot_to_offscreen(
        &self,
        dc: &ID2D1DeviceContext5,
        target: &ID2D1Bitmap1,
        slot: LyricContent<'_>,
        tone: f32,
        alpha: f32,
        center_x: f32,
        center_y: f32,
        countdown_remaining: f32,
        karaoke_scan: Option<(usize, usize, f32)>,
    ) -> bool {
        unsafe {
            dc.SetTarget(target);
            dc.BeginDraw();
            dc.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            dc.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_DEFAULT);
            dc.Clear(Some(&rgba(0.0, 0.0, 0.0, 0.0)));
            self.draw_lyric_slot_direct(
                dc,
                slot,
                tone,
                alpha,
                center_x,
                center_y,
                countdown_remaining,
                karaoke_scan,
            );
            dc.EndDraw(None, None).is_ok()
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_lyric_slot_direct(
        &self,
        dc: &ID2D1DeviceContext5,
        slot: LyricContent<'_>,
        tone: f32,
        alpha: f32,
        center_x: f32,
        center_y: f32,
        countdown_remaining: f32,
        karaoke_scan: Option<(usize, usize, f32)>,
    ) {
        if alpha <= 0.005 {
            return;
        }
        match slot {
            LyricContent::Empty => {}
            LyricContent::Text(text) => {
                let text_cy = center_y + LYRIC_TEXT_OPTICAL_Y_OFFSET;
                let cached = self.cached_lyric_text == text;
                let half_width = if cached {
                    (self.cached_lyric_width * 0.5 + 2.0).max(3000.0)
                } else {
                    3000.0
                };
                let rect = D2D_RECT_F {
                    left: center_x - half_width,
                    top: text_cy - 8.5,
                    right: center_x + half_width,
                    bottom: text_cy + 8.5,
                };
                if let Some((u16_s, u16_e, frac)) = karaoke_scan {
                    if self.wave_in_cache.text == text && self.wave_in_cache.total_width > 0.5 {
                        let line_left = center_x - self.wave_in_cache.total_width * 0.5;
                        let scan_dx = self.wave_in_cache.x_for_utf16_scan(u16_s, u16_e, frac);
                        let origin = D2D_POINT_2F {
                            x: line_left,
                            y: text_cy - 8.5,
                        };
                        // Pass 1: dimmed unsung base (reuse cached IDWriteTextLayout -> 0 DirectWrite shaping!)
                        unsafe {
                            self.solid_brush
                                .SetColor(&rgba(tone, tone, tone, alpha * 0.42));
                        }
                        if let Some(ref line_layout) = self.wave_in_cache.line_layout {
                            unsafe {
                                ID2D1RenderTarget::DrawTextLayout(
                                    dc,
                                    origin,
                                    line_layout,
                                    &self.solid_brush,
                                    D2D1_DRAW_TEXT_OPTIONS_NO_SNAP,
                                );
                            }
                        } else if cached {
                            draw_text_utf16_no_snap(dc, &self.cached_lyric_utf16, &self.fmt_compact_lyric, rect, &self.solid_brush);
                        } else {
                            draw_text_no_snap(dc, text, &self.fmt_compact_lyric, rect, &self.solid_brush);
                        }
                        // Pass 2: crisp bright Karaoke highlight clipped strictly to [line_left .. scan_x]
                        if scan_dx > 0.25 {
                            let sung_clip = D2D_RECT_F {
                                left: line_left - 2.0,
                                top: text_cy - 10.0,
                                right: line_left + scan_dx,
                                bottom: text_cy + 10.0,
                            };
                            unsafe {
                                dc.PushAxisAlignedClip(&sung_clip, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
                                self.solid_brush.SetColor(&rgba(tone, tone, tone, alpha));
                            }
                            if let Some(ref line_layout) = self.wave_in_cache.line_layout {
                                unsafe {
                                    ID2D1RenderTarget::DrawTextLayout(
                                        dc,
                                        origin,
                                        line_layout,
                                        &self.solid_brush,
                                        D2D1_DRAW_TEXT_OPTIONS_NO_SNAP,
                                    );
                                }
                            } else if cached {
                                draw_text_utf16_no_snap(dc, &self.cached_lyric_utf16, &self.fmt_compact_lyric, rect, &self.solid_brush);
                            } else {
                                draw_text_no_snap(dc, text, &self.fmt_compact_lyric, rect, &self.solid_brush);
                            }
                            unsafe {
                                dc.PopAxisAlignedClip();
                            }
                        }
                        return;
                    }
                }
                unsafe {
                    self.solid_brush.SetColor(&rgba(tone, tone, tone, alpha));
                }
                if cached {
                    draw_text_utf16_no_snap(
                        dc,
                        &self.cached_lyric_utf16,
                        &self.fmt_compact_lyric,
                        rect,
                        &self.solid_brush,
                    );
                } else {
                    draw_text_no_snap(dc, text, &self.fmt_compact_lyric, rect, &self.solid_brush);
                }
            }
            LyricContent::Countdown => {
                self.draw_ktv_countdown_dots(dc, tone, alpha, center_x, center_y, countdown_remaining);
            }
        }
    }

    /// Draws KTV-style 3-dot vocal entry countdown (`● ● ●` -> `● ● ○` -> `● ○ ○`).
    fn draw_ktv_countdown_dots(
        &self,
        dc: &ID2D1DeviceContext5,
        tone: f32,
        alpha: f32,
        center_x: f32,
        center_y: f32,
        remaining_secs: f32,
    ) {
        let window = crate::lyrics::COUNTDOWN_WINDOW_SECS as f32;
        let beat = (window / 3.0).max(0.1);
        let spacing = 10.5_f32;
        let base_r = 2.6_f32;

        // Dots 0, 1, 2 represent 1s, 2s, 3s remaining (extinguishing smoothly right-to-left: 3 -> 2 -> 1 -> SING)
        for i in 0..3 {
            let dot_end = (i as f32) * beat;
            let dot_start = dot_end + beat;
            // Lit while remaining_secs > dot_end; smoothly dims during its beat or stays bright until its turn
            let (dot_alpha, scale) = if remaining_secs >= dot_start {
                // Waiting beat (still fully lit)
                (0.92, 1.0)
            } else if remaining_secs > dot_end {
                // Active countdown beat: gentle rhythmic pulse then smooth fade
                let local_p = clamp01((dot_start - remaining_secs) / beat);
                let pulse = 1.0 + 0.16 * (1.0 - local_p).powi(2);
                let fade = lerp(0.96, 0.24, smoothstep(0.60, 1.0, local_p));
                (fade, pulse)
            } else {
                // Already counted down (soft dimmed dot)
                (0.22, 0.86)
            };

            let x = center_x + ((i as f32) - 1.0) * spacing;
            let r = base_r * scale;
            unsafe {
                self.solid_brush
                    .SetColor(&rgba(tone, tone, tone, alpha * dot_alpha));
                dc.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: D2D_POINT_2F { x, y: center_y },
                        radiusX: r,
                        radiusY: r,
                    },
                    &self.solid_brush,
                );
            }
        }
    }

    /// Pre-renders the blurred portion of a per-character wave onto a dedicated offscreen bitmap.
    #[allow(clippy::too_many_arguments)]
    fn render_lyric_wave_to_offscreen(
        &self,
        dc: &ID2D1DeviceContext5,
        target: &ID2D1Bitmap1,
        slot: LyricContent<'_>,
        cache: &CachedWaveLayout,
        is_outgoing: bool,
        elapsed: f32,
        tone: f32,
        base_alpha: f32,
        center_x: f32,
        center_y: f32,
        countdown_remaining: f32,
        karaoke_scan: Option<(usize, usize, f32)>,
    ) -> bool {
        unsafe {
            dc.SetTarget(target);
            dc.BeginDraw();
            dc.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            dc.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_DEFAULT);
            dc.Clear(Some(&rgba(0.0, 0.0, 0.0, 0.0)));
            let drew_any = self.draw_lyric_wave_slot(
                dc,
                slot,
                cache,
                is_outgoing,
                elapsed,
                tone,
                base_alpha,
                center_x,
                center_y,
                countdown_remaining,
                WaveBlurPass::BlurOnly,
                karaoke_scan,
            );
            dc.EndDraw(None, None).is_ok() && drew_any
        }
    }

    /// Renders a staggered per-character spring ribbon (SlideWave / SlideWaveBlur) for outgoing or incoming lyrics/dots.
    /// Returns true if at least one character or dot was drawn.
    #[allow(clippy::too_many_arguments)]
    fn draw_lyric_wave_slot(
        &self,
        dc: &ID2D1DeviceContext5,
        slot: LyricContent<'_>,
        cache: &CachedWaveLayout,
        is_outgoing: bool,
        elapsed: f32,
        tone: f32,
        base_alpha: f32,
        center_x: f32,
        center_y: f32,
        countdown_remaining: f32,
        pass: WaveBlurPass,
        karaoke_scan: Option<(usize, usize, f32)>,
    ) -> bool {
        if base_alpha <= 0.005 {
            return false;
        }
        let mut drew_any = false;
        match slot {
            LyricContent::Empty => {}
            LyricContent::Text(_) => {
                let count = cache.clusters.len();
                if count == 0 {
                    return false;
                }
                let start_x = center_x - cache.total_width * 0.5;
                let text_cy = center_y + LYRIC_TEXT_OPTICAL_Y_OFFSET;
                let scan_dx = karaoke_scan
                    .map(|(u16_s, u16_e, frac)| cache.x_for_utf16_scan(u16_s, u16_e, frac));

                // Batch-render any settled incoming prefix (dy == 0, alpha == 1, blur == 0) in 1 single
                // cached `DrawTextLayout` call instead of 30-50 separate per-character DrawText calls!
                let mut loop_start = 0usize;
                if !is_outgoing && !matches!(pass, WaveBlurPass::BlurOnly) {
                    if let Some(ref line_layout) = cache.line_layout {
                        let mut settled_end = 0usize;
                        for (i, _) in cache.clusters.iter().enumerate() {
                            let (dy, char_alpha, blur_w) = wave_char_incoming(elapsed, i, count);
                            let pass_w = match pass {
                                WaveBlurPass::All => 1.0,
                                WaveBlurPass::CrispOnly => 1.0 - blur_w,
                                WaveBlurPass::BlurOnly => blur_w,
                            };
                            if dy.abs() < 0.04
                                && (char_alpha - 1.0).abs() < 0.005
                                && (pass_w - 1.0).abs() < 0.005
                            {
                                settled_end = i + 1;
                            } else {
                                break;
                            }
                        }
                        if settled_end >= 2 {
                            let settled_right_dx = {
                                let last = &cache.clusters[settled_end - 1];
                                last.x_offset + last.width
                            };
                            let prefix_clip = D2D_RECT_F {
                                left: start_x - 2.0,
                                top: text_cy - 10.0,
                                right: start_x + settled_right_dx,
                                bottom: text_cy + 10.0,
                            };
                            let origin = D2D_POINT_2F {
                                x: start_x,
                                y: text_cy - 8.5,
                            };
                            unsafe {
                                dc.PushAxisAlignedClip(
                                    &prefix_clip,
                                    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                                );
                                if let Some(sx) = scan_dx {
                                    self.solid_brush
                                        .SetColor(&rgba(tone, tone, tone, base_alpha * 0.42));
                                    ID2D1RenderTarget::DrawTextLayout(
                                        dc,
                                        origin,
                                        line_layout,
                                        &self.solid_brush,
                                        D2D1_DRAW_TEXT_OPTIONS_NO_SNAP,
                                    );
                                    let clamped_sx = sx.min(settled_right_dx);
                                    if clamped_sx > 0.25 {
                                        let sung_clip = D2D_RECT_F {
                                            left: start_x - 2.0,
                                            top: text_cy - 10.0,
                                            right: start_x + clamped_sx,
                                            bottom: text_cy + 10.0,
                                        };
                                        dc.PushAxisAlignedClip(
                                            &sung_clip,
                                            D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                                        );
                                        self.solid_brush
                                            .SetColor(&rgba(tone, tone, tone, base_alpha));
                                        ID2D1RenderTarget::DrawTextLayout(
                                            dc,
                                            origin,
                                            line_layout,
                                            &self.solid_brush,
                                            D2D1_DRAW_TEXT_OPTIONS_NO_SNAP,
                                        );
                                        dc.PopAxisAlignedClip();
                                    }
                                } else {
                                    self.solid_brush
                                        .SetColor(&rgba(tone, tone, tone, base_alpha));
                                    ID2D1RenderTarget::DrawTextLayout(
                                        dc,
                                        origin,
                                        line_layout,
                                        &self.solid_brush,
                                        D2D1_DRAW_TEXT_OPTIONS_NO_SNAP,
                                    );
                                }
                                dc.PopAxisAlignedClip();
                            }
                            drew_any = true;
                            loop_start = settled_end;
                        }
                    }
                }

                for (i, cluster) in cache.clusters.iter().enumerate().skip(loop_start) {
                    if cluster.is_whitespace {
                        continue;
                    }
                    let (dy, char_alpha, blur_w) = if is_outgoing {
                        wave_char_outgoing(elapsed, i, count)
                    } else {
                        wave_char_incoming(elapsed, i, count)
                    };
                    let pass_w = match pass {
                        WaveBlurPass::All => 1.0,
                        WaveBlurPass::CrispOnly => 1.0 - blur_w,
                        WaveBlurPass::BlurOnly => blur_w,
                    };
                    let base_char_a = base_alpha * char_alpha * pass_w;
                    if base_char_a <= 0.006 {
                        continue;
                    }
                    let char_origin = D2D_POINT_2F {
                        x: start_x + cluster.x_offset,
                        y: text_cy - 8.5 + dy,
                    };
                    let draw_cluster = |dc: &ID2D1DeviceContext5, brush: &ID2D1SolidColorBrush| {
                        if let Some(ref cl) = cluster.layout {
                            unsafe {
                                ID2D1RenderTarget::DrawTextLayout(
                                    dc,
                                    char_origin,
                                    cl,
                                    brush,
                                    D2D1_DRAW_TEXT_OPTIONS_NO_SNAP,
                                );
                            }
                        } else {
                            let slice = &cache.wide[cluster.utf16_start..cluster.utf16_end];
                            let char_rect = D2D_RECT_F {
                                left: char_origin.x,
                                top: char_origin.y,
                                right: char_origin.x + cluster.width + 8.0,
                                bottom: char_origin.y + 17.0,
                            };
                            draw_text_utf16_no_snap(
                                dc,
                                slice,
                                &self.fmt_compact_lyric_leading,
                                char_rect,
                                brush,
                            );
                        }
                    };
                    if let Some(sx) = scan_dx {
                        let c_left = cluster.x_offset;
                        let c_right = cluster.x_offset + cluster.width;
                        if sx >= c_right - 0.1 {
                            unsafe {
                                self.solid_brush.SetColor(&rgba(tone, tone, tone, base_char_a));
                            }
                            draw_cluster(dc, &self.solid_brush);
                        } else if sx <= c_left + 0.1 {
                            unsafe {
                                self.solid_brush
                                    .SetColor(&rgba(tone, tone, tone, base_char_a * 0.42));
                            }
                            draw_cluster(dc, &self.solid_brush);
                        } else {
                            unsafe {
                                self.solid_brush
                                    .SetColor(&rgba(tone, tone, tone, base_char_a * 0.42));
                            }
                            draw_cluster(dc, &self.solid_brush);
                            let sung_clip = D2D_RECT_F {
                                left: start_x + c_left - 1.0,
                                top: text_cy - 10.0 + dy,
                                right: start_x + sx,
                                bottom: text_cy + 10.0 + dy,
                            };
                            unsafe {
                                dc.PushAxisAlignedClip(&sung_clip, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
                                self.solid_brush.SetColor(&rgba(tone, tone, tone, base_char_a));
                            }
                            draw_cluster(dc, &self.solid_brush);
                            unsafe {
                                dc.PopAxisAlignedClip();
                            }
                        }
                    } else {
                        unsafe {
                            self.solid_brush.SetColor(&rgba(tone, tone, tone, base_char_a));
                        }
                        draw_cluster(dc, &self.solid_brush);
                    }
                    drew_any = true;
                }
            }
            LyricContent::Countdown => {
                let window = crate::lyrics::COUNTDOWN_WINDOW_SECS as f32;
                let beat = (window / 3.0).max(0.1);
                let spacing = 10.5_f32;
                let base_r = 2.6_f32;
                for i in 0..3 {
                    let (dy, dot_wave_a, blur_w) = if is_outgoing {
                        wave_char_outgoing(elapsed, i, 3)
                    } else {
                        wave_char_incoming(elapsed, i, 3)
                    };
                    let pass_w = match pass {
                        WaveBlurPass::All => 1.0,
                        WaveBlurPass::CrispOnly => 1.0 - blur_w,
                        WaveBlurPass::BlurOnly => blur_w,
                    };
                    let dot_end = (i as f32) * beat;
                    let dot_start = dot_end + beat;
                    let (dot_alpha, scale) = if countdown_remaining >= dot_start {
                        (0.92, 1.0)
                    } else if countdown_remaining > dot_end {
                        let local_p = clamp01((dot_start - countdown_remaining) / beat);
                        let pulse = 1.0 + 0.16 * (1.0 - local_p).powi(2);
                        let fade = lerp(0.96, 0.24, smoothstep(0.60, 1.0, local_p));
                        (fade, pulse)
                    } else {
                        (0.22, 0.86)
                    };
                    let final_a = base_alpha * dot_wave_a * dot_alpha * pass_w;
                    if final_a <= 0.006 {
                        continue;
                    }
                    let x = center_x + ((i as f32) - 1.0) * spacing;
                    let r = base_r * scale;
                    unsafe {
                        self.solid_brush.SetColor(&rgba(tone, tone, tone, final_a));
                        dc.FillEllipse(
                            &D2D1_ELLIPSE {
                                point: D2D_POINT_2F { x, y: center_y + dy },
                                radiusX: r,
                                radiusY: r,
                            },
                            &self.solid_brush,
                        );
                    }
                    drew_any = true;
                }
            }
        }
        drew_any
    }

    fn composite_lyric_blurred(
        effect: Option<&ID2D1Effect>,
        dc: &ID2D1DeviceContext5,
        source: &ID2D1Bitmap1,
        sigma: f32,
        src_w_dip: f32,
        dest_x: f32,
        dest_y: f32,
    ) -> bool {
        unsafe {
            let Some(effect) = effect else { return false };
            effect.SetInput(0, source, true);
            let _ = set_effect_f32(
                effect,
                D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION.0 as u32,
                sigma,
            );
            let _ = set_effect_u32(
                effect,
                D2D1_GAUSSIANBLUR_PROP_OPTIMIZATION.0 as u32,
                D2D1_GAUSSIANBLUR_OPTIMIZATION_SPEED.0 as u32,
            );
            let _ = set_effect_u32(
                effect,
                D2D1_GAUSSIANBLUR_PROP_BORDER_MODE.0 as u32,
                D2D1_BORDER_MODE_HARD.0 as u32,
            );
            let Ok(output) = effect.GetOutput() else {
                return false;
            };
            // Restrict Gaussian blur shader dispatch strictly to the active lyric width
            // instead of blurring the entire power-of-two backing bitmap.
            let src_rect = D2D_RECT_F {
                left: 0.0,
                top: 0.0,
                right: src_w_dip,
                bottom: LYRIC_BLUR_LANE_H,
            };
            let target_pt = D2D_POINT_2F { x: dest_x, y: dest_y };
            dc.DrawImage(
                &output,
                Some(&target_pt),
                Some(&src_rect),
                D2D1_INTERPOLATION_MODE_LINEAR,
                D2D1_COMPOSITE_MODE_SOURCE_OVER,
            );
            true
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_media_header(
        &mut self,
        dc: &ID2D1DeviceContext5,
        cfg: &AppConfig,
        media: &MediaSnapshot,
        spectrum_levels: [f32; SPECTRUM_BANDS],
        header: &MediaHeader,
        pill: Rect,
        metadata: &str,
        cover_transition: f32,
        lyrics: LyricRenderState<'_>,
        kin_out: LyricLayerKinematics,
        kin_in: LyricLayerKinematics,
        blurred_lyric_out: Option<&(ID2D1Bitmap1, f32, f32)>,
        blurred_lyric_in: Option<&(ID2D1Bitmap1, f32, f32)>,
    ) {
        let is_dark = cfg.is_dark_effective();
        let t = header.progress;
        self.draw_album_art(
            dc,
            header.art,
            header.art_radius,
            header.cover_opacity(media.is_playing, cover_transition),
            is_dark,
        );

        if cfg.show_visualizer {
            self.draw_visualizer(
                dc,
                header.visualizer.x,
                header.visualizer.y,
                header.visualizer.w,
                lerp(COMPACT_VIZ_H, 14.0, t),
                media.is_playing,
                spectrum_levels,
                1.0,
                is_dark,
            );
        }

        let tone = if is_dark { 0.97 } else { 0.09 };
        let lyric_active =
            !lyrics.current.is_empty() || (lyrics.transitioning && !lyrics.outgoing.is_empty());
        let compact_lyric_alpha = if lyric_active {
            1.0 - smoothstep(0.04, 0.36, t)
        } else {
            0.0
        };

        // Compact-only real-time synced lyric / KTV countdown (NEVER shown in expanded state!)
        if compact_lyric_alpha > 0.01 {
            let lane_left = header.art.x + header.art.w + LYRIC_GAP_LEFT;
            let lane_right = if cfg.show_visualizer {
                header.visualizer.x - LYRIC_GAP_RIGHT_VIZ
            } else {
                pill.x + pill.w - LYRIC_GAP_RIGHT_PLAIN
            };
            if lane_right > lane_left + 1.0 {
                // Keep soft blur halo strictly between album art and visualizer
                let clip_left = header.art.x + header.art.w + 1.5;
                let clip_right = if cfg.show_visualizer {
                    header.visualizer.x - 1.5
                } else {
                    pill.x + pill.w - 2.0
                };
                let clip_rect = D2D_RECT_F {
                    left: clip_left,
                    top: pill.y + 1.0,
                    right: clip_right.max(clip_left + 1.0),
                    bottom: pill.y + pill.h - 1.0,
                };
                let lane = Rect {
                    x: lane_left,
                    y: pill.y,
                    w: lane_right - lane_left,
                    h: pill.h.clamp(COMPACT_PILL_H, DUAL_LYRIC_COMPACT_H),
                };
                self.draw_lyric_lane(
                    dc,
                    lyrics,
                    kin_out,
                    kin_in,
                    blurred_lyric_out,
                    blurred_lyric_in,
                    lane,
                    clip_rect,
                    tone,
                    compact_lyric_alpha,
                );
            }
        }

        // Song title:
        // Lock expanded title's DirectWrite layout box to the CONSTANT settled `expanded_title_lane`
        // so spring bounce/overshoot NEVER flip-flops "..." truncation ("一二三四" <-> "一二三...").
        let title_str = media.title.trim();
        if !title_str.is_empty() && header.title.w > 0.0 {
            let expanded_layout_w = header.expanded_title_lane / 1.2;
            let title_clip = D2D_RECT_F {
                left: header.title.x,
                top: pill.y + 1.0,
                right: header.title.x + header.title.w,
                bottom: pill.y + pill.h - 1.0,
            };
            if lyric_active {
                let exp_alpha = smoothstep(0.18, 0.56, t);
                if exp_alpha > 0.01 {
                    let scale = header.title_scale;
                    unsafe {
                        dc.PushAxisAlignedClip(&title_clip, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
                        self.solid_brush
                            .SetColor(&rgba(tone, tone, tone, 0.97 * exp_alpha));
                        let mut prev_tf = Matrix3x2::default();
                        dc.GetTransform(&mut prev_tf);
                        let transform = Matrix3x2 {
                            M11: scale,
                            M22: scale,
                            M31: header.title.x,
                            M32: header.title.y,
                            ..Matrix3x2::identity()
                        };
                        dc.SetTransform(&(transform * prev_tf));
                        draw_text(
                            dc,
                            title_str,
                            &self.fmt_compact_title,
                            D2D_RECT_F {
                                left: 0.0,
                                top: 0.0,
                                right: expanded_layout_w,
                                bottom: 17.0,
                            },
                            &self.solid_brush,
                        );
                        dc.SetTransform(&prev_tf);
                        dc.PopAxisAlignedClip();
                    }
                }
            } else {
                // Non-lyric mode: crossfade compact full title <-> fixed-width expanded title if title
                // overflows expanded lane, eliminating any mid-morph ellipsis flip-flop.
                let will_ellipsize_in_expanded = self.cached_title_text == title_str
                    && self.cached_title_width * 1.2 > header.expanded_title_lane - 1.0;
                let scale = header.title_scale;
                unsafe {
                    dc.PushAxisAlignedClip(&title_clip, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
                    let mut prev_tf = Matrix3x2::default();
                    dc.GetTransform(&mut prev_tf);
                    let transform = Matrix3x2 {
                        M11: scale,
                        M22: scale,
                        M31: header.title.x,
                        M32: header.title.y,
                        ..Matrix3x2::identity()
                    };
                    dc.SetTransform(&(transform * prev_tf));
                    if will_ellipsize_in_expanded && cfg.show_compact_title {
                        let compact_alpha = 1.0 - smoothstep(0.06, 0.36, t);
                        let exp_alpha = smoothstep(0.16, 0.48, t);
                        if compact_alpha > 0.01 {
                            self.solid_brush
                                .SetColor(&rgba(tone, tone, tone, 0.97 * compact_alpha));
                            draw_text(
                                dc,
                                title_str,
                                &self.fmt_compact_title,
                                D2D_RECT_F {
                                    left: 0.0,
                                    top: 0.0,
                                    right: (self.cached_title_width + 4.0).max(expanded_layout_w),
                                    bottom: 17.0,
                                },
                                &self.solid_brush,
                            );
                        }
                        if exp_alpha > 0.01 {
                            self.solid_brush
                                .SetColor(&rgba(tone, tone, tone, 0.97 * exp_alpha));
                            draw_text(
                                dc,
                                title_str,
                                &self.fmt_compact_title,
                                D2D_RECT_F {
                                    left: 0.0,
                                    top: 0.0,
                                    right: expanded_layout_w,
                                    bottom: 17.0,
                                },
                                &self.solid_brush,
                            );
                        }
                    } else {
                        let title_opacity = if cfg.show_compact_title {
                            1.0
                        } else {
                            smoothstep(0.18, 0.70, t)
                        };
                        if title_opacity > 0.01 {
                            self.solid_brush
                                .SetColor(&rgba(tone, tone, tone, 0.97 * title_opacity));
                            draw_text(
                                dc,
                                title_str,
                                &self.fmt_compact_title,
                                D2D_RECT_F {
                                    left: 0.0,
                                    top: 0.0,
                                    right: expanded_layout_w.max(header.title.w / scale),
                                    bottom: 17.0,
                                },
                                &self.solid_brush,
                            );
                        }
                    }
                    dc.SetTransform(&prev_tf);
                    dc.PopAxisAlignedClip();
                }
            }
        }

        let artist_alpha = smoothstep(0.48, 0.92, t);
        if artist_alpha > 0.01 && !metadata.is_empty() && header.title.w > 0.0 {
            let color = if is_dark {
                rgba(0.76, 0.78, 0.84, 0.90 * artist_alpha)
            } else {
                rgba(0.34, 0.36, 0.42, 0.94 * artist_alpha)
            };
            let artist_clip = D2D_RECT_F {
                left: header.title.x,
                top: header.title.y + header.title.h,
                right: header.title.x + header.title.w,
                bottom: header.title.y + header.title.h + 16.0,
            };
            unsafe {
                dc.PushAxisAlignedClip(&artist_clip, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
                self.solid_brush.SetColor(&color);
                draw_text(
                    dc,
                    metadata,
                    &self.fmt_exp_artist,
                    D2D_RECT_F {
                        left: header.title.x,
                        top: header.title.y + header.title.h,
                        right: header.title.x + header.expanded_title_lane,
                        bottom: header.title.y + header.title.h + 16.0,
                    },
                    &self.solid_brush,
                );
                dc.PopAxisAlignedClip();
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_side_media_header(
        &mut self,
        dc: &ID2D1DeviceContext5,
        cfg: &AppConfig,
        media: &MediaSnapshot,
        levels: [f32; SPECTRUM_BANDS],
        header: &SideMediaHeader,
        alpha: f32,
        cover_transition: f32,
        has_lyric: bool,
    ) {
        let dark = cfg.is_dark_effective();
        self.draw_album_art(
            dc,
            header.art,
            COMPACT_ART_RADIUS,
            lerp(
                if media.is_playing { 1.0 } else { 0.65 },
                1.0,
                header.progress,
            ) * (1.0 - 0.25 * cover_transition),
            dark,
        );
        if cfg.show_visualizer {
            self.draw_visualizer(
                dc,
                header.viz.x,
                header.viz.y,
                header.viz.w,
                header.viz.h,
                media.is_playing,
                levels,
                1.0,
                dark,
            );
        }
        if !has_lyric && alpha > 0.01 && header.lyric_clip.w >= 12.0 {
            let tone = if dark { 0.97 } else { 0.09 };
            unsafe {
                self.solid_brush
                    .SetColor(&rgba(tone, tone, tone, 0.97 * alpha));
            }
            draw_text_no_snap(
                dc,
                media.title.trim(),
                &self.fmt_compact_lyric,
                header.lyric_clip.d2d(),
                &self.solid_brush,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_lyric_lane(
        &self,
        dc: &ID2D1DeviceContext5,
        lyrics: LyricRenderState<'_>,
        kin_out: LyricLayerKinematics,
        kin_in: LyricLayerKinematics,
        blurred_lyric_out: Option<&(ID2D1Bitmap1, f32, f32)>,
        blurred_lyric_in: Option<&(ID2D1Bitmap1, f32, f32)>,
        lane: Rect,
        clip_rect: D2D_RECT_F,
        tone: f32,
        alpha: f32,
    ) {
        let lane_left = lane.x;
        let lane_center_x = lane.x + lane.w * 0.5;
        let incoming_x = lane_center_x + lyrics.horizontal_offset;
        let lane_center_y = lane.y + lane.h * 0.5;
        unsafe {
            dc.PushAxisAlignedClip(&clip_rect, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        }

        // Dual-line lyrics mode (36dp pill: 11.2pt Line 1 + 8.6pt Line 2, tight 11.8dp spacing,
        // optically centered on lane_center_y to match the 26dp album cover and visualizer)
        if lyrics.dual_active {
            let y_line1 = lane_center_y - 5.6;
            let y_line2 = lane_center_y + 6.2;
            if lyrics.transition_mode == LyricTransition::LineCarousel && lyrics.transitioning {
                let s = clamp01(lyrics.spring_value);
                let is_promote = lyrics.outgoing_secondary.is_some()
                    && matches!(lyrics.current, LyricContent::Text(cur) if lyrics.outgoing_secondary == Some(cur));
                if is_promote {
                    // Classic carousel: old Line 1 exits UP; old Line 2 glides UP into Line 1 with silky GPU font-scale morph; new Line 2 enters from below!
                    if let LyricContent::Text(out_txt) = lyrics.outgoing {
                        let out_a = 0.97 * alpha * (1.0 - smoothstep(0.0, 0.55, s));
                        self.draw_dual_text_scaled(
                            dc, out_txt, &self.fmt_dual_lyric_primary, tone, out_a,
                            lane_center_x, lerp(y_line1, lane.y - 2.0, s), 1.0, None,
                        );
                    }
                    if let LyricContent::Text(cur_txt) = lyrics.current {
                        let scale = lerp(8.6 / 11.2, 1.0, s);
                        let cur_a = lerp(0.66, 0.97, s) * alpha;
                        self.draw_dual_text_scaled(
                            dc, cur_txt, &self.fmt_dual_lyric_primary, tone, cur_a,
                            incoming_x, lerp(y_line2, y_line1, s), scale, lyrics.karaoke_scan,
                        );
                    }
                    if let Some(sec_txt) = lyrics.secondary {
                        let sec_a = 0.66 * alpha * smoothstep(0.15, 0.85, s);
                        self.draw_dual_text_scaled(
                            dc, sec_txt, &self.fmt_dual_lyric_secondary, tone, sec_a,
                            incoming_x, lerp(lane.y + 36.5, y_line2, s), 1.0, None,
                        );
                    }
                } else {
                    // Translation pair carousel: outgoing (L1, L2) glides UP, incoming (L1, L2) glides UP from below
                    let out_a = alpha * (1.0 - smoothstep(0.0, 0.60, s));
                    let in_a = alpha * smoothstep(0.12, 0.85, s);
                    let out_dy = -13.0 * s;
                    let in_dy = 13.0 * (1.0 - s);
                    if let LyricContent::Text(out_txt) = lyrics.outgoing {
                        self.draw_dual_text_scaled(
                            dc, out_txt, &self.fmt_dual_lyric_primary, tone, 0.97 * out_a,
                            lane_center_x, y_line1 + out_dy, 1.0, None,
                        );
                    }
                    if let Some(out_sec) = lyrics.outgoing_secondary {
                        self.draw_dual_text_scaled(
                            dc, out_sec, &self.fmt_dual_lyric_secondary, tone, 0.66 * out_a,
                            lane_center_x, y_line2 + out_dy, 1.0, None,
                        );
                    }
                    if let LyricContent::Text(cur_txt) = lyrics.current {
                        self.draw_dual_text_scaled(
                            dc, cur_txt, &self.fmt_dual_lyric_primary, tone, 0.97 * in_a,
                            incoming_x, y_line1 + in_dy, 1.0, lyrics.karaoke_scan,
                        );
                    }
                    if let Some(sec_txt) = lyrics.secondary {
                        self.draw_dual_text_scaled(
                            dc, sec_txt, &self.fmt_dual_lyric_secondary, tone, 0.66 * in_a,
                            incoming_x, y_line2 + in_dy, 1.0, None,
                        );
                    }
                }
            } else if lyrics.transitioning {
                // Non-carousel transition modes in dual-line layout
                if let LyricContent::Text(out_txt) = lyrics.outgoing {
                    self.draw_dual_text_scaled(
                        dc, out_txt, &self.fmt_dual_lyric_primary, tone, 0.97 * alpha * kin_out.alpha,
                        lane_center_x, y_line1 + kin_out.dy * 0.75, 1.0, None,
                    );
                }
                if let Some(out_sec) = lyrics.outgoing_secondary {
                    self.draw_dual_text_scaled(
                        dc, out_sec, &self.fmt_dual_lyric_secondary, tone, 0.66 * alpha * kin_out.alpha,
                        lane_center_x, y_line2 + kin_out.dy * 0.75, 1.0, None,
                    );
                }
                if let LyricContent::Text(cur_txt) = lyrics.current {
                    self.draw_dual_text_scaled(
                        dc, cur_txt, &self.fmt_dual_lyric_primary, tone, 0.97 * alpha * kin_in.alpha,
                        incoming_x, y_line1 + kin_in.dy * 0.75, 1.0, lyrics.karaoke_scan,
                    );
                }
                if let Some(sec_txt) = lyrics.secondary {
                    self.draw_dual_text_scaled(
                        dc, sec_txt, &self.fmt_dual_lyric_secondary, tone, 0.66 * alpha * kin_in.alpha,
                        incoming_x, y_line2 + kin_in.dy * 0.75, 1.0, None,
                    );
                }
            } else {
                if let LyricContent::Text(cur_txt) = lyrics.current {
                    self.draw_dual_text_scaled(
                        dc, cur_txt, &self.fmt_dual_lyric_primary, tone, 0.97 * alpha,
                        incoming_x, y_line1, 1.0, lyrics.karaoke_scan,
                    );
                }
                if let Some(sec_txt) = lyrics.secondary {
                    self.draw_dual_text_scaled(
                        dc, sec_txt, &self.fmt_dual_lyric_secondary, tone, 0.66 * alpha,
                        incoming_x, y_line2, 1.0, None,
                    );
                }
            }
            unsafe {
                dc.PopAxisAlignedClip();
            }
            return;
        }

        let blur_dest_y = lane_center_y - LYRIC_BLUR_LANE_H * 0.5;
        if lyrics.transitioning
            && matches!(
                lyrics.transition_mode,
                LyricTransition::SlideWave | LyricTransition::SlideWaveBlur
            )
        {
            if !lyrics.outgoing.is_empty() {
                let drew_blur = lyrics.transition_mode == LyricTransition::SlideWaveBlur
                    && blurred_lyric_out.is_some_and(|(bmp, s, src_w)| {
                        Self::composite_lyric_blurred(
                            self.lyric_blur_effect_out.as_ref(),
                            dc,
                            bmp,
                            *s,
                            *src_w,
                            lane_left - LYRIC_BLUR_PAD_X,
                            blur_dest_y,
                        )
                    });
                let pass = if drew_blur {
                    WaveBlurPass::CrispOnly
                } else {
                    WaveBlurPass::All
                };
                self.draw_lyric_wave_slot(
                    dc,
                    lyrics.outgoing,
                    &self.wave_out_cache,
                    true,
                    lyrics.elapsed_secs,
                    tone,
                    0.97 * alpha,
                    lane_center_x,
                    lane_center_y,
                    lyrics.countdown_remaining,
                    pass,
                    None,
                );
            }
            if !lyrics.current.is_empty() {
                let drew_blur = lyrics.transition_mode == LyricTransition::SlideWaveBlur
                    && blurred_lyric_in.is_some_and(|(bmp, s, src_w)| {
                        Self::composite_lyric_blurred(
                            self.lyric_blur_effect_in.as_ref(),
                            dc,
                            bmp,
                            *s,
                            *src_w,
                            lane_left - LYRIC_BLUR_PAD_X,
                            blur_dest_y,
                        )
                    });
                let pass = if drew_blur {
                    WaveBlurPass::CrispOnly
                } else {
                    WaveBlurPass::All
                };
                self.draw_lyric_wave_slot(
                    dc,
                    lyrics.current,
                    &self.wave_in_cache,
                    false,
                    lyrics.elapsed_secs,
                    tone,
                    0.97 * alpha,
                    incoming_x,
                    lane_center_y,
                    lyrics.countdown_remaining,
                    pass,
                    lyrics.karaoke_scan,
                );
            }
        } else if lyrics.transitioning {
            if !lyrics.outgoing.is_empty() && kin_out.alpha > 0.008 {
                let drew_blur = blurred_lyric_out.is_some_and(|(bmp, s, src_w)| {
                    Self::composite_lyric_blurred(
                        self.lyric_blur_effect_out.as_ref(),
                        dc,
                        bmp,
                        *s,
                        *src_w,
                        lane_left - LYRIC_BLUR_PAD_X,
                        blur_dest_y,
                    )
                });
                if !drew_blur {
                    self.draw_lyric_slot_direct(
                        dc,
                        lyrics.outgoing,
                        tone,
                        0.97 * alpha * kin_out.alpha,
                        lane_center_x,
                        lane_center_y + kin_out.dy,
                        lyrics.countdown_remaining,
                        None,
                    );
                }
            }
            if !lyrics.current.is_empty() && kin_in.alpha > 0.008 {
                let drew_blur = blurred_lyric_in.is_some_and(|(bmp, s, src_w)| {
                    Self::composite_lyric_blurred(
                        self.lyric_blur_effect_in.as_ref(),
                        dc,
                        bmp,
                        *s,
                        *src_w,
                        lane_left - LYRIC_BLUR_PAD_X,
                        blur_dest_y,
                    )
                });
                if !drew_blur {
                    self.draw_lyric_slot_direct(
                        dc,
                        lyrics.current,
                        tone,
                        0.97 * alpha * kin_in.alpha,
                        incoming_x,
                        lane_center_y + kin_in.dy,
                        lyrics.countdown_remaining,
                        lyrics.karaoke_scan,
                    );
                }
            }
        } else if !lyrics.current.is_empty() {
            self.draw_lyric_slot_direct(
                dc,
                lyrics.current,
                tone,
                0.97 * alpha,
                incoming_x,
                lane_center_y,
                lyrics.countdown_remaining,
                lyrics.karaoke_scan,
            );
        }

        unsafe {
            dc.PopAxisAlignedClip();
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_dual_text_scaled(
        &self,
        dc: &ID2D1DeviceContext5,
        text: &str,
        fmt: &IDWriteTextFormat,
        tone: f32,
        alpha: f32,
        center_x: f32,
        center_y: f32,
        scale: f32,
        karaoke_scan: Option<(usize, usize, f32)>,
    ) {
        if alpha <= 0.006 || text.is_empty() {
            return;
        }
        let text_cy = center_y + LYRIC_TEXT_OPTICAL_Y_OFFSET;
        let rect = D2D_RECT_F {
            left: center_x - 3000.0,
            top: text_cy - 9.0,
            right: center_x + 3000.0,
            bottom: text_cy + 9.0,
        };
        let use_scale = (scale - 1.0).abs() > 0.002;
        let mut prev_tf = Matrix3x2::default();
        if use_scale {
            let m = Matrix3x2 {
                M11: scale,
                M12: 0.0,
                M21: 0.0,
                M22: scale,
                M31: center_x * (1.0 - scale),
                M32: text_cy * (1.0 - scale),
            };
            unsafe {
                dc.GetTransform(&mut prev_tf);
                dc.SetTransform(&(m * prev_tf));
            }
        }
        if let Some((u16_s, u16_e, frac)) = karaoke_scan {
            if self.wave_in_cache.text == text && self.wave_in_cache.total_width > 0.5 {
                // Scale cluster width from 11.5pt to 11.2pt dual-line primary font ratio
                let font_ratio = 11.2 / 11.5;
                let total_w = self.wave_in_cache.total_width * font_ratio;
                let scan_dx = self.wave_in_cache.x_for_utf16_scan(u16_s, u16_e, frac) * font_ratio;
                let line_left = center_x - total_w * 0.5;
                unsafe {
                    self.solid_brush
                        .SetColor(&rgba(tone, tone, tone, alpha * 0.42));
                }
                draw_text_no_snap(dc, text, fmt, rect, &self.solid_brush);
                if scan_dx > 0.25 {
                    let sung_clip = D2D_RECT_F {
                        left: line_left - 2.0,
                        top: text_cy - 10.0,
                        right: line_left + scan_dx,
                        bottom: text_cy + 10.0,
                    };
                    unsafe {
                        dc.PushAxisAlignedClip(&sung_clip, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
                        self.solid_brush.SetColor(&rgba(tone, tone, tone, alpha));
                    }
                    draw_text_no_snap(dc, text, fmt, rect, &self.solid_brush);
                    unsafe {
                        dc.PopAxisAlignedClip();
                    }
                }
                if use_scale {
                    unsafe {
                        dc.SetTransform(&prev_tf);
                    }
                }
                return;
            }
        }
        unsafe {
            self.solid_brush.SetColor(&rgba(tone, tone, tone, alpha));
        }
        draw_text_no_snap(dc, text, fmt, rect, &self.solid_brush);
        if use_scale {
            unsafe {
                dc.SetTransform(&prev_tf);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_session_pager_bars(
        &self,
        dc: &ID2D1DeviceContext5,
        cfg: &AppConfig,
        pill: Rect,
        panel_opacity: f32,
        hover_target: HitTarget,
        pressed_target: HitTarget,
    ) {
        let is_dark = cfg.is_dark_effective();
        let draw_bar = |left_side: bool, active_rect: Rect, target: HitTarget| {
            if active_rect.w <= 0.0 {
                return;
            }
            let is_hov = hover_target == target;
            let is_press = pressed_target == target;
            let bw = if is_press { 2.8 } else if is_hov { 3.2 } else { 2.5 };
            let bh = if is_press { 11.0 } else if is_hov { 15.0 } else { 13.0 };
            let bx = if left_side {
                pill.x + 4.0
            } else {
                pill.x + pill.w - 4.0 - bw
            };
            let by = pill.y + (pill.h - bh) * 0.5;
            let alpha =
                (if is_press { 0.92 } else if is_hov { 0.82 } else { 0.36 }) * panel_opacity;
            let col = if is_dark {
                rgba(1.0, 1.0, 1.0, alpha)
            } else {
                rgba(0.08, 0.08, 0.12, alpha)
            };
            unsafe {
                self.solid_brush.SetColor(&col);
                dc.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F {
                            left: bx,
                            top: by,
                            right: bx + bw,
                            bottom: by + bh,
                        },
                        radiusX: bw * 0.5,
                        radiusY: bw * 0.5,
                    },
                    &self.solid_brush,
                );
            }
        };
        draw_bar(true, self.layout.btn_page_prev, HitTarget::PrevSession);
        draw_bar(false, self.layout.btn_page_next, HitTarget::NextSession);
    }

    fn draw_widget_card_settings_btn(
        &mut self,
        dc: &ID2D1DeviceContext5,
        cfg: &AppConfig,
        slide_dx: f32,
        alpha: f32,
        hover: HitTarget,
        pressed: HitTarget,
    ) {
        let is_dark = cfg.is_dark_effective();
        let mut sb = self.layout.btn_settings;
        sb.x += slide_dx;
        let bg_a = match (
            hover == HitTarget::BtnSettings,
            pressed == HitTarget::BtnSettings,
        ) {
            (_, true) => 0.24,
            (true, false) => 0.15,
            _ => 0.07,
        };
        let btn_bg = if is_dark {
            rgba(1.0, 1.0, 1.0, bg_a * alpha)
        } else {
            rgba(0.0, 0.0, 0.0, bg_a * alpha)
        };
        unsafe {
            self.solid_brush.SetColor(&btn_bg);
            dc.FillEllipse(
                &D2D1_ELLIPSE {
                    point: D2D_POINT_2F {
                        x: sb.x + sb.w * 0.5,
                        y: sb.y + sb.h * 0.5,
                    },
                    radiusX: sb.h * 0.5,
                    radiusY: sb.h * 0.5,
                },
                &self.solid_brush,
            );
        }
        let icon_hex = if is_dark { 0xF4F4F5 } else { 0x18181B };
        self.svg.draw(
            dc,
            IconKind::Settings,
            sb.x + sb.w * 0.5,
            sb.y + sb.h * 0.5,
            13.5,
            icon_hex,
            if hover == HitTarget::BtnSettings {
                0.96 * alpha
            } else {
                0.70 * alpha
            },
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_expanded_content(
        &mut self,
        dc: &ID2D1DeviceContext5,
        cfg: &AppConfig,
        media: &MediaSnapshot,
        pill: Rect,
        alpha: f32,
        hover: HitTarget,
        pressed: HitTarget,
        seek_preview: Option<f32>,
        xiaoyu: Option<&XiaoyuFrame>,
        idle_expanded_width: f32,
    ) {
        let is_dark = cfg.is_dark_effective();
        let side_mode = self.layout.side_shape.is_some();
        let slide_dx = pill.x - self.layout.pill.x;
        let fg_primary = if is_dark {
            rgba(0.97, 0.97, 0.98, 0.97 * alpha)
        } else {
            rgba(0.09, 0.09, 0.11, 0.97 * alpha)
        };
        let fg_secondary = if is_dark {
            rgba(0.76, 0.78, 0.84, 0.76 * alpha)
        } else {
            rgba(0.34, 0.36, 0.42, 0.82 * alpha)
        };
        let icon_hex = if is_dark { 0xF4F4F5 } else { 0x18181B };

        if !media.has_session {
            // --- Expanded Idle Quick Card (adaptive width for Xiaoyu so both lines never truncate) ---
            if let Some(xy) = xiaoyu {
                let headline = xy
                    .expanded_greeting
                    .or(xy.greeting)
                    .unwrap_or_else(|| xy.expression.expanded_title_zh());
                if side_mode {
                    unsafe {
                        self.solid_brush.SetColor(&fg_primary);
                    }
                    draw_text_no_snap(
                        dc,
                        headline,
                        &self.fmt_compact_title,
                        D2D_RECT_F {
                            left: pill.x + 43.0,
                            top: pill.y,
                            right: self.layout.btn_settings.x - 5.0,
                            bottom: pill.y + pill.h,
                        },
                        &self.solid_brush,
                    );
                } else {
                    let subline = current_xiaoyu_subline(cfg.use_24h_time);
                    // Lock text layout lane to target expanded width so spring bounce never triggers `...`
                    let locked_lane_w = (idle_expanded_width - 78.0 - 52.0).max(170.0);
                    let text_left = pill.x + 78.0;
                    let text_right = text_left + locked_lane_w;
                    let mid_y = pill.y + pill.h * 0.5;
                    unsafe {
                        self.solid_brush.SetColor(&fg_primary);
                        let r1 = D2D_RECT_F {
                            left: text_left,
                            top: mid_y - 21.0,
                            right: text_right,
                            bottom: mid_y + 1.0,
                        };
                        draw_text(dc, headline, &self.fmt_exp_title, r1, &self.solid_brush);

                        self.solid_brush.SetColor(&fg_secondary);
                        let r2 = D2D_RECT_F {
                            left: text_left,
                            top: mid_y + 3.0,
                            right: text_right,
                            bottom: mid_y + 21.0,
                        };
                        draw_text(dc, &subline, &self.fmt_idle_sub, r2, &self.solid_brush);
                    }
                }
            } else if !side_mode {
                let (time_str, date_str) =
                    current_local_time_strings(cfg.use_24h_time, cfg.idle_time_style);
                unsafe {
                    self.solid_brush.SetColor(&fg_primary);
                    let r1 = D2D_RECT_F {
                        left: pill.x + 18.0,
                        top: pill.y + 13.0,
                        right: pill.x + pill.w - 48.0,
                        bottom: pill.y + 34.0,
                    };
                    draw_text(dc, &time_str, &self.fmt_exp_title, r1, &self.solid_brush);

                    self.solid_brush.SetColor(&fg_secondary);
                    let r2 = D2D_RECT_F {
                        left: pill.x + 18.0,
                        top: pill.y + 35.0,
                        right: pill.x + pill.w - 48.0,
                        bottom: pill.y + 53.0,
                    };
                    draw_text(
                        dc,
                        &format!("{} · 等待媒体播放", date_str),
                        &self.fmt_idle_sub,
                        r2,
                        &self.solid_brush,
                    );
                }
            }
            let mut sb = self.layout.btn_settings;
            sb.x += slide_dx;
            unsafe {
                // Icon-only circular settings button on right
                let bg_a = match (
                    hover == HitTarget::BtnSettings,
                    pressed == HitTarget::BtnSettings,
                ) {
                    (_, true) => 0.22,
                    (true, false) => 0.14,
                    _ => 0.07,
                };
                let btn_bg = if is_dark {
                    rgba(1.0, 1.0, 1.0, bg_a * alpha)
                } else {
                    rgba(0.0, 0.0, 0.0, bg_a * alpha)
                };
                self.solid_brush.SetColor(&btn_bg);
                dc.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: D2D_POINT_2F {
                            x: sb.x + sb.w * 0.5,
                            y: sb.y + sb.h * 0.5,
                        },
                        radiusX: sb.h * 0.5,
                        radiusY: sb.h * 0.5,
                    },
                    &self.solid_brush,
                );
            }
            self.svg.draw(
                dc,
                IconKind::Settings,
                sb.x + sb.w * 0.5,
                sb.y + sb.h * 0.5,
                if side_mode { 11.0 } else { 14.5 },
                icon_hex,
                if hover == HitTarget::BtnSettings {
                    0.98 * alpha
                } else {
                    0.76 * alpha
                },
            );
            return;
        }

        let [ar, ag, ab] = self.accent_rgb;
        let dx = pill.x - self.layout.pill.x;
        let shift = |r: Rect| Rect { x: r.x + dx, ..r };

        let sb = shift(self.layout.btn_settings);
        unsafe {
            let gear_bg = match (
                hover == HitTarget::BtnSettings,
                pressed == HitTarget::BtnSettings,
            ) {
                (_, true) => 0.22,
                (true, false) => 0.14,
                _ => 0.06,
            };
            let bg_c = if is_dark {
                rgba(1.0, 1.0, 1.0, gear_bg * alpha)
            } else {
                rgba(0.0, 0.0, 0.0, gear_bg * alpha)
            };
            self.solid_brush.SetColor(&bg_c);
            dc.FillEllipse(
                &D2D1_ELLIPSE {
                    point: D2D_POINT_2F {
                        x: sb.x + sb.w * 0.5,
                        y: sb.y + sb.h * 0.5,
                    },
                    radiusX: sb.w.min(sb.h) * 0.5,
                    radiusY: sb.w.min(sb.h) * 0.5,
                },
                &self.solid_brush,
            );
        }
        self.svg.draw(
            dc,
            IconKind::Settings,
            sb.x + sb.w * 0.5,
            sb.y + sb.h * 0.5,
            13.5,
            icon_hex,
            if hover == HitTarget::BtnSettings {
                0.98 * alpha
            } else {
                0.68 * alpha
            },
        );

        // 4. Interactive Timeline Progress Bar + Timestamps
        let pb = shift(self.layout.progress_bar);
        let has_timeline = media.has_timeline();
        let can_seek = has_timeline && media.can_seek;
        let seek_preview = seek_preview.filter(|_| can_seek);
        let is_prog_hover = can_seek && (hover == HitTarget::ProgressBar || seek_preview.is_some());
        let bar_h = if is_prog_hover { 5.5 } else { 3.8 };
        let bar_y = pb.y + (pb.h - bar_h) * 0.5;
        let ratio = seek_preview.unwrap_or_else(|| media.progress_ratio());
        let fill_w = (pb.w * ratio).clamp(0.0, pb.w);

        unsafe {
            let track_c = if is_dark {
                rgba(1.0, 1.0, 1.0, 0.16 * alpha)
            } else {
                rgba(0.0, 0.0, 0.0, 0.12 * alpha)
            };
            self.solid_brush.SetColor(&track_c);
            dc.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: pb.x,
                        top: bar_y,
                        right: pb.x + pb.w,
                        bottom: bar_y + bar_h,
                    },
                    radiusX: bar_h * 0.5,
                    radiusY: bar_h * 0.5,
                },
                &self.solid_brush,
            );

            if fill_w > 1.0 {
                self.solid_brush.SetColor(&rgba(ar, ag, ab, 0.95 * alpha));
                dc.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F {
                            left: pb.x,
                            top: bar_y,
                            right: pb.x + fill_w,
                            bottom: bar_y + bar_h,
                        },
                        radiusX: bar_h * 0.5,
                        radiusY: bar_h * 0.5,
                    },
                    &self.solid_brush,
                );
            }

            if is_prog_hover {
                let kx = pb.x + fill_w;
                let ky = bar_y + bar_h * 0.5;
                self.solid_brush.SetColor(&fg_primary);
                dc.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: D2D_POINT_2F { x: kx, y: ky },
                        radiusX: 4.8,
                        radiusY: 4.8,
                    },
                    &self.solid_brush,
                );
            }

            let cur_secs = if let Some(sr) = seek_preview {
                (sr as f64) * media.duration_secs
            } else {
                media.live_position_secs()
            };
            let duration_label;
            let (right_s, right_format) = if has_timeline {
                duration_label = format_mmss(media.duration_secs);
                (duration_label.as_str(), &self.fmt_time_right)
            } else {
                ("未提供歌曲进度", &self.fmt_timeline_unavailable)
            };
            let time_color = if is_dark {
                rgba(0.86, 0.87, 0.90, 0.96 * alpha)
            } else {
                rgba(0.27, 0.29, 0.33, 0.99 * alpha)
            };
            self.solid_brush.SetColor(&time_color);
            let row_y = pill.y + pill.h * 0.5;
            let (left_label, right_label) = if side_mode {
                let left = D2D_RECT_F {
                    left: pb.x - SIDE_TIME_LANE,
                    top: row_y,
                    right: pb.x - 4.0,
                    bottom: row_y + SIDE_ROW_H,
                };
                let right = if has_timeline {
                    let right_x = pb.x + pb.w;
                    D2D_RECT_F {
                        left: right_x + 4.0,
                        right: right_x + SIDE_TIME_LANE - 4.0,
                        ..left
                    }
                } else {
                    D2D_RECT_F {
                        left: pb.x - SIDE_NO_TIMELINE_LANE,
                        right: pb.x - 5.0,
                        ..left
                    }
                };
                (left, right)
            } else {
                let left = D2D_RECT_F {
                    left: pb.x,
                    top: pb.y + 6.0,
                    right: pb.x + 56.0,
                    bottom: pb.y + 20.0,
                };
                let right = D2D_RECT_F {
                    left: left.right,
                    right: pb.x + pb.w,
                    ..left
                };
                (left, right)
            };
            if !side_mode || has_timeline {
                draw_text(
                    dc,
                    &format_mmss(cur_secs),
                    &self.fmt_time_left,
                    left_label,
                    &self.solid_brush,
                );
            }
            draw_text(dc, right_s, right_format, right_label, &self.solid_brush);
        }

        // 5. Transport Buttons: Previous | Play/Pause | Next
        self.draw_transport_button(
            dc,
            shift(self.layout.btn_prev),
            IconKind::SkipPrev,
            if side_mode { 15.5 } else { 22.0 },
            hover == HitTarget::BtnPrev,
            pressed == HitTarget::BtnPrev,
            alpha,
            is_dark,
        );
        self.draw_transport_button(
            dc,
            shift(self.layout.btn_play),
            if media.is_playing {
                IconKind::Pause
            } else {
                IconKind::Play
            },
            if side_mode { 20.0 } else { 28.0 },
            hover == HitTarget::BtnPlayPause,
            pressed == HitTarget::BtnPlayPause,
            alpha,
            is_dark,
        );
        self.draw_transport_button(
            dc,
            shift(self.layout.btn_next),
            IconKind::SkipNext,
            if side_mode { 15.5 } else { 22.0 },
            hover == HitTarget::BtnNext,
            pressed == HitTarget::BtnNext,
            alpha,
            is_dark,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_transport_button(
        &mut self,
        dc: &ID2D1DeviceContext5,
        rect: Rect,
        icon: IconKind,
        icon_size: f32,
        hovered: bool,
        pressed: bool,
        alpha: f32,
        is_dark: bool,
    ) {
        let cx = rect.x + rect.w * 0.5;
        let cy = rect.y + rect.h * 0.5;
        let scale = if pressed {
            0.91
        } else if hovered {
            1.05
        } else {
            1.0
        };
        self.svg.draw(
            dc,
            icon,
            cx,
            cy,
            icon_size * scale,
            if is_dark { 0xF4F4F5 } else { 0x18181B },
            0.98 * alpha,
        );
    }

    fn draw_album_art(
        &mut self,
        dc: &ID2D1DeviceContext5,
        rect: Rect,
        radius: f32,
        alpha: f32,
        is_dark: bool,
    ) {
        unsafe {
            let rr = D2D1_ROUNDED_RECT {
                rect: rect.d2d(),
                radiusX: radius,
                radiusY: radius,
            };
            if let Some(ref bmp) = self.album_art {
                let art_key = (
                    (rect.x * 8.0).round() as i32,
                    (rect.y * 8.0).round() as i32,
                    (rect.w * 8.0).round() as i32,
                    (rect.h * 8.0).round() as i32,
                    (radius * 8.0).round() as i32,
                );
                if art_key != self.cached_art_clip_key || self.cached_art_clip_geo.is_none() {
                    self.cached_art_clip_geo = build_rounded_rect_geometry(dc, rect, radius).ok();
                    self.cached_art_clip_key = art_key;
                }
                if let Some(ref geo) = self.cached_art_clip_geo {
                    let mut params = rounded_clip(rect, geo, alpha);
                    let size = bmp.GetSize();
                    let source = square_crop(size.width, size.height);
                    dc.PushLayer(&params, None);
                    dc.DrawBitmap(
                        bmp,
                        Some(&rect.d2d()),
                        1.0,
                        D2D1_INTERPOLATION_MODE_LINEAR,
                        Some(&source),
                        None,
                    );
                    dc.PopLayer();
                    std::mem::ManuallyDrop::drop(&mut params.geometricMask);
                    return;
                }
            }
            let tone = if is_dark { 1.0 } else { 0.0 };
            self.solid_brush.SetColor(&rgba(tone, tone, tone, 0.07));
            dc.FillRoundedRectangle(&rr, &self.solid_brush);
            self.solid_brush.SetColor(&rgba(tone, tone, tone, 0.12));
            dc.DrawRoundedRectangle(&rr, &self.solid_brush, 0.7, None);
        }
    }

    /// Draws 5 real-time WASAPI FFT sampled frequency bars (left = lowest bass, right = highest treble).
    #[allow(clippy::too_many_arguments)]
    fn draw_visualizer(
        &self,
        dc: &ID2D1DeviceContext5,
        x: f32,
        cy: f32,
        width: f32,
        max_h: f32,
        is_playing: bool,
        levels: [f32; SPECTRUM_BANDS],
        alpha: f32,
        is_dark: bool,
    ) {
        let [ar, ag, ab] = self.accent_rgb;
        let bar_count = SPECTRUM_BANDS;
        let bar_w = 2.2;
        let gap = (width - bar_w * (bar_count as f32)) / ((bar_count - 1) as f32);

        unsafe {
            for (i, &lvl) in levels.iter().enumerate() {
                let h = if is_playing {
                    (2.4 + lvl.clamp(0.0, 1.0) * (max_h - 2.4)).clamp(2.4, max_h)
                } else {
                    2.4
                };
                let bx = x + (i as f32) * (bar_w + gap);
                let mix = (i as f32) / ((bar_count - 1) as f32);
                let (r, g, b) = if is_dark {
                    (
                        lerp(ar, (ar + 0.25).min(1.0), mix),
                        lerp(ag, (ag + 0.10).min(1.0), mix),
                        lerp(ab, 1.0, mix * 0.5),
                    )
                } else {
                    (ar * 0.78, ag * 0.78, ab * 0.78)
                };
                self.solid_brush.SetColor(&rgba(
                    r,
                    g,
                    b,
                    if is_playing {
                        0.96 * alpha
                    } else {
                        0.45 * alpha
                    },
                ));
                dc.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F {
                            left: bx,
                            top: cy - h * 0.5,
                            right: bx + bar_w,
                            bottom: cy + h * 0.5,
                        },
                        radiusX: bar_w * 0.5,
                        radiusY: bar_w * 0.5,
                    },
                    &self.solid_brush,
                );
            }
        }
    }
}

fn format_mmss(secs: f64) -> String {
    let total = secs.max(0.0).round() as u64;
    let m = total / 60;
    let s = total % 60;
    format!("{:02}:{:02}", m, s)
}

#[allow(clippy::too_many_arguments)]
fn format_local_time_strings(
    year: u16,
    month: u16,
    day: u16,
    day_of_week: u16,
    hour: u16,
    minute: u16,
    second: u16,
    use_24h: bool,
    style: crate::config::IdleTimeStyle,
) -> (String, String) {
    let week = match day_of_week {
        0 => "周日",
        1 => "周一",
        2 => "周二",
        3 => "周三",
        4 => "周四",
        5 => "周五",
        _ => "周六",
    };
    let show_secs = style.shows_seconds();
    let time_part = if use_24h {
        if show_secs {
            format!("{:02}:{:02}:{:02}", hour, minute, second)
        } else {
            format!("{:02}:{:02}", hour, minute)
        }
    } else {
        let h12 = match hour % 12 {
            0 => 12,
            h => h,
        };
        let meridiem = if hour < 12 { "AM" } else { "PM" };
        if show_secs {
            format!("{:02}:{:02}:{:02} {}", h12, minute, second, meridiem)
        } else {
            format!("{:02}:{:02} {}", h12, minute, meridiem)
        }
    };
    let compact = match style {
        crate::config::IdleTimeStyle::MonthDayCn
        | crate::config::IdleTimeStyle::MonthDayCnSeconds => {
            format!("{}月{}日 {}", month, day, time_part)
        }
        crate::config::IdleTimeStyle::YearMonthDaySlash => {
            format!("{:04}/{:02}/{:02} {}", year, month, day, time_part)
        }
        crate::config::IdleTimeStyle::MonthDaySlash => {
            format!("{:02}/{:02} {}", month, day, time_part)
        }
        crate::config::IdleTimeStyle::YearMonthDayDash => {
            format!("{:04}-{:02}-{:02} {}", year, month, day, time_part)
        }
        crate::config::IdleTimeStyle::MonthDayWeek => {
            format!("{}月{}日 {} {}", month, day, week, time_part)
        }
        crate::config::IdleTimeStyle::TimeOnly
        | crate::config::IdleTimeStyle::TimeSecondsOnly => time_part,
    };
    let date = format!("{}月{}日 {}", month, day, week);
    (compact, date)
}

fn current_local_time_strings(
    use_24h: bool,
    style: crate::config::IdleTimeStyle,
) -> (String, String) {
    let st = unsafe { GetLocalTime() };
    format_local_time_strings(
        st.wYear,
        st.wMonth,
        st.wDay,
        st.wDayOfWeek,
        st.wHour,
        st.wMinute,
        st.wSecond,
        use_24h,
        style,
    )
}

/// Clean non-duplicated local date + weekday + clock subline for Xiaoyu's expanded idle card.
pub(super) fn current_xiaoyu_subline(use_24h: bool) -> String {
    let st = unsafe { GetLocalTime() };
    let week = match st.wDayOfWeek {
        0 => "周日",
        1 => "周一",
        2 => "周二",
        3 => "周三",
        4 => "周四",
        5 => "周五",
        _ => "周六",
    };
    if use_24h {
        format!(
            "{}月{}日 {} · {:02}:{:02}",
            st.wMonth, st.wDay, week, st.wHour, st.wMinute
        )
    } else {
        let h12 = match st.wHour % 12 {
            0 => 12,
            h => h,
        };
        let meridiem = if st.wHour < 12 { "AM" } else { "PM" };
        format!(
            "{}月{}日 {} · {:02}:{:02} {}",
            st.wMonth, st.wDay, week, h12, st.wMinute, meridiem
        )
    }
}

fn draw_text_utf16_no_snap(
    dc: &ID2D1DeviceContext5,
    wide: &[u16],
    fmt: &IDWriteTextFormat,
    rect: D2D_RECT_F,
    brush: &ID2D1SolidColorBrush,
) {
    unsafe {
        let rt: &ID2D1RenderTarget = dc;
        rt.DrawText(
            wide,
            fmt,
            &rect,
            brush,
            D2D1_DRAW_TEXT_OPTIONS_CLIP | D2D1_DRAW_TEXT_OPTIONS_NO_SNAP,
            DWRITE_MEASURING_MODE_NATURAL,
        );
    }
}

fn draw_text_no_snap(
    dc: &ID2D1DeviceContext5,
    text: &str,
    fmt: &IDWriteTextFormat,
    rect: D2D_RECT_F,
    brush: &ID2D1SolidColorBrush,
) {
    crate::gfx::with_utf16(text, |wide| draw_text_utf16_no_snap(dc, wide, fmt, rect, brush));
}

fn draw_text(
    dc: &ID2D1DeviceContext5,
    text: &str,
    fmt: &IDWriteTextFormat,
    rect: D2D_RECT_F,
    brush: &ID2D1SolidColorBrush,
) {
    crate::gfx::with_utf16(text, |wide| {
        unsafe {
            let rt: &ID2D1RenderTarget = dc;
            rt.DrawText(
                wide,
                fmt,
                &rect,
                brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
    });
}

fn build_rounded_rect_geometry(
    dc: &ID2D1DeviceContext5,
    rect: Rect,
    r: f32,
) -> windows::core::Result<windows::Win32::Graphics::Direct2D::ID2D1RoundedRectangleGeometry> {
    unsafe {
        let factory = dc.GetFactory()?;
        let rr = D2D1_ROUNDED_RECT {
            rect: rect.d2d(),
            radiusX: r,
            radiusY: r,
        };
        factory.CreateRoundedRectangleGeometry(&rr)
    }
}

fn rounded_clip(
    rect: Rect,
    geometry: &windows::Win32::Graphics::Direct2D::ID2D1RoundedRectangleGeometry,
    opacity: f32,
) -> D2D1_LAYER_PARAMETERS1 {
    geometry_clip(rect.d2d(), geometry.clone().into(), opacity)
}

fn geometry_clip(
    bounds: D2D_RECT_F,
    geometry: ID2D1Geometry,
    opacity: f32,
) -> D2D1_LAYER_PARAMETERS1 {
    D2D1_LAYER_PARAMETERS1 {
        contentBounds: bounds,
        geometricMask: std::mem::ManuallyDrop::new(Some(geometry)),
        maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
        maskTransform: identity_matrix(),
        opacity,
        opacityBrush: std::mem::ManuallyDrop::new(None),
        layerOptions: D2D1_LAYER_OPTIONS1_NONE,
    }
}

fn make_radial_brush(
    dc: &ID2D1DeviceContext5,
    cx: f32,
    cy: f32,
    rx: f32,
    ry: f32,
    stops: &[D2D1_GRADIENT_STOP],
) -> windows::core::Result<ID2D1RadialGradientBrush> {
    unsafe {
        let rt: &ID2D1RenderTarget = dc;
        let coll =
            rt.CreateGradientStopCollection(stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)?;
        let props = D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES {
            center: D2D_POINT_2F { x: cx, y: cy },
            gradientOriginOffset: D2D_POINT_2F { x: 0.0, y: 0.0 },
            radiusX: rx.max(1.0),
            radiusY: ry.max(1.0),
        };
        dc.CreateRadialGradientBrush(&props, None, &coll)
    }
}

fn identity_matrix() -> Matrix3x2 {
    Matrix3x2::identity()
}

unsafe fn set_effect_f32(effect: &ID2D1Effect, prop: u32, val: f32) -> windows::core::Result<()> {
    effect.SetValue(
        prop,
        windows::Win32::Graphics::Direct2D::D2D1_PROPERTY_TYPE_FLOAT,
        &val.to_le_bytes(),
    )
}

unsafe fn set_effect_u32(effect: &ID2D1Effect, prop: u32, val: u32) -> windows::core::Result<()> {
    effect.SetValue(
        prop,
        windows::Win32::Graphics::Direct2D::D2D1_PROPERTY_TYPE_UINT32,
        &val.to_le_bytes(),
    )
}

#[cfg(test)]
mod idle_time_tests {
    use super::*;
    use crate::config::IdleTimeStyle;

    #[test]
    fn format_local_time_strings_supports_all_idle_time_styles() {
        let cases = [
            (IdleTimeStyle::MonthDayCn, true, "12月7日 14:05"),
            (IdleTimeStyle::MonthDayCn, false, "12月7日 02:05 PM"),
            (IdleTimeStyle::MonthDayCnSeconds, true, "12月7日 14:05:09"),
            (IdleTimeStyle::MonthDayCnSeconds, false, "12月7日 02:05:09 PM"),
            (IdleTimeStyle::YearMonthDaySlash, true, "2026/12/07 14:05"),
            (IdleTimeStyle::YearMonthDaySlash, false, "2026/12/07 02:05 PM"),
            (IdleTimeStyle::MonthDaySlash, true, "12/07 14:05"),
            (IdleTimeStyle::MonthDaySlash, false, "12/07 02:05 PM"),
            (IdleTimeStyle::YearMonthDayDash, true, "2026-12-07 14:05"),
            (IdleTimeStyle::YearMonthDayDash, false, "2026-12-07 02:05 PM"),
            (IdleTimeStyle::MonthDayWeek, true, "12月7日 周一 14:05"),
            (IdleTimeStyle::MonthDayWeek, false, "12月7日 周一 02:05 PM"),
            (IdleTimeStyle::TimeOnly, true, "14:05"),
            (IdleTimeStyle::TimeOnly, false, "02:05 PM"),
            (IdleTimeStyle::TimeSecondsOnly, true, "14:05:09"),
            (IdleTimeStyle::TimeSecondsOnly, false, "02:05:09 PM"),
        ];
        for (style, use_24h, expected) in cases {
            let (compact, date) =
                format_local_time_strings(2026, 12, 7, 1, 14, 5, 9, use_24h, style);
            assert_eq!(compact, expected);
            assert_eq!(date, "12月7日 周一");
        }
    }
}

pub(super) fn effective_material(requested: GlassMaterial, acrylic_available: bool) -> GlassMaterial {
    if requested == GlassMaterial::Acrylic && !acrylic_available { GlassMaterial::Solid } else { requested }
}
#[cfg(test)]
mod material_fallback_tests {
    use super::*;
    #[test]
    fn acrylic_failure_falls_back_without_changing_other_materials() {
        assert_eq!(effective_material(GlassMaterial::Acrylic, false), GlassMaterial::Solid);
        assert_eq!(effective_material(GlassMaterial::Acrylic, true), GlassMaterial::Acrylic);
        assert_eq!(effective_material(GlassMaterial::Solid, false), GlassMaterial::Solid);
        assert_eq!(effective_material(GlassMaterial::LiquidGlass, false), GlassMaterial::LiquidGlass);
        let cfg = AppConfig::default();
        assert_eq!(cfg.material, GlassMaterial::Acrylic);
        assert_eq!(cfg.acrylic_border_opacity_percent, 30);
        assert!(!cfg.dual_line_lyrics);
    }

    #[test]
    fn comet_bezier_is_single_hump_and_perimeter_starts_top_center_clockwise() {
        let (p0, v0) = cubic_bezier_single_hump(0.0);
        let (p_mid, v_mid) = cubic_bezier_single_hump(0.5);
        let (p1, v1) = cubic_bezier_single_hump(1.0);
        assert!(p0.abs() < 1e-4);
        assert!((p_mid - 0.5).abs() < 1e-3);
        assert!((p1 - 1.0).abs() < 1e-4);
        // Single-hump speed: low at start/end, peak at midpoint
        assert!(v_mid > v0 + 0.5);
        assert!(v_mid > v1 + 0.5);
        let (_, v_q1) = cubic_bezier_single_hump(0.25);
        let (_, v_q3) = cubic_bezier_single_hump(0.75);
        assert!(v_mid > v_q1 && v_mid > v_q3);

        // Perimeter starts at top-center and travels clockwise (right -> bottom -> left -> top)
        let r = Rect { x: 10.0, y: 20.0, w: 200.0, h: 40.0 };
        let start = sample_rounded_rect_cw(r, 18.0, 0.0);
        assert!((start.x - 110.0).abs() < 0.1 && (start.y - 20.0).abs() < 0.1);
        let step1 = sample_rounded_rect_cw(r, 18.0, 0.05);
        assert!(step1.x > start.x); // moving right along top edge (clockwise)
        let half = sample_rounded_rect_cw(r, 18.0, 0.5);
        assert!((half.x - 110.0).abs() < 0.5 && (half.y - 60.0).abs() < 0.5); // bottom-center
        let end = sample_rounded_rect_cw(r, 18.0, 1.0);
        assert!((end.x - start.x).abs() < 0.1 && (end.y - start.y).abs() < 0.1);
    }
}

/// Evaluates a single-hump speed cubic-bezier `cubic-bezier(0.65, 0.0, 0.35, 1.0)`:
/// returns `(position_0_to_1, normalized_speed_0_to_1)` where speed eases in from 0,
/// reaches a single peak at `t = 0.5`, and eases out smoothly back to 0.
fn cubic_bezier_single_hump(t: f32) -> (f32, f32) {
    let t = t.clamp(0.0, 1.0);
    if t <= 0.0 {
        return (0.0, 0.0);
    }
    if t >= 1.0 {
        return (1.0, 0.0);
    }
    const X1: f32 = 0.65;
    const X2: f32 = 0.35;
    // Newton-Raphson inversion for x(u) = t
    let mut u = t;
    for _ in 0..6 {
        let inv = 1.0 - u;
        let x = 3.0 * inv * inv * u * X1 + 3.0 * inv * u * u * X2 + u * u * u;
        let dx = 3.0 * inv * inv * X1
            + 6.0 * inv * u * (X2 - X1)
            + 3.0 * u * u * (1.0 - X2);
        if dx.abs() < 1e-5 {
            break;
        }
        u = (u - (x - t) / dx).clamp(0.0, 1.0);
    }
    let inv = 1.0 - u;
    // y1 = 0.0, y2 = 1.0 -> y(u) = 3*(1-u)*u^2 + u^3
    let y = 3.0 * inv * u * u + u * u * u;
    let dx = (3.0 * inv * inv * X1
        + 6.0 * inv * u * (X2 - X1)
        + 3.0 * u * u * (1.0 - X2))
        .max(1e-4);
    let dy = 6.0 * inv * u;
    let speed_norm = (dy / dx / 2.4).clamp(0.0, 1.0);
    (y.clamp(0.0, 1.0), speed_norm)
}

struct PreparedToastComet {
    snake_geo: windows::Win32::Graphics::Direct2D::ID2D1PathGeometry,
    core_brush: ID2D1RadialGradientBrush,
    wake_cmd: Option<windows::Win32::Graphics::Direct2D::ID2D1CommandList>,
    head: D2D_POINT_2F,
    env: f32,
}

fn rounded_rect_perimeter(rect: Rect, radius: f32) -> f32 {
    let r = radius.min(rect.w * 0.5).min(rect.h * 0.5).max(0.0);
    let w_str = (rect.w - 2.0 * r).max(0.0);
    let h_str = (rect.h - 2.0 * r).max(0.0);
    (2.0 * w_str + 2.0 * h_str + 2.0 * std::f32::consts::PI * r).max(1e-3)
}

/// Samples a point and its outward unit normal at normalized clockwise arc-length `frac`
/// along a rounded rectangle, starting strictly at **top-center** (`frac = 0.0`).
fn sample_rounded_rect_cw_with_normal(
    rect: Rect,
    radius: f32,
    frac: f32,
) -> (D2D_POINT_2F, D2D_POINT_2F) {
    let r = radius.min(rect.w * 0.5).min(rect.h * 0.5).max(0.0);
    let w_str = (rect.w - 2.0 * r).max(0.0);
    let h_str = (rect.h - 2.0 * r).max(0.0);
    let top_half = w_str * 0.5;
    let arc_len = std::f32::consts::FRAC_PI_2 * r;
    let perim = (2.0 * w_str + 2.0 * h_str + 4.0 * arc_len).max(1e-3);

    let mut d = frac.rem_euclid(1.0) * perim;
    let left = rect.x;
    let right = rect.x + rect.w;
    let top = rect.y;
    let bottom = rect.y + rect.h;
    let cx = rect.x + rect.w * 0.5;

    if d <= top_half {
        return (D2D_POINT_2F { x: cx + d, y: top }, D2D_POINT_2F { x: 0.0, y: -1.0 });
    }
    d -= top_half;

    if d <= arc_len && r > 0.0 {
        let ang = -std::f32::consts::FRAC_PI_2 + (d / r);
        let (c, s) = (ang.cos(), ang.sin());
        return (
            D2D_POINT_2F { x: (right - r) + r * c, y: (top + r) + r * s },
            D2D_POINT_2F { x: c, y: s },
        );
    }
    d -= arc_len;

    if d <= h_str {
        return (D2D_POINT_2F { x: right, y: top + r + d }, D2D_POINT_2F { x: 1.0, y: 0.0 });
    }
    d -= h_str;

    if d <= arc_len && r > 0.0 {
        let ang = d / r;
        let (c, s) = (ang.cos(), ang.sin());
        return (
            D2D_POINT_2F { x: (right - r) + r * c, y: (bottom - r) + r * s },
            D2D_POINT_2F { x: c, y: s },
        );
    }
    d -= arc_len;

    if d <= w_str {
        return (D2D_POINT_2F { x: right - r - d, y: bottom }, D2D_POINT_2F { x: 0.0, y: 1.0 });
    }
    d -= w_str;

    if d <= arc_len && r > 0.0 {
        let ang = std::f32::consts::FRAC_PI_2 + (d / r);
        let (c, s) = (ang.cos(), ang.sin());
        return (
            D2D_POINT_2F { x: (left + r) + r * c, y: (bottom - r) + r * s },
            D2D_POINT_2F { x: c, y: s },
        );
    }
    d -= arc_len;

    if d <= h_str {
        return (D2D_POINT_2F { x: left, y: bottom - r - d }, D2D_POINT_2F { x: -1.0, y: 0.0 });
    }
    d -= h_str;

    if d <= arc_len && r > 0.0 {
        let ang = std::f32::consts::PI + (d / r);
        let (c, s) = (ang.cos(), ang.sin());
        return (
            D2D_POINT_2F { x: (left + r) + r * c, y: (top + r) + r * s },
            D2D_POINT_2F { x: c, y: s },
        );
    }
    d -= arc_len;

    (
        D2D_POINT_2F { x: (left + r + d).min(cx), y: top },
        D2D_POINT_2F { x: 0.0, y: -1.0 },
    )
}

#[cfg(test)]
fn sample_rounded_rect_cw(rect: Rect, radius: f32, frac: f32) -> D2D_POINT_2F {
    sample_rounded_rect_cw_with_normal(rect, radius, frac).0
}

/// Builds a single continuous closed `ID2D1PathGeometry` ribbon with true semicircular
/// caps at both tail (`pts[0]`) and head (`pts[last]`). Zero dots, zero segment overlap!
fn build_comet_ribbon_geometry(
    factory: &windows::Win32::Graphics::Direct2D::ID2D1Factory,
    pts: &[D2D_POINT_2F],
    normals: &[D2D_POINT_2F],
    half_width: impl Fn(f32) -> f32,
) -> Option<windows::Win32::Graphics::Direct2D::ID2D1PathGeometry> {
    let n = pts.len();
    if n < 2 || normals.len() != n {
        return None;
    }
    unsafe {
        let geo = factory.CreatePathGeometry().ok()?;
        let sink = geo.Open().ok()?;
        let last = n - 1;
        let hw0 = half_width(0.0);
        let first_outer = D2D_POINT_2F {
            x: pts[0].x + normals[0].x * hw0,
            y: pts[0].y + normals[0].y * hw0,
        };
        sink.BeginFigure(first_outer, D2D1_FIGURE_BEGIN_FILLED);

        // 1. Outer edge from tail (0) -> head (last)
        for i in 1..n {
            let k = i as f32 / last as f32;
            let hw = half_width(k);
            sink.AddLine(D2D_POINT_2F {
                x: pts[i].x + normals[i].x * hw,
                y: pts[i].y + normals[i].y * hw,
            });
        }

        // 2. True semicircular cap around head (outer normal -> forward tangent -> inner normal)
        let h_hw = half_width(1.0);
        let hn = normals[last];
        // For clockwise traversal, forward tangent = (-ny, nx)
        let ht = D2D_POINT_2F { x: -hn.y, y: hn.x };
        const CAP_STEPS: usize = 8;
        for s in 1..CAP_STEPS {
            let theta = std::f32::consts::PI * (s as f32 / CAP_STEPS as f32);
            let c = theta.cos();
            let sn = theta.sin();
            sink.AddLine(D2D_POINT_2F {
                x: pts[last].x + (hn.x * c + ht.x * sn) * h_hw,
                y: pts[last].y + (hn.y * c + ht.y * sn) * h_hw,
            });
        }

        // 3. Inner edge from head (last) -> tail (0)
        for i in (0..n).rev() {
            let k = i as f32 / last as f32;
            let hw = half_width(k);
            sink.AddLine(D2D_POINT_2F {
                x: pts[i].x - normals[i].x * hw,
                y: pts[i].y - normals[i].y * hw,
            });
        }

        // 4. True semicircular cap around tail (inner normal -> backward tangent -> outer normal)
        let tn = normals[0];
        let bt = D2D_POINT_2F { x: tn.y, y: -tn.x }; // backward tangent
        for s in 1..CAP_STEPS {
            let theta = std::f32::consts::PI * (s as f32 / CAP_STEPS as f32);
            let c = theta.cos();
            let sn = theta.sin();
            sink.AddLine(D2D_POINT_2F {
                x: pts[0].x + (-tn.x * c + bt.x * sn) * hw0,
                y: pts[0].y + (-tn.y * c + bt.y * sn) * hw0,
            });
        }

        sink.EndFigure(D2D1_FIGURE_END_CLOSED);
        sink.Close().ok()?;
        Some(geo)
    }
}
