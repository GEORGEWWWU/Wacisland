use windows::core::Result;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_END_CLOSED, D2D_POINT_2F, D2D_RECT_F,
};
use windows::Win32::Graphics::Direct2D::{
    ID2D1Factory, ID2D1Geometry, D2D1_COMBINE_MODE_UNION, D2D1_ROUNDED_RECT,
};

use super::renderer::Rect;
use super::side::arc_inset;

/// 主胶囊与附着卡片在完全展开态下的净距（DIP）。
pub(crate) const ATTACH_GAP_DIP: f32 = 6.0;
/// 液态连接桥平滑融合半径（DIP），满足 g = 6 时 d_mid = -1.5 且过冲至 g = 8 时仍连续桥接。
pub(crate) const BRIDGE_K_DIP: f32 = 18.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct BridgeShape {
    pub main: Rect,
    pub main_r: f32,
    pub aux: Rect,
    pub aux_r: f32,
    pub bridge_k: f32,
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

/// 标准 L2 圆角矩形解析距离与梯度，与 liquid_glass.hlsl 的 sdg_rrect(n=2) 严格同源。
#[inline]
fn rrect_sdg(x: f32, y: f32, rect: Rect, r_raw: f32) -> (f32, f32, f32) {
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
        let qx = wx.max(0.0);
        let qy = wy.max(0.0);
        let l = qx.hypot(qy).max(1e-7);
        (l - r, sx * qx / l, sy * qy / l)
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

/// 根据主胶囊位置、附着卡片目标尺寸与展开进度计算实时附着矩形、圆角和液桥半径。
#[allow(clippy::too_many_arguments)]
pub(crate) fn place_attached(
    main: Rect,
    aux_w: f32,
    aux_h: f32,
    aux_r: f32,
    progress: f32,
    canvas_w: f32,
    canvas_h: f32,
    bottom_anchor: bool,
) -> (Rect, f32, f32) {
    let t_size = progress.clamp(0.0, 1.0);
    let t_pos = progress.clamp(0.0, 1.06);
    let w_start = main.w.min(aux_w).max(32.0);
    let h_start = main.h.min(aux_h).max(20.0);
    let w = lerp(w_start, aux_w, t_size).clamp(32.0, (canvas_w - 8.0).max(32.0));
    let h = lerp(h_start, aux_h, t_size).max(20.0);
    let r = aux_r.min(w * 0.5).min(h * 0.5).max(8.0);
    let max_x = (canvas_w - 4.0 - w).max(4.0);
    let x = (main.x + (main.w - w) * 0.5).clamp(4.0, max_x);

    let (start_y, final_y) = if bottom_anchor {
        (main.y + main.h - h, main.y - h - ATTACH_GAP_DIP)
    } else {
        (main.y, main.y + main.h + ATTACH_GAP_DIP)
    };
    let max_y = (canvas_h - 4.0 - h).max(4.0);
    let y = (start_y + (final_y - start_y) * t_pos).clamp(4.0, max_y);
    let gap = if bottom_anchor {
        main.y - (y + h)
    } else {
        y - (main.y + main.h)
    };
    // 深重叠阶段抑制液桥外扩，分离进入过渡带后平滑激活液态桥接。
    let bridge_k = smoothstep(-10.0, 4.0, gap) * BRIDGE_K_DIP;
    (Rect { x, y, w, h }, r, bridge_k)
}

impl BridgeShape {
    /// 按纵向先后排序返回 `(top, top_r, bot, bot_r)`，同时兼容顶部与底部停靠。
    fn ordered(&self) -> (Rect, f32, Rect, f32) {
        if self.main.y <= self.aux.y {
            (self.main, self.main_r, self.aux, self.aux_r)
        } else {
            (self.aux, self.aux_r, self.main, self.main_r)
        }
    }

    #[inline]
    pub(crate) fn sdg(&self, x: f32, y: f32) -> (f32, f32, f32) {
        let a = rrect_sdg(x, y, self.main, self.main_r);
        let b = rrect_sdg(x, y, self.aux, self.aux_r);
        smin_sdg(a, b, self.bridge_k)
    }

    #[inline]
    pub(crate) fn sdf(&self, x: f32, y: f32) -> f32 {
        self.sdg(x, y).0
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
        let (top, _, bot, _) = self.ordered();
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
            let new_l = if self.sdf(cur_l - 0.12, ys) <= pad {
                let mut lo = out_l;
                let mut hi = cur_l;
                for _ in 0..12 {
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
            let new_r = if self.sdf(cur_r + 0.12, ys) <= pad {
                let mut lo = cur_r;
                let mut hi = out_r;
                for _ in 0..12 {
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
        let (top, r1_raw, bot, r2_raw) = self.ordered();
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
        if rrect_sdg(start.0, start.1, bot, r2_raw).0 <= 0.5 {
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

        for step_idx in 0..1400 {
            // 屏幕坐标系 y 向下，外法线 (nx, ny) 顺时针切线为 (-ny, nx)。
            let (tx, ty) = (-ny, nx);
            // 在纯直边远离融合区时允许以稍大步长推进，减少无意义共线顶点。
            let d1 = rrect_sdg(px, py, self.main, self.main_r).0;
            let d2 = rrect_sdg(px, py, self.aux, self.aux_r).0;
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
        let (top, r1_raw, bot, r2_raw) = self.ordered();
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
        let (aux0, _, k0) = place_attached(main, 340.0, 54.0, 27.0, 0.0, 760.0, 240.0, false);
        assert!((aux0.y - main.y).abs() < 0.01);
        assert_eq!(k0, 0.0);

        let (aux1, r1, k1) = place_attached(main, 340.0, 54.0, 27.0, 1.0, 760.0, 240.0, false);
        assert!((aux1.y - (main.y + main.h + ATTACH_GAP_DIP)).abs() < 0.01);
        assert!((aux1.w - 340.0).abs() < 0.01);
        assert!((r1 - 27.0).abs() < 0.01);
        assert!((k1 - BRIDGE_K_DIP).abs() < 0.01);

        // 底部停靠应镜像向上长出，且在极小画布高度下不产生负坐标。
        let main_bot = Rect { x: 250.0, y: 180.0, w: 260.0, h: 34.0 };
        let (aux_b, _, k_b) = place_attached(main_bot, 340.0, 54.0, 27.0, 1.0, 760.0, 240.0, true);
        assert!((aux_b.y + aux_b.h + ATTACH_GAP_DIP - main_bot.y).abs() < 0.01);
        assert!((k_b - BRIDGE_K_DIP).abs() < 0.01);

        let (aux_clamp, _, _) = place_attached(
            Rect { x: 250.0, y: 80.0, w: 260.0, h: 34.0 },
            520.0,
            261.0,
            28.0,
            1.0,
            760.0,
            320.0,
            true,
        );
        assert!(aux_clamp.y >= 4.0);
    }

    #[test]
    fn bridge_shape_contour_and_span_match_smin_across_gaps_and_widths() {
        let cases = [
            // 窄主条 + 宽通知
            (Rect { x: 280.0, y: 8.0, w: 200.0, h: 34.0 }, 17.0, 340.0, 54.0, 27.0),
            // 窄主条 + 极宽日历
            (Rect { x: 280.0, y: 8.0, w: 200.0, h: 34.0 }, 17.0, 520.0, 261.0, 28.0),
            // 宽歌词主条 + 窄系统横幅
            (Rect { x: 100.0, y: 8.0, w: 540.0, h: 40.0 }, 20.0, 230.0, 36.0, 18.0),
        ];
        for (main, mr, aw, ah, ar) in cases {
            for progress in [0.35_f32, 0.65, 0.85, 1.0, 1.05] {
                let (aux, r, k) = place_attached(main, aw, ah, ar, progress, 760.0, 420.0, false);
                let shape = BridgeShape { main, main_r: mr, aux, aux_r: r, bridge_k: k };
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
