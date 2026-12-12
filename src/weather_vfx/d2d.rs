//! 全 8 種天氣的 Direct2D 雙層向量動態引擎（零堆配置、批次 SetColor）：
//! 1. `draw_weather_background_vfx`：文字背後的微塵、繁星流星、斜雨、樹狀閃電、飄雪。
//! 2. `draw_weather_foreground_vfx`：文字與分隔線之後的 UI 邊緣撞擊水花、積雪枕與光影掃線。

use std::f32::consts::PI;

use windows::Win32::Graphics::Direct2D::Common::{D2D1_COLOR_F, D2D_POINT_2F};
use windows::Win32::Graphics::Direct2D::{
    ID2D1DeviceContext5, ID2D1SolidColorBrush, ID2D1StrokeStyle, D2D1_ELLIPSE,
};

use crate::island::renderer::Rect;
use crate::weather::{WeatherExpandedStyle, WeatherIcon};

use super::{hash12_cpu, storm_flash_pulse};

#[inline]
unsafe fn set_rgba(brush: &ID2D1SolidColorBrush, rgb: [f32; 3], a: f32) {
    brush.SetColor(&D2D1_COLOR_F {
        r: rgb[0],
        g: rgb[1],
        b: rgb[2],
        a,
    });
}

#[inline]
unsafe fn fill_oval(
    dc: &ID2D1DeviceContext5,
    brush: &ID2D1SolidColorBrush,
    x: f32,
    y: f32,
    rx: f32,
    ry: f32,
) {
    dc.FillEllipse(
        &D2D1_ELLIPSE {
            point: D2D_POINT_2F { x, y },
            radiusX: rx,
            radiusY: ry,
        },
        brush,
    );
}

#[inline]
unsafe fn draw_seg(
    dc: &ID2D1DeviceContext5,
    brush: &ID2D1SolidColorBrush,
    stroke: Option<&ID2D1StrokeStyle>,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    width: f32,
) {
    dc.DrawLine(
        D2D_POINT_2F { x: x0, y: y0 },
        D2D_POINT_2F { x: x1, y: y1 },
        brush,
        width,
        stroke,
    );
}

/// 卡片內的真實水平互動邊界（頂緣屋簷、內部玻璃分隔線、底緣／次橫線）。
#[derive(Debug, Clone, Copy)]
pub(crate) struct UiLedge {
    pub x1: f32,
    pub x2: f32,
    pub y: f32,
    pub rain_slots: usize,
    pub draw_incoming_rain: bool,
    pub is_top_rim: bool,
}

impl UiLedge {
    const fn new(x1: f32, x2: f32, y: f32, rain_slots: usize, incoming: bool, top: bool) -> Self {
        Self {
            x1,
            x2,
            y,
            rain_slots,
            draw_incoming_rain: incoming,
            is_top_rim: top,
        }
    }
}

/// 針對三種天氣展開版型（`Atmosphere`、`Hourly`、`Detailed`）提取水平碰撞邊界。
pub(crate) fn collect_ui_ledges(style: WeatherExpandedStyle, pill: Rect) -> ([UiLedge; 3], usize) {
    let pad = 14.0;
    let inner_w = (pill.w - pad * 2.0).max(160.0);
    let top = UiLedge::new(pill.x + 26.0, pill.x + pill.w - 26.0, pill.y + 1.3, 12, false, true);
    let (mid_y, mid_slots, bot) = match style {
        WeatherExpandedStyle::Atmosphere => (
            pill.y + 72.0,
            10,
            UiLedge::new(pill.x + 28.0, pill.x + pill.w - 28.0, pill.y + pill.h - 2.0, 7, true, false),
        ),
        WeatherExpandedStyle::Hourly => (
            pill.y + 44.5,
            11,
            UiLedge::new(pill.x + 28.0, pill.x + pill.w - 28.0, pill.y + pill.h - 2.0, 6, true, false),
        ),
        WeatherExpandedStyle::Detailed => {
            let grid_x = pill.x + pad + (inner_w * 0.36).clamp(92.0, 128.0) + 18.0;
            (
                pill.y + 41.0,
                10,
                UiLedge::new(grid_x, pill.x + pill.w - pad, pill.y + 87.0, 6, true, false),
            )
        }
    };
    let mid = UiLedge::new(pill.x + pad, pill.x + pill.w - pad, mid_y, mid_slots, true, false);
    ([top, mid, bot], 3)
}

// ============================================================================
// 第一層：背景大氣動態層（繪於背景漸層之後、文字之前）
// ============================================================================

#[allow(clippy::too_many_arguments)]
pub fn draw_weather_background_vfx(
    dc: &ID2D1DeviceContext5,
    brush: &ID2D1SolidColorBrush,
    stroke: Option<&ID2D1StrokeStyle>,
    icon: WeatherIcon,
    pill: Rect,
    is_dark: bool,
    alpha: f32,
    t: f32,
) {
    if alpha <= 0.005 {
        return;
    }
    unsafe {
        match icon {
            WeatherIcon::ClearDay => draw_bg_clear_day(dc, brush, pill, is_dark, alpha, t),
            WeatherIcon::ClearNight => draw_bg_clear_night(dc, brush, stroke, pill, is_dark, alpha, t),
            WeatherIcon::PartlyCloudy | WeatherIcon::Cloudy => {} // 3D 體積雲與太陽 100% 由 HLSL 渲染
            WeatherIcon::Fog => draw_bg_fog(dc, brush, pill, is_dark, alpha, t),
            WeatherIcon::Rain | WeatherIcon::Storm => {
                draw_bg_rain(dc, brush, stroke, pill, is_dark, alpha, t, icon == WeatherIcon::Storm)
            }
            WeatherIcon::Snow => draw_bg_snow(dc, brush, pill, is_dark, alpha, t),
        }
    }
}

/// 晴天背景：10 顆極微弱緩漂日光空氣微塵（連續太陽與捲雲全由 HLSL 渲染，零硬邊圓盤）
unsafe fn draw_bg_clear_day(
    dc: &ID2D1DeviceContext5,
    brush: &ID2D1SolidColorBrush,
    pill: Rect,
    is_dark: bool,
    alpha: f32,
    t: f32,
) {
    let base_a = (if is_dark { 0.22 } else { 0.16 }) * alpha;
    let span_w = (pill.w - 36.0).max(1.0);
    for i in 0..10 {
        let s = i as f32;
        let h1 = hash12_cpu(s * 5.17, 13.7);
        let h2 = hash12_cpu(s * 8.43, 41.9);
        let h3 = hash12_cpu(s * 3.91, 79.3);
        let px = pill.x + 18.0 + (h1 * span_w + t * (2.4 + h3 * 2.6)).rem_euclid(span_w);
        let py = pill.y + 10.0 + h2 * (pill.h * 0.72) + (t * (0.45 + h3 * 0.4) + s * 1.9).sin() * 2.2;
        let pulse = 0.35 + 0.65 * (0.5 + 0.5 * (t * (0.85 + h3 * 1.1) + h1 * 14.0).sin());
        let r = 0.65 + h3 * 0.60;
        set_rgba(brush, [1.0, 0.98, 0.93], base_a * pulse);
        fill_oval(dc, brush, px, py, r, r);
    }
}

/// 晴夜背景：28 顆分星等色溫繁星 ＋ 雙軌道極細拖尾流星（3D 真實月相與銀河由 HLSL 渲染）
unsafe fn draw_bg_clear_night(
    dc: &ID2D1DeviceContext5,
    brush: &ID2D1SolidColorBrush,
    stroke: Option<&ID2D1StrokeStyle>,
    pill: Rect,
    is_dark: bool,
    alpha: f32,
    t: f32,
) {
    const PALETTES: [[f32; 3]; 3] = [
        [0.80, 0.90, 1.0],
        [1.0, 0.99, 0.95],
        [1.0, 0.91, 0.74],
    ];
    let night_a = (if is_dark { 0.68 } else { 0.50 }) * alpha;
    for i in 0..28 {
        let s = i as f32;
        let h1 = hash12_cpu(s * 3.17, 7.13);
        let h2 = hash12_cpu(s * 6.41, 29.9);
        let h3 = hash12_cpu(s * 9.73, 61.3);
        let sx = pill.x + 16.0 + (0.12 + h1 * 0.84) * (pill.w - 32.0);
        let sy = pill.y + 7.0 + h2 * (pill.h * 0.78);
        let tw = 0.24 + 0.76 * (0.5 + 0.5 * (t * (1.2 + h3 * 2.4) + h1 * 12.0).sin());
        let rgb = PALETTES[i % 3];
        let major = i % 6 == 0;
        let a = night_a * tw * if major { 1.0 } else { 0.72 };
        let r = if major { 1.15 + h3 * 0.55 } else { 0.55 + h3 * 0.65 };

        if major {
            set_rgba(brush, rgb, a * 0.24);
            fill_oval(dc, brush, sx, sy, r * 2.8, r * 2.8);
        }
        set_rgba(brush, rgb, a);
        fill_oval(dc, brush, sx, sy, r, r);

        if major && tw > 0.55 {
            let arm = 2.4 + tw * 2.4;
            set_rgba(brush, rgb, a * 0.42);
            draw_seg(dc, brush, stroke, sx - arm, sy, sx + arm, sy, 0.65);
            draw_seg(dc, brush, stroke, sx, sy - arm, sx, sy + arm, 0.65);
        }
    }

    // 雙軌道自然拖尾流星
    for (slot, (period, offset)) in [(5.2_f32, 1.1_f32), (8.1_f32, 4.4_f32)].into_iter().enumerate() {
        let phase_t = (t + offset) / period;
        let ph = phase_t.rem_euclid(1.0);
        if ph >= 0.13 {
            continue;
        }
        let u = ph / 0.13;
        let env = (u * PI).sin().clamp(0.0, 1.0);
        let cyc = phase_t.floor();
        let r1 = hash12_cpu(cyc + slot as f32 * 13.0, 41.7);
        let r2 = hash12_cpu(cyc + slot as f32 * 29.0, 88.3);

        let sx = pill.x + pill.w * (0.56 + r1 * 0.34);
        let sy = pill.y + 8.0 + r2 * (pill.h * 0.32);
        let dx = -78.0 - r2 * 38.0;
        let dy = 32.0 + r1 * 22.0;
        let (hx, hy) = (sx + dx * u, sy + dy * u);
        let tu = (u - 0.36).max(0.0);
        let (tx, ty) = (sx + dx * tu, sy + dy * tu);

        for seg in 0..3 {
            let (f0, f1) = (seg as f32 / 3.0, (seg + 1) as f32 / 3.0);
            set_rgba(brush, [0.84, 0.93, 1.0], env * (0.12 + 0.24 * f1) * alpha);
            draw_seg(
                dc,
                brush,
                stroke,
                tx + (hx - tx) * f0,
                ty + (hy - ty) * f0,
                tx + (hx - tx) * f1,
                ty + (hy - ty) * f1,
                0.55 + f1 * 0.65,
            );
        }
        set_rgba(brush, [1.0, 0.99, 0.97], env * 0.86 * alpha);
        fill_oval(dc, brush, hx, hy, 1.35, 1.35);
    }
}

/// 霧霾背景：10 顆微細懸浮微粒（單次 SetColor 批次繪製，濃霧流帶由 HLSL 渲染）
unsafe fn draw_bg_fog(
    dc: &ID2D1DeviceContext5,
    brush: &ID2D1SolidColorBrush,
    pill: Rect,
    is_dark: bool,
    alpha: f32,
    t: f32,
) {
    let rgb = if is_dark { [0.78, 0.84, 0.91] } else { [0.38, 0.46, 0.56] };
    set_rgba(brush, rgb, (if is_dark { 0.14 } else { 0.10 }) * alpha);
    let w = pill.w.max(1.0);
    for i in 0..10 {
        let s = i as f32;
        let h1 = hash12_cpu(s * 2.13, 19.7);
        let h2 = hash12_cpu(s * 4.71, 53.3);
        let px = pill.x + (h1 * w + t * (3.8 + h2 * 4.2)).rem_euclid(w);
        let py = pill.y + 10.0 + h2 * (pill.h - 20.0) + (t * 0.50 + s).sin() * 2.2;
        let r = 0.60 + h1 * 0.50;
        fill_oval(dc, brush, px, py, r, r);
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn draw_rain_sheet(
    dc: &ID2D1DeviceContext5,
    brush: &ID2D1SolidColorBrush,
    stroke: Option<&ID2D1StrokeStyle>,
    pill: Rect,
    t: f32,
    count: usize,
    seed_base: usize,
    slope: f32,
    speed_base: f32,
    speed_span: f32,
    len_base: f32,
    len_span: f32,
    pad_x: f32,
    stroke_w: f32,
) {
    let travel_y = pill.h + 20.0;
    let span_x = (pill.w - pad_x * 2.0).max(1.0);
    for i in 0..count {
        let s = (i + seed_base) as f32;
        let h1 = hash12_cpu(s * 3.71, 17.3);
        let h2 = hash12_cpu(s * 7.13, 53.9);
        let prog = (t * (speed_base + h2 * speed_span) + h1).fract();
        let ry = pill.y - 13.0 + prog * travel_y;
        let rx = pill.x + pad_x + h1 * span_x - prog * travel_y * slope;
        let len = len_base + h2 * len_span;
        draw_seg(dc, brush, stroke, rx, ry, rx - len * slope, ry + len, stroke_w);
    }
}

/// 雨天 / 雷雨背景：雙層景深斜雨幕 ＋（雷雨時）與 HLSL 同相位的樹狀折線閃電
#[allow(clippy::too_many_arguments)]
unsafe fn draw_bg_rain(
    dc: &ID2D1DeviceContext5,
    brush: &ID2D1SolidColorBrush,
    stroke: Option<&ID2D1StrokeStyle>,
    pill: Rect,
    is_dark: bool,
    alpha: f32,
    t: f32,
    is_storm: bool,
) {
    let slope = if is_storm { 0.21 } else { 0.16 };
    let boost = if is_storm { 0.35 } else { 0.0 };

    // 遠景細雨幕（單次 SetColor）
    set_rgba(
        brush,
        if is_dark { [0.76, 0.86, 0.96] } else { [0.18, 0.34, 0.52] },
        (if is_dark { 0.16 } else { 0.14 }) * alpha,
    );
    draw_rain_sheet(
        dc,
        brush,
        stroke,
        pill,
        t,
        if is_storm { 24 } else { 18 },
        0,
        slope,
        1.25 + boost,
        0.55,
        10.0,
        7.5,
        8.0,
        0.85,
    );

    // 中景快雨絲（單次 SetColor）
    set_rgba(
        brush,
        if is_dark { [0.84, 0.92, 1.0] } else { [0.14, 0.40, 0.64] },
        (if is_dark { 0.28 } else { 0.24 }) * alpha,
    );
    draw_rain_sheet(
        dc,
        brush,
        stroke,
        pill,
        t,
        if is_storm { 16 } else { 10 },
        37,
        slope,
        1.75 + boost,
        0.65,
        13.5,
        8.5,
        12.0,
        1.05,
    );

    // 雷雨：同相位主幹分叉折線閃電（爆閃光場已由 HLSL 連續渲染）
    if is_storm {
        let flash = storm_flash_pulse(t);
        if flash > 0.22 {
            let bx = pill.x + pill.w * (0.58 + hash12_cpu((t / 5.4).floor(), 7.1) * 0.28);
            let by = pill.y + 6.0;
            let pt = |dx: f32, dy: f32| D2D_POINT_2F { x: bx + dx, y: by + dy };
            let main = [
                pt(0.0, 0.0),
                pt(-7.0, 13.0),
                pt(-1.5, 16.0),
                pt(-10.5, 33.0),
                pt(-5.5, 36.0),
                pt(-14.0, 54.0),
            ];
            let br_a = [main[1], pt(-16.0, 22.0), pt(-21.0, 31.0)];
            let br_b = [main[3], pt(1.0, 44.0)];

            set_rgba(brush, [0.70, 0.86, 1.0], flash * 0.36 * alpha);
            for w in main.windows(2) {
                dc.DrawLine(w[0], w[1], brush, 3.8, stroke);
            }
            for w in br_a.windows(2) {
                dc.DrawLine(w[0], w[1], brush, 2.2, stroke);
            }

            set_rgba(brush, [1.0, 0.99, 0.90], flash * 0.85 * alpha);
            for w in main.windows(2) {
                dc.DrawLine(w[0], w[1], brush, 1.35, stroke);
            }
            for w in br_a.windows(2) {
                dc.DrawLine(w[0], w[1], brush, 0.85, stroke);
            }
            dc.DrawLine(br_b[0], br_b[1], brush, 0.75, stroke);
        }
    }
}

/// 下雪背景：遠景細雪粉 ＋ 中景雙層柔暈雪片（批次化 SetColor：36 → 2 次切換，零堆配置）
unsafe fn draw_bg_snow(
    dc: &ID2D1DeviceContext5,
    brush: &ID2D1SolidColorBrush,
    pill: Rect,
    is_dark: bool,
    alpha: f32,
    t: f32,
) {
    let rgb = if is_dark { [0.90, 0.96, 1.0] } else { [0.24, 0.52, 0.80] };

    // 1. 遠景細密雪粉（24 顆，1 次 SetColor）
    set_rgba(brush, rgb, (if is_dark { 0.30 } else { 0.24 }) * alpha);
    for i in 0..24 {
        let s = i as f32;
        let h1 = hash12_cpu(s * 1.93, 13.7);
        let h2 = hash12_cpu(s * 5.21, 41.3);
        let prog = (t * (0.12 + h2 * 0.08) + h1).fract();
        let sx = pill.x + 12.0 + h1 * (pill.w - 24.0) + (t * 0.95 + s * 1.9).sin() * 5.5 - prog * 6.0;
        if sx < pill.x + 4.0 || sx > pill.x + pill.w - 4.0 {
            continue;
        }
        let r = 0.70 + h2 * 0.50;
        fill_oval(dc, brush, sx, pill.y + 4.0 + prog * (pill.h - 10.0), r, r);
    }

    // 2. 中景微風柔邊雪片（18 顆：棧上快取座標後僅 2 次 SetColor 完成全部柔暈與雪核）
    let mut mid_flakes = [(0.0_f32, 0.0_f32, 0.0_f32); 18];
    let mut n_mid = 0usize;
    for i in 0..18 {
        let s = (i + 30) as f32;
        let h1 = hash12_cpu(s * 2.71, 23.1);
        let h2 = hash12_cpu(s * 7.39, 67.7);
        let prog = (t * (0.22 + h2 * 0.11) + h1).fract();
        let sx = pill.x + 18.0 + h1 * (pill.w - 26.0) - prog * 16.0
            + (t * (1.35 + h2 * 0.85) + s * 2.3).sin() * 8.0;
        if sx < pill.x + 6.0 || sx > pill.x + pill.w - 6.0 {
            continue;
        }
        mid_flakes[n_mid] = (sx, pill.y + 4.0 + prog * (pill.h - 10.0), 1.35 + h2 * 0.95);
        n_mid += 1;
    }

    let base_a = (if is_dark { 0.56 } else { 0.42 }) * alpha;
    set_rgba(brush, rgb, base_a * 0.30);
    for &(sx, sy, r) in &mid_flakes[..n_mid] {
        fill_oval(dc, brush, sx, sy, r * 1.95, r * 1.95);
    }
    set_rgba(brush, rgb, base_a);
    for &(sx, sy, r) in &mid_flakes[..n_mid] {
        fill_oval(dc, brush, sx, sy, r * 0.88, r * 0.88);
    }
}

// ============================================================================
// 第二層：前景 UI 邊緣物理碰撞與光影互動層（繪於文字與分隔線之後）
// ============================================================================

#[allow(clippy::too_many_arguments)]
pub fn draw_weather_foreground_vfx(
    dc: &ID2D1DeviceContext5,
    brush: &ID2D1SolidColorBrush,
    stroke: Option<&ID2D1StrokeStyle>,
    icon: WeatherIcon,
    style: WeatherExpandedStyle,
    pill: Rect,
    is_dark: bool,
    alpha: f32,
    t: f32,
) {
    if alpha <= 0.005 {
        return;
    }
    let (ledges, count) = collect_ui_ledges(style, pill);
    let ledges = &ledges[..count];
    unsafe {
        match icon {
            WeatherIcon::Rain | WeatherIcon::Storm => {
                draw_fg_rain_collision(dc, brush, stroke, ledges, pill, is_dark, alpha, t, icon == WeatherIcon::Storm)
            }
            WeatherIcon::Snow => draw_fg_snow_ledges(dc, brush, ledges, pill, is_dark, alpha, t),
            WeatherIcon::ClearDay => draw_fg_sunlit_ledges(dc, brush, stroke, ledges, is_dark, alpha, t),
            WeatherIcon::ClearNight => draw_fg_moonlit_ledges(dc, brush, stroke, ledges, is_dark, alpha, t),
            WeatherIcon::PartlyCloudy | WeatherIcon::Cloudy => {
                draw_fg_cloud_breeze(dc, brush, stroke, ledges, is_dark, alpha, t, icon == WeatherIcon::Cloudy)
            }
            WeatherIcon::Fog => draw_fg_fog_condensation(dc, brush, ledges, is_dark, alpha, t),
        }
    }
}

/// 雨 / 雷雨前景：UI 邊緣重力拋物線飛濺水花 ＋ 積水反光珠鏈
#[allow(clippy::too_many_arguments)]
unsafe fn draw_fg_rain_collision(
    dc: &ID2D1DeviceContext5,
    brush: &ID2D1SolidColorBrush,
    stroke: Option<&ID2D1StrokeStyle>,
    ledges: &[UiLedge],
    pill: Rect,
    is_dark: bool,
    alpha: f32,
    t: f32,
    is_storm: bool,
) {
    let rgb = if is_dark { [0.92, 0.96, 1.0] } else { [0.14, 0.42, 0.68] };
    let (speed_boost, slope) = if is_storm { (1.24, 0.21) } else { (1.0, 0.16) };

    for (li, l) in ledges.iter().enumerate() {
        let span_x = (l.x2 - l.x1).max(20.0);
        let slots = l.rain_slots + if is_storm { 3 } else { 0 };

        // 1. 邊緣呼吸微積水珠鏈
        let bead_count = ((span_x / 18.0) as usize).clamp(5, 18);
        for bi in 0..bead_count {
            let seed = (li * 53 + bi * 17 + 7) as f32;
            let r1 = hash12_cpu(seed, 12.98);
            if r1 < 0.26 {
                continue;
            }
            let r2 = hash12_cpu(seed + 3.1, 78.23);
            let bx = l.x1 + ((bi as f32 + 0.15 + r1 * 0.7) / bead_count as f32) * span_x;
            let pulse = 0.45 + 0.55 * (0.5 + 0.5 * (t * (1.2 + r2 * 1.4) + r1 * 6.28).sin());
            let rx = 0.95 + r2 * 0.85;
            let ry = rx * 0.68;
            set_rgba(brush, rgb, (0.20 + 0.30 * pulse) * alpha);
            fill_oval(dc, brush, bx, l.y - ry * 0.4, rx, ry);
        }

        // 2. 雨滴撞擊截斷 ＋ 重力拋物線飛濺水花
        for si in 0..slots {
            let seed = (li * 101 + si * 29 + 3) as f32;
            let h1 = hash12_cpu(seed, 19.19);
            let h2 = hash12_cpu(seed + 4.1, 47.37);
            let h3 = hash12_cpu(seed + 8.3, 83.71);

            let cycle_dur = (0.62 + h2 * 0.46) / speed_boost;
            let cyc_t = (t / cycle_dur) + h1 * 10.0;
            let phase = cyc_t.fract();
            let hx = l.x1 + 6.0 + hash12_cpu(cyc_t.floor(), seed * 1.7 + 31.1) * (span_x - 12.0).max(4.0);

            if l.draw_incoming_rain && phase < 0.34 {
                let p = phase / 0.34;
                let tip_y = l.y - (1.0 - p) * (l.y - pill.y).clamp(16.0, 48.0);
                let tip_x = hx + (l.y - tip_y) * slope;
                let tail_y = (tip_y - (8.5 + h3 * 5.0)).max(pill.y + 1.0);
                if tip_y > tail_y + 1.0 {
                    set_rgba(brush, rgb, (0.18 + 0.24 * p) * alpha);
                    draw_seg(dc, brush, stroke, tip_x + (tip_y - tail_y) * slope, tail_y, tip_x, tip_y, 0.95);
                }
            } else if (0.34..0.76).contains(&phase) {
                let u = (phase - 0.34) / 0.42;
                let fade = (1.0 - u) * (1.0 - u);
                if u < 0.45 {
                    let cu = u / 0.45;
                    set_rgba(brush, rgb, (1.0 - cu) * 0.62 * alpha);
                    fill_oval(dc, brush, hx, l.y - 0.6, 1.1 + cu * 2.8, 0.65 + cu * 0.5);
                }

                let splash_dy = |vy: f32, s_u: f32| -> f32 {
                    if l.is_top_rim {
                        (vy * 0.45 * s_u + 7.0 * s_u * s_u).max(0.4)
                    } else {
                        -vy * s_u + 14.0 * s_u * s_u
                    }
                };
                let specs = [
                    (-6.8 - h2 * 3.8, 10.5 + h3 * 4.5, 1.05_f32),
                    (6.4 + h3 * 3.8, 10.2 + h2 * 4.2, 1.00),
                    (-2.6 - h1 * 2.5, 13.5 + h2 * 4.0, 0.80),
                    (2.8 + h2 * 2.4, 12.0 + h1 * 3.5, 0.78),
                ];
                let p_a = fade * 0.72 * alpha;
                set_rgba(brush, rgb, p_a);
                let mut trails = [(0.0_f32, 0.0_f32, 0.0_f32, 0.0_f32); 2];
                let mut n_trails = 0usize;
                for &(vx, vy, rad) in specs.iter().take(if h3 > 0.45 { 4 } else { 3 }) {
                    let px = hx + vx * u;
                    let py = l.y + splash_dy(vy, u);
                    if py < pill.y + 0.8 || py > pill.y + pill.h - 1.0 {
                        continue;
                    }
                    let r = (rad * (0.55 + 0.45 * (1.0 - u))).max(0.45);
                    fill_oval(dc, brush, px, py, r, r);
                    if u < 0.52 && rad > 0.9 && n_trails < 2 {
                        let up = (u - 0.10).max(0.0);
                        trails[n_trails] = (hx + vx * up, l.y + splash_dy(vy, up), px, py);
                        n_trails += 1;
                    }
                }
                if n_trails > 0 {
                    set_rgba(brush, rgb, p_a * 0.55);
                    for &(x0, y0, x1, y1) in &trails[..n_trails] {
                        draw_seg(dc, brush, stroke, x0, y0, x1, y1, 0.75);
                    }
                }
            }
        }
    }
}

/// 雪天前景：UI 邊緣立體積雪枕（每條 ledge 僅 2 次 SetColor）＋ 落雪微雪塵
unsafe fn draw_fg_snow_ledges(
    dc: &ID2D1DeviceContext5,
    brush: &ID2D1SolidColorBrush,
    ledges: &[UiLedge],
    pill: Rect,
    is_dark: bool,
    alpha: f32,
    t: f32,
) {
    let cap_hi = if is_dark { [0.95, 0.98, 1.0] } else { [0.96, 0.99, 1.0] };
    let cap_sh = if is_dark { [0.54, 0.76, 0.96] } else { [0.34, 0.60, 0.86] };
    let sh_a = (if is_dark { 0.30 } else { 0.26 }) * alpha;
    let hi_a = (if is_dark { 0.64 } else { 0.72 }) * alpha;

    for (li, l) in ledges.iter().enumerate() {
        let span_x = (l.x2 - l.x1).max(20.0);
        let mound_count = ((span_x / 22.0) as usize).clamp(4, 14);
        let mut mounds = [(0.0_f32, 0.0_f32, 0.0_f32, 0.0_f32); 14];
        let mut n_mounds = 0usize;

        for mi in 0..mound_count {
            let s = (li * 41 + mi * 13 + 5) as f32;
            let r1 = hash12_cpu(s, 17.3);
            if r1 < 0.24 {
                continue;
            }
            let r2 = hash12_cpu(s + 9.1, 61.7);
            let mx = l.x1 + ((mi as f32 + 0.18 + r1 * 0.64) / mound_count as f32) * span_x;
            let rx = (4.5 + r2 * 6.5) * (0.88 + 0.12 * (t * 0.45 + r2 * 6.28).sin());
            let ry = if l.is_top_rim { 1.3 + r1 * 1.1 } else { 1.1 + r1 * 0.9 };
            let my = if l.is_top_rim { l.y + ry * 0.35 } else { l.y - ry * 0.35 };
            mounds[n_mounds] = (mx, my, rx, ry);
            n_mounds += 1;
        }

        // 批次繪製冷影底層與純白雪頂（單條 ledge 僅 2 次 SetColor）
        set_rgba(brush, cap_sh, sh_a);
        for &(mx, my, rx, ry) in &mounds[..n_mounds] {
            fill_oval(dc, brush, mx, my + 0.45, rx * 1.05, ry);
        }
        set_rgba(brush, cap_hi, hi_a);
        for &(mx, my, rx, ry) in &mounds[..n_mounds] {
            fill_oval(dc, brush, mx, my, rx * 0.86, ry * 0.78);
        }

        // 落雪微雪塵
        let dir_y = if l.is_top_rim { 1.0 } else { -1.0 };
        for si in 0..5 {
            let s = (li * 73 + si * 23 + 11) as f32;
            let h1 = hash12_cpu(s, 33.1);
            let h2 = hash12_cpu(s + 5.7, 71.9);
            let cyc_t = (t / (1.65 + h2 * 1.1)) + h1 * 8.0;
            let ph = cyc_t.fract();
            if ph > 0.38 {
                continue;
            }
            let u = ph / 0.38;
            let hx = l.x1 + 10.0 + hash12_cpu(cyc_t.floor() + s, 91.7) * (span_x - 20.0).max(4.0);
            let r = (1.05 - u * 0.55).max(0.45);
            set_rgba(brush, cap_hi, (1.0 - u) * (1.0 - u) * 0.55 * alpha);
            for k in 0..3 {
                let kf = k as f32 - 1.0;
                let py = l.y + dir_y * (2.5 + (1.0 - kf.abs() * 0.35) * 4.0) * u;
                if py >= pill.y + 1.0 && py <= pill.y + pill.h - 1.0 {
                    fill_oval(dc, brush, hx + kf * (4.2 + h1 * 3.0) * u, py, r, r);
                }
            }
        }
    }
}

/// 晴天前景：日光冰白掃光線與鏡面高光點
unsafe fn draw_fg_sunlit_ledges(
    dc: &ID2D1DeviceContext5,
    brush: &ID2D1SolidColorBrush,
    stroke: Option<&ID2D1StrokeStyle>,
    ledges: &[UiLedge],
    is_dark: bool,
    alpha: f32,
    t: f32,
) {
    let base_a = (if is_dark { 0.28 } else { 0.24 }) * alpha;
    for (li, l) in ledges.iter().take(2).enumerate() {
        let span_x = (l.x2 - l.x1).max(20.0);
        let prog = (t * (0.12 + li as f32 * 0.03) + li as f32 * 0.42).fract();
        let cx = l.x1 + prog * span_x;
        let half = (span_x * 0.16).clamp(22.0, 48.0);
        let (x0, x1) = ((cx - half).max(l.x1), (cx + half).min(l.x2));
        if x1 <= x0 + 4.0 {
            continue;
        }
        let g_a = (prog * PI).sin().clamp(0.0, 1.0) * base_a;
        set_rgba(brush, [0.90, 0.96, 1.0], g_a);
        draw_seg(dc, brush, stroke, x0, l.y, x1, l.y, if l.is_top_rim { 1.2 } else { 0.9 });
        set_rgba(brush, [1.0, 1.0, 1.0], g_a * 1.2);
        fill_oval(dc, brush, cx, l.y, 2.2, 0.85);
    }
}

/// 晴夜前景：右側克制冷銀月光邊
unsafe fn draw_fg_moonlit_ledges(
    dc: &ID2D1DeviceContext5,
    brush: &ID2D1SolidColorBrush,
    stroke: Option<&ID2D1StrokeStyle>,
    ledges: &[UiLedge],
    is_dark: bool,
    alpha: f32,
    t: f32,
) {
    let base_a = (if is_dark { 0.18 } else { 0.14 }) * alpha;
    for (li, l) in ledges.iter().take(2).enumerate() {
        let x0 = l.x1 + (l.x2 - l.x1).max(20.0) * 0.52;
        let x1 = l.x2 - 4.0;
        if x1 > x0 {
            let pulse = 0.55 + 0.45 * (t * 0.85 + li as f32 * 1.7).sin();
            set_rgba(brush, [0.72, 0.84, 0.98], pulse * base_a);
            draw_seg(dc, brush, stroke, x0, l.y, x1, l.y, 0.9);
        }
    }
}

/// 多雲 / 陰天前景：輕拂分隔線的微風流線
#[allow(clippy::too_many_arguments)]
unsafe fn draw_fg_cloud_breeze(
    dc: &ID2D1DeviceContext5,
    brush: &ID2D1SolidColorBrush,
    stroke: Option<&ID2D1StrokeStyle>,
    ledges: &[UiLedge],
    is_dark: bool,
    alpha: f32,
    t: f32,
    overcast: bool,
) {
    let rgb = match (is_dark, overcast) {
        (true, true) => [0.72, 0.78, 0.86],
        (true, false) => [0.88, 0.94, 1.0],
        (false, _) => [0.24, 0.34, 0.48],
    };
    let base_a = (if is_dark { 0.20 } else { 0.15 }) * alpha;
    for (li, l) in ledges.iter().take(2).enumerate() {
        let span_x = (l.x2 - l.x1).max(20.0);
        let prog = (t * (0.16 + li as f32 * 0.05) + li as f32 * 0.37).fract();
        let cx = l.x2 - prog * span_x;
        let (x0, x1) = ((cx - 24.0).max(l.x1), (cx + 24.0).min(l.x2));
        if x1 > x0 + 4.0 {
            set_rgba(brush, rgb, (prog * PI).sin().clamp(0.0, 1.0) * base_a);
            draw_seg(dc, brush, stroke, x0, l.y - 0.5, x1, l.y - 0.5, 0.9);
        }
    }
}

/// 霧霾前景：頂緣與分隔線上的淡冷凝霧珠
unsafe fn draw_fg_fog_condensation(
    dc: &ID2D1DeviceContext5,
    brush: &ID2D1SolidColorBrush,
    ledges: &[UiLedge],
    is_dark: bool,
    alpha: f32,
    t: f32,
) {
    let rgb = if is_dark { [0.82, 0.88, 0.94] } else { [0.32, 0.40, 0.50] };
    let base_a = (if is_dark { 0.22 } else { 0.16 }) * alpha;
    for (li, l) in ledges.iter().take(2).enumerate() {
        let span_x = (l.x2 - l.x1).max(20.0);
        let count = ((span_x / 26.0) as usize).clamp(4, 12);
        for bi in 0..count {
            let s = (li * 37 + bi * 19 + 3) as f32;
            let r1 = hash12_cpu(s, 27.1);
            if r1 < 0.35 {
                continue;
            }
            let r2 = hash12_cpu(s + 4.3, 63.7);
            let bx = l.x1 + ((bi as f32 + 0.2 + r1 * 0.6) / count as f32) * span_x;
            let breath = 0.40 + 0.60 * (0.5 + 0.5 * (t * (0.65 + r2 * 0.6) + r1 * 6.28).sin());
            let r = 0.80 + r2 * 0.65;
            set_rgba(brush, rgb, breath * base_a);
            fill_oval(dc, brush, bx, l.y - r * 0.35, r * 1.1, r * 0.72);
        }
    }
}
