//! 資料驅動 Direct2D 雙層天氣動態引擎（零堆配置、批次 SetColor、平滑交叉淡化，支援全 16 場景）。

use std::f32::consts::PI;

use windows::Win32::Graphics::Direct2D::Common::{D2D1_COLOR_F, D2D_POINT_2F};
use windows::Win32::Graphics::Direct2D::{ID2D1DeviceContext5, ID2D1SolidColorBrush, ID2D1StrokeStyle, D2D1_ELLIPSE};

use crate::island::renderer::Rect;
use crate::weather::WeatherExpandedStyle;

use super::{hash12_cpu, storm_flash_pulse, WeatherScene, WeatherSurfaceState};

struct DrawCtx<'a> {
    dc: &'a ID2D1DeviceContext5, brush: &'a ID2D1SolidColorBrush, stroke: Option<&'a ID2D1StrokeStyle>,
    pill: Rect, is_dark: bool, alpha: f32, t: f32,
}

impl<'a> DrawCtx<'a> {
    #[inline] unsafe fn rgba(&self, c: [f32; 3], a: f32) { self.brush.SetColor(&D2D1_COLOR_F { r: c[0], g: c[1], b: c[2], a }); }
    #[inline] unsafe fn oval(&self, x: f32, y: f32, rx: f32, ry: f32) {
        self.dc.FillEllipse(&D2D1_ELLIPSE { point: D2D_POINT_2F { x, y }, radiusX: rx, radiusY: ry }, self.brush);
    }
    #[inline] unsafe fn seg(&self, x0: f32, y0: f32, x1: f32, y1: f32, w: f32) {
        self.dc.DrawLine(D2D_POINT_2F { x: x0, y: y0 }, D2D_POINT_2F { x: x1, y: y1 }, self.brush, w, self.stroke);
    }
    #[inline] fn rgb(&self, d: [f32; 3], l: [f32; 3]) -> [f32; 3] { if self.is_dark { d } else { l } }
    #[inline] fn a(&self, d: f32, l: f32) -> f32 { (if self.is_dark { d } else { l }) * self.alpha }
}

/// 精確圓角膠囊內部判定（零顯存、零配置，杜絕斜雨絲／冰雹／風線超出 R=28 圓角外框）。
#[inline]
fn in_rrect(x: f32, y: f32, p: Rect, pad: f32) -> bool {
    let r = (28.0_f32).min(p.w * 0.5).min(p.h * 0.5);
    let (hx, hy) = (p.w * 0.5, p.h * 0.5);
    let (qx, qy) = ((x - (p.x + hx)).abs() - (hx - r), (y - (p.y + hy)).abs() - (hy - r));
    let d = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r;
    d <= -pad
}

/// 將線段 (x0,y0)-(x1,y1) 精確收斂至圓角膠囊內（若整條在外部回傳 None）。
#[inline]
fn clip_seg_rrect(x0: f32, y0: f32, x1: f32, y1: f32, p: Rect, pad: f32) -> Option<(f32, f32, f32, f32)> {
    let (mut t0, mut t1) = (0.0_f32, 1.0_f32);
    let (dx, dy) = (x1 - x0, y1 - y0);
    for &(pv, qv) in &[
        (-dx, x0 - (p.x + pad)), (dx, (p.x + p.w - pad) - x0),
        (-dy, y0 - (p.y + pad)), (dy, (p.y + p.h - pad) - y0),
    ] {
        if pv.abs() < 1e-6 {
            if qv < 0.0 { return None; }
        } else {
            let u = qv / pv;
            if pv < 0.0 { t0 = t0.max(u); } else { t1 = t1.min(u); }
            if t0 > t1 { return None; }
        }
    }
    let (mut ax, mut ay, mut bx, mut by) = (x0 + dx * t0, y0 + dy * t0, x0 + dx * t1, y0 + dy * t1);
    if !in_rrect(ax, ay, p, pad) {
        let (mx, my) = ((ax + bx) * 0.5, (ay + by) * 0.5);
        if !in_rrect(mx, my, p, pad) { return None; }
        ax = mx; ay = my;
    }
    if !in_rrect(bx, by, p, pad) {
        let (mx, my) = ((ax + bx) * 0.5, (ay + by) * 0.5);
        if !in_rrect(mx, my, p, pad) { return None; }
        bx = mx; by = my;
    }
    if (bx - ax).hypot(by - ay) < 1.2 { None } else { Some((ax, ay, bx, by)) }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct UiLedge { pub x1: f32, pub x2: f32, pub y: f32, pub rain_slots: usize, pub incoming: bool, pub top: bool }

pub(crate) fn collect_ui_ledges(style: WeatherExpandedStyle, p: Rect) -> [UiLedge; 3] {
    let pad = 14.0;
    let mk = |x1, x2, y, rain_slots, incoming, top| UiLedge { x1, x2, y, rain_slots, incoming, top };
    let top = mk(p.x + 26.0, p.x + p.w - 26.0, p.y + 1.3, 12, false, true);
    let (my, ms, bot) = match style {
        WeatherExpandedStyle::Atmosphere => (p.y + 72.0, 10, mk(p.x + 28.0, p.x + p.w - 28.0, p.y + p.h - 2.0, 7, true, false)),
        WeatherExpandedStyle::Hourly => (p.y + 44.5, 11, mk(p.x + 28.0, p.x + p.w - 28.0, p.y + p.h - 2.0, 6, true, false)),
        WeatherExpandedStyle::Detailed => {
            let gx = p.x + pad + ((p.w - pad * 2.0).max(160.0) * 0.36).clamp(92.0, 128.0) + 18.0;
            (p.y + 41.0, 10, mk(gx, p.x + p.w - pad, p.y + 87.0, 6, true, false))
        }
    };
    [top, mk(p.x + pad, p.x + p.w - pad, my, ms, true, false), bot]
}

#[derive(Clone, Copy)] enum PKind { Drift, Star, Rain, Snow, Hail, Wind }
#[derive(Clone, Copy)]
struct PSpec {
    k: PKind, n: usize, seed: usize, v0: f32, dv: f32, sz0: f32, dsz: f32,
    p1: f32, p2: f32, sw: f32, rd: [f32; 3], rl: [f32; 3], ad: f32, al: f32,
}
const fn ps(k: PKind, n: usize, seed: usize, v0: f32, dv: f32, sz0: f32, dsz: f32, p1: f32, p2: f32, sw: f32, rd: [f32; 3], rl: [f32; 3], ad: f32, al: f32) -> PSpec {
    PSpec { k, n, seed, v0, dv, sz0, dsz, p1, p2, sw, rd, rl, ad, al }
}

const BG_SPECS: [&[PSpec]; WeatherScene::COUNT] = [
    &[ps(PKind::Drift, 10, 0, 2.4, 2.6, 0.65, 0.60, 1.0, 2.2, 0.0, [1.0,0.98,0.93], [1.0,0.98,0.93], 0.22, 0.16)],
    &[ps(PKind::Star, 28, 0, 1.2, 2.4, 0.55, 0.65, 0.0, 0.0, 0.65, [1.0;3], [1.0;3], 0.68, 0.50)],
    &[], &[], &[],
    &[ps(PKind::Drift, 10, 0, 3.8, 4.2, 0.60, 0.50, 0.0, 2.2, 0.0, [0.78,0.84,0.91], [0.38,0.46,0.56], 0.14, 0.10)],
    &[ps(PKind::Rain, 18, 0, 1.25, 0.55, 10.0, 7.5, 0.16, 8.0, 0.85, [0.76,0.86,0.96], [0.18,0.34,0.52], 0.16, 0.14),
      ps(PKind::Rain, 10, 37, 1.75, 0.65, 13.5, 8.5, 0.16, 12.0, 1.05, [0.84,0.92,1.0], [0.14,0.40,0.64], 0.28, 0.24)],
    &[ps(PKind::Rain, 24, 0, 1.60, 0.55, 10.0, 7.5, 0.21, 8.0, 0.85, [0.76,0.86,0.96], [0.18,0.34,0.52], 0.16, 0.14),
      ps(PKind::Rain, 16, 37, 2.10, 0.65, 13.5, 8.5, 0.21, 12.0, 1.05, [0.84,0.92,1.0], [0.14,0.40,0.64], 0.28, 0.24)],
    &[ps(PKind::Snow, 24, 0, 0.12, 0.08, 0.70, 0.50, 5.5, 0.0, 6.0, [0.90,0.96,1.0], [0.24,0.52,0.80], 0.30, 0.24),
      ps(PKind::Snow, 18, 30, 0.22, 0.11, 1.35, 0.95, 8.0, 1.95, 16.0, [0.90,0.96,1.0], [0.24,0.52,0.80], 0.56, 0.42)],
    // 9: 霧霾（暖黃灰緩降懸浮顆粒，立體塵感）
    &[ps(PKind::Drift, 22, 7, 2.2, 3.2, 0.80, 0.85, 1.0, 3.2, 0.0, [0.95,0.84,0.56], [0.58,0.44,0.22], 0.26, 0.20)],
    // 10: 沙塵暴（筆直高速橫吹細沙流線＋極細微飛沙礫，零彎線零棉絮）
    &[ps(PKind::Wind, 20, 11, 185.0, 90.0, 20.0, 24.0, 0.18, 0.0, 0.85, [0.98,0.78,0.46], [0.64,0.38,0.14], 0.28, 0.22),
      ps(PKind::Wind, 12, 39, 240.0, 105.0, 30.0, 28.0, 0.20, 0.0, 1.05, [1.00,0.84,0.54], [0.60,0.36,0.14], 0.34, 0.26),
      ps(PKind::Drift, 22, 41, 110.0, 75.0, 0.45, 0.40, 0.0, 1.4, 0.0, [1.00,0.84,0.54], [0.60,0.36,0.14], 0.32, 0.24)],
    // 11: 大雨／暴雨（雙層高密度強傾斜暴雨幕，圓角精確裁切）
    &[ps(PKind::Rain, 28, 0, 1.75, 0.60, 12.5, 8.5, 0.26, 6.0, 0.90, [0.74,0.86,0.98], [0.16,0.34,0.54], 0.20, 0.18),
      ps(PKind::Rain, 18, 43, 2.25, 0.70, 16.0, 9.5, 0.26, 10.0, 1.20, [0.86,0.94,1.0], [0.12,0.38,0.64], 0.30, 0.26)],
    // 12: 凍雨／雨夾雪（冷斜凍雨絲＋斜飄碎冰雪粒混落）
    &[ps(PKind::Rain, 18, 5, 1.48, 0.55, 10.5, 6.5, 0.20, 8.0, 0.90, [0.78,0.90,1.0], [0.18,0.42,0.66], 0.22, 0.20),
      ps(PKind::Snow, 18, 29, 0.28, 0.14, 1.05, 0.85, 6.5, 1.65, 22.0, [0.92,0.98,1.0], [0.30,0.58,0.84], 0.50, 0.38)],
    // 13: 冰雹（強化雙層高速硬質亮白冰粒＋冷青高能短尾跡）
    &[ps(PKind::Hail, 20, 3, 1.85, 0.65, 1.55, 0.90, 0.24, 9.5, 1.05, [0.88,0.95,1.0], [0.24,0.42,0.66], 0.56, 0.46),
      ps(PKind::Hail, 14, 31, 2.30, 0.75, 2.35, 1.15, 0.24, 13.5, 1.40, [0.97,0.99,1.0], [0.18,0.40,0.68], 0.86, 0.72)],
    // 14: 暴雪／大雪（強斜風大雪片＋橫掃雪霧流線，收斂不遮字）
    &[ps(PKind::Snow, 24, 9, 0.26, 0.14, 1.00, 0.75, 9.5, 0.0, 38.0, [0.92,0.97,1.0], [0.28,0.56,0.84], 0.34, 0.26),
      ps(PKind::Snow, 22, 47, 0.38, 0.18, 1.55, 1.10, 12.0, 1.90, 54.0, [0.96,0.99,1.0], [0.24,0.52,0.82], 0.58, 0.46),
      ps(PKind::Wind, 10, 61, 155.0, 70.0, 28.0, 26.0, 0.24, 0.0, 0.90, [0.94,0.98,1.0], [0.34,0.58,0.84], 0.16, 0.14)],
    // 15: 大風／強風／颱風（零白點零彎線：雙層近水平筆直橫吹水霧絲，強颱風橫風感）
    &[ps(PKind::Wind, 22, 17, 195.0, 95.0, 26.0, 28.0, 0.22, 0.0, 0.85, [0.80,0.92,0.98], [0.16,0.42,0.60], 0.22, 0.18),
      ps(PKind::Wind, 14, 59, 255.0, 110.0, 36.0, 34.0, 0.24, 0.0, 1.05, [0.90,0.97,1.0], [0.12,0.38,0.58], 0.30, 0.24)],
];

#[derive(Clone, Copy)]
enum FgKind {
    Sweep { dir: f32, spd: f32, hw: f32, glint: bool, rd: [f32; 3], rl: [f32; 3], ad: f32, al: f32 },
    Beads { max_l: usize, step: f32, min_n: usize, max_n: usize, cut: f32, rx0: f32, drx: f32, ay: f32, spd: f32, snow: bool, rd: [f32; 3], rl: [f32; 3], ad: f32, al: f32 },
}

const SWEEP_CLOUD: FgKind = FgKind::Sweep { dir: -1.0, spd: 0.16, hw: 24.0, glint: false, rd: [0.88,0.94,1.0], rl: [0.24,0.34,0.48], ad: 0.20, al: 0.15 };
const BEADS_RAIN: FgKind = FgKind::Beads { max_l: 3, step: 18.0, min_n: 5, max_n: 18, cut: 0.26, rx0: 0.95, drx: 0.85, ay: 0.68, spd: 1.20, snow: false, rd: [0.92,0.96,1.0], rl: [0.14,0.42,0.68], ad: 0.50, al: 0.50 };
const FG_SPECS: [FgKind; WeatherScene::COUNT] = [
    FgKind::Sweep { dir: 1.0, spd: 0.12, hw: 0.0, glint: true, rd: [0.90,0.96,1.0], rl: [0.90,0.96,1.0], ad: 0.28, al: 0.24 },
    FgKind::Sweep { dir: 0.0, spd: 0.85, hw: 0.0, glint: false, rd: [0.72,0.84,0.98], rl: [0.72,0.84,0.98], ad: 0.18, al: 0.14 },
    SWEEP_CLOUD, SWEEP_CLOUD,
    FgKind::Sweep { dir: -1.0, spd: 0.16, hw: 24.0, glint: false, rd: [0.72,0.78,0.86], rl: [0.24,0.34,0.48], ad: 0.20, al: 0.15 },
    FgKind::Beads { max_l: 2, step: 26.0, min_n: 4, max_n: 12, cut: 0.35, rx0: 0.88, drx: 0.72, ay: 0.65, spd: 0.65, snow: false, rd: [0.82,0.88,0.94], rl: [0.32,0.40,0.50], ad: 0.22, al: 0.16 },
    BEADS_RAIN, BEADS_RAIN,
    FgKind::Beads { max_l: 3, step: 22.0, min_n: 4, max_n: 14, cut: 0.24, rx0: 4.5, drx: 6.5, ay: 0.22, spd: 0.45, snow: true, rd: [0.95,0.98,1.0], rl: [0.96,0.99,1.0], ad: 0.64, al: 0.72 },
    // 9: 霧霾（暖灰慢掃光線）
    FgKind::Sweep { dir: 1.0, spd: 0.09, hw: 32.0, glint: false, rd: [0.94,0.82,0.56], rl: [0.54,0.42,0.22], ad: 0.22, al: 0.16 },
    // 10: 沙塵暴（暖金高速捲沙掃線）
    FgKind::Sweep { dir: -1.0, spd: 0.52, hw: 38.0, glint: true, rd: [1.00,0.80,0.44], rl: [0.68,0.40,0.14], ad: 0.36, al: 0.28 },
    // 11: 大雨／暴雨（密集水珠＋克制文字區水花）
    FgKind::Beads { max_l: 3, step: 16.0, min_n: 6, max_n: 18, cut: 0.22, rx0: 1.00, drx: 0.85, ay: 0.68, spd: 1.55, snow: false, rd: [0.92,0.97,1.0], rl: [0.12,0.40,0.68], ad: 0.46, al: 0.46 },
    // 12: 凍雨／雨夾雪（冷青薄冰珠＋克制衝擊保字）
    FgKind::Beads { max_l: 3, step: 20.0, min_n: 5, max_n: 14, cut: 0.28, rx0: 1.00, drx: 0.85, ay: 0.60, spd: 1.05, snow: false, rd: [0.88,0.96,1.0], rl: [0.20,0.48,0.74], ad: 0.42, al: 0.40 },
    // 13: 冰雹（冷白冰粒點綴＋高彈跳冰雹撞擊）
    FgKind::Beads { max_l: 3, step: 24.0, min_n: 4, max_n: 12, cut: 0.36, rx0: 1.25, drx: 0.95, ay: 0.78, spd: 1.40, snow: false, rd: [0.94,0.98,1.0], rl: [0.22,0.44,0.72], ad: 0.56, al: 0.48 },
    // 14: 暴雪／大雪（細緻柔和積雪丘，避免分隔線突兀白條與蓋字）
    FgKind::Beads { max_l: 3, step: 22.0, min_n: 5, max_n: 12, cut: 0.28, rx0: 3.4, drx: 4.4, ay: 0.22, spd: 0.60, snow: true, rd: [0.95,0.98,1.0], rl: [0.96,0.99,1.0], ad: 0.44, al: 0.52 },
    // 15: 大風／強風／颱風（高速青白氣流掠光）
    FgKind::Sweep { dir: -1.0, spd: 0.68, hw: 44.0, glint: true, rd: [0.86,0.97,1.0], rl: [0.18,0.48,0.68], ad: 0.36, al: 0.28 },
];

#[inline]
fn run_blended(from: WeatherScene, to: WeatherScene, blend: f32, alpha: f32, mut f: impl FnMut(WeatherScene, f32)) {
    if alpha <= 0.005 { return; }
    if from == to || blend >= 0.995 { f(to, alpha); }
    else { f(from, alpha * (1.0 - blend)); f(to, alpha * blend); }
}

#[allow(clippy::too_many_arguments)]
pub fn draw_weather_background_vfx(
    dc: &ID2D1DeviceContext5, brush: &ID2D1SolidColorBrush, stroke: Option<&ID2D1StrokeStyle>,
    from: WeatherScene, to: WeatherScene, blend: f32, surface: WeatherSurfaceState,
    pill: Rect, is_dark: bool, alpha: f32, t: f32,
) {
    run_blended(from, to, blend, alpha, |sc, a| {
        if a <= 0.005 { return; }
        let c = DrawCtx { dc, brush, stroke, pill, is_dark, alpha: a, t };
        unsafe {
            for sp in BG_SPECS[sc as usize] { draw_particles(&c, sp); }
            if sc == WeatherScene::ClearNight { draw_meteors(&c); } else if sc == WeatherScene::Storm { draw_storm_bolt(&c); }
        }
    });
    // 強風／沙塵／暴雪平息後殘留微弱餘風漸息（平滑淡出，並在原強風退場時依 blend 接棒避免雙重疊加）
    let wind_fade = ((surface.wind_energy - 0.12) / 0.35).clamp(0.0, 1.0);
    let wind_handoff = if from != to && matches!(from, WeatherScene::Windy | WeatherScene::Sandstorm | WeatherScene::Blizzard) { blend } else { 1.0 };
    let linger_a = alpha * surface.wind_energy * 0.65 * wind_fade * wind_handoff;
    if linger_a > 0.005
        && !matches!(to, WeatherScene::Windy | WeatherScene::Sandstorm | WeatherScene::Blizzard)
    {
        let c = DrawCtx { dc, brush, stroke, pill, is_dark, alpha: linger_a, t };
        let linger_wind = ps(PKind::Wind, 8, 73, 125.0, 55.0, 18.0, 18.0, 0.18, 0.0, 0.75, [0.86, 0.94, 1.0], [0.22, 0.44, 0.62], 0.22, 0.18);
        unsafe { draw_particles(&c, &linger_wind); }
    }
}

unsafe fn draw_particles(c: &DrawCtx<'_>, sp: &PSpec) {
    let (p, t, rgb, ba) = (c.pill, c.t, c.rgb(sp.rd, sp.rl), c.a(sp.ad, sp.al));
    match sp.k {
        PKind::Drift => {
            let sw = (p.w - if sp.p1 > 0.0 { 36.0 } else { 0.0 }).max(1.0);
            if sp.p1 <= 0.0 { c.rgba(rgb, ba); }
            for i in 0..sp.n {
                let s = (i + sp.seed) as f32;
                let (h1, h2, h3) = (hash12_cpu(s * 5.17, 13.7), hash12_cpu(s * 8.43, 41.9), hash12_cpu(s * 3.91, 79.3));
                let px = p.x + if sp.p1 > 0.0 { 18.0 } else { 0.0 } + (h1 * sw + t * (sp.v0 + h3 * sp.dv)).rem_euclid(sw);
                let py = p.y + 10.0 + h2 * (p.h * 0.78) + (t * (0.45 + h3 * 0.4) + s * 1.9).sin() * sp.p2;
                if sp.p1 > 0.0 { c.rgba(rgb, ba * (0.35 + 0.65 * (0.5 + 0.5 * (t * (0.85 + h3 * 1.1) + h1 * 14.0).sin()))); }
                let r = sp.sz0 + h3 * sp.dsz;
                if in_rrect(px, py, p, r + 2.0) { c.oval(px, py, r, r); }
            }
        }
        PKind::Star => {
            const PAL: [[f32; 3]; 3] = [[0.80, 0.90, 1.0], [1.0, 0.99, 0.95], [1.0, 0.91, 0.74]];
            for i in 0..sp.n {
                let s = i as f32;
                let (h1, h2, h3) = (hash12_cpu(s * 3.17, 7.13), hash12_cpu(s * 6.41, 29.9), hash12_cpu(s * 9.73, 61.3));
                let (sx, sy) = (p.x + 16.0 + (0.12 + h1 * 0.84) * (p.w - 32.0), p.y + 7.0 + h2 * (p.h * 0.78));
                let tw = 0.24 + 0.76 * (0.5 + 0.5 * (t * (sp.v0 + h3 * sp.dv) + h1 * 12.0).sin());
                let (col, maj) = (PAL[i % 3], i % 6 == 0);
                let (a, r) = (ba * tw * if maj { 1.0 } else { 0.72 }, if maj { 1.15 + h3 * 0.55 } else { sp.sz0 + h3 * sp.dsz });
                if maj { c.rgba(col, a * 0.24); c.oval(sx, sy, r * 2.8, r * 2.8); }
                c.rgba(col, a); c.oval(sx, sy, r, r);
                if maj && tw > 0.55 {
                    let arm = 2.4 + tw * 2.4;
                    c.rgba(col, a * 0.42); c.seg(sx - arm, sy, sx + arm, sy, sp.sw); c.seg(sx, sy - arm, sx, sy + arm, sp.sw);
                }
            }
        }
        PKind::Rain => {
            c.rgba(rgb, ba);
            let (ty, sx_span) = (p.h + 20.0, (p.w - sp.p2 * 2.0).max(1.0));
            for i in 0..sp.n {
                let s = (i + sp.seed) as f32;
                let (h1, h2) = (hash12_cpu(s * 3.71, 17.3), hash12_cpu(s * 7.13, 53.9));
                let prog = (t * (sp.v0 + h2 * sp.dv) + h1).fract();
                let (ry, rx, len) = (p.y - 13.0 + prog * ty, p.x + sp.p2 + h1 * sx_span - prog * ty * sp.p1, sp.sz0 + h2 * sp.dsz);
                if let Some((ax, ay, bx, by)) = clip_seg_rrect(rx, ry, rx - len * sp.p1, ry + len, p, 2.5) {
                    c.seg(ax, ay, bx, by, sp.sw);
                }
            }
        }
        PKind::Snow => {
            let (mut buf, mut n, pad, fq) = ([(0.0_f32, 0.0_f32, 0.0_f32); 24], 0usize, if sp.p2 > 0.0 { 6.0 } else { 4.0 }, if sp.p2 > 0.0 { 1.35 } else { 0.95 });
            for i in 0..sp.n.min(24) {
                let s = (i + sp.seed) as f32;
                let (h1, h2) = (hash12_cpu(s * 2.31, 17.7), hash12_cpu(s * 6.29, 53.3));
                let prog = (t * (sp.v0 + h2 * sp.dv) + h1).fract();
                let sx = p.x + 12.0 + h1 * (p.w - 24.0) - prog * sp.sw + (t * (fq + h2 * 0.85) + s * 2.1).sin() * sp.p1;
                let sy = p.y + 4.0 + prog * (p.h - 10.0);
                let r = sp.sz0 + h2 * sp.dsz;
                if in_rrect(sx, sy, p, pad + r) { buf[n] = (sx, sy, r); n += 1; }
            }
            if sp.p2 > 0.0 { c.rgba(rgb, ba * 0.30); for &(x, y, r) in &buf[..n] { c.oval(x, y, r * sp.p2, r * sp.p2); } }
            c.rgba(rgb, ba);
            let k = if sp.p2 > 0.0 { 0.88 } else { 1.0 };
            for &(x, y, r) in &buf[..n] { c.oval(x, y, r * k, r * k); }
        }
        PKind::Hail => {
            let (ty, sx_span) = (p.h + 24.0, (p.w - 16.0).max(1.0));
            let (mut buf, mut n) = ([(0.0_f32, 0.0_f32, 0.0_f32); 24], 0usize);
            c.rgba(c.rgb([0.74, 0.90, 1.0], [0.20, 0.44, 0.72]), ba * 0.48);
            for i in 0..sp.n.min(24) {
                let s = (i + sp.seed) as f32;
                let (h1, h2) = (hash12_cpu(s * 4.19, 23.1), hash12_cpu(s * 8.11, 61.7));
                let prog = (t * (sp.v0 + h2 * sp.dv) + h1).fract();
                let (hy, hx, r) = (p.y - 10.0 + prog * ty, p.x + 8.0 + h1 * sx_span - prog * ty * sp.p1, sp.sz0 + h2 * sp.dsz);
                if in_rrect(hx, hy, p, r + 3.0) {
                    if let Some((ax, ay, bx, by)) = clip_seg_rrect(hx + sp.p2 * sp.p1, hy - sp.p2, hx, hy, p, 2.5) {
                        c.seg(ax, ay, bx, by, sp.sw);
                    }
                    buf[n] = (hx, hy, r); n += 1;
                }
            }
            c.rgba(rgb, ba);
            for &(x, y, r) in &buf[..n] { c.oval(x, y, r, r * 0.86); }
            c.rgba([1.0; 3], (ba * 0.92).min(0.98));
            for &(x, y, r) in &buf[..n] { c.oval(x - r * 0.25, y - r * 0.25, r * 0.45, r * 0.45); }
        }
        PKind::Wind => {
            let sw = p.w + 90.0;
            for i in 0..sp.n {
                let s = (i + sp.seed) as f32;
                let (h1, h2, h3) = (hash12_cpu(s * 3.83, 19.7), hash12_cpu(s * 7.27, 43.1), hash12_cpu(s * 5.41, 89.3));
                let px = p.x + p.w + 45.0 - (h1 * sw + t * (sp.v0 + h3 * sp.dv)).rem_euclid(sw);
                let py = p.y + 8.0 + h2 * (p.h - 16.0);
                let len = sp.sz0 + h3 * sp.dsz;
                let env = (((px - p.x) / p.w.max(1.0)).clamp(0.0, 1.0) * PI).sin().clamp(0.0, 1.0);
                if env <= 0.05 { continue; }
                // 統一筆直高速橫吹氣流絲（頭尾漸細兩段，徹底杜絕彎折線頭感）
                let (xm, ym, x2, y2) = (px + len * 0.5, py - len * 0.5 * sp.p1, px + len, py - len * sp.p1);
                c.rgba(rgb, ba * env);
                if let Some((ax, ay, bx, by)) = clip_seg_rrect(px, py, xm, ym, p, 2.5) { c.seg(ax, ay, bx, by, sp.sw); }
                c.rgba(rgb, ba * env * 0.48);
                if let Some((ax, ay, bx, by)) = clip_seg_rrect(xm, ym, x2, y2, p, 2.5) { c.seg(ax, ay, bx, by, sp.sw * 0.65); }
            }
        }
    }
}

unsafe fn draw_meteors(c: &DrawCtx<'_>) {
    for (slot, (per, off)) in [(5.2_f32, 1.1_f32), (8.1_f32, 4.4_f32)].into_iter().enumerate() {
        let pt = (c.t + off) / per;
        let ph = pt.rem_euclid(1.0);
        if ph >= 0.13 { continue; }
        let (u, env, cyc) = (ph / 0.13, ((ph / 0.13) * PI).sin().clamp(0.0, 1.0), pt.floor());
        let (r1, r2) = (hash12_cpu(cyc + slot as f32 * 13.0, 41.7), hash12_cpu(cyc + slot as f32 * 29.0, 88.3));
        let (sx, sy, dx, dy) = (c.pill.x + c.pill.w * (0.56 + r1 * 0.34), c.pill.y + 8.0 + r2 * c.pill.h * 0.32, -78.0 - r2 * 38.0, 32.0 + r1 * 22.0);
        let (hx, hy, tu) = (sx + dx * u, sy + dy * u, (u - 0.36).max(0.0));
        let (tx, ty) = (sx + dx * tu, sy + dy * tu);
        for seg in 0..3 {
            let (f0, f1) = (seg as f32 / 3.0, (seg + 1) as f32 / 3.0);
            c.rgba([0.84, 0.93, 1.0], env * (0.12 + 0.24 * f1) * c.alpha);
            c.seg(tx + (hx - tx) * f0, ty + (hy - ty) * f0, tx + (hx - tx) * f1, ty + (hy - ty) * f1, 0.55 + f1 * 0.65);
        }
        c.rgba([1.0, 0.99, 0.97], env * 0.86 * c.alpha); c.oval(hx, hy, 1.35, 1.35);
    }
}

unsafe fn draw_storm_bolt(c: &DrawCtx<'_>) {
    let fl = storm_flash_pulse(c.t);
    if fl <= 0.22 { return; }
    let (bx, by) = (c.pill.x + c.pill.w * (0.58 + hash12_cpu((c.t / 5.4).floor(), 7.1) * 0.28), c.pill.y + 6.0);
    const MAIN: [(f32, f32); 6] = [(0.0, 0.0), (-7.0, 13.0), (-1.5, 16.0), (-10.5, 33.0), (-5.5, 36.0), (-14.0, 54.0)];
    const BR: [((f32, f32), (f32, f32), f32); 3] = [((-7.0, 13.0), (-16.0, 22.0), 0.62), ((-16.0, 22.0), (-21.0, 31.0), 0.62), ((-10.5, 33.0), (1.0, 44.0), 0.52)];
    for (rgb, am, wm) in [([0.70, 0.86, 1.0], 0.36, 3.8_f32), ([1.0, 0.99, 0.90], 0.85, 1.35)] {
        c.rgba(rgb, fl * am * c.alpha);
        for w in MAIN.windows(2) { c.seg(bx + w[0].0, by + w[0].1, bx + w[1].0, by + w[1].1, wm); }
        for &(p0, p1, k) in &BR { c.seg(bx + p0.0, by + p0.1, bx + p1.0, by + p1.1, wm * k); }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn draw_weather_foreground_vfx(
    dc: &ID2D1DeviceContext5, brush: &ID2D1SolidColorBrush, stroke: Option<&ID2D1StrokeStyle>,
    from: WeatherScene, to: WeatherScene, blend: f32, surface: WeatherSurfaceState,
    style: WeatherExpandedStyle, pill: Rect, is_dark: bool, alpha: f32, t: f32,
) {
    let ledges = collect_ui_ledges(style, pill);
    run_blended(from, to, blend, alpha, |sc, a| {
        if a <= 0.005 { return; }
        let c = DrawCtx { dc, brush, stroke, pill, is_dark, alpha: a, t };
        unsafe {
            match FG_SPECS[sc as usize] {
                FgKind::Sweep { dir, spd, hw, glint, rd, rl, ad, al } => {
                    let (rgb, ba) = (c.rgb(rd, rl), c.a(ad, al));
                    for (li, l) in ledges.iter().take(2).enumerate() {
                        let span = (l.x2 - l.x1).max(20.0);
                        if dir == 0.0 {
                            let (x0, x1) = (l.x1 + span * 0.52, l.x2 - 4.0);
                            if x1 > x0 { c.rgba(rgb, (0.55 + 0.45 * (t * spd + li as f32 * 1.7).sin()) * ba); c.seg(x0, l.y, x1, l.y, 0.9); }
                            continue;
                        }
                        let prog = (t * (spd + li as f32 * 0.04) + li as f32 * 0.40).fract();
                        let cx = if dir > 0.0 { l.x1 + prog * span } else { l.x2 - prog * span };
                        let half = if hw > 0.0 { hw } else { (span * 0.16).clamp(22.0, 48.0) };
                        let (x0, x1) = ((cx - half).max(l.x1), (cx + half).min(l.x2));
                        if x1 <= x0 + 4.0 { continue; }
                        let ga = (prog * PI).sin().clamp(0.0, 1.0) * ba;
                        c.rgba(rgb, ga); c.seg(x0, if dir < 0.0 { l.y - 0.5 } else { l.y }, x1, if dir < 0.0 { l.y - 0.5 } else { l.y }, if glint && l.top { 1.2 } else { 0.9 });
                        if glint { c.rgba([1.0; 3], ga * 1.2); c.oval(cx, l.y, 2.2, 0.85); }
                    }
                }
                FgKind::Beads { max_l, step, min_n, max_n, cut, rx0, drx, ay, spd, snow, rd, rl, ad, al } => {
                    let growth = if snow {
                        surface.snow_cover.clamp(0.18, 1.0)
                    } else if sc.is_precipitating_rain() {
                        surface.wetness.clamp(0.28, 1.0)
                    } else {
                        1.0
                    };
                    let (rgb, ba) = (c.rgb(rd, rl), c.a(ad, al) * (0.45 + 0.55 * growth));
                    for (li, l) in ledges[..max_l].iter().enumerate() {
                        let (span, cnt) = ((l.x2 - l.x1).max(20.0), (((l.x2 - l.x1).max(20.0) / step) as usize).clamp(min_n, max_n));
                        if snow {
                            draw_snow_mounds(&c, li, *l, cnt, cut, rx0, drx, spd, growth, rgb, ba, false);
                        } else {
                            for bi in 0..cnt {
                                let s = (li * 53 + bi * 17 + 7) as f32;
                                let (r1, r2) = (hash12_cpu(s, 12.98), hash12_cpu(s + 3.1, 78.23));
                                if r1 < cut { continue; }
                                let rx = (rx0 + r2 * drx) * (0.65 + 0.35 * growth);
                                c.rgba(rgb, (0.40 + 0.60 * (0.5 + 0.5 * (t * (spd + r2 * 0.9) + r1 * 6.28).sin())) * ba);
                                c.oval(l.x1 + ((bi as f32 + 0.15 + r1 * 0.70) / cnt as f32) * span, l.y - rx * ay * 0.4, rx, rx * ay);
                            }
                        }
                    }
                    if matches!(sc, WeatherScene::Rain | WeatherScene::Storm | WeatherScene::Snow
                        | WeatherScene::HeavyRain | WeatherScene::Sleet | WeatherScene::Hail | WeatherScene::Blizzard)
                    {
                        draw_fg_impacts(&c, &ledges, sc);
                    }
                }
            }
        }
    });

    if alpha > 0.008 && surface.has_residual_effects() {
        let c = DrawCtx { dc, brush, stroke, pill, is_dark, alpha, t };
        unsafe { draw_surface_transitions(&c, &ledges, from, to, blend, surface); }
    }
}

/// 共用批次積雪丘繪製（降雪漸積＋雪停融化共用，每條 ledge 僅 2 次 SetColor、零堆配置）。
#[allow(clippy::too_many_arguments)]
unsafe fn draw_snow_mounds(
    c: &DrawCtx<'_>, li: usize, l: UiLedge, cnt: usize, cut: f32,
    rx0: f32, drx: f32, spd: f32, growth: f32, rgb: [f32; 3], ba: f32, melting: bool,
) {
    let span = (l.x2 - l.x1).max(20.0);
    let (mut m, mut n) = ([(0.0_f32, 0.0_f32, 0.0_f32, 0.0_f32); 14], 0usize);
    for bi in 0..cnt.min(14) {
        let s = (li * 41 + bi * 13 + 5) as f32;
        let (r1, r2) = (hash12_cpu(s, 17.3), hash12_cpu(s + 9.1, 61.7));
        if r1 < cut { continue; }
        let pulse = if melting { 1.0 } else { 0.88 + 0.12 * (c.t * spd + r2 * 6.28).sin() };
        let rx = (rx0 + r2 * drx) * (if melting { 0.35 + 0.65 * growth } else { 0.55 + 0.45 * growth }) * pulse;
        let ry = if melting { (0.75 + r1 * 1.05) * growth } else { (if l.top { 1.3 + r1 * 1.1 } else { 1.1 + r1 * 0.9 }) * (0.35 + 0.65 * growth) };
        m[n] = (l.x1 + ((bi as f32 + 0.18 + r1 * 0.64) / cnt as f32) * span, if l.top { l.y + ry * 0.35 } else { l.y - ry * 0.35 }, rx, ry);
        n += 1;
    }
    if n == 0 { return; }
    c.rgba(c.rgb([0.56, 0.78, 0.96], [0.35, 0.62, 0.87]), c.a(0.28, 0.24) * growth);
    for &(mx, my, rx, ry) in &m[..n] { c.oval(mx, my + 0.40, rx * 1.05, ry); }
    c.rgba(rgb, ba);
    for &(mx, my, rx, ry) in &m[..n] { c.oval(mx, my, rx * 0.86, ry * 0.78); }
}

/// 繪製全 16 種天氣的物理地表累積與消散過渡（全批次 SetColor、零堆配置）。
unsafe fn draw_surface_transitions(c: &DrawCtx<'_>, ledges: &[UiLedge; 3], from: WeatherScene, active: WeatherScene, blend: f32, s: WeatherSurfaceState) {
    // 1. 積水帶（雨中增寬加深＋漣漪；雨停收縮變乾＋晴天蒸散微光）
    if s.wetness > 0.02 {
        let w = s.wetness.clamp(0.0, 1.0);
        let rain_now = active.is_precipitating_rain();
        let body_col = c.rgb([0.52, 0.74, 0.96], [0.18, 0.44, 0.72]);
        let glint_col = c.rgb([0.92, 0.97, 1.0], [0.76, 0.90, 1.0]);
        for (idx, l) in [ledges[1], ledges[2]].into_iter().enumerate() {
            let span = (l.x2 - l.x1).max(20.0);
            let puddles = if idx == 0 { 3usize } else { 4usize };
            let (mut pb, mut pn) = ([(0.0_f32, 0.0_f32, 0.0_f32, 0.0_f32, 0.0_f32); 4], 0usize);
            for pi in 0..puddles {
                let (pf, r1) = (pi as f32, hash12_cpu(pi as f32 * 7.3 + idx as f32 * 19.0, 31.7));
                let cx = l.x1 + ((pf + 0.25 + r1 * 0.50) / puddles as f32) * span;
                let rx = (span / puddles as f32) * (0.24 + 0.34 * w) * (0.80 + 0.35 * r1);
                let ry = (0.75 + 1.35 * w) * if idx == 1 { 1.15 } else { 0.85 };
                if rx >= 2.2 { pb[pn] = (cx, l.y - ry * 0.35, rx, ry, r1); pn += 1; }
            }
            if pn > 0 {
                c.rgba(body_col, c.a(0.28, 0.22) * w);
                for &(cx, py, rx, ry, _) in &pb[..pn] { c.oval(cx, py + 0.35, rx, ry); }
                for (pi, &(cx, py, rx, ry, r1)) in pb[..pn].iter().enumerate() {
                    let shim = 0.65 + 0.35 * (c.t * (1.2 + r1) + pi as f32 * 2.1).sin();
                    c.rgba(glint_col, c.a(0.46, 0.38) * w * shim);
                    c.oval(cx, py - 0.15, rx * 0.72, (ry * 0.42).max(0.45));
                    if rain_now {
                        let rp = (c.t * (0.95 + r1 * 0.65) + pi as f32 * 0.37).fract();
                        c.rgba(glint_col, (1.0 - rp) * c.a(0.36, 0.28) * w);
                        c.oval(cx + (r1 - 0.5) * rx * 0.4, py, (1.5 + rp * rx * 0.55).min(rx * 0.85), (0.35 + rp * 0.85).min(1.4));
                    }
                }
            }
            if s.evap_shimmer > 0.04 && idx == 1 {
                let ecol = c.rgb([0.96, 0.98, 1.0], [1.0, 0.98, 0.92]);
                for vi in 0..6 {
                    let (vf, r1) = (vi as f32, hash12_cpu(vi as f32 * 11.3, 47.9));
                    let ph = (c.t * (0.28 + r1 * 0.18) + r1 * 3.0).fract();
                    let (vx, vy, env) = (l.x1 + (0.12 + 0.76 * hash12_cpu(vf * 5.7, 83.1)) * span + (c.t * 1.1 + vf).sin() * 2.5, l.y - 2.0 - ph * 14.0, (ph * PI).sin());
                    if env > 0.08 && in_rrect(vx, vy, c.pill, 3.0) {
                        c.rgba(ecol, c.a(0.28, 0.22) * s.evap_shimmer * env);
                        c.oval(vx, vy, 1.6 + ph * 1.4, 0.85 + ph * 0.5);
                    }
                }
            }
        }
    }

    // 2. 雪停後殘留積雪慢慢融化（由原雪丘依 blend 平滑接棒，同網格參數避免雙層重影）＋ 融雪垂滴
    if !active.is_precipitating_snow() && s.snow_cover > 0.02 {
        let snow_handoff = if from != active && from.is_precipitating_snow() { blend } else { 1.0 };
        if snow_handoff > 0.01 {
            let sn = s.snow_cover.clamp(0.0, 1.0);
            let sc_ctx = DrawCtx { alpha: c.alpha * snow_handoff, ..*c };
            let (rgb, ba) = (sc_ctx.rgb([0.95, 0.98, 1.0], [0.96, 0.99, 1.0]), sc_ctx.a(0.56, 0.62) * sn);
            for (li, &l) in ledges.iter().enumerate() {
                let cnt = (((l.x2 - l.x1).max(20.0) / 22.0) as usize).clamp(4, 14);
                draw_snow_mounds(&sc_ctx, li, l, cnt, 0.24, 3.6, 5.2, 0.0, sn, rgb, ba, true);
            }
        }
    }
    if s.melt_drip > 0.05 {
        let (dr, dcol) = (s.melt_drip.clamp(0.0, 1.0), c.rgb([0.84, 0.94, 1.0], [0.16, 0.46, 0.74]));
        for (li, l) in ledges.iter().take(2).enumerate() {
            let span = (l.x2 - l.x1).max(20.0);
            for di in 0..4 {
                let df = (li * 17 + di * 7 + 3) as f32;
                let r1 = hash12_cpu(df, 59.3);
                let ph = (c.t * (0.42 + r1 * 0.22) + r1 * 4.0).fract();
                let dx = l.x1 + (0.10 + 0.80 * hash12_cpu(df + 2.3, 19.1)) * span;
                if ph < 0.55 {
                    let g = ph / 0.55;
                    let r = 0.65 + g * 0.85;
                    c.rgba(dcol, c.a(0.62, 0.54) * dr * g);
                    c.oval(dx, l.y + r * 0.9, r * 0.78, r * 1.15);
                } else {
                    let (u, dy) = ((ph - 0.55) / 0.45, l.y + 1.5 + ((ph - 0.55) / 0.45).powi(2) * 18.0);
                    if in_rrect(dx, dy, c.pill, 2.5) { c.rgba(dcol, (1.0 - u) * c.a(0.66, 0.56) * dr); c.oval(dx, dy, 0.90, 1.45); }
                }
            }
        }
    }

    // 3. 冰雹碎冰／凍雨薄冰（批次 2 次 SetColor）
    if s.ice_cover > 0.02 {
        let (ic, l) = (s.ice_cover.clamp(0.0, 1.0), ledges[2]);
        let span = (l.x2 - l.x1).max(20.0);
        let (mut ib, mut n) = ([(0.0_f32, 0.0_f32); 10], 0usize);
        for ii in 0..10 {
            let f = ii as f32;
            let (r1, r2) = (hash12_cpu(f * 6.7, 29.3), hash12_cpu(f * 13.1, 71.9));
            let (ix, r) = (l.x1 + (0.06 + 0.88 * ((f + r1 * 0.6) / 10.0)) * span, (0.95 + r2 * 1.25) * (0.35 + 0.65 * ic));
            if r >= 0.45 && in_rrect(ix, l.y - r * 0.5, c.pill, 2.0) { ib[n] = (ix, r); n += 1; }
        }
        if n > 0 {
            c.rgba(c.rgb([0.76, 0.92, 1.0], [0.28, 0.54, 0.82]), c.a(0.58, 0.46) * ic);
            for &(ix, r) in &ib[..n] { c.oval(ix, l.y - r * 0.45, r * 1.15, r * 0.72); }
            c.rgba([1.0; 3], c.a(0.76, 0.66) * ic);
            for &(ix, r) in &ib[..n] { c.oval(ix - r * 0.25, l.y - r * 0.65, r * 0.45, r * 0.32); }
        }
    }

    // 4. 沙塵暴／霧霾底緣積沙（單次 SetColor）
    if s.dust_cover > 0.02 {
        let (du, l) = (s.dust_cover.clamp(0.0, 1.0), ledges[2]);
        let span = (l.x2 - l.x1).max(20.0);
        c.rgba(c.rgb([0.92, 0.72, 0.42], [0.66, 0.44, 0.18]), c.a(0.32, 0.26) * du);
        for di in 0..6 {
            let (f, r1) = (di as f32, hash12_cpu(di as f32 * 9.3, 41.1));
            let ry = (0.7 + 1.1 * du) * (0.7 + 0.5 * r1);
            c.oval(l.x1 + ((f + 0.2 + r1 * 0.6) / 6.0) * span, l.y - ry * 0.35, (span / 6.0) * (0.28 + 0.30 * du), ry);
        }
    }
}

unsafe fn draw_fg_impacts(c: &DrawCtx<'_>, ledges: &[UiLedge], sc: WeatherScene) {
    let is_snow = matches!(sc, WeatherScene::Snow | WeatherScene::Blizzard);
    let is_blizzard = sc == WeatherScene::Blizzard;
    let is_hail = sc == WeatherScene::Hail;
    let is_heavy = matches!(sc, WeatherScene::Storm | WeatherScene::HeavyRain);
    let rgb = if is_snow || is_hail { c.rgb([0.96, 0.99, 1.0], [0.96, 0.99, 1.0]) } else { c.rgb([0.92, 0.96, 1.0], [0.14, 0.42, 0.68]) };
    let (boost, slope) = match sc {
        WeatherScene::HeavyRain => (1.42, 0.26),
        WeatherScene::Storm => (1.24, 0.21),
        WeatherScene::Hail => (1.35, 0.24),
        WeatherScene::Sleet => (1.08, 0.20),
        _ => (1.0, 0.16),
    };
    for (li, l) in ledges.iter().enumerate() {
        let span = (l.x2 - l.x1).max(20.0);
        let slots = if is_blizzard { 8 } else if is_snow { 5 } else if is_hail { l.rain_slots } else { l.rain_slots + if is_heavy { 4 } else { 0 } };
        for si in 0..slots {
            let s = (li * 101 + si * 29 + 3) as f32;
            let (h1, h2, h3) = (hash12_cpu(s, 19.19), hash12_cpu(s + 4.1, 47.37), hash12_cpu(s + 8.3, 83.71));
            let dur = if is_snow { (1.65 + h2 * 1.1) / if is_blizzard { 1.45 } else { 1.0 } } else { (0.62 + h2 * 0.46) / boost };
            let cyc_t = (c.t / dur) + h1 * 10.0;
            let ph = cyc_t.fract();
            let hx = l.x1 + 8.0 + hash12_cpu(cyc_t.floor() + if is_snow { s } else { 0.0 }, s * 1.7 + 31.1) * (span - 16.0).max(4.0);
            if is_snow || (sc == WeatherScene::Sleet && si % 3 == 0) {
                if ph > 0.38 { continue; }
                let (u, dir_y, wind_x) = (ph / 0.38, if l.top { 1.0 } else { -1.0 }, if is_blizzard { -9.0 } else { 0.0 });
                let r = (1.05 - u * 0.55).max(0.45);
                c.rgba(rgb, (1.0 - u) * (1.0 - u) * if is_blizzard { 0.70 } else { 0.55 } * c.alpha);
                for k in -1..=1 {
                    let kf = k as f32;
                    let py = l.y + dir_y * (2.5 + (1.0 - kf.abs() * 0.35) * 4.0) * u;
                    if py >= c.pill.y + 1.0 && py <= c.pill.y + c.pill.h - 1.0 { c.oval(hx + (kf * (4.2 + h1 * 3.0) + wind_x) * u, py, r, r); }
                }
            } else if l.incoming && ph < 0.34 {
                if li == 2 { continue; }
                let p = ph / 0.34;
                let tip_y = l.y - (1.0 - p) * (l.y - c.pill.y).clamp(16.0, 48.0);
                let (tip_x, tail_y) = (hx + (l.y - tip_y) * slope, (tip_y - (8.5 + h3 * 5.0)).max(c.pill.y + 1.0));
                if let Some((ax, ay, bx, by)) = clip_seg_rrect(tip_x + (tip_y - tail_y) * slope, tail_y, tip_x, tip_y, c.pill, 2.5) {
                    c.rgba(rgb, (0.18 + 0.24 * p) * c.alpha);
                    c.seg(ax, ay, bx, by, if is_hail { 1.20 } else { 0.90 });
                    if is_hail && in_rrect(bx, by, c.pill, 3.0) { c.rgba([1.0; 3], (0.58 + 0.32 * p) * c.alpha); c.oval(bx, by, 1.85, 1.72); }
                }
            } else if (0.34..0.76).contains(&ph) {
                let u = (ph - 0.34) / 0.42;
                let bot_scale = if li == 2 { 0.36 } else { 1.0 };
                let bot_dim = if li == 2 { 0.52 } else { 1.0 };
                if is_hail {
                    if u < 0.38 && in_rrect(hx, l.y - 0.6, c.pill, 2.5) { let cu = u / 0.38; c.rgba([0.92, 0.98, 1.0], (1.0 - cu) * 0.84 * bot_dim * c.alpha); c.oval(hx, l.y - 0.6, 1.4 + cu * 3.6, 0.75 + cu * 0.60); }
                    let dir = if h1 > 0.5 { 1.0 } else { -1.0 };
                    let (bx, by) = (hx + dir * (10.5 + h2 * 8.5) * u, l.y + if l.top { (8.0 * u + 12.0 * u * u).max(0.5) } else { (-(18.0 + h3 * 6.5) * u + 22.0 * u * u) * bot_scale });
                    if in_rrect(bx, by, c.pill, 3.0) {
                        let a = (1.0 - u) * 0.88 * bot_dim * c.alpha;
                        c.rgba([0.84, 0.94, 1.0], a); c.oval(bx, by, 1.95 * (1.0 - u * 0.35), 1.80 * (1.0 - u * 0.35));
                        c.rgba([1.0; 3], a); c.oval(bx - 0.35, by - 0.35, 0.80, 0.80);
                    }
                    continue;
                }
                if u < 0.45 && in_rrect(hx, l.y - 0.6, c.pill, 2.5) { let cu = u / 0.45; c.rgba(rgb, (1.0 - cu) * 0.55 * bot_dim * c.alpha); c.oval(hx, l.y - 0.6, 1.0 + cu * 2.4, 0.55 + cu * 0.40); }
                let dy = |vy: f32, su: f32| if l.top { (vy * 0.45 * su + 7.0 * su * su).max(0.4) } else { (-vy * su + 14.0 * su * su) * bot_scale };
                let pa = (1.0 - u) * (1.0 - u) * 0.64 * bot_dim * c.alpha;
                c.rgba(rgb, pa);
                let (mut tr, mut nt) = ([(0.0_f32, 0.0_f32, 0.0_f32, 0.0_f32); 2], 0usize);
                for &(vx, vy, rad) in [(-6.8 - h2 * 3.8, 10.5 + h3 * 4.5, 1.05_f32), (6.4 + h3 * 3.8, 10.2 + h2 * 4.2, 1.0), (-2.6 - h1 * 2.5, 13.5 + h2 * 4.0, 0.8), (2.8 + h2 * 2.4, 12.0 + h1 * 3.5, 0.78)].iter().take(if h3 > 0.45 { 4 } else { 3 }) {
                    let (px, py) = (hx + vx * u, l.y + dy(vy, u));
                    if !in_rrect(px, py, c.pill, 2.5) { continue; }
                    let r = (rad * (0.55 + 0.45 * (1.0 - u))).max(0.45);
                    c.oval(px, py, r, r);
                    if u < 0.52 && rad > 0.9 && nt < 2 { let up = (u - 0.10).max(0.0); tr[nt] = (hx + vx * up, l.y + dy(vy, up), px, py); nt += 1; }
                }
                if nt > 0 { c.rgba(rgb, pa * 0.50); for &(x0, y0, x1, y1) in &tr[..nt] { if let Some((ax, ay, bx, by)) = clip_seg_rrect(x0, y0, x1, y1, c.pill, 2.5) { c.seg(ax, ay, bx, by, 0.70); } } }
            }
        }
    }
}
