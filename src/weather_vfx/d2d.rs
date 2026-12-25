//! 資料驅動 Direct2D 雙層天氣動態引擎（零堆配置、棧分桶批次 SetColor、平滑交叉淡化，支援全 16 場景）。

use std::f32::consts::PI;
use windows::Win32::Graphics::Direct2D::{Common::{D2D1_COLOR_F, D2D_POINT_2F}, ID2D1DeviceContext5, ID2D1SolidColorBrush, ID2D1StrokeStyle, D2D1_ELLIPSE};
use crate::{island::renderer::Rect, weather::WeatherExpandedStyle};
use super::{fold_anim_time, hash12_cpu, storm_flash_pulse, WeatherEnv, WeatherScene, WeatherSeam, WeatherSurfaceState};

struct DrawCtx<'a> {
    dc: &'a ID2D1DeviceContext5, brush: &'a ID2D1SolidColorBrush, stroke: Option<&'a ID2D1StrokeStyle>,
    pill: Rect, corner_r: f32, seam: WeatherSeam, env: WeatherEnv, is_dark: bool, alpha: f32, t: f32, perf_mode: bool,
}
impl<'a> DrawCtx<'a> {
    #[inline] unsafe fn rgba(&self, c: [f32; 3], a: f32) { self.brush.SetColor(&D2D1_COLOR_F { r: c[0], g: c[1], b: c[2], a }); }
    #[inline] unsafe fn oval(&self, x: f32, y: f32, rx: f32, ry: f32) { self.dc.FillEllipse(&D2D1_ELLIPSE { point: D2D_POINT_2F { x, y }, radiusX: rx, radiusY: ry }, self.brush); }
    #[inline] unsafe fn seg(&self, x0: f32, y0: f32, x1: f32, y1: f32, w: f32) { self.dc.DrawLine(D2D_POINT_2F { x: x0, y: y0 }, D2D_POINT_2F { x: x1, y: y1 }, self.brush, w, self.stroke); }
    #[inline] fn rgb(&self, d: [f32; 3], l: [f32; 3]) -> [f32; 3] { if self.is_dark { d } else { l } }
    #[inline] fn a(&self, d: f32, l: f32) -> f32 { (if self.is_dark { d } else { l }) * self.alpha }
    #[inline] fn in_pill(&self, x: f32, y: f32, pad: f32) -> bool { in_rrect(x, y, self.pill, self.corner_r, pad) }
    #[inline] fn clip_seg(&self, x0: f32, y0: f32, x1: f32, y1: f32, pad: f32) -> Option<(f32, f32, f32, f32)> { clip_seg_rrect(x0, y0, x1, y1, self.pill, self.corner_r, pad) }
    #[inline] fn count(&self, n: usize) -> usize { if self.perf_mode { (n / 2).max(4).min(n) } else { n } }
    #[inline] fn seam_fade(&self, y: f32) -> f32 { seam_edge_fade(self.seam, self.pill, y) }
    #[inline] fn skip_ledge(&self, l: &UiLedge) -> bool { ledge_on_seam(self.seam, l, self.pill) }
}

/// 接缝内侧 2..28dp 平滑淡入曲线，避免雨雪风粒子在中缝被一刀切断。
#[inline] fn seam_edge_fade(seam: WeatherSeam, p: Rect, y: f32) -> f32 {
    let dy = match seam {
        WeatherSeam::None => return 1.0,
        WeatherSeam::Top => y - p.y,
        WeatherSeam::Bottom => (p.y + p.h) - y,
    };
    let t = ((dy - 2.0) / 26.0).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}
#[inline] fn ledge_on_seam(seam: WeatherSeam, l: &UiLedge, p: Rect) -> bool {
    match seam {
        WeatherSeam::None => false,
        WeatherSeam::Top => l.top,
        WeatherSeam::Bottom => (p.y + p.h - l.y).abs() <= 8.0,
    }
}
#[inline] fn seam_tier4(u: f32) -> usize { if u < 0.30 { 0 } else if u < 0.62 { 1 } else if u < 0.90 { 2 } else { 3 } }

/// 共用零堆配置棧分桶緩衝：將逐粒子 COM `SetColor` 壓縮為每桶 1 次呼叫。
struct BucketBuf<T: Copy, const N: usize, const K: usize> { items: [(T, u8); N], len: usize, has: [bool; K] }
impl<T: Copy + Default, const N: usize, const K: usize> Default for BucketBuf<T, N, K> {
    #[inline] fn default() -> Self { Self { items: [(T::default(), 0); N], len: 0, has: [false; K] } }
}
impl<T: Copy, const N: usize, const K: usize> BucketBuf<T, N, K> {
    #[inline] fn push(&mut self, v: T, k: usize) { if self.len < N && k < K { self.has[k] = true; self.items[self.len] = (v, k as u8); self.len += 1; } }
    #[inline] unsafe fn flush(&self, mut set_bucket: impl FnMut(usize), mut draw: impl FnMut(T)) {
        for k in 0..K { if self.has[k] { set_bucket(k); for &(v, ik) in &self.items[..self.len] { if ik as usize == k { draw(v); } } } }
    }
}

#[inline] fn alpha_bucket(u: f32) -> usize { if u < 0.34 { 0 } else if u < 0.67 { 1 } else { 2 } }
#[inline] fn in_rrect(x: f32, y: f32, p: Rect, corner_r: f32, pad: f32) -> bool {
    let (hx, hy) = (p.w * 0.5, p.h * 0.5);
    let r = corner_r.max(0.0).min(hx).min(hy);
    let (qx, qy) = ((x - (p.x + hx)).abs() - (hx - r), (y - (p.y + hy)).abs() - (hy - r));
    qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r <= -pad
}
/// 4 次輕量二分逼近圓角內側端點，消除斜雨絲／風線在圓角處突跳。
#[inline] fn bisect_rrect(ox: f32, oy: f32, ix: f32, iy: f32, p: Rect, corner_r: f32, pad: f32) -> (f32, f32) {
    let (mut lo, mut hi) = (0.0_f32, 1.0_f32);
    for _ in 0..4 { let m = 0.5 * (lo + hi); if in_rrect(ox + (ix - ox) * m, oy + (iy - oy) * m, p, corner_r, pad) { hi = m; } else { lo = m; } }
    (ox + (ix - ox) * hi, oy + (iy - oy) * hi)
}
#[inline] fn clip_seg_rrect(x0: f32, y0: f32, x1: f32, y1: f32, p: Rect, corner_r: f32, pad: f32) -> Option<(f32, f32, f32, f32)> {
    let (mut t0, mut t1, dx, dy) = (0.0_f32, 1.0_f32, x1 - x0, y1 - y0);
    for &(pv, qv) in &[(-dx, x0 - (p.x + pad)), (dx, (p.x + p.w - pad) - x0), (-dy, y0 - (p.y + pad)), (dy, (p.y + p.h - pad) - y0)] {
        if pv.abs() < 1e-6 { if qv < 0.0 { return None; } }
        else { let u = qv / pv; if pv < 0.0 { t0 = t0.max(u); } else { t1 = t1.min(u); } if t0 > t1 { return None; } }
    }
    let (mut ax, mut ay, mut bx, mut by) = (x0 + dx * t0, y0 + dy * t0, x0 + dx * t1, y0 + dy * t1);
    match (in_rrect(ax, ay, p, corner_r, pad), in_rrect(bx, by, p, corner_r, pad)) {
        (false, false) => {
            let (mx, my) = ((ax + bx) * 0.5, (ay + by) * 0.5);
            if !in_rrect(mx, my, p, corner_r, pad) { return None; }
            (ax, ay) = bisect_rrect(ax, ay, mx, my, p, corner_r, pad); (bx, by) = bisect_rrect(bx, by, mx, my, p, corner_r, pad);
        }
        (false, true) => (ax, ay) = bisect_rrect(ax, ay, bx, by, p, corner_r, pad),
        (true, false) => (bx, by) = bisect_rrect(bx, by, ax, ay, p, corner_r, pad),
        (true, true) => {}
    }
    ((bx - ax).hypot(by - ay) >= 1.2).then_some((ax, ay, bx, by))
}

/// 天氣展開卡片三條橫向停靠線 Y 座標（頂緣、主分隔線、底緣／詳細樣式右欄中線），與 `widgets.rs` 共用單一真相。
#[inline] pub(crate) fn weather_card_ledge_ys(style: WeatherExpandedStyle, p: Rect) -> (f32, f32, f32) {
    match style { WeatherExpandedStyle::Atmosphere => (p.y + 1.3, p.y + 72.0, p.y + p.h - 2.0), WeatherExpandedStyle::Hourly => (p.y + 1.3, p.y + 44.5, p.y + p.h - 2.0), WeatherExpandedStyle::Detailed => (p.y + 1.3, p.y + 41.0, p.y + 87.0) }
}
#[derive(Debug, Clone, Copy)]
pub(crate) struct UiLedge { pub x1: f32, pub x2: f32, pub y: f32, pub rain_slots: usize, pub incoming: bool, pub top: bool }
pub(crate) fn collect_ui_ledges(style: WeatherExpandedStyle, p: Rect) -> [UiLedge; 3] {
    let (pad, (top_y, mid_y, bot_y)) = (14.0, weather_card_ledge_ys(style, p));
    let mk = |x1, x2, y, rain_slots, incoming, top| UiLedge { x1, x2, y, rain_slots, incoming, top };
    let (ms, bx1, bx2, bs) = match style {
        WeatherExpandedStyle::Atmosphere => (10, p.x + 28.0, p.x + p.w - 28.0, 7),
        WeatherExpandedStyle::Hourly => (11, p.x + 28.0, p.x + p.w - 28.0, 6),
        WeatherExpandedStyle::Detailed => (10, p.x + pad + ((p.w - pad * 2.0).max(160.0) * 0.36).clamp(92.0, 128.0) + 18.0, p.x + p.w - pad, 6),
    };
    [mk(p.x + 26.0, p.x + p.w - 26.0, top_y, 12, false, true), mk(p.x + pad, p.x + p.w - pad, mid_y, ms, true, false), mk(bx1, bx2, bot_y, bs, true, false)]
}

#[derive(Clone, Copy)] enum PKind { Drift, Star, Rain, Snow, Hail, Wind }
#[derive(Clone, Copy)]
struct PSpec { k: PKind, n: usize, seed: usize, v0: f32, dv: f32, sz0: f32, dsz: f32, p1: f32, p2: f32, sw: f32, rd: [f32; 3], rl: [f32; 3], ad: f32, al: f32 }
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
    &[ps(PKind::Drift, 22, 7, 2.2, 3.2, 0.80, 0.85, 1.0, 3.2, 0.0, [0.95,0.84,0.56], [0.58,0.44,0.22], 0.26, 0.20)],
    &[ps(PKind::Wind, 20, 11, 185.0, 90.0, 20.0, 24.0, 0.18, 0.0, 0.85, [0.98,0.78,0.46], [0.64,0.38,0.14], 0.28, 0.22),
      ps(PKind::Wind, 12, 39, 240.0, 105.0, 30.0, 28.0, 0.20, 0.0, 1.05, [1.00,0.84,0.54], [0.60,0.36,0.14], 0.34, 0.26),
      ps(PKind::Drift, 22, 41, 110.0, 75.0, 0.45, 0.40, 0.0, 1.4, 0.0, [1.00,0.84,0.54], [0.60,0.36,0.14], 0.32, 0.24)],
    &[ps(PKind::Rain, 28, 0, 1.75, 0.60, 12.5, 8.5, 0.26, 6.0, 0.90, [0.74,0.86,0.98], [0.16,0.34,0.54], 0.20, 0.18),
      ps(PKind::Rain, 18, 43, 2.25, 0.70, 16.0, 9.5, 0.26, 10.0, 1.20, [0.86,0.94,1.0], [0.12,0.38,0.64], 0.30, 0.26)],
    &[ps(PKind::Rain, 18, 5, 1.48, 0.55, 10.5, 6.5, 0.20, 8.0, 0.90, [0.78,0.90,1.0], [0.18,0.42,0.66], 0.22, 0.20),
      ps(PKind::Snow, 18, 29, 0.28, 0.14, 1.05, 0.85, 6.5, 1.65, 22.0, [0.92,0.98,1.0], [0.30,0.58,0.84], 0.50, 0.38)],
    &[ps(PKind::Hail, 20, 3, 1.85, 0.65, 1.55, 0.90, 0.24, 9.5, 1.05, [0.88,0.95,1.0], [0.24,0.42,0.66], 0.56, 0.46),
      ps(PKind::Hail, 14, 31, 2.30, 0.75, 2.35, 1.15, 0.24, 13.5, 1.40, [0.97,0.99,1.0], [0.18,0.40,0.68], 0.86, 0.72)],
    &[ps(PKind::Snow, 24, 9, 0.26, 0.14, 1.00, 0.75, 9.5, 0.0, 38.0, [0.92,0.97,1.0], [0.28,0.56,0.84], 0.34, 0.26),
      ps(PKind::Snow, 22, 47, 0.38, 0.18, 1.55, 1.10, 12.0, 1.90, 54.0, [0.96,0.99,1.0], [0.24,0.52,0.82], 0.58, 0.46),
      ps(PKind::Wind, 10, 61, 155.0, 70.0, 28.0, 26.0, 0.24, 0.0, 0.90, [0.94,0.98,1.0], [0.34,0.58,0.84], 0.16, 0.14)],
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
    FgKind::Sweep { dir: 1.0, spd: 0.09, hw: 32.0, glint: false, rd: [0.94,0.82,0.56], rl: [0.54,0.42,0.22], ad: 0.22, al: 0.16 },
    FgKind::Sweep { dir: -1.0, spd: 0.52, hw: 38.0, glint: true, rd: [1.00,0.80,0.44], rl: [0.68,0.40,0.14], ad: 0.36, al: 0.28 },
    FgKind::Beads { max_l: 3, step: 16.0, min_n: 6, max_n: 18, cut: 0.22, rx0: 1.00, drx: 0.85, ay: 0.68, spd: 1.55, snow: false, rd: [0.92,0.97,1.0], rl: [0.12,0.40,0.68], ad: 0.46, al: 0.46 },
    FgKind::Beads { max_l: 3, step: 20.0, min_n: 5, max_n: 14, cut: 0.28, rx0: 1.00, drx: 0.85, ay: 0.60, spd: 1.05, snow: false, rd: [0.88,0.96,1.0], rl: [0.20,0.48,0.74], ad: 0.42, al: 0.40 },
    FgKind::Beads { max_l: 3, step: 24.0, min_n: 4, max_n: 12, cut: 0.36, rx0: 1.25, drx: 0.95, ay: 0.78, spd: 1.40, snow: false, rd: [0.94,0.98,1.0], rl: [0.22,0.44,0.72], ad: 0.56, al: 0.48 },
    FgKind::Beads { max_l: 3, step: 22.0, min_n: 5, max_n: 12, cut: 0.28, rx0: 3.4, drx: 4.4, ay: 0.22, spd: 0.60, snow: true, rd: [0.95,0.98,1.0], rl: [0.96,0.99,1.0], ad: 0.44, al: 0.52 },
    FgKind::Sweep { dir: -1.0, spd: 0.68, hw: 44.0, glint: true, rd: [0.86,0.97,1.0], rl: [0.18,0.48,0.68], ad: 0.36, al: 0.28 },
];

#[inline] fn run_blended(from: WeatherScene, to: WeatherScene, blend: f32, alpha: f32, mut f: impl FnMut(WeatherScene, f32)) {
    if alpha <= 0.005 { return; }
    if from == to || blend >= 0.995 { f(to, alpha); } else { f(from, alpha * (1.0 - blend)); f(to, alpha * blend); }
}
#[inline] fn sloped_span(p: Rect, pad_x: f32, ty: f32, raw_slope: f32) -> (f32, f32, f32) {
    let slope = raw_slope.clamp(-0.55, 0.55);
    (slope, (p.w - pad_x * 2.0).max(1.0) + ty * slope.abs(), p.x + pad_x - (ty * slope).max(0.0))
}

#[allow(clippy::too_many_arguments)]
pub fn draw_weather_background_vfx(
    dc: &ID2D1DeviceContext5, brush: &ID2D1SolidColorBrush, stroke: Option<&ID2D1StrokeStyle>,
    from: WeatherScene, to: WeatherScene, blend: f32, surface: WeatherSurfaceState,
    env: WeatherEnv, pill: Rect, corner_r: f32, seam: WeatherSeam, is_dark: bool, alpha: f32, t: f32, perf_mode: bool,
) {
    let (t, mut bolt_a) = (fold_anim_time(t), 0.0_f32);
    let mk = |a| DrawCtx { dc, brush, stroke, pill, corner_r, seam, env, is_dark, alpha: a, t, perf_mode };
    run_blended(from, to, blend, alpha, |sc, a| {
        if a <= 0.005 { return; }
        let c = mk(a);
        unsafe { for sp in BG_SPECS[sc as usize] { draw_particles(&c, sp); } if sc == WeatherScene::ClearNight { draw_meteors(&c); } }
        if sc == WeatherScene::Storm || (sc == to && env.has_thunder) { bolt_a += a; }
    });
    if bolt_a > 0.005 { unsafe { draw_storm_bolt(&mk(bolt_a)); } }
    let we = surface.wind_energy();
    let linger_a = alpha * we * 0.65 * ((we - 0.12) / 0.35).clamp(0.0, 1.0)
        * if from != to && matches!(from, WeatherScene::Windy | WeatherScene::Sandstorm | WeatherScene::Blizzard) { blend } else { 1.0 };
    if linger_a > 0.005 && !matches!(to, WeatherScene::Windy | WeatherScene::Sandstorm | WeatherScene::Blizzard) {
        let lw = ps(PKind::Wind, 8, 73, 125.0, 55.0, 18.0, 18.0, 0.18, 0.0, 0.75, [0.86,0.94,1.0], [0.22,0.44,0.62], 0.22, 0.18);
        unsafe { draw_particles(&mk(linger_a), &lw); }
    }
}

unsafe fn draw_particles(c: &DrawCtx<'_>, sp: &PSpec) {
    let (p, t, rgb, ba, count) = (c.pill, c.t, c.rgb(sp.rd, sp.rl), c.a(sp.ad, sp.al), c.count(sp.n));
    match sp.k {
        PKind::Drift => {
            let use_buckets = sp.p1 > 0.0 || c.seam != WeatherSeam::None;
            let (sw, ox, mut buf) = ((p.w - if sp.p1 > 0.0 { 36.0 } else { 0.0 }).max(1.0), if sp.p1 > 0.0 { 18.0 } else { 0.0 }, BucketBuf::<(f32, f32, f32), 24, 3>::default());
            if !use_buckets { c.rgba(rgb, ba); }
            for i in 0..count.min(24) {
                let s = (i + sp.seed) as f32;
                let (h1, h2, h3) = (hash12_cpu(s * 5.17, 13.7), hash12_cpu(s * 8.43, 41.9), hash12_cpu(s * 3.91, 79.3));
                let (px, py, r) = (p.x + ox + (h1 * sw + t * (sp.v0 + h3 * sp.dv) * c.env.wind_vec).rem_euclid(sw), p.y + 10.0 + h2 * (p.h * 0.78) + (t * (0.45 + h3 * 0.4) + s * 1.9).sin() * sp.p2, sp.sz0 + h3 * sp.dsz);
                if !c.in_pill(px, py, r + 2.0) { continue; }
                let sf = c.seam_fade(py);
                if sf <= 0.04 { continue; }
                if !use_buckets { c.oval(px, py, r, r); }
                else {
                    let u = if sp.p1 > 0.0 { (0.5 + 0.5 * (t * (0.85 + h3 * 1.1) + h1 * 14.0).sin()) * sf } else { sf };
                    buf.push((px, py, r), alpha_bucket(u));
                }
            }
            if use_buckets { buf.flush(|k| c.rgba(rgb, ba * [0.38, 0.68, 0.96][k]), |(x, y, r)| c.oval(x, y, r, r)); }
        }
        PKind::Star => {
            const PAL: [[f32; 3]; 3] = [[0.80, 0.90, 1.0], [1.0, 0.99, 0.95], [1.0, 0.91, 0.74]];
            let (mut cores, mut majs): (BucketBuf<(f32, f32, f32), 28, 9>, BucketBuf<(f32, f32, f32, f32), 6, 3>) = Default::default();
            for i in 0..count.min(28) {
                let s = i as f32;
                let (h1, h2, h3) = (hash12_cpu(s * 3.17, 7.13), hash12_cpu(s * 6.41, 29.9), hash12_cpu(s * 9.73, 61.3));
                let (sx, sy, tw, col, maj) = (p.x + 16.0 + (0.12 + h1 * 0.84) * (p.w - 32.0), p.y + 7.0 + h2 * (p.h * 0.78), 0.24 + 0.76 * (0.5 + 0.5 * (t * (sp.v0 + h3 * sp.dv) + h1 * 12.0).sin()), i % 3, i % 6 == 0);
                let r = if maj { 1.15 + h3 * 0.55 } else { sp.sz0 + h3 * sp.dsz };
                let sf = c.seam_fade(sy);
                if sf <= 0.04 || !c.in_pill(sx, sy, r + 2.0) { continue; }
                cores.push((sx, sy, r), col * 3 + alpha_bucket((tw * sf * if maj { 1.0 } else { 0.72 }).clamp(0.0, 1.0)));
                if maj && sf > 0.35 { majs.push((sx, sy, r * 2.8, if tw > 0.55 { 2.4 + tw * 2.4 } else { 0.0 }), col); }
            }
            majs.flush(|col| c.rgba(PAL[col], ba * 0.18), |(x, y, hr, _)| c.oval(x, y, hr, hr));
            cores.flush(|k| c.rgba(PAL[k / 3], ba * [0.28, 0.56, 0.88][k % 3]), |(x, y, r)| c.oval(x, y, r, r));
            majs.flush(|col| c.rgba(PAL[col], ba * 0.34), |(x, y, _, a)| if a > 0.0 { c.seg(x - a, y, x + a, y, sp.sw); c.seg(x, y - a, x, y + a, sp.sw); });
        }
        PKind::Rain => {
            let (ty, (slope, span_x, x_base)) = (p.h + 20.0, sloped_span(p, sp.p2, p.h + 20.0, sp.p1 * c.env.wind_vec));
            if c.seam == WeatherSeam::None {
                c.rgba(rgb, ba);
                for i in 0..count {
                    let (h1, h2) = (hash12_cpu((i + sp.seed) as f32 * 3.71, 17.3), hash12_cpu((i + sp.seed) as f32 * 7.13, 53.9));
                    let prog = (t * (sp.v0 + h2 * sp.dv) + h1).fract();
                    let (ry, rx, len) = (p.y - 13.0 + prog * ty, x_base + h1 * span_x + prog * ty * slope, sp.sz0 + h2 * sp.dsz);
                    if let Some((ax, ay, bx, by)) = c.clip_seg(rx, ry, rx + len * slope, ry + len, 2.5) { c.seg(ax, ay, bx, by, sp.sw); }
                }
            } else {
                // 跨越接缝过渡带的雨丝自动拆为淡入段，消除中缝处垂直截断感。
                let mut segs: BucketBuf<(f32, f32, f32, f32), 64, 4> = BucketBuf::default();
                for i in 0..count {
                    let (h1, h2) = (hash12_cpu((i + sp.seed) as f32 * 3.71, 17.3), hash12_cpu((i + sp.seed) as f32 * 7.13, 53.9));
                    let prog = (t * (sp.v0 + h2 * sp.dv) + h1).fract();
                    let (ry, rx, len) = (p.y - 13.0 + prog * ty, x_base + h1 * span_x + prog * ty * slope, sp.sz0 + h2 * sp.dsz);
                    let Some((ax, ay, bx, by)) = c.clip_seg(rx, ry, rx + len * slope, ry + len, 2.5) else { continue };
                    let (sa, sb) = (c.seam_fade(ay), c.seam_fade(by));
                    if sa >= 0.98 && sb >= 0.98 {
                        segs.push((ax, ay, bx, by), 3);
                    } else if sa > 0.03 || sb > 0.03 {
                        let (mx, my) = ((ax + bx) * 0.5, (ay + by) * 0.5);
                        let (f1, f2) = (c.seam_fade((ay + my) * 0.5), c.seam_fade((my + by) * 0.5));
                        if f1 > 0.04 { segs.push((ax, ay, mx, my), seam_tier4(f1)); }
                        if f2 > 0.04 { segs.push((mx, my, bx, by), seam_tier4(f2)); }
                    }
                }
                segs.flush(|k| c.rgba(rgb, ba * [0.18, 0.45, 0.76, 1.0][k]), |(ax, ay, bx, by)| c.seg(ax, ay, bx, by, sp.sw));
            }
        }
        PKind::Snow => {
            let (pad, fq, drift, sw) = (if sp.p2 > 0.0 { 6.0 } else { 4.0 }, if sp.p2 > 0.0 { 1.35 } else { 0.95 }, sp.sw * c.env.wind_vec, (p.w - 16.0).max(1.0));
            let mut buf: BucketBuf<(f32, f32, f32), 24, 3> = BucketBuf::default();
            for i in 0..count.min(24) {
                let s = (i + sp.seed) as f32;
                let (h1, h2) = (hash12_cpu(s * 2.31, 17.7), hash12_cpu(s * 6.29, 53.3));
                let prog = (t * (sp.v0 + h2 * sp.dv) + h1).fract();
                let (sx, sy, r) = (p.x + 8.0 + (h1 * sw + prog * drift).rem_euclid(sw) + (t * (fq + h2 * 0.85) + s * 2.1).sin() * sp.p1, p.y + 4.0 + prog * (p.h - 10.0), sp.sz0 + h2 * sp.dsz);
                let sf = c.seam_fade(sy);
                if sf > 0.04 && c.in_pill(sx, sy, pad + r) { buf.push((sx, sy, r), if c.seam == WeatherSeam::None { 2 } else { alpha_bucket(sf) }); }
            }
            const TIER: [f32; 3] = [0.28, 0.64, 1.0];
            if sp.p2 > 0.0 { buf.flush(|k| c.rgba(rgb, ba * 0.30 * TIER[k]), |(x, y, r)| c.oval(x, y, r * sp.p2, r * sp.p2)); }
            let rk = if sp.p2 > 0.0 { 0.88 } else { 1.0 };
            buf.flush(|k| c.rgba(rgb, ba * TIER[k]), |(x, y, r)| c.oval(x, y, r * rk, r * rk));
        }
        PKind::Hail => {
            let (ty, (slope, span_x, x_base)) = (p.h + 24.0, sloped_span(p, 8.0, p.h + 24.0, sp.p1 * c.env.wind_vec));
            let (mut trails, mut stones): (BucketBuf<(f32, f32, f32, f32), 24, 3>, BucketBuf<(f32, f32, f32), 24, 3>) = Default::default();
            for i in 0..count.min(24) {
                let (h1, h2) = (hash12_cpu((i + sp.seed) as f32 * 4.19, 23.1), hash12_cpu((i + sp.seed) as f32 * 8.11, 61.7));
                let prog = (t * (sp.v0 + h2 * sp.dv) + h1).fract();
                let (hy, hx, r) = (p.y - 10.0 + prog * ty, x_base + h1 * span_x + prog * ty * slope, sp.sz0 + h2 * sp.dsz);
                let sf = c.seam_fade(hy);
                if sf > 0.04 && c.in_pill(hx, hy, r + 3.0) {
                    let tier = if c.seam == WeatherSeam::None { 2 } else { alpha_bucket(sf) };
                    if let Some((ax, ay, bx, by)) = c.clip_seg(hx - sp.p2 * slope, hy - sp.p2, hx, hy, 2.5) { trails.push((ax, ay, bx, by), tier); }
                    stones.push((hx, hy, r), tier);
                }
            }
            const TIER: [f32; 3] = [0.28, 0.64, 1.0];
            let tr_col = c.rgb([0.74, 0.90, 1.0], [0.20, 0.44, 0.72]);
            trails.flush(|k| c.rgba(tr_col, ba * 0.48 * TIER[k]), |(ax, ay, bx, by)| c.seg(ax, ay, bx, by, sp.sw));
            stones.flush(|k| c.rgba(rgb, ba * TIER[k]), |(x, y, r)| c.oval(x, y, r, r * 0.86));
            stones.flush(|k| c.rgba([1.0; 3], (ba * 0.92 * TIER[k]).min(0.98)), |(x, y, r)| c.oval(x - r * 0.25, y - r * 0.25, r * 0.45, r * 0.45));
        }
        PKind::Wind => {
            let (sw, wdir, wspd) = (p.w + 90.0, if c.env.wind_vec >= 0.0 { 1.0_f32 } else { -1.0_f32 }, c.env.wind_vec.abs().clamp(0.45, 1.80));
            let (mut heads, mut tails): (BucketBuf<(f32, f32, f32, f32), 24, 3>, BucketBuf<(f32, f32, f32, f32), 24, 3>) = Default::default();
            for i in 0..count.min(24) {
                let s = (i + sp.seed) as f32;
                let (h1, h2, h3) = (hash12_cpu(s * 3.83, 19.7), hash12_cpu(s * 7.27, 43.1), hash12_cpu(s * 5.41, 89.3));
                let tr = (h1 * sw + t * (sp.v0 + h3 * sp.dv) * wspd).rem_euclid(sw);
                let (px, py, len) = (if wdir < 0.0 { p.x + p.w + 45.0 - tr } else { p.x - 45.0 + tr }, p.y + 8.0 + h2 * (p.h - 16.0), sp.sz0 + h3 * sp.dsz);
                let env_a = (((px - p.x) / p.w.max(1.0)).clamp(0.0, 1.0) * PI).sin().clamp(0.0, 1.0) * c.seam_fade(py);
                if env_a <= 0.05 { continue; }
                let (tier, tdx) = (alpha_bucket(env_a), -wdir * len);
                let (xm, ym, x2, y2) = (px + tdx * 0.5, py - len * 0.5 * sp.p1, px + tdx, py - len * sp.p1);
                if let Some(seg) = c.clip_seg(px, py, xm, ym, 2.5) { heads.push(seg, tier); }
                if let Some(seg) = c.clip_seg(xm, ym, x2, y2, 2.5) { tails.push(seg, tier); }
            }
            heads.flush(|k| c.rgba(rgb, ba * [0.28, 0.62, 0.92][k]), |(ax, ay, bx, by)| c.seg(ax, ay, bx, by, sp.sw));
            tails.flush(|k| c.rgba(rgb, ba * [0.28, 0.62, 0.92][k] * 0.48), |(ax, ay, bx, by)| c.seg(ax, ay, bx, by, sp.sw * 0.65));
        }
    }
}

unsafe fn draw_meteors(c: &DrawCtx<'_>) {
    for (slot, (per, off)) in [(5.2_f32, 1.1_f32), (8.1_f32, 4.4_f32)].into_iter().enumerate() {
        let (pt, ph) = ((c.t + off) / per, ((c.t + off) / per).rem_euclid(1.0));
        if ph >= 0.13 { continue; }
        let (u, env, cyc) = (ph / 0.13, ((ph / 0.13) * PI).sin().clamp(0.0, 1.0), pt.floor());
        let (r1, r2) = (hash12_cpu(cyc + slot as f32 * 13.0, 41.7), hash12_cpu(cyc + slot as f32 * 29.0, 88.3));
        let (sx, sy, dx, dy) = (c.pill.x + c.pill.w * (0.56 + r1 * 0.34), c.pill.y + 8.0 + r2 * c.pill.h * 0.32, -78.0 - r2 * 38.0, 32.0 + r1 * 22.0);
        let (hx, hy, tx, ty) = (sx + dx * u, sy + dy * u, sx + dx * (u - 0.36).max(0.0), sy + dy * (u - 0.36).max(0.0));
        for seg in 0..3 {
            let (f0, f1) = (seg as f32 / 3.0, (seg + 1) as f32 / 3.0);
            if let Some((ax, ay, bx, by)) = c.clip_seg(tx + (hx - tx) * f0, ty + (hy - ty) * f0, tx + (hx - tx) * f1, ty + (hy - ty) * f1, 2.0) {
                let sf = c.seam_fade((ay + by) * 0.5);
                if sf > 0.04 { c.rgba([0.84, 0.93, 1.0], env * sf * (0.12 + 0.24 * f1) * c.alpha); c.seg(ax, ay, bx, by, 0.55 + f1 * 0.65); }
            }
        }
        let hsf = c.seam_fade(hy);
        if hsf > 0.04 && c.in_pill(hx, hy, 2.0) { c.rgba([1.0, 0.99, 0.97], env * hsf * 0.86 * c.alpha); c.oval(hx, hy, 1.35, 1.35); }
    }
}
unsafe fn draw_storm_bolt(c: &DrawCtx<'_>) {
    let fl = storm_flash_pulse(c.t);
    if fl <= 0.22 { return; }
    let top_pad = if c.seam == WeatherSeam::Top { 14.0 } else { 6.0 };
    let (bx, by) = (c.pill.x + c.pill.w * (0.58 + hash12_cpu((c.t / 5.4).floor(), 7.1) * 0.28), c.pill.y + top_pad);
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
    env: WeatherEnv, style: WeatherExpandedStyle, pill: Rect, corner_r: f32, seam: WeatherSeam,
    is_dark: bool, alpha: f32, t: f32, perf_mode: bool,
) {
    let (t, ledges) = (fold_anim_time(t), collect_ui_ledges(style, pill));
    let mk = |a| DrawCtx { dc, brush, stroke, pill, corner_r, seam, env, is_dark, alpha: a, t, perf_mode };
    run_blended(from, to, blend, alpha, |sc, a| {
        if a <= 0.005 { return; }
        let c = mk(a);
        unsafe {
            match FG_SPECS[sc as usize] {
                FgKind::Sweep { dir, spd, hw, glint, rd, rl, ad, al } => {
                    let (rgb, ba) = (c.rgb(rd, rl), c.a(ad, al));
                    let (ed, es) = if matches!(sc, WeatherScene::Windy | WeatherScene::Sandstorm) { (if env.wind_vec >= 0.0 { 1.0 } else { -1.0 }, spd * env.wind_vec.abs().clamp(0.55, 1.65)) } else { (dir, spd) };
                    for (li, l) in ledges.iter().take(2).enumerate() {
                        if c.skip_ledge(l) { continue; }
                        let span = (l.x2 - l.x1).max(20.0);
                        if ed == 0.0 { if l.x2 - 4.0 > l.x1 + span * 0.52 { c.rgba(rgb, (0.55 + 0.45 * (t * es + li as f32 * 1.7).sin()) * ba); c.seg(l.x1 + span * 0.52, l.y, l.x2 - 4.0, l.y, 0.9); } continue; }
                        let prog = (t * (es + li as f32 * 0.04) + li as f32 * 0.40).fract();
                        let (cx, half) = (if ed > 0.0 { l.x1 + prog * span } else { l.x2 - prog * span }, if hw > 0.0 { hw } else { (span * 0.16).clamp(22.0, 48.0) });
                        let (x0, x1) = ((cx - half).max(l.x1), (cx + half).min(l.x2));
                        if x1 <= x0 + 4.0 { continue; }
                        let (ga, sy) = ((prog * PI).sin().clamp(0.0, 1.0) * ba, if ed < 0.0 { l.y - 0.5 } else { l.y });
                        c.rgba(rgb, ga); c.seg(x0, sy, x1, sy, if glint && l.top { 1.2 } else { 0.9 });
                        if glint { c.rgba([1.0; 3], ga * 1.2); c.oval(cx, l.y, 2.2, 0.85); }
                    }
                }
                FgKind::Beads { max_l, step, min_n, max_n, cut, rx0, drx, ay, spd, snow, rd, rl, ad, al } => {
                    let growth = if snow { surface.snow_cover().clamp(0.18, 1.0) } else if sc.is_precipitating_rain() { surface.wetness().clamp(0.28, 1.0) } else { 1.0 };
                    let (rgb, ba) = (c.rgb(rd, rl), c.a(ad, al) * (0.45 + 0.55 * growth));
                    if snow { draw_snow_mounds_on_ledges(&c, &ledges[..max_l], step, min_n, max_n, cut, rx0, drx, spd, growth, rgb, ba, false); }
                    else {
                        let mut buf: BucketBuf<(f32, f32, f32, f32), 54, 3> = BucketBuf::default();
                        for (li, l) in ledges[..max_l].iter().enumerate() {
                            if c.skip_ledge(l) { continue; }
                            let span = (l.x2 - l.x1).max(20.0);
                            let cnt = c.count(((span / step) as usize).clamp(min_n, max_n));
                            for bi in 0..cnt {
                                let (r1, r2) = (hash12_cpu((li * 53 + bi * 17 + 7) as f32, 12.98), hash12_cpu((li * 53 + bi * 17 + 7) as f32 + 3.1, 78.23));
                                if r1 < cut { continue; }
                                let rx = (rx0 + r2 * drx) * (0.65 + 0.35 * growth);
                                buf.push((l.x1 + ((bi as f32 + 0.15 + r1 * 0.70) / cnt as f32) * span, l.y - rx * ay * 0.4, rx, rx * ay), alpha_bucket(0.5 + 0.5 * (t * (spd + r2 * 0.9) + r1 * 6.28).sin()));
                            }
                        }
                        buf.flush(|k| c.rgba(rgb, ba * [0.50, 0.72, 0.94][k]), |(x, y, rx, ry)| c.oval(x, y, rx, ry));
                    }
                    if matches!(sc, WeatherScene::Rain | WeatherScene::Storm | WeatherScene::Snow | WeatherScene::HeavyRain | WeatherScene::Sleet | WeatherScene::Hail | WeatherScene::Blizzard) { draw_fg_impacts(&c, &ledges, sc); }
                }
            }
        }
    });
    if alpha > 0.008 && surface.has_residual_effects() { unsafe { draw_surface_transitions(&mk(alpha), &ledges, from, to, blend, surface); } }
}

/// 共用多條停靠線批次積雪丘繪製（降雪漸積與雪停融化單一路徑收斂，每線僅 2 次 SetColor）。
#[allow(clippy::too_many_arguments)]
unsafe fn draw_snow_mounds_on_ledges(
    c: &DrawCtx<'_>, ledges: &[UiLedge], step: f32, min_n: usize, max_n: usize, cut: f32,
    rx0: f32, drx: f32, spd: f32, growth: f32, rgb: [f32; 3], ba: f32, melting: bool,
) {
    let (sh_rgb, sh_a) = (c.rgb([0.56, 0.78, 0.96], [0.35, 0.62, 0.87]), c.a(0.28, 0.24) * growth);
    for (li, &l) in ledges.iter().enumerate() {
        if c.skip_ledge(&l) { continue; }
        let (span, cnt, mut m, mut n) = ((l.x2 - l.x1).max(20.0), c.count((((l.x2 - l.x1).max(20.0) / step) as usize).clamp(min_n, max_n)).min(14), [(0.0_f32, 0.0_f32, 0.0_f32, 0.0_f32); 14], 0usize);
        for bi in 0..cnt {
            let (r1, r2) = (hash12_cpu((li * 41 + bi * 13 + 5) as f32, 17.3), hash12_cpu((li * 41 + bi * 13 + 5) as f32 + 9.1, 61.7));
            if r1 < cut { continue; }
            let rx = (rx0 + r2 * drx) * if melting { 0.35 + 0.65 * growth } else { (0.55 + 0.45 * growth) * (0.88 + 0.12 * (c.t * spd + r2 * 6.28).sin()) };
            let ry = if melting { (0.75 + r1 * 1.05) * growth } else { (if l.top { 1.3 + r1 * 1.1 } else { 1.1 + r1 * 0.9 }) * (0.35 + 0.65 * growth) };
            m[n] = (l.x1 + ((bi as f32 + 0.18 + r1 * 0.64) / cnt as f32) * span, if l.top { l.y + ry * 0.35 } else { l.y - ry * 0.35 }, rx, ry); n += 1;
        }
        if n == 0 { continue; }
        c.rgba(sh_rgb, sh_a); for &(mx, my, rx, ry) in &m[..n] { c.oval(mx, my + 0.40, rx * 1.05, ry); }
        c.rgba(rgb, ba); for &(mx, my, rx, ry) in &m[..n] { c.oval(mx, my, rx * 0.86, ry * 0.78); }
    }
}

/// 繪製全 16 種天氣的物理地表累積與消散過渡（全批次 SetColor、零堆配置）。
unsafe fn draw_surface_transitions(c: &DrawCtx<'_>, ledges: &[UiLedge; 3], from: WeatherScene, active: WeatherScene, blend: f32, s: WeatherSurfaceState) {
    if s.wetness() > 0.02 {
        let (w, rain_now, body_col, glint_col) = (s.wetness().clamp(0.0, 1.0), active.is_precipitating_rain(), c.rgb([0.52, 0.74, 0.96], [0.18, 0.44, 0.72]), c.rgb([0.92, 0.97, 1.0], [0.76, 0.90, 1.0]));
        for (idx, l) in [ledges[1], ledges[2]].into_iter().enumerate() {
            if c.skip_ledge(&l) { continue; }
            let (span, puddles, mut pb, mut pn) = ((l.x2 - l.x1).max(20.0), if idx == 0 { 3usize } else { 4usize }, [(0.0_f32, 0.0_f32, 0.0_f32, 0.0_f32, 0.0_f32); 4], 0usize);
            for pi in 0..puddles {
                let r1 = hash12_cpu(pi as f32 * 7.3 + idx as f32 * 19.0, 31.7);
                let (cx, rx, ry) = (l.x1 + ((pi as f32 + 0.25 + r1 * 0.50) / puddles as f32) * span, (span / puddles as f32) * (0.24 + 0.34 * w) * (0.80 + 0.35 * r1), (0.75 + 1.35 * w) * if idx == 1 { 1.15 } else { 0.85 });
                if rx >= 2.2 { pb[pn] = (cx, l.y - ry * 0.35, rx, ry, r1); pn += 1; }
            }
            if pn > 0 {
                c.rgba(body_col, c.a(0.28, 0.22) * w); for &(cx, py, rx, ry, _) in &pb[..pn] { c.oval(cx, py + 0.35, rx, ry); }
                c.rgba(glint_col, c.a(0.42, 0.34) * w); for &(cx, py, rx, ry, _) in &pb[..pn] { c.oval(cx, py - 0.15, rx * 0.72, (ry * 0.42).max(0.45)); }
                if rain_now && !c.perf_mode {
                    c.rgba(glint_col, c.a(0.24, 0.19) * w);
                    for (pi, &(cx, py, rx, _, r1)) in pb[..pn].iter().enumerate() { let rp = (c.t * (0.95 + r1 * 0.65) + pi as f32 * 0.37).fract(); if rp < 0.82 { c.oval(cx + (r1 - 0.5) * rx * 0.4, py, (1.5 + rp * rx * 0.55).min(rx * 0.85), (0.35 + rp * 0.85).min(1.4)); } }
                }
            }
            if s.evap_shimmer > 0.04 && idx == 1 {
                c.rgba(c.rgb([0.96, 0.98, 1.0], [1.0, 0.98, 0.92]), c.a(0.22, 0.18) * s.evap_shimmer);
                for vi in 0..if c.perf_mode { 3 } else { 6 } {
                    let (vf, r1) = (vi as f32, hash12_cpu(vi as f32 * 11.3, 47.9));
                    let ph = (c.t * (0.28 + r1 * 0.18) + r1 * 3.0).fract();
                    let (vx, vy) = (l.x1 + (0.12 + 0.76 * hash12_cpu(vf * 5.7, 83.1)) * span + (c.t * 1.1 + vf).sin() * 2.5, l.y - 2.0 - ph * 14.0);
                    if (ph * PI).sin() > 0.18 && c.in_pill(vx, vy, 3.0) { c.oval(vx, vy, 1.6 + ph * 1.4, 0.85 + ph * 0.5); }
                }
            }
        }
    }
    if !active.is_precipitating_snow() && s.snow_cover() > 0.02 {
        let handoff = if from != active && from.is_precipitating_snow() { blend } else { 1.0 };
        if handoff > 0.01 { let (sn, sc) = (s.snow_cover().clamp(0.0, 1.0), DrawCtx { alpha: c.alpha * handoff, ..*c }); draw_snow_mounds_on_ledges(&sc, ledges, 22.0, 4, 14, 0.24, 3.6, 5.2, 0.0, sn, sc.rgb([0.95, 0.98, 1.0], [0.96, 0.99, 1.0]), sc.a(0.56, 0.62) * sn, true); }
    }
    if s.melt_drip > 0.05 {
        c.rgba(c.rgb([0.84, 0.94, 1.0], [0.16, 0.46, 0.74]), c.a(0.56, 0.48) * s.melt_drip.clamp(0.0, 1.0));
        for (li, l) in ledges.iter().take(2).enumerate() {
            if c.skip_ledge(l) { continue; }
            let span = (l.x2 - l.x1).max(20.0);
            for di in 0..if c.perf_mode { 2 } else { 4 } {
                let df = (li * 17 + di * 7 + 3) as f32; let r1 = hash12_cpu(df, 59.3);
                let (ph, dx) = ((c.t * (0.42 + r1 * 0.22) + r1 * 4.0).fract(), l.x1 + (0.10 + 0.80 * hash12_cpu(df + 2.3, 19.1)) * span);
                if ph < 0.55 { let g = ph / 0.55; let r = 0.65 + g * 0.85; if g > 0.15 { c.oval(dx, l.y + r * 0.9, r * 0.78, r * 1.15); } }
                else { let u = (ph - 0.55) / 0.45; let dy = l.y + 1.5 + u * u * 18.0; if u < 0.92 && c.in_pill(dx, dy, 2.5) { c.oval(dx, dy, 0.90, 1.45); } }
            }
        }
    }
    if s.ice_cover() > 0.02 && !c.skip_ledge(&ledges[2]) {
        let (ic, l, ice_n, mut ib, mut n) = (s.ice_cover().clamp(0.0, 1.0), ledges[2], c.count(10).min(10), [(0.0_f32, 0.0_f32); 10], 0usize);
        let span = (l.x2 - l.x1).max(20.0);
        for ii in 0..ice_n {
            let (r1, r2) = (hash12_cpu(ii as f32 * 6.7, 29.3), hash12_cpu(ii as f32 * 13.1, 71.9));
            let (ix, r) = (l.x1 + (0.06 + 0.88 * ((ii as f32 + r1 * 0.6) / ice_n as f32)) * span, (0.95 + r2 * 1.25) * (0.35 + 0.65 * ic));
            if r >= 0.45 && c.in_pill(ix, l.y - r * 0.5, 2.0) { ib[n] = (ix, r); n += 1; }
        }
        if n > 0 {
            c.rgba(c.rgb([0.76, 0.92, 1.0], [0.28, 0.54, 0.82]), c.a(0.58, 0.46) * ic); for &(ix, r) in &ib[..n] { c.oval(ix, l.y - r * 0.45, r * 1.15, r * 0.72); }
            c.rgba([1.0; 3], c.a(0.76, 0.66) * ic); for &(ix, r) in &ib[..n] { c.oval(ix - r * 0.25, l.y - r * 0.65, r * 0.45, r * 0.32); }
        }
    }
    if s.dust_cover() > 0.02 && !c.skip_ledge(&ledges[2]) {
        let (du, l, span) = (s.dust_cover().clamp(0.0, 1.0), ledges[2], (ledges[2].x2 - ledges[2].x1).max(20.0));
        c.rgba(c.rgb([0.92, 0.72, 0.42], [0.66, 0.44, 0.18]), c.a(0.32, 0.26) * du);
        for di in 0..6 { let r1 = hash12_cpu(di as f32 * 9.3, 41.1); let ry = (0.7 + 1.1 * du) * (0.7 + 0.5 * r1); c.oval(l.x1 + ((di as f32 + 0.2 + r1 * 0.6) / 6.0) * span, l.y - ry * 0.35, (span / 6.0) * (0.28 + 0.30 * du), ry); }
    }
}

/// 前景撞擊與水花批次繪製（共用 `BucketBuf` 3 檔分桶，每幀 <= 9 次 SetColor；省電模式減半並簡化尾跡）。
unsafe fn draw_fg_impacts(c: &DrawCtx<'_>, ledges: &[UiLedge], sc: WeatherScene) {
    let (is_snow, is_blizzard, is_hail, is_heavy) = (matches!(sc, WeatherScene::Snow | WeatherScene::Blizzard), sc == WeatherScene::Blizzard, sc == WeatherScene::Hail, matches!(sc, WeatherScene::Storm | WeatherScene::HeavyRain));
    let rgb = if is_snow || is_hail { [0.96, 0.99, 1.0] } else { c.rgb([0.92, 0.96, 1.0], [0.14, 0.42, 0.68]) };
    let (boost, base_slope) = match sc { WeatherScene::HeavyRain => (1.42, 0.26), WeatherScene::Storm => (1.24, 0.21), WeatherScene::Hail => (1.35, 0.24), WeatherScene::Sleet => (1.08, 0.20), _ => (1.0, 0.16) };
    let (slope, mut ovals, mut segs) = ((base_slope * c.env.wind_vec).clamp(-0.55, 0.55), BucketBuf::<(f32, f32, f32, f32), 160, 6>::default(), BucketBuf::<(f32, f32, f32, f32, f32), 48, 3>::default());
    let mut add_oval = |x, y, rx, ry, na: f32, hi: bool| if na > 0.03 { ovals.push((x, y, rx, ry), alpha_bucket(na.clamp(0.0, 1.0)) + if hi { 3 } else { 0 }); };
    let mut add_seg = |ax, ay, bx, by, w, na: f32| if na > 0.03 { segs.push((ax, ay, bx, by, w), alpha_bucket(na.clamp(0.0, 1.0))); };
    for (li, l) in ledges.iter().enumerate() {
        if c.skip_ledge(l) { continue; }
        let (span, slots) = ((l.x2 - l.x1).max(20.0), c.count(if is_blizzard { 8 } else if is_snow { 5 } else if is_hail { l.rain_slots } else { l.rain_slots + if is_heavy { 4 } else { 0 } }));
        for si in 0..slots {
            let s = (li * 101 + si * 29 + 3) as f32;
            let (h1, h2, h3) = (hash12_cpu(s, 19.19), hash12_cpu(s + 4.1, 47.37), hash12_cpu(s + 8.3, 83.71));
            let cyc_t = (c.t / if is_snow { (1.65 + h2 * 1.1) / if is_blizzard { 1.45 } else { 1.0 } } else { (0.62 + h2 * 0.46) / boost }) + h1 * 10.0;
            let (ph, hx) = (cyc_t.fract(), l.x1 + 8.0 + hash12_cpu(cyc_t.floor() + if is_snow { s } else { 0.0 }, s * 1.7 + 31.1) * (span - 16.0).max(4.0));
            if is_snow || (sc == WeatherScene::Sleet && si % 3 == 0) {
                if ph > 0.38 { continue; }
                let (u, dy_dir, wx, r, na) = (ph / 0.38, if l.top { 1.0 } else { -1.0 }, if is_blizzard { 9.0 * c.env.wind_vec } else { 0.0 }, (1.05 - (ph / 0.38) * 0.55).max(0.45), (1.0 - ph / 0.38).powi(2) * if is_blizzard { 0.70 } else { 0.55 });
                for &k in if c.perf_mode { &[-1, 1][..] } else { &[-1, 0, 1][..] } {
                    let (px, py) = (hx + (k as f32 * (4.2 + h1 * 3.0) + wx) * u, l.y + dy_dir * (2.5 + (1.0 - (k as f32).abs() * 0.35) * 4.0) * u);
                    if py >= c.pill.y + 1.0 && py <= c.pill.y + c.pill.h - 1.0 && c.in_pill(px, py, 2.0) { add_oval(px, py, r, r, na, false); }
                }
            } else if l.incoming && ph < 0.34 && li != 2 {
                let (p, tip_y) = (ph / 0.34, l.y - (1.0 - ph / 0.34) * (l.y - c.pill.y).clamp(16.0, 48.0));
                let (tip_x, tail_y) = (hx - (l.y - tip_y) * slope, (tip_y - (8.5 + h3 * 5.0)).max(c.pill.y + 1.0));
                if let Some((ax, ay, bx, by)) = c.clip_seg(tip_x - (tip_y - tail_y) * slope, tail_y, tip_x, tip_y, 2.5) {
                    let sf = c.seam_fade((ay + by) * 0.5);
                    if sf > 0.04 {
                        add_seg(ax, ay, bx, by, if is_hail { 1.20 } else { 0.90 }, (0.18 + 0.24 * p) * sf);
                        if is_hail && c.in_pill(bx, by, 3.0) { add_oval(bx, by, 1.85, 1.72, (0.58 + 0.32 * p) * sf, true); }
                    }
                }
            } else if (0.34..0.76).contains(&ph) {
                let (u, bot_scale, bot_dim) = ((ph - 0.34) / 0.42, if li == 2 { 0.36 } else { 1.0 }, if li == 2 { 0.52 } else { 1.0 });
                if is_hail {
                    if u < 0.38 && c.in_pill(hx, l.y - 0.6, 2.5) { let cu = u / 0.38; add_oval(hx, l.y - 0.6, 1.4 + cu * 3.6, 0.75 + cu * 0.60, (1.0 - cu) * 0.84 * bot_dim, false); }
                    let (bx, by) = (hx + (if h1 > 0.5 { 1.0 } else { -1.0 }) * (10.5 + h2 * 8.5) * u, l.y + if l.top { (8.0 * u + 12.0 * u * u).max(0.5) } else { (-(18.0 + h3 * 6.5) * u + 22.0 * u * u) * bot_scale });
                    if c.in_pill(bx, by, 3.0) { let na = (1.0 - u) * 0.88 * bot_dim; add_oval(bx, by, 1.95 * (1.0 - u * 0.35), 1.80 * (1.0 - u * 0.35), na, false); if !c.perf_mode { add_oval(bx - 0.35, by - 0.35, 0.80, 0.80, na, true); } }
                    continue;
                }
                if u < 0.45 && c.in_pill(hx, l.y - 0.6, 2.5) { let cu = u / 0.45; add_oval(hx, l.y - 0.6, 1.0 + cu * 2.4, 0.55 + cu * 0.40, (1.0 - cu) * 0.55 * bot_dim, false); }
                let dy = |vy: f32, su: f32| if l.top { (vy * 0.45 * su + 7.0 * su * su).max(0.4) } else { (-vy * su + 14.0 * su * su) * bot_scale };
                let (na, drop_n, mut nt) = ((1.0 - u) * (1.0 - u) * 0.64 * bot_dim, if c.perf_mode { 2 } else if h3 > 0.45 { 4 } else { 3 }, 0usize);
                for &(vx, vy, rad) in [(-6.8 - h2 * 3.8, 10.5 + h3 * 4.5, 1.05_f32), (6.4 + h3 * 3.8, 10.2 + h2 * 4.2, 1.0), (-2.6 - h1 * 2.5, 13.5 + h2 * 4.0, 0.8), (2.8 + h2 * 2.4, 12.0 + h1 * 3.5, 0.78)].iter().take(drop_n) {
                    let (px, py) = (hx + vx * u, l.y + dy(vy, u));
                    if !c.in_pill(px, py, 2.5) { continue; }
                    let r = (rad * (0.55 + 0.45 * (1.0 - u))).max(0.45);
                    add_oval(px, py, r, r, na, false);
                    if !c.perf_mode && u < 0.52 && rad > 0.9 && nt < 2 {
                        let up = (u - 0.10).max(0.0);
                        if let Some((ax, ay, bx, by)) = c.clip_seg(hx + vx * up, l.y + dy(vy, up), px, py, 2.5) { add_seg(ax, ay, bx, by, 0.70, na * 0.50); }
                        nt += 1;
                    }
                }
            }
        }
    }
    const TIER_A: [f32; 3] = [0.22, 0.52, 0.84];
    let body_rgb = if is_hail { [0.86, 0.95, 1.0] } else { rgb };
    segs.flush(|k| c.rgba(rgb, TIER_A[k] * c.alpha), |(ax, ay, bx, by, w)| c.seg(ax, ay, bx, by, w));
    ovals.flush(|k| c.rgba(if k < 3 { body_rgb } else { [1.0; 3] }, TIER_A[k % 3] * c.alpha), |(x, y, rx, ry)| c.oval(x, y, rx, ry));
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ledge_ys_and_dynamic_rrect_clip_behave_smoothly() {
        let pill = Rect { x: 40.0, y: 12.0, w: 360.0, h: 142.0 };
        for s in WeatherExpandedStyle::ALL { let l = collect_ui_ledges(s, pill); assert_eq!((l[0].y, l[1].y, l[2].y), weather_card_ledge_ys(s, pill)); }
        assert!(in_rrect(pill.x + 6.0, pill.y + 6.0, pill, 6.0, 2.0) && !in_rrect(pill.x + 6.0, pill.y + 6.0, pill, 28.0, 2.0));
        let (ax, ay, bx, by) = clip_seg_rrect(pill.x + 2.0, pill.y + 2.0, pill.x + 36.0, pill.y + 36.0, pill, 28.0, 2.5).expect("diagonal clipped smoothly");
        assert!(in_rrect(ax, ay, pill, 28.0, 2.5) && in_rrect(bx, by, pill, 28.0, 2.5) && (bx - ax).hypot(by - ay) > 20.0);

        // 接缝柔和淡入与接缝停靠线屏蔽：顶缝屏蔽顶缘、底缝屏蔽底缘（但保留 Detailed 右栏中线）。
        assert_eq!(seam_edge_fade(WeatherSeam::None, pill, pill.y), 1.0);
        assert_eq!(seam_edge_fade(WeatherSeam::Top, pill, pill.y + 1.0), 0.0);
        assert!(seam_edge_fade(WeatherSeam::Top, pill, pill.y + 15.0) > 0.4);
        assert_eq!(seam_edge_fade(WeatherSeam::Top, pill, pill.y + 30.0), 1.0);
        assert_eq!(seam_edge_fade(WeatherSeam::Bottom, pill, pill.y + pill.h - 1.0), 0.0);
        assert_eq!(seam_edge_fade(WeatherSeam::Bottom, pill, pill.y + 10.0), 1.0);
        let atmo = collect_ui_ledges(WeatherExpandedStyle::Atmosphere, pill);
        assert!(ledge_on_seam(WeatherSeam::Top, &atmo[0], pill) && !ledge_on_seam(WeatherSeam::Top, &atmo[1], pill) && !ledge_on_seam(WeatherSeam::Top, &atmo[2], pill));
        assert!(!ledge_on_seam(WeatherSeam::Bottom, &atmo[0], pill) && !ledge_on_seam(WeatherSeam::Bottom, &atmo[1], pill) && ledge_on_seam(WeatherSeam::Bottom, &atmo[2], pill));
        let det = collect_ui_ledges(WeatherExpandedStyle::Detailed, pill);
        assert!(!ledge_on_seam(WeatherSeam::Bottom, &det[2], pill));
    }
}
