use windows::core::Interface;
use windows::Win32::Graphics::Direct2D::Common::{D2D1_COLOR_F, D2D_POINT_2F};
use windows::Win32::Graphics::Direct2D::{
    ID2D1DeviceContext5, ID2D1RenderTarget, ID2D1SolidColorBrush, D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_ELLIPSE,
    D2D1_ROUNDED_RECT,
};
use windows::Win32::Graphics::DirectWrite::{IDWriteTextFormat, DWRITE_MEASURING_MODE_NATURAL};

use crate::config::GlassMaterial;
use crate::gfx::rgba;
use crate::gfx::svg::{IconKind, SvgIconCache};
use crate::island::renderer::Rect;
use crate::physics::clamp01;

// Share a brush only for this paint pass; no device resources survive the window/frame.
struct PaintBrush {
    key: usize,
    brush: ID2D1SolidColorBrush,
    bounds: Option<(f32, f32)>,
}
thread_local! {
    static PAINT_BRUSH: std::cell::RefCell<Option<PaintBrush>> = const { std::cell::RefCell::new(None) };
}
pub(crate) struct PaintScope(Option<PaintBrush>, std::marker::PhantomData<std::rc::Rc<()>>);
impl PaintScope {
    pub(crate) fn begin(dc: &ID2D1DeviceContext5) -> Self {
        let brush = unsafe { dc.CreateSolidColorBrush(&rgba(0.0, 0.0, 0.0, 1.0), None).ok() };
        let size = unsafe { dc.GetSize() };
        let mut transform = windows::Foundation::Numerics::Matrix3x2::default();
        unsafe { dc.GetTransform(&mut transform); }
        // These window paint passes use client coordinates. Disable culling for transformed targets.
        let bounds = (size.width > 0.0 && size.height > 0.0
            && transform.M11 == 1.0 && transform.M22 == 1.0 && transform.M12 == 0.0
            && transform.M21 == 0.0 && transform.M31 == 0.0 && transform.M32 == 0.0)
            .then_some((size.width, size.height));
        let previous = PAINT_BRUSH.with(|slot| slot.replace(brush.map(|brush| PaintBrush { key: dc.as_raw() as usize, brush, bounds })));
        Self(previous, std::marker::PhantomData)
    }
}
impl Drop for PaintScope {
    fn drop(&mut self) { PAINT_BRUSH.with(|slot| { slot.replace(self.0.take()); }); }
}
fn with_brush(dc: &ID2D1DeviceContext5, color: D2D1_COLOR_F, rect: Rect, padding: f32, draw: impl FnOnce(&ID2D1SolidColorBrush)) {
    PAINT_BRUSH.with(|slot| {
        let cached = slot.borrow();
        if let Some(paint) = cached.as_ref().filter(|paint| paint.key == dc.as_raw() as usize) {
            if paint.bounds.is_some_and(|(w, h)| rect.x + rect.w + padding < 0.0
                || rect.y + rect.h + padding < 0.0 || rect.x - padding > w || rect.y - padding > h) {
                return;
            }
            unsafe { paint.brush.SetColor(&color); }
            draw(&paint.brush);
        } else if let Ok(brush) = unsafe { dc.CreateSolidColorBrush(&color, None) } {
            draw(&brush);
        }
    });
}

// Only populated while locating a search result; no retained strings or row registry.
thread_local! {
    static SEARCH_TRACE: std::cell::Cell<Option<(&'static str, Option<Rect>)>> = const { std::cell::Cell::new(None) };
}
pub(super) fn begin_search_trace(title: Option<&'static str>) {
    SEARCH_TRACE.with(|state| state.set(title.map(|title| (title, None))));
}
pub(super) fn search_trace_rect() -> Option<Rect> {
    SEARCH_TRACE.with(|state| state.replace(None).and_then(|(_, rect)| rect))
}
fn trace_search_row(title: &str, rect: Rect) {
    SEARCH_TRACE.with(|state| {
        if let Some((wanted, previous)) = state.get() {
            if title == wanted && previous.is_none_or(|r| rect.h > r.h) {
                state.set(Some((wanted, Some(rect))));
            }
        }
    });
}

/// Modern flat tonal cool-slate theme (borderless luminance hierarchy).
#[derive(Debug, Clone, Copy)]
pub struct Theme {
    pub dark: bool,
    pub window_tint: D2D1_COLOR_F,
    pub rail_bg: D2D1_COLOR_F,
    pub card_bg: D2D1_COLOR_F,
    pub popup_bg: D2D1_COLOR_F,
    pub hover_bg: D2D1_COLOR_F,
    pub active_bg: D2D1_COLOR_F,
    pub text_primary: D2D1_COLOR_F,
    pub text_secondary: D2D1_COLOR_F,
    pub text_muted: D2D1_COLOR_F,
    pub icon_primary: u32,
    pub icon_muted: u32,
    pub accent: D2D1_COLOR_F,
    pub accent_fg: D2D1_COLOR_F,
    pub accent_hex: u32,
    pub accent_fg_hex: u32,
    pub pill_bg: D2D1_COLOR_F,
}

impl Theme {
    pub fn from_dark(dark: bool) -> Self {
        if dark {
            Self {
                dark: true,
                window_tint: rgba(0.067, 0.067, 0.067, 1.0),
                rail_bg: rgba(0.098, 0.098, 0.098, 1.0),
                card_bg: rgba(0.118, 0.118, 0.118, 1.0),
                popup_bg: rgba(0.169, 0.169, 0.169, 1.0),
                hover_bg: rgba(1.0, 1.0, 1.0, 0.085),
                active_bg: rgba(1.0, 1.0, 1.0, 0.115),
                text_primary: rgba(0.953, 0.953, 0.953, 0.98),
                text_secondary: rgba(0.710, 0.710, 0.710, 0.95),
                text_muted: rgba(0.525, 0.525, 0.525, 0.92),
                icon_primary: 0xF3F3F3,
                icon_muted: 0x8E8E8E,
                accent: rgba(0.102, 0.451, 0.784, 1.0),
                accent_fg: rgba(0.985, 0.992, 1.0, 1.0),
                accent_hex: 0x1A73C8,
                accent_fg_hex: 0xFFFFFF,
                pill_bg: rgba(1.0, 1.0, 1.0, 0.055),
            }
        } else {
            Self {
                dark: false,
                window_tint: rgba(0.945, 0.945, 0.945, 0.96),
                rail_bg: rgba(0.976, 0.976, 0.976, 0.99),
                card_bg: rgba(0.988, 0.988, 0.988, 0.99),
                popup_bg: rgba(0.941, 0.941, 0.941, 0.99),
                hover_bg: rgba(0.0, 0.0, 0.0, 0.072),
                active_bg: rgba(0.0, 0.0, 0.0, 0.098),
                text_primary: rgba(0.102, 0.102, 0.102, 0.98),
                text_secondary: rgba(0.353, 0.353, 0.353, 0.95),
                text_muted: rgba(0.498, 0.498, 0.498, 0.92),
                icon_primary: 0x1A1A1A,
                icon_muted: 0x767676,
                accent: rgba(0.000, 0.353, 0.620, 1.0),
                accent_fg: rgba(1.0, 1.0, 1.0, 0.99),
                accent_hex: 0x005A9E,
                accent_fg_hex: 0xFFFFFF,
                pill_bg: rgba(0.0, 0.0, 0.0, 0.048),
            }
        }
    }
}

fn fill_circle(dc: &ID2D1DeviceContext5, cx: f32, cy: f32, r: f32, color: D2D1_COLOR_F) {
    let bounds = Rect { x: cx - r, y: cy - r, w: r * 2.0, h: r * 2.0 };
    unsafe {
        with_brush(dc, color, bounds, 1.0, |br| {
            dc.FillEllipse(
                &D2D1_ELLIPSE { point: D2D_POINT_2F { x: cx, y: cy }, radiusX: r, radiusY: r },
                br,
            );
        });
    }
}

pub fn fill_rr(dc: &ID2D1DeviceContext5, rect: Rect, r: f32, color: D2D1_COLOR_F) {
    unsafe {
        with_brush(dc, color, rect, 1.0, |br| {
            dc.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: rect.d2d(),
                    radiusX: r,
                    radiusY: r,
                },
                br,
            );
        });
    }
}

pub fn stroke_rr(dc: &ID2D1DeviceContext5, rect: Rect, r: f32, width: f32, color: D2D1_COLOR_F) {
    unsafe {
        with_brush(dc, color, rect, width.abs() * 0.5 + 1.0, |br| {
            dc.DrawRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: rect.d2d(),
                    radiusX: r,
                    radiusY: r,
                },
                br,
                width,
                None,
            );
        });
    }
}

pub fn draw_text_s(
    dc: &ID2D1DeviceContext5,
    text: &str,
    fmt: &IDWriteTextFormat,
    rect: Rect,
    color: D2D1_COLOR_F,
) {
    trace_search_row(text, rect);
    crate::gfx::with_utf16(text, |wide| {
        unsafe {
            with_brush(dc, color, rect, 1.0, |br| {
                let rt: &ID2D1RenderTarget = dc;
                rt.DrawText(
                    wide,
                    fmt,
                    &rect.d2d(),
                    br,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    DWRITE_MEASURING_MODE_NATURAL,
                );
            });
        }
    });
}

/// Borderless flat tonal card (8dp radius).
pub fn draw_card(dc: &ID2D1DeviceContext5, rect: Rect, theme: &Theme) {
    fill_rr(dc, rect, 8.0, theme.card_bg);
}

/// Clean row header: understated 15dp monochrome icon (no heavy background box) + tight title/subtitle.
#[allow(clippy::too_many_arguments)]
pub fn draw_setting_row_header(
    dc: &ID2D1DeviceContext5,
    svg: &mut SvgIconCache,
    row: Rect,
    icon: IconKind,
    title: &str,
    subtitle: &str,
    theme: &Theme,
    fmt_title: &IDWriteTextFormat,
    fmt_sub: &IDWriteTextFormat,
    right_reserve: f32,
) {
    trace_search_row(title, row);
    svg.draw(
        dc,
        icon,
        row.x + 20.0,
        row.y + row.h * 0.5,
        15.0,
        theme.icon_muted,
        0.92,
    );

    let tx = row.x + 38.0;
    let tw = (row.w - 46.0 - right_reserve).max(80.0);
    let title_y = row.y + (row.h - 34.0).max(8.0) * 0.5;
    draw_text_s(
        dc,
        title,
        fmt_title,
        Rect {
            x: tx,
            y: title_y,
            w: tw,
            h: 18.0,
        },
        theme.text_primary,
    );
    draw_text_s(
        dc,
        subtitle,
        fmt_sub,
        Rect {
            x: tx,
            y: title_y + 17.5,
            w: tw,
            h: 16.0,
        },
        theme.text_muted,
    );
}

/// Crisp pill-shaped feature highlight tag rendered beside a setting row title (e.g., "小雨助手").
pub fn draw_feature_tag(
    dc: &ID2D1DeviceContext5,
    rect: Rect,
    label: &str,
    theme: &Theme,
    fmt: &IDWriteTextFormat,
) {
    let (bg, fg) = if theme.dark {
        (rgba(0.102, 0.451, 0.784, 0.22), rgba(0.68, 0.86, 1.0, 0.98))
    } else {
        (rgba(0.000, 0.353, 0.620, 0.12), rgba(0.000, 0.310, 0.560, 0.98))
    };
    let radius = (rect.h * 0.5).min(8.5);
    fill_rr(dc, rect, radius, bg);
    draw_text_s(
        dc,
        label,
        fmt,
        Rect {
            x: rect.x,
            y: rect.y - 0.4,
            w: rect.w,
            h: rect.h,
        },
        fg,
    );
}

/// Minimalist flat dropdown selector button (5dp radius).
#[allow(clippy::too_many_arguments)]
pub fn draw_dropdown(
    dc: &ID2D1DeviceContext5,
    svg: &mut SvgIconCache,
    rect: Rect,
    selected_label: &str,
    open: bool,
    hovered: bool,
    theme: &Theme,
    fmt: &IDWriteTextFormat,
) {
    let bg = if open {
        theme.active_bg
    } else if hovered {
        theme.hover_bg
    } else {
        theme.pill_bg
    };
    fill_rr(dc, rect, 6.0, bg);
    draw_text_s(
        dc,
        selected_label,
        fmt,
        Rect {
            x: rect.x + 10.0,
            y: rect.y,
            w: (rect.w - 28.0).max(20.0),
            h: rect.h,
        },
        theme.text_primary,
    );
    svg.draw(
        dc,
        IconKind::ChevronDown,
        rect.x + rect.w - 13.0,
        rect.y + rect.h * 0.5,
        12.0,
        if open {
            theme.icon_primary
        } else {
            theme.icon_muted
        },
        0.9,
    );
}

/// Disabled/locked dropdown button (e.g., lyric transition locked by Performance Mode).
#[allow(clippy::too_many_arguments)]
pub fn draw_dropdown_disabled(
    dc: &ID2D1DeviceContext5,
    svg: &mut SvgIconCache,
    rect: Rect,
    selected_label: &str,
    theme: &Theme,
    fmt: &IDWriteTextFormat,
) {
    fill_rr(dc, rect, 6.0, theme.pill_bg);
    draw_text_s(
        dc,
        selected_label,
        fmt,
        Rect {
            x: rect.x + 10.0,
            y: rect.y,
            w: (rect.w - 28.0).max(20.0),
            h: rect.h,
        },
        theme.text_muted,
    );
    svg.draw(
        dc,
        IconKind::ChevronDown,
        rect.x + rect.w - 13.0,
        rect.y + rect.h * 0.5,
        12.0,
        theme.icon_muted,
        0.4,
    );
}

/// Compact flat stepper button (`-` / `+`) used for numeric adjustments like lyric delay offset.
pub fn draw_stepper_button(
    dc: &ID2D1DeviceContext5,
    rect: Rect,
    symbol: &str,
    hovered: bool,
    theme: &Theme,
    fmt: &IDWriteTextFormat,
) {
    fill_rr(dc, rect, 6.0, if hovered { theme.hover_bg } else { theme.pill_bg });
    draw_text_s(dc, symbol, fmt, rect, theme.text_primary);
}

pub const DROPDOWN_ITEM_GAP: f32 = 3.0;

/// Floating dropdown popup menu with rounded corners and tactile option spacing.
#[allow(clippy::too_many_arguments)]
pub fn draw_dropdown_popup(
    dc: &ID2D1DeviceContext5,
    svg: &mut SvgIconCache,
    popup_rect: Rect,
    options: &[&str],
    item_h: f32,
    selected_idx: usize,
    hovered_idx: Option<usize>,
    theme: &Theme,
    fmt: &IDWriteTextFormat,
    selected_indices: &[usize],
) {
    fill_rr(dc, popup_rect, 8.0, theme.popup_bg);

    let pad = 4.0;
    let step = item_h + DROPDOWN_ITEM_GAP;
    // Reserve right gutter for ↑/↓ reorder buttons only when 2+ items are selected.
    let has_reorder = selected_indices.len() > 1;
    let text_right_pad = if has_reorder { 44.0 } else { 26.0 };
    for (i, label) in options.iter().enumerate() {
        let ir = Rect {
            x: popup_rect.x + pad,
            y: popup_rect.y + pad + (i as f32) * step,
            w: popup_rect.w - pad * 2.0,
            h: item_h,
        };
        let is_sel = if selected_indices.is_empty() {
            i == selected_idx
        } else {
            selected_indices.contains(&i)
        };
        let is_hov = hovered_idx == Some(i);
        if is_sel {
            fill_rr(dc, ir, 5.0, theme.active_bg);
        } else if is_hov {
            fill_rr(dc, ir, 5.0, theme.hover_bg);
        }
        draw_text_s(
            dc,
            label,
            fmt,
            Rect {
                x: ir.x + 8.0,
                y: ir.y,
                w: ir.w - text_right_pad,
                h: ir.h,
            },
            if is_sel {
                theme.text_primary
            } else {
                theme.text_secondary
            },
        );
        if is_sel && !has_reorder {
            svg.draw(
                dc,
                IconKind::Check,
                ir.x + ir.w - 12.0,
                ir.y + ir.h * 0.5,
                12.0,
                theme.icon_primary,
                1.0,
            );
        }
    }
}

/// Slim flat tonal toggle switch (38x20dp, borderless).
pub fn draw_toggle(
    dc: &ID2D1DeviceContext5,
    rect: Rect,
    checked: bool,
    hovered: bool,
    theme: &Theme,
) {
    let r = rect.h * 0.5;
    fill_rr(
        dc,
        rect,
        r,
        if checked {
            theme.accent
        } else if hovered {
            theme.hover_bg
        } else {
            theme.pill_bg
        },
    );
    let pad = 2.5;
    let knob_r = (rect.h - pad * 2.0) * 0.5;
    let kx = if checked { rect.x + rect.w - pad - knob_r } else { rect.x + pad + knob_r };
    let knob_color = if checked { theme.accent_fg } else { theme.text_secondary };
    fill_circle(dc, kx, rect.y + r, knob_r, knob_color);
}

/// Greyed-out, non-interactive OFF toggle switch (used when locked by Performance Mode).
pub fn draw_toggle_disabled(dc: &ID2D1DeviceContext5, rect: Rect, theme: &Theme) {
    let r = rect.h * 0.5;
    fill_rr(dc, rect, r, theme.pill_bg);
    let pad = 2.5;
    let knob_r = (rect.h - pad * 2.0) * 0.5;
    let knob_color = D2D1_COLOR_F { a: 0.42, ..theme.text_muted };
    fill_circle(dc, rect.x + pad + knob_r, rect.y + r, knob_r, knob_color);
}

/// Crisp flat slider + compact 4dp numeric badge.
#[allow(clippy::too_many_arguments)]
pub fn draw_slider(
    dc: &ID2D1DeviceContext5,
    track_rect: Rect,
    ratio: f32,
    value_label: &str,
    hovered: bool,
    dragging: bool,
    theme: &Theme,
    fmt_badge: &IDWriteTextFormat,
) {
    let ratio = clamp01(ratio);
    let cy = track_rect.y + track_rect.h * 0.5;
    let bar_h = 3.5;
    let bar_rect = Rect {
        x: track_rect.x,
        y: cy - bar_h * 0.5,
        w: track_rect.w,
        h: bar_h,
    };

    fill_rr(dc, bar_rect, 1.75, theme.pill_bg);

    let fill_w = (bar_rect.w * ratio).max(3.5);
    fill_rr(
        dc,
        Rect {
            x: bar_rect.x,
            y: bar_rect.y,
            w: fill_w,
            h: bar_h,
        },
        1.75,
        theme.accent,
    );

    let kx = bar_rect.x + bar_rect.w * ratio;
    let thumb_r = if dragging {
        6.5
    } else if hovered {
        6.0
    } else {
        5.2
    };
    fill_circle(dc, kx, cy, thumb_r, theme.accent);
    fill_circle(dc, kx, cy, thumb_r * 0.38, theme.accent_fg);

    let badge = Rect {
        x: track_rect.x + track_rect.w + 10.0,
        y: cy - 10.0,
        w: 48.0,
        h: 20.0,
    };
    fill_rr(dc, badge, 4.0, theme.pill_bg);
    draw_text_s(dc, value_label, fmt_badge, badge, theme.text_primary);
}

/// Borderless tonal Material Preview Card (8dp radius).
#[allow(clippy::too_many_arguments)]
pub fn draw_material_card(
    dc: &ID2D1DeviceContext5,
    svg: &mut SvgIconCache,
    rect: Rect,
    material: GlassMaterial,
    selected: bool,
    hovered: bool,
    theme: &Theme,
    fmt_title: &IDWriteTextFormat,
    fmt_sub: &IDWriteTextFormat,
) {
    let bg = if selected {
        theme.active_bg
    } else if hovered {
        theme.hover_bg
    } else {
        theme.card_bg
    };
    fill_rr(dc, rect, 8.0, bg);

    // Compact neutral desktop preview strip
    let pv = Rect {
        x: rect.x + 8.0,
        y: rect.y + 8.0,
        w: rect.w - 16.0,
        h: 48.0,
    };
    let pv_bg = match material {
        GlassMaterial::Solid => {
            if theme.dark {
                rgba(0.16, 0.16, 0.18, 0.95)
            } else {
                rgba(0.86, 0.86, 0.89, 0.95)
            }
        }
        GlassMaterial::Acrylic => {
            if theme.dark {
                rgba(0.22, 0.23, 0.25, 0.95)
            } else {
                rgba(0.82, 0.84, 0.87, 0.95)
            }
        }
        GlassMaterial::LiquidGlass => {
            if theme.dark {
                rgba(0.26, 0.30, 0.36, 0.95)
            } else {
                rgba(0.84, 0.88, 0.94, 0.95)
            }
        }
    };
    fill_rr(dc, pv, 4.0, pv_bg);

    // Subtle geometric desktop blocks behind the pill to showcase translucency & edge refraction
    let block_col = if material == GlassMaterial::LiquidGlass {
        if theme.dark {
            rgba(0.76, 0.86, 1.0, 0.28)
        } else {
            rgba(0.30, 0.48, 0.78, 0.22)
        }
    } else if theme.dark {
        rgba(1.0, 1.0, 1.0, 0.14)
    } else {
        rgba(0.0, 0.0, 0.0, 0.10)
    };
    fill_rr(
        dc,
        Rect {
            x: pv.x + pv.w * 0.18,
            y: pv.y + 8.0,
            w: 36.0,
            h: 32.0,
        },
        3.0,
        block_col,
    );
    fill_rr(
        dc,
        Rect {
            x: pv.x + pv.w * 0.56,
            y: pv.y + 12.0,
            w: 44.0,
            h: 26.0,
        },
        3.0,
        block_col,
    );

    // Mini Dynamic Island pill (authentic 3.5:1 ratio)
    let mp_w = (pv.w - 28.0).clamp(72.0, 92.0);
    let mp = Rect {
        x: pv.x + (pv.w - mp_w) * 0.5,
        y: pv.y + 13.0,
        w: mp_w,
        h: 22.0,
    };
    match material {
        GlassMaterial::Solid => fill_rr(dc, mp, 11.0, rgba(0.05, 0.05, 0.06, 0.99)),
        GlassMaterial::Acrylic => fill_rr(dc, mp, 11.0, rgba(0.08, 0.09, 0.11, 0.68)),
        GlassMaterial::LiquidGlass => {
            // Ultra-sheer theme-matched glass body with top-bright / bottom-soft vertical specular
            let body = if theme.dark {
                rgba(0.05, 0.055, 0.07, 0.26)
            } else {
                rgba(1.0, 1.0, 1.0, 0.32)
            };
            fill_rr(dc, mp, 11.0, body);
            // Bright top specular highlight (no left/right border)
            fill_rr(
                dc,
                Rect {
                    x: mp.x + 10.0,
                    y: mp.y + 0.6,
                    w: (mp.w - 20.0).max(8.0),
                    h: 1.4,
                },
                0.7,
                rgba(1.0, 1.0, 1.0, 0.92),
            );
            // Softer bottom secondary specular highlight
            fill_rr(
                dc,
                Rect {
                    x: mp.x + 12.0,
                    y: mp.y + mp.h - 1.8,
                    w: (mp.w - 24.0).max(8.0),
                    h: 1.0,
                },
                0.5,
                rgba(1.0, 1.0, 1.0, 0.38),
            );
        }
    }
    // Minimal monochrome dot + 3 bars inside preview pill
    let fg_pill = if material == GlassMaterial::LiquidGlass && !theme.dark {
        rgba(0.10, 0.12, 0.16, 0.88)
    } else {
        rgba(0.95, 0.95, 0.96, 0.92)
    };
    fill_rr(
        dc,
        Rect {
            x: mp.x + 8.0,
            y: mp.y + 7.0,
            w: 8.0,
            h: 8.0,
        },
        4.0,
        fg_pill,
    );
    for (i, h) in [6.0f32, 11.0, 5.0].iter().enumerate() {
        fill_rr(
            dc,
            Rect {
                x: mp.x + mp.w - 20.0 + (i as f32) * 4.2,
                y: mp.y + (mp.h - h) * 0.5,
                w: 2.2,
                h: *h,
            },
            1.1,
            fg_pill,
        );
    }

    if selected {
        let cx = rect.x + rect.w - 16.0;
        let cy = rect.y + 16.0;
        fill_circle(dc, cx, cy, 7.5, theme.accent);
        svg.draw(dc, IconKind::Check, cx, cy, 10.0, theme.accent_fg_hex, 1.0);
    }

    draw_text_s(
        dc,
        material.label_zh(),
        fmt_title,
        Rect {
            x: rect.x + 10.0,
            y: pv.y + pv.h + 7.0,
            w: rect.w - 20.0,
            h: 18.0,
        },
        theme.text_primary,
    );
    draw_text_s(
        dc,
        material.subtitle_zh(),
        fmt_sub,
        Rect {
            x: rect.x + 10.0,
            y: pv.y + pv.h + 25.0,
            w: rect.w - 20.0,
            h: 16.0,
        },
        theme.text_muted,
    );
}

/// Compact square per-parameter reset icon button (22x22dp, 4dp radius).
pub fn draw_reset_icon_btn(
    dc: &ID2D1DeviceContext5,
    svg: &mut SvgIconCache,
    rect: Rect,
    modified: bool,
    hovered: bool,
    theme: &Theme,
) {
    if hovered {
        fill_rr(dc, rect, 5.0, theme.hover_bg);
    } else if modified {
        fill_rr(dc, rect, 5.0, theme.pill_bg);
    }
    svg.draw(
        dc,
        IconKind::Reset,
        rect.x + rect.w * 0.5,
        rect.y + rect.h * 0.5,
        11.5,
        if hovered || modified {
            theme.icon_primary
        } else {
            theme.icon_muted
        },
        if hovered {
            0.96
        } else if modified {
            0.85
        } else {
            0.35
        },
    );
}

/// Crisp flat action button (5dp radius, solid monochrome primary / bordered secondary).
#[allow(clippy::too_many_arguments)]
pub fn draw_action_button(
    dc: &ID2D1DeviceContext5,
    svg: &mut SvgIconCache,
    rect: Rect,
    icon: IconKind,
    label: &str,
    primary: bool,
    hovered: bool,
    theme: &Theme,
    fmt: &IDWriteTextFormat,
) {
    if primary {
        fill_rr(dc, rect, 5.0, theme.accent);
        if hovered {
            fill_rr(
                dc,
                rect,
                5.0,
                if theme.dark {
                    rgba(0.0, 0.0, 0.0, 0.12)
                } else {
                    rgba(1.0, 1.0, 1.0, 0.14)
                },
            );
        }
        svg.draw(
            dc,
            icon,
            rect.x + 16.0,
            rect.y + rect.h * 0.5,
            14.0,
            theme.accent_fg_hex,
            0.96,
        );
        draw_text_s(
            dc,
            label,
            fmt,
            Rect {
                x: rect.x + 22.0,
                y: rect.y,
                w: rect.w - 26.0,
                h: rect.h,
            },
            theme.accent_fg,
        );
    } else {
        fill_rr(dc, rect, 6.0, if hovered { theme.hover_bg } else { theme.pill_bg });
        svg.draw(
            dc,
            icon,
            rect.x + 16.0,
            rect.y + rect.h * 0.5,
            14.0,
            theme.icon_primary,
            0.88,
        );
        draw_text_s(
            dc,
            label,
            fmt,
            Rect {
                x: rect.x + 22.0,
                y: rect.y,
                w: rect.w - 26.0,
                h: rect.h,
            },
            theme.text_primary,
        );
    }
}

/// Red danger confirmation button (e.g., double-confirm reset defaults).
#[allow(clippy::too_many_arguments)]
pub fn draw_danger_button(
    dc: &ID2D1DeviceContext5,
    svg: &mut SvgIconCache,
    rect: Rect,
    icon: IconKind,
    label: &str,
    hovered: bool,
    theme: &Theme,
    fmt: &IDWriteTextFormat,
) {
    let (bg, text_col, icon_hex) = if theme.dark {
        (
            rgba(0.92, 0.24, 0.28, if hovered { 0.28 } else { 0.16 }),
            rgba(0.99, 0.48, 0.50, 1.0),
            0xFC7A80u32,
        )
    } else {
        (
            rgba(0.86, 0.18, 0.22, if hovered { 0.18 } else { 0.10 }),
            rgba(0.78, 0.14, 0.18, 1.0),
            0xC7242Eu32,
        )
    };
    fill_rr(dc, rect, 6.0, bg);
    svg.draw(
        dc,
        icon,
        rect.x + 14.0,
        rect.y + rect.h * 0.5,
        13.5,
        icon_hex,
        0.96,
    );
    draw_text_s(
        dc,
        label,
        fmt,
        Rect {
            x: rect.x + 20.0,
            y: rect.y,
            w: rect.w - 24.0,
            h: rect.h,
        },
        text_col,
    );
}

#[cfg(test)]
mod search_location_tests {
    use super::*;
    #[test]
    fn locates_the_full_offscreen_row_and_clears_after_render() {
        begin_search_trace(Some("测试设置"));
        trace_search_row("其他设置", Rect { x: 0.0, y: 1.0, w: 50.0, h: 100.0 });
        trace_search_row("测试设置", Rect { x: 200.0, y: 1008.0, w: 90.0, h: 18.0 });
        trace_search_row("测试设置", Rect { x: 190.0, y: 1000.0, w: 552.0, h: 46.0 });
        let row = search_trace_rect().unwrap();
        assert_eq!(row.y, 1000.0);
        assert_eq!(row.w, 552.0);
        assert_eq!(row.h, 46.0);
        assert!(search_trace_rect().is_none());
        trace_search_row("测试设置", row);
        assert!(search_trace_rect().is_none());
    }
}

#[cfg(test)]
mod paint_scope_tests {
    use super::*;
    #[test]
    fn brush_scope_restores_nested_contexts_and_releases_at_end_of_paint() {
        let gpu = crate::gfx::GpuContext::new().unwrap();
        let dc = gpu.create_device_context(96.0).unwrap();
        let other = gpu.create_device_context(96.0).unwrap();
        let target = gpu.create_offscreen_bitmap(&dc, 64, 64, 96.0).unwrap();
        unsafe { dc.SetTarget(&target); }
        assert!(PAINT_BRUSH.with(|slot| slot.borrow().is_none()));
        {
            let _outer = PaintScope::begin(&dc);
            let outer = PAINT_BRUSH.with(|slot| slot.borrow().as_ref().unwrap().brush.as_raw());
            {
                let _inner = PaintScope::begin(&other);
                // A nested paint on a different context must not reuse its brush for the outer DC.
                with_brush(&dc, rgba(1.0, 0.0, 0.0, 1.0), Rect::default(), 1.0, |brush| {
                    assert_eq!(unsafe { brush.GetColor() }.r, 1.0);
                });
                assert_eq!(PAINT_BRUSH.with(|slot| slot.borrow().as_ref().unwrap().key), other.as_raw() as usize);
            }
            assert_eq!(PAINT_BRUSH.with(|slot| slot.borrow().as_ref().unwrap().brush.as_raw()), outer);
            let mut drawn = false;
            with_brush(&dc, rgba(1.0, 0.0, 0.0, 1.0), Rect { x: 70.0, y: 0.0, w: 4.0, h: 4.0 }, 1.0, |_| drawn = true);
            assert!(!drawn, "fully clipped geometry must not create draw work");
            with_brush(&dc, rgba(1.0, 0.0, 0.0, 1.0), Rect { x: 63.5, y: 0.0, w: 4.0, h: 4.0 }, 1.0, |_| drawn = true);
            assert!(drawn, "partially visible and antialiased edges must remain");
        }
        assert!(PAINT_BRUSH.with(|slot| slot.borrow().is_none()));
    }
}
