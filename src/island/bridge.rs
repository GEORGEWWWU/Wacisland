use windows::core::Result;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_END_CLOSED, D2D_POINT_2F, D2D_RECT_F,
};
use windows::Win32::Graphics::Direct2D::{
    ID2D1Factory, ID2D1Geometry, D2D1_COMBINE_MODE_UNION, D2D1_ROUNDED_RECT,
};

use super::renderer::Rect;
use super::side::arc_inset;

/// 主胶囊与附着卡片在完全展开态下的纵向净距（DIP）：微叠 1dp 零缝隙融接，消除中间双高光割裂线。
pub(crate) const ATTACH_GAP_DIP: f32 = -1.0;
/// 液态连接桥平滑融合半径（DIP），在零缝隙融接时自然拉出饱满丝滑的内凹液态倒圆角。
pub(crate) const BRIDGE_K_DIP: f32 = 26.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct BridgeShape {
    pub main: Rect,
    pub main_r: f32,
    pub aux: Rect,
    pub aux_r: f32,
    pub bridge_k: f32,
    pub aux_corner_n: f32,
}

#[inline]
fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

#[inline]
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// 圆角/超椭圆矩形解析距离与梯度，与 liquid_glass.hlsl 的 sdg_rrect 严格同源。
#[inline]
pub(crate) fn rrect_sdg(x: f32, y: f32, rect: Rect, r_raw: f32, n: f32) -> (f32, f32, f32) {
    let hw = (rect.w * 0.5).max(0.5);
    let hh = (rect.h * 0.5).max(0.5);
    let r = r_raw.min(hw).min(hh).max(0.0);
    let px = x - (rect.x + hw);
    let py = y - (rect.y + hh);
    let sx = if px >= 0.0 { 1.0 } else { -1.0 };
    let sy = if py >= 0.0 { 1.0 } else { -1.0 };
    let wx = px.abs() - (hw - r);
    let wy = py.abs() - (hh - r);
    let g = wx.max(wy);
    if g > 0.0 {
        let qx = wx.max(1e-7);
        let qy = wy.max(1e-7);
        if n <= 2.001 {
            let l = qx.hypot(qy);
            return (l - r, sx * qx / l, sy * qy / l);
        }
        let l = (qx.powf(n) + qy.powf(n)).powf(1.0 / n);
        let gx = (qx / l).powf(n - 1.0);
        let gy = (qy / l).powf(n - 1.0);
        let gl = gx.hypot(gy).max(1e-4);
        ((l - r) / gl, sx * gx / gl, sy * gy / gl)
    } else if wx >= wy {
        (g - r, sx, 0.0)
    } else {
        (g - r, 0.0, sy)
    }
}

/// 二次多项式 smooth-min 解析距离与梯度，与 liquid_glass.hlsl 的 smin_grad 严格同源。
#[inline]
fn smin_sdg(a: (f32, f32, f32), b: (f32, f32, f32), k: f32) -> (f32, f32, f32) {
    if k <= 0.001 {
        return if a.0 < b.0 { a } else { b };
    }
    let h = (k - (a.0 - b.0).abs()).max(0.0) / k;
    let s = 0.25 * h * h * k;
    let w = 0.5 * h;
    if a.0 < b.0 {
        (a.0 - s, lerp(a.1, b.1, w), lerp(a.2, b.2, w))
    } else {
        (b.0 - s, lerp(b.1, a.1, w), lerp(b.2, a.2, w))
    }
}

/// 计算附着卡片完全展开时的水平左边界：以 anchor_cx 为中心，兼顾液桥重叠与适度外溢并夹在画布内。
pub(crate) fn attached_final_x(
    main: Rect,
    aux_w: f32,
    anchor_cx: f32,
    canvas_w: f32,
) -> f32 {
    let min_w = main.w.min(aux_w).max(0.0);
    // 至少保留较窄胶囊 55%（且窄胶囊下限 96dp）的水平重叠，确保液桥饱满连续。
    let min_overlap = (min_w * 0.55).max(min_w.min(96.0));
    let bridge_lo = main.x + min_overlap - aux_w;
    let bridge_hi = main.x + main.w - min_overlap;
    let fit_lo = main.x.min(main.x + main.w - aux_w);
    let fit_hi = main.x.max(main.x + main.w - aux_w);
    let overhang = (aux_w * 0.24).clamp(24.0, 72.0);
    let soft_lo = (fit_lo - overhang).max(bridge_lo);
    let soft_hi = (fit_hi + overhang).min(bridge_hi);
    let lo = soft_lo.min(soft_hi);
    let hi = soft_hi.max(lo);
    let anchored_x = (anchor_cx - aux_w * 0.5).clamp(lo, hi);
    let canvas_max_x = (canvas_w - 4.0 - aux_w).max(4.0);
    anchored_x.clamp(4.0, canvas_max_x)
}

/// 根据主胶囊位置、触发锚点、附着卡片目标尺寸与展开进度计算实时附着矩形、圆角和液桥半径。
#[allow(clippy::too_many_arguments)]
pub(crate) fn place_attached(
    main: Rect,
    aux_w: f32,
    aux_h: f32,
    aux_r: f32,
    progress: f32,
    anchor_cx: f32,
    anchor_w: f32,
    canvas_w: f32,
    canvas_h: f32,
    bottom_anchor: bool,
) -> (Rect, f32, f32) {
    // 零缝隙连体流体形变：展开时自锚点底缘向下/两侧膨出；收回时宽高与圆角率先向锚点坍缩吸平回主条底线。
    let u = progress.clamp(0.0, 1.0);
    let over = (progress - 1.0).max(0.0);
    let u_smooth = u * u * (3.0 - 2.0 * u);
    let t_y = u.powf(0.70) + (over * 0.90).min(0.045);
    let t_w = u_smooth.powf(1.15) + (over * 0.65).min(0.035);
    let t_h = u_smooth.powf(1.35) + (over * 0.65).min(0.035);
    let t_x = u_smooth + (over * 0.45).min(0.025);
    let max_w = (canvas_w - 8.0).max(32.0);
    let final_w = aux_w.clamp(32.0, max_w);
    let start_max_w = main.w.min(final_w).min((main.h * 2.4).max(32.0)).max(32.0);
    // 起始宽度收敛为液滴胶囊尺度（34..82dp），使宽主段与通知收放也呈水滴融回而非宽卡片硬插。
    let start_min_w = main.h.min(start_max_w).max(32.0);
    let w_start = anchor_w.clamp(start_min_w, start_max_w);
    let h_start = main.h.min(aux_h).max(20.0);
    let w = lerp(w_start, final_w, t_w).clamp(32.0, max_w);
    let h = lerp(h_start, aux_h, t_h).max(20.0);
    let pill_r = (w * 0.5).min(h * 0.5);
    let target_r = aux_r.min(pill_r).max(8.0);
    // 中低进度自动回圆成水滴半径，高进度再舒展为目标卡片圆角。
    let r_shape_t = smoothstep(0.35, 0.88, u);
    let r = lerp(pill_r, target_r, r_shape_t).min(pill_r).max(8.0);

    let clamped_anchor = anchor_cx.clamp(main.x, main.x + main.w);
    let start_max_x = (main.x + main.w - w_start).max(main.x);
    let start_x = (clamped_anchor - w_start * 0.5).clamp(main.x, start_max_x);
    let final_x = attached_final_x(main, final_w, clamped_anchor, canvas_w);
    let max_x = (canvas_w - 4.0 - w).max(4.0);
    let x = lerp(start_x, final_x, t_x).clamp(4.0, max_x);

    let (start_y, final_y) = if bottom_anchor {
        (main.y + main.h - h, main.y - h - ATTACH_GAP_DIP)
    } else {
        (main.y, main.y + main.h + ATTACH_GAP_DIP)
    };
    let max_y = (canvas_h - 4.0 - h).max(4.0);
    let y = (start_y + (final_y - start_y) * t_y).clamp(4.0, max_y);
    let protrusion = if bottom_anchor {
        main.y - y
    } else {
        (y + h) - (main.y + main.h)
    };
    // 按附着体相对主胶囊的实际外露厚度激活液桥，确保流出萌芽与收回融平全程保持饱满液颈而不出现硬折角。
    let bridge_k = smoothstep(0.5, 20.0, protrusion) * BRIDGE_K_DIP;
    (Rect { x, y, w, h }, r, bridge_k)
}

impl BridgeShape {
    /// 按纵向先后排序返回 `(top, top_r, top_n, bot, bot_r, bot_n)`，同时兼容顶部与底部停靠。
    fn ordered(&self) -> (Rect, f32, f32, Rect, f32, f32) {
        if self.main.y <= self.aux.y {
            (self.main, self.main_r, 2.0, self.aux, self.aux_r, self.aux_corner_n)
        } else {
            (self.aux, self.aux_r, self.aux_corner_n, self.main, self.main_r, 2.0)
        }
    }

    #[inline]
    pub(crate) fn sdg(&self, x: f32, y: f32) -> (f32, f32, f32) {
        let a = rrect_sdg(x, y, self.main, self.main_r, 2.0);
        let b = rrect_sdg(x, y, self.aux, self.aux_r, self.aux_corner_n);
        smin_sdg(a, b, self.bridge_k)
    }

    #[inline]
    pub(crate) fn sdf(&self, x: f32, y: f32) -> f32 {
        self.sdg(x, y).0
    }

    #[inline]
    pub(crate) fn aux_contains(&self, x: f32, y: f32, padding: f32) -> bool {
        rrect_sdg(x, y, self.aux, self.aux_r, self.aux_corner_n).0 <= padding
    }

    pub(crate) fn union_bounds(&self) -> Rect {
        let min_x = self.main.x.min(self.aux.x);
        let min_y = self.main.y.min(self.aux.y);
        let max_x = (self.main.x + self.main.w).max(self.aux.x + self.aux.w);
        let max_y = (self.main.y + self.main.h).max(self.aux.y + self.aux.h);
        Rect {
            x: min_x,
            y: min_y,
            w: (max_x - min_x).max(0.0),
            h: (max_y - min_y).max(0.0),
        }
    }

    pub(crate) fn contains(&self, x: f32, y: f32, padding: f32) -> bool {
        self.sdf(x, y) <= padding
    }

    /// 计算像素/逻辑坐标系下单行 `[y0, y1]` 的水平跨度，与 GPU smin 零等值线严格一致。
    pub(crate) fn span_at_y(&self, y0: f32, y1: f32, pad: f32) -> Option<(f32, f32)> {
        let mut span: Option<(f32, f32)> = None;
        let merge = |acc: &mut Option<(f32, f32)>, next: Option<(f32, f32)>| {
            if let Some((nx0, nx1)) = next {
                *acc = Some(match *acc {
                    Some((ax0, ax1)) => (ax0.min(nx0), ax1.max(nx1)),
                    None => (nx0, nx1),
                });
            }
        };
        merge(&mut span, rrect_span_at_y(self.main, self.main_r, y0, y1, pad));
        merge(&mut span, rrect_span_at_y(self.aux, self.aux_r, y0, y1, pad));

        if self.bridge_k <= 0.5 {
            return span;
        }
        let (top, _, _, bot, _, _) = self.ordered();
        let y1b = top.y + top.h;
        let y2t = bot.y;
        let band_top = y2t - self.bridge_k - pad;
        let band_bot = y1b + self.bridge_k + pad;
        if y1 <= band_top || y0 >= band_bot {
            return span;
        }

        let ub = self.union_bounds();
        let bulge = (self.bridge_k * 0.25).ceil();
        let out_l = ub.x - pad - bulge - 1.0;
        let out_r = ub.x + ub.w + pad + bulge + 1.0;
        let ov_l = top.x.max(bot.x);
        let ov_r = (top.x + top.w).min(bot.x + bot.w);
        let default_cx = if ov_r > ov_l {
            0.5 * (ov_l + ov_r)
        } else {
            0.5 * (top.x + top.w * 0.5 + bot.x + bot.w * 0.5)
        };

        for ys in [y0, 0.5 * (y0 + y1), y1] {
            if ys < band_top || ys > band_bot {
                continue;
            }
            let cx = span.map_or(default_cx, |(sx0, sx1)| 0.5 * (sx0 + sx1));
            let anchor = if self.sdf(cx, ys) <= pad {
                cx
            } else if self.sdf(default_cx, ys) <= pad {
                default_cx
            } else {
                continue;
            };
            let cur_l = span.map_or(anchor, |(sx0, _)| sx0);
            let cur_r = span.map_or(anchor, |(_, sx1)| sx1);
            let new_l = if self.sdf(cur_l - 1e-3, ys) <= pad {
                let mut lo = out_l;
                let mut hi = cur_l;
                for _ in 0..16 {
                    let mid = 0.5 * (lo + hi);
                    if self.sdf(mid, ys) <= pad {
                        hi = mid;
                    } else {
                        lo = mid;
                    }
                }
                hi
            } else {
                cur_l
            };
            let new_r = if self.sdf(cur_r + 1e-3, ys) <= pad {
                let mut lo = cur_r;
                let mut hi = out_r;
                for _ in 0..16 {
                    let mid = 0.5 * (lo + hi);
                    if self.sdf(mid, ys) <= pad {
                        lo = mid;
                    } else {
                        hi = mid;
                    }
                }
                lo
            } else {
                cur_r
            };
            merge(&mut span, (new_r > new_l).then_some((new_l, new_r)));
        }
        span
    }

    /// 沿 smin 零等值线顺时针追踪单一封闭轮廓（CPU/D2D/DComp 与 GPU HLSL 严格同曲线）。
    fn trace_smin_contour(&self) -> Option<Vec<D2D_POINT_2F>> {
        if self.bridge_k <= 0.5 {
            return None;
        }
        let (top, r1_raw, _, bot, r2_raw, n2) = self.ordered();
        let y1b = top.y + top.h;
        let y2t = bot.y;
        let ov_l = top.x.max(bot.x);
        let ov_r = (top.x + top.w).min(bot.x + bot.w);
        if y1b < y2t {
            let cx = if ov_r > ov_l {
                0.5 * (ov_l + ov_r)
            } else {
                0.5 * (top.x + top.w * 0.5 + bot.x + bot.w * 0.5)
            };
            if self.sdf(cx, 0.5 * (y1b + y2t)) > -0.15 {
                return None;
            }
        }

        // 起点取上胶囊顶边中点；若顶部已深重叠则交由精确圆角矩形并集处理。
        let start = (top.x + top.w * 0.5, top.y);
        if rrect_sdg(start.0, start.1, bot, r2_raw, n2).0 <= 0.5 {
            return None;
        }

        let project = |mut px: f32, mut py: f32| -> Option<(f32, f32, f32, f32)> {
            for _ in 0..3 {
                let (d, gx, gy) = self.sdg(px, py);
                let g2 = gx * gx + gy * gy;
                if !d.is_finite() || g2 <= 1e-4 {
                    return None;
                }
                let s = (d / g2).clamp(-4.0, 4.0);
                px -= gx * s;
                py -= gy * s;
            }
            let (d, gx, gy) = self.sdg(px, py);
            let glen = gx.hypot(gy);
            if !d.is_finite() || d.abs() > 0.25 || glen <= 1e-2 {
                return None;
            }
            Some((px, py, gx / glen, gy / glen))
        };

        let (mut px, mut py, mut nx, mut ny) = project(start.0, start.1)?;
        let p0 = (px, py);
        let mut pts = Vec::with_capacity(192);
        pts.push(D2D_POINT_2F { x: px, y: py });
        let bot_bottom = bot.y + bot.h;
        let mut max_y = py;
        let base_step = 1.8_f32;
        let _ = (r1_raw, r2_raw);

        for step_idx in 0..2000 {
            // 屏幕坐标系 y 向下，外法线 (nx, ny) 顺时针切线为 (-ny, nx)。
            let (tx, ty) = (-ny, nx);
            // 在纯直边远离融合区时允许以稍大步长推进，减少无意义共线顶点。
            let d1 = rrect_sdg(px, py, self.main, self.main_r, 2.0).0;
            let d2 = rrect_sdg(px, py, self.aux, self.aux_r, self.aux_corner_n).0;
            let flat = (nx.abs() > 0.999 || ny.abs() > 0.999) && (d1 - d2).abs() > self.bridge_k + 3.0;
            let step = if flat { 5.0 } else { base_step };

            let (qx, qy, qnx, qny) = project(px + tx * step, py + ty * step)?;
            max_y = max_y.max(qy);

            if step_idx > 12 {
                let dx0 = qx - p0.0;
                let dy0 = qy - p0.1;
                if dx0.hypot(dy0) <= step * 1.2 && dx0 * tx + dy0 * ty >= -step * 0.6 {
                    // 只有真正绕经下方胶囊底边才视为有效单回路，否则回退并集。
                    return (max_y >= bot_bottom - 1.5).then_some(pts);
                }
            }

            // 共线点压缩：三点几乎共线时就地替换末尾点，保持轮廓干净轻量。
            if pts.len() >= 2 {
                let a = pts[pts.len() - 2];
                let b = pts[pts.len() - 1];
                let abx = b.x - a.x;
                let aby = b.y - a.y;
                let aqx = qx - a.x;
                let aqy = qy - a.y;
                let len = aqx.hypot(aqy).max(1e-5);
                let cross = (abx * aqy - aby * aqx).abs() / len;
                if cross < 0.03 && (abx * aqx + aby * aqy) > 0.0 {
                    *pts.last_mut().unwrap() = D2D_POINT_2F { x: qx, y: qy };
                } else {
                    pts.push(D2D_POINT_2F { x: qx, y: qy });
                }
            } else {
                pts.push(D2D_POINT_2F { x: qx, y: qy });
            }

            px = qx;
            py = qy;
            nx = qnx;
            ny = qny;
        }
        None
    }

    /// 构造单一连续封闭的 D2D 外轮廓几何（Solid/Acrylic 填色、外描边与 DComp 裁切共用）。
    pub(crate) fn geometry(&self, factory: &ID2D1Factory) -> Result<ID2D1Geometry> {
        let (top, r1_raw, _, bot, r2_raw, _) = self.ordered();
        let r1 = r1_raw.min(top.w * 0.5).min(top.h * 0.5).max(0.0);
        let r2 = r2_raw.min(bot.w * 0.5).min(bot.h * 0.5).max(0.0);

        let Some(pts) = self.trace_smin_contour() else {
            return union_rounded_rects(factory, top, r1, bot, r2);
        };
        if pts.len() < 8 {
            return union_rounded_rects(factory, top, r1, bot, r2);
        }

        unsafe {
            let path = factory.CreatePathGeometry()?;
            let sink = path.Open()?;
            sink.BeginFigure(pts[0], D2D1_FIGURE_BEGIN_FILLED);
            sink.AddLines(&pts[1..]);
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            sink.Close()?;
            Ok(path.into())
        }
    }
}

fn union_rounded_rects(
    factory: &ID2D1Factory,
    top: Rect,
    r1: f32,
    bot: Rect,
    r2: f32,
) -> Result<ID2D1Geometry> {
    unsafe {
        let g1 = factory.CreateRoundedRectangleGeometry(&D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: top.x,
                top: top.y,
                right: top.x + top.w,
                bottom: top.y + top.h,
            },
            radiusX: r1,
            radiusY: r1,
        })?;
        let g2 = factory.CreateRoundedRectangleGeometry(&D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: bot.x,
                top: bot.y,
                right: bot.x + bot.w,
                bottom: bot.y + bot.h,
            },
            radiusX: r2,
            radiusY: r2,
        })?;
        let path = factory.CreatePathGeometry()?;
        let sink = path.Open()?;
        g1.CombineWithGeometry(&g2, D2D1_COMBINE_MODE_UNION, None, 0.25, &sink)?;
        sink.Close()?;
        Ok(path.into())
    }
}

pub(crate) fn rrect_span_at_y(
    rect: Rect,
    radius: f32,
    y0: f32,
    y1: f32,
    pad: f32,
) -> Option<(f32, f32)> {
    let top = rect.y - pad;
    let bot = rect.y + rect.h + pad;
    if y1 <= top || y0 >= bot || rect.w <= 0.0 || rect.h <= 0.0 {
        return None;
    }
    let left = rect.x - pad;
    let right = rect.x + rect.w + pad;
    let r = (radius + pad)
        .min((right - left) * 0.5)
        .min((bot - top) * 0.5)
        .max(0.0);
    let dist = (r - (y1 - top)).max((y0 - top) - (bot - top - r)).max(0.0);
    let inset = arc_inset(r, dist);
    let x0 = left + inset;
    let x1 = right - inset;
    (x1 > x0).then_some((x0, x1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn place_attached_separates_smoothly_and_activates_bridge() {
        let main = Rect { x: 250.0, y: 8.0, w: 260.0, h: 34.0 };
        let cx = main.x + main.w * 0.5;
        let (aux0, _, k0) = place_attached(main, 340.0, 54.0, 27.0, 0.0, cx, main.w, 760.0, 240.0, false);
        assert!((aux0.y - main.y).abs() < 0.01);
        assert_eq!(k0, 0.0);

        let (aux1, r1, k1) = place_attached(main, 340.0, 54.0, 27.0, 1.0, cx, main.w, 760.0, 240.0, false);
        assert!((aux1.y - (main.y + main.h + ATTACH_GAP_DIP)).abs() < 0.01);
        assert!((aux1.w - 340.0).abs() < 0.01);
        assert!((r1 - 27.0).abs() < 0.01);
        assert!((k1 - BRIDGE_K_DIP).abs() < 0.01);

        // 过冲阶段宽高同步柔和呼吸，不在 1.0 处被硬墙截断。
        let (aux_over, _, _) = place_attached(main, 340.0, 54.0, 27.0, 1.03, cx, main.w, 760.0, 240.0, false);
        assert!(aux_over.w > aux1.w && aux_over.h > aux1.h);

        // 收回中低进度段（0.25）宽/圆角先收聚成圆润水滴，且液桥保持饱满不提前断开成硬直角。
        let (drop_mid, r_mid, k_mid) = place_attached(main, 360.0, 174.0, 28.0, 0.25, cx, main.w, 760.0, 320.0, false);
        assert!(drop_mid.w < 130.0, "droplet mid width should narrow smoothly, got {}", drop_mid.w);
        assert!((r_mid - (drop_mid.w * 0.5).min(drop_mid.h * 0.5)).abs() < 0.01);
        assert!(k_mid > 12.0, "bridge_k must stay active while droplet still protrudes, got {k_mid}");

        // 底部停靠应镜像向上长出，且在极小画布高度下不产生负坐标。
        let main_bot = Rect { x: 250.0, y: 180.0, w: 260.0, h: 34.0 };
        let (aux_b, _, k_b) = place_attached(main_bot, 340.0, 54.0, 27.0, 1.0, cx, main_bot.w, 760.0, 240.0, true);
        assert!((aux_b.y + aux_b.h + ATTACH_GAP_DIP - main_bot.y).abs() < 0.01);
        assert!((k_b - BRIDGE_K_DIP).abs() < 0.01);

        let (aux_clamp, _, _) = place_attached(
            Rect { x: 250.0, y: 80.0, w: 260.0, h: 34.0 },
            520.0,
            261.0,
            28.0,
            1.0,
            cx,
            260.0,
            760.0,
            320.0,
            true,
        );
        assert!(aux_clamp.y >= 4.0);
    }

    #[test]
    fn place_attached_emerges_from_anchor_and_preserves_bridge_when_off_center() {
        let wide_main = Rect { x: 80.0, y: 8.0, w: 600.0, h: 34.0 };
        // 右端组件锚点：起点紧贴该组件槽位，展开后明显偏右且保持充裕重叠。
        let right_cx = 655.0;
        let (a0, _, _) = place_attached(wide_main, 360.0, 174.0, 28.0, 0.0, right_cx, 44.0, 760.0, 320.0, false);
        assert!((a0.w - 44.0).abs() < 0.01);
        assert!(((a0.x + a0.w * 0.5) - right_cx).abs() < 2.0);
        let (a1, _, k1) = place_attached(wide_main, 360.0, 174.0, 28.0, 1.0, right_cx, 44.0, 760.0, 320.0, false);
        assert!(a1.x + a1.w * 0.5 > wide_main.x + wide_main.w * 0.5 + 150.0);
        assert!((k1 - BRIDGE_K_DIP).abs() < 0.01);
        assert!(a1.x >= 4.0 && a1.x + a1.w <= 756.0);

        // 左端媒体锚点：对称偏左展开，不锁回正中。
        let left_cx = 130.0;
        let (l0, _, _) = place_attached(wide_main, 320.0, 142.0, 28.0, 0.0, left_cx, 80.0, 760.0, 320.0, false);
        assert!(((l0.x + l0.w * 0.5) - left_cx).abs() < 2.0);
        let (l1, _, _) = place_attached(wide_main, 320.0, 142.0, 28.0, 1.0, left_cx, 80.0, 760.0, 320.0, false);
        assert!(l1.x + l1.w * 0.5 < wide_main.x + wide_main.w * 0.5 - 150.0);

        // 主条与卡片宽度相近时，右端锚点仍可明显偏右而不是卡死居中。
        let near_main = Rect { x: 210.0, y: 8.0, w: 340.0, h: 34.0 };
        let (n1, _, _) = place_attached(near_main, 360.0, 174.0, 28.0, 1.0, 520.0, 44.0, 760.0, 320.0, false);
        assert!(n1.x + n1.w * 0.5 > near_main.x + near_main.w * 0.5 + 60.0);
    }

    #[test]
    fn bridge_shape_contour_and_span_match_smin_across_gaps_and_widths() {
        let cases = [
            // (main, main_r, aux_w, aux_h, aux_r, anchor_cx, anchor_w)
            // 窄主条 + 宽通知（居中）
            (Rect { x: 280.0, y: 8.0, w: 200.0, h: 34.0 }, 17.0, 340.0, 54.0, 27.0, 380.0, 200.0),
            // 窄主条 + 极宽日历（偏右）
            (Rect { x: 280.0, y: 8.0, w: 200.0, h: 34.0 }, 17.0, 520.0, 261.0, 28.0, 460.0, 44.0),
            // 宽歌词主条 + 窄系统横幅（居中）
            (Rect { x: 100.0, y: 8.0, w: 540.0, h: 40.0 }, 20.0, 230.0, 36.0, 18.0, 370.0, 540.0),
            // 宽主条 + 最右时钟卡片（偏右并适度外溢）
            (Rect { x: 80.0, y: 8.0, w: 600.0, h: 34.0 }, 17.0, 360.0, 174.0, 28.0, 655.0, 44.0),
            // 宽主条 + 最左媒体卡片（偏左并适度外溢）
            (Rect { x: 80.0, y: 8.0, w: 600.0, h: 34.0 }, 17.0, 320.0, 142.0, 28.0, 120.0, 80.0),
            // 等宽主条 + 右端展开卡片
            (Rect { x: 210.0, y: 8.0, w: 340.0, h: 34.0 }, 17.0, 360.0, 174.0, 28.0, 520.0, 44.0),
        ];
        for (main, mr, aw, ah, ar, acx, aw_start) in cases {
            for progress in [0.35_f32, 0.65, 0.85, 1.0, 1.05] {
                let (aux, r, k) = place_attached(main, aw, ah, ar, progress, acx, aw_start, 760.0, 420.0, false);
                let shape = BridgeShape { main, main_r: mr, aux, aux_r: r, bridge_k: k, aux_corner_n: 2.0 };
                if k > 1.0 {
                    let pts = shape
                        .trace_smin_contour()
                        .expect("connected smin shape must trace a single closed contour");
                    assert!(pts.len() >= 16);
                    for p in &pts {
                        assert!(
                            shape.sdf(p.x, p.y).abs() < 0.08,
                            "contour point ({}, {}) deviated: sdf={}",
                            p.x,
                            p.y,
                            shape.sdf(p.x, p.y)
                        );
                    }
                    // 检查液桥中点行 span_at_y 精确贴合 smin 肩部（不削肩也不过度外扩）。
                    let ym = 0.5 * (main.y + main.h + aux.y);
                    let (sx0, sx1) = shape.span_at_y(ym, ym, 0.0).unwrap();
                    assert!(shape.sdf(sx0 - 0.5, ym) > 0.0);
                    assert!(shape.sdf(sx1 + 0.5, ym) > 0.0);
                    assert!(shape.sdf(sx0 + 0.5, ym) <= 0.0);
                    assert!(shape.sdf(sx1 - 0.5, ym) <= 0.0);
                    // 1px 扫描带必须包住单点跨度（防 HRGN 在斜肩处削边）。
                    let (bx0, bx1) = shape.span_at_y(ym - 0.5, ym + 0.5, 0.0).unwrap();
                    assert!(bx0 <= sx0 + 0.01 && bx1 >= sx1 - 0.01);
                }
            }
        }
    }
}
