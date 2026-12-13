//! 資料驅動 Direct2D 雙層天氣動態引擎（零堆配置、批次 SetColor、平滑交叉淡化）。

use std::f32::consts::PI;

use windows::Win32::Graphics::Direct2D::Common::{D2D1_COLOR_F, D2D_POINT_2F};
use windows::Win32::Graphics::Direct2D::{ID2D1DeviceContext5, ID2D1SolidColorBrush, ID2D1StrokeStyle, D2D1_ELLIPSE};

use crate::island::renderer::Rect;
use crate::weather::WeatherExpandedStyle;

use super::{hash12_cpu, storm_flash_pulse, WeatherScene};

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

// ============================================================================
// 資料驅動粒子與前景規格表
// ============================================================================

#[derive(Clone, Copy)] enum PKind { Drift, Star, Rain, Snow }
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
];

#[inline]
fn run_blended(from: WeatherScene, to: WeatherScene, blend: f32, alpha: f32, mut f: impl FnMut(WeatherScene, f32)) {
    if alpha <= 0.005 { return; }
    if from == to || blend >= 0.995 { f(to, alpha); }
    else { f(from, alpha * (1.0 - blend)); f(to, alpha * blend); }
}

// 第一層：統一背景粒子管線 ＋ 流星 ／ 雷雨分叉閃電
#[allow(clippy::too_many_arguments)]
pub fn draw_weather_background_vfx(
    dc: &ID2D1DeviceContext5, brush: &ID2D1SolidColorBrush, stroke: Option<&ID2D1StrokeStyle>,
    from: WeatherScene, to: WeatherScene, blend: f32, pill: Rect, is_dark: bool, alpha: f32, t: f32,
) {
    run_blended(from, to, blend, alpha, |sc, a| {
        if a <= 0.005 { return; }
        let c = DrawCtx { dc, brush, stroke, pill, is_dark, alpha: a, t };
        unsafe {
            for sp in BG_SPECS[sc as usize] { draw_particles(&c, sp); }
            if sc == WeatherScene::ClearNight { draw_meteors(&c); } else if sc == WeatherScene::Storm { draw_storm_bolt(&c); }
        }
    });
}

unsafe fn draw_particles(c: &DrawCtx<'_>, sp: &PSpec) {
    let (p, t, rgb, ba) = (c.pill, c.t, c.rgb(sp.rd, sp.rl), c.a(sp.ad, sp.al));
    match sp.k {
        PKind::Drift => {
            let sw = (p.w - if sp.p1 > 0.0 { 36.0 } else { 0.0 }).max(1.0);
            if sp.p1 <= 0.0 { c.rgba(rgb, ba); }
            for i in 0..sp.n {
                let s = i as f32;
                let (h1, h2, h3) = (hash12_cpu(s * 5.17, 13.7), hash12_cpu(s * 8.43, 41.9), hash12_cpu(s * 3.91, 79.3));
                let px = p.x + if sp.p1 > 0.0 { 18.0 } else { 0.0 } + (h1 * sw + t * (sp.v0 + h3 * sp.dv)).rem_euclid(sw);
                let py = p.y + 10.0 + h2 * (p.h * 0.78) + (t * (0.45 + h3 * 0.4) + s * 1.9).sin() * sp.p2;
                if sp.p1 > 0.0 { c.rgba(rgb, ba * (0.35 + 0.65 * (0.5 + 0.5 * (t * (0.85 + h3 * 1.1) + h1 * 14.0).sin()))); }
                let r = sp.sz0 + h3 * sp.dsz;
                c.oval(px, py, r, r);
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
                c.seg(rx, ry, rx - len * sp.p1, ry + len, sp.sw);
            }
        }
        PKind::Snow => {
            let (mut buf, mut n, pad, fq) = ([(0.0_f32, 0.0_f32, 0.0_f32); 24], 0usize, if sp.p2 > 0.0 { 6.0 } else { 4.0 }, if sp.p2 > 0.0 { 1.35 } else { 0.95 });
            for i in 0..sp.n.min(24) {
                let s = (i + sp.seed) as f32;
                let (h1, h2) = (hash12_cpu(s * 2.31, 17.7), hash12_cpu(s * 6.29, 53.3));
                let prog = (t * (sp.v0 + h2 * sp.dv) + h1).fract();
                let sx = p.x + 12.0 + h1 * (p.w - 24.0) - prog * sp.sw + (t * (fq + h2 * 0.85) + s * 2.1).sin() * sp.p1;
                if sx >= p.x + pad && sx <= p.x + p.w - pad { buf[n] = (sx, p.y + 4.0 + prog * (p.h - 10.0), sp.sz0 + h2 * sp.dsz); n += 1; }
            }
            if sp.p2 > 0.0 { c.rgba(rgb, ba * 0.30); for &(x, y, r) in &buf[..n] { c.oval(x, y, r * sp.p2, r * sp.p2); } }
            c.rgba(rgb, ba);
            let k = if sp.p2 > 0.0 { 0.88 } else { 1.0 };
            for &(x, y, r) in &buf[..n] { c.oval(x, y, r * k, r * k); }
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

// 第二層：統一前景 UI 邊緣互動管線（掃光／附著珠枕／撞擊水花雪塵）
#[allow(clippy::too_many_arguments)]
pub fn draw_weather_foreground_vfx(
    dc: &ID2D1DeviceContext5, brush: &ID2D1SolidColorBrush, stroke: Option<&ID2D1StrokeStyle>,
    from: WeatherScene, to: WeatherScene, blend: f32, style: WeatherExpandedStyle, pill: Rect, is_dark: bool, alpha: f32, t: f32,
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
                    let (rgb, ba) = (c.rgb(rd, rl), c.a(ad, al));
                    for (li, l) in ledges[..max_l].iter().enumerate() {
                        let (span, cnt) = ((l.x2 - l.x1).max(20.0), (((l.x2 - l.x1).max(20.0) / step) as usize).clamp(min_n, max_n));
                        if snow {
                            let (mut m, mut n) = ([(0.0_f32, 0.0_f32, 0.0_f32, 0.0_f32); 14], 0usize);
                            for bi in 0..cnt.min(14) {
                                let s = (li * 41 + bi * 13 + 5) as f32;
                                let (r1, r2) = (hash12_cpu(s, 17.3), hash12_cpu(s + 9.1, 61.7));
                                if r1 < cut { continue; }
                                let (rx, ry) = ((rx0 + r2 * drx) * (0.88 + 0.12 * (t * spd + r2 * 6.28).sin()), if l.top { 1.3 + r1 * 1.1 } else { 1.1 + r1 * 0.9 });
                                m[n] = (l.x1 + ((bi as f32 + 0.18 + r1 * 0.64) / cnt as f32) * span, if l.top { l.y + ry * 0.35 } else { l.y - ry * 0.35 }, rx, ry);
                                n += 1;
                            }
                            c.rgba(c.rgb([0.54, 0.76, 0.96], [0.34, 0.60, 0.86]), c.a(0.30, 0.26));
                            for &(mx, my, rx, ry) in &m[..n] { c.oval(mx, my + 0.45, rx * 1.05, ry); }
                            c.rgba(rgb, ba);
                            for &(mx, my, rx, ry) in &m[..n] { c.oval(mx, my, rx * 0.86, ry * 0.78); }
                        } else {
                            for bi in 0..cnt {
                                let s = (li * 53 + bi * 17 + 7) as f32;
                                let (r1, r2) = (hash12_cpu(s, 12.98), hash12_cpu(s + 3.1, 78.23));
                                if r1 < cut { continue; }
                                let rx = rx0 + r2 * drx;
                                c.rgba(rgb, (0.40 + 0.60 * (0.5 + 0.5 * (t * (spd + r2 * 0.9) + r1 * 6.28).sin())) * ba);
                                c.oval(l.x1 + ((bi as f32 + 0.15 + r1 * 0.70) / cnt as f32) * span, l.y - rx * ay * 0.4, rx, rx * ay);
                            }
                        }
                    }
                    if matches!(sc, WeatherScene::Rain | WeatherScene::Storm | WeatherScene::Snow) { draw_fg_impacts(&c, &ledges, sc); }
                }
            }
        }
    });
}

unsafe fn draw_fg_impacts(c: &DrawCtx<'_>, ledges: &[UiLedge], sc: WeatherScene) {
    let is_snow = sc == WeatherScene::Snow;
    let is_storm = sc.is_storm();
    let rgb = if is_snow { c.rgb([0.95, 0.98, 1.0], [0.96, 0.99, 1.0]) } else { c.rgb([0.92, 0.96, 1.0], [0.14, 0.42, 0.68]) };
    let (boost, slope) = if is_storm { (1.24, 0.21) } else { (1.0, 0.16) };
    for (li, l) in ledges.iter().enumerate() {
        let span = (l.x2 - l.x1).max(20.0);
        let slots = if is_snow { 5 } else { l.rain_slots + if is_storm { 3 } else { 0 } };
        for si in 0..slots {
            let s = (li * 101 + si * 29 + 3) as f32;
            let (h1, h2, h3) = (hash12_cpu(s, 19.19), hash12_cpu(s + 4.1, 47.37), hash12_cpu(s + 8.3, 83.71));
            let dur = if is_snow { 1.65 + h2 * 1.1 } else { (0.62 + h2 * 0.46) / boost };
            let cyc_t = (c.t / dur) + h1 * 10.0;
            let ph = cyc_t.fract();
            let hx = l.x1 + 8.0 + hash12_cpu(cyc_t.floor() + if is_snow { s } else { 0.0 }, s * 1.7 + 31.1) * (span - 16.0).max(4.0);
            if is_snow {
                if ph > 0.38 { continue; }
                let (u, dir_y) = (ph / 0.38, if l.top { 1.0 } else { -1.0 });
                let r = (1.05 - u * 0.55).max(0.45);
                c.rgba(rgb, (1.0 - u) * (1.0 - u) * 0.55 * c.alpha);
                for k in -1..=1 {
                    let kf = k as f32;
                    let py = l.y + dir_y * (2.5 + (1.0 - kf.abs() * 0.35) * 4.0) * u;
                    if py >= c.pill.y + 1.0 && py <= c.pill.y + c.pill.h - 1.0 { c.oval(hx + kf * (4.2 + h1 * 3.0) * u, py, r, r); }
                }
            } else if l.incoming && ph < 0.34 {
                let p = ph / 0.34;
                let tip_y = l.y - (1.0 - p) * (l.y - c.pill.y).clamp(16.0, 48.0);
                let (tip_x, tail_y) = (hx + (l.y - tip_y) * slope, (tip_y - (8.5 + h3 * 5.0)).max(c.pill.y + 1.0));
                if tip_y > tail_y + 1.0 { c.rgba(rgb, (0.18 + 0.24 * p) * c.alpha); c.seg(tip_x + (tip_y - tail_y) * slope, tail_y, tip_x, tip_y, 0.95); }
            } else if (0.34..0.76).contains(&ph) {
                let u = (ph - 0.34) / 0.42;
                if u < 0.45 { let cu = u / 0.45; c.rgba(rgb, (1.0 - cu) * 0.62 * c.alpha); c.oval(hx, l.y - 0.6, 1.1 + cu * 2.8, 0.65 + cu * 0.5); }
                let dy = |vy: f32, su: f32| if l.top { (vy * 0.45 * su + 7.0 * su * su).max(0.4) } else { -vy * su + 14.0 * su * su };
                let pa = (1.0 - u) * (1.0 - u) * 0.72 * c.alpha;
                c.rgba(rgb, pa);
                let (mut tr, mut nt) = ([(0.0_f32, 0.0_f32, 0.0_f32, 0.0_f32); 2], 0usize);
                for &(vx, vy, rad) in [(-6.8 - h2 * 3.8, 10.5 + h3 * 4.5, 1.05_f32), (6.4 + h3 * 3.8, 10.2 + h2 * 4.2, 1.0), (-2.6 - h1 * 2.5, 13.5 + h2 * 4.0, 0.8), (2.8 + h2 * 2.4, 12.0 + h1 * 3.5, 0.78)].iter().take(if h3 > 0.45 { 4 } else { 3 }) {
                    let (px, py) = (hx + vx * u, l.y + dy(vy, u));
                    if py < c.pill.y + 0.8 || py > c.pill.y + c.pill.h - 1.0 { continue; }
                    let r = (rad * (0.55 + 0.45 * (1.0 - u))).max(0.45);
                    c.oval(px, py, r, r);
                    if u < 0.52 && rad > 0.9 && nt < 2 { let up = (u - 0.10).max(0.0); tr[nt] = (hx + vx * up, l.y + dy(vy, up), px, py); nt += 1; }
                }
                if nt > 0 { c.rgba(rgb, pa * 0.55); for &(x0, y0, x1, y1) in &tr[..nt] { c.seg(x0, y0, x1, y1, 0.75); } }
            }
        }
    }
}
