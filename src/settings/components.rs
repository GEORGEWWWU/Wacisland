use windows::core::HSTRING;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_COLOR_F, D2D1_GRADIENT_STOP, D2D_POINT_2F, D2D_RECT_F,
};
use windows::Win32::Graphics::Direct2D::{
    ID2D1DeviceContext5, ID2D1LinearGradientBrush, ID2D1RenderTarget, D2D1_DRAW_TEXT_OPTIONS_CLIP,
    D2D1_ELLIPSE, D2D1_EXTEND_MODE_CLAMP, D2D1_GAMMA_2_2, D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES,
    D2D1_ROUNDED_RECT,
};
use windows::Win32::Graphics::DirectWrite::{IDWriteTextFormat, DWRITE_MEASURING_MODE_NATURAL};

use crate::config::GlassMaterial;
use crate::gfx::rgba;
use crate::gfx::svg::{IconKind, SvgIconCache};
use crate::island::renderer::Rect;
use crate::physics::clamp01;

#[derive(Debug, Clone, Copy)]
pub struct Theme {
    pub dark: bool,
    pub window_tint: D2D1_COLOR_F,
    pub rail_bg: D2D1_COLOR_F,
    pub card_bg: D2D1_COLOR_F,
    pub card_border: D2D1_COLOR_F,
    pub divider: D2D1_COLOR_F,
    pub hover_bg: D2D1_COLOR_F,
    pub active_bg: D2D1_COLOR_F,
    pub text_primary: D2D1_COLOR_F,
    pub text_secondary: D2D1_COLOR_F,
    pub text_muted: D2D1_COLOR_F,
    pub icon_primary: u32,
    pub icon_muted: u32,
    pub accent: D2D1_COLOR_F,
    pub accent_2: D2D1_COLOR_F,
    pub accent_hex: u32,
    pub pill_bg: D2D1_COLOR_F,
}

impl Theme {
    pub fn from_dark(dark: bool) -> Self {
        if dark {
            Self {
                dark: true,
                window_tint: rgba(0.055, 0.068, 0.105, 0.72),
                rail_bg: rgba(0.035, 0.045, 0.075, 0.45),
                card_bg: rgba(1.0, 1.0, 1.0, 0.055),
                card_border: rgba(1.0, 1.0, 1.0, 0.105),
                divider: rgba(1.0, 1.0, 1.0, 0.07),
                hover_bg: rgba(1.0, 1.0, 1.0, 0.08),
                active_bg: rgba(0.22, 0.74, 0.97, 0.17),
                text_primary: rgba(0.97, 0.98, 1.0, 0.96),
                text_secondary: rgba(0.76, 0.82, 0.92, 0.74),
                text_muted: rgba(0.62, 0.69, 0.82, 0.56),
                icon_primary: 0xF1F5F9,
                icon_muted: 0x94A3B8,
                accent: rgba(0.22, 0.74, 0.97, 1.0),
                accent_2: rgba(0.49, 0.52, 0.98, 1.0),
                accent_hex: 0x38BDF8,
                pill_bg: rgba(1.0, 1.0, 1.0, 0.09),
            }
        } else {
            Self {
                dark: false,
                window_tint: rgba(0.95, 0.97, 1.0, 0.78),
                rail_bg: rgba(0.91, 0.94, 0.99, 0.58),
                card_bg: rgba(1.0, 1.0, 1.0, 0.74),
                card_border: rgba(0.06, 0.10, 0.20, 0.10),
                divider: rgba(0.06, 0.10, 0.20, 0.07),
                hover_bg: rgba(0.06, 0.10, 0.20, 0.055),
                active_bg: rgba(0.15, 0.39, 0.92, 0.12),
                text_primary: rgba(0.07, 0.10, 0.17, 0.96),
                text_secondary: rgba(0.24, 0.30, 0.42, 0.80),
                text_muted: rgba(0.38, 0.45, 0.56, 0.72),
                icon_primary: 0x0F172A,
                icon_muted: 0x475569,
                accent: rgba(0.15, 0.44, 0.94, 1.0),
                accent_2: rgba(0.39, 0.40, 0.95, 1.0),
                accent_hex: 0x2563EB,
                pill_bg: rgba(0.06, 0.10, 0.20, 0.065),
            }
        }
    }
}

pub fn fill_rr(dc: &ID2D1DeviceContext5, rect: Rect, r: f32, color: D2D1_COLOR_F) {
    unsafe {
        if let Ok(br) = dc.CreateSolidColorBrush(&color, None) {
            dc.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: rect.d2d(),
                    radiusX: r,
                    radiusY: r,
                },
                &br,
            );
        }
    }
}

pub fn stroke_rr(dc: &ID2D1DeviceContext5, rect: Rect, r: f32, width: f32, color: D2D1_COLOR_F) {
    unsafe {
        if let Ok(br) = dc.CreateSolidColorBrush(&color, None) {
            dc.DrawRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: rect.d2d(),
                    radiusX: r,
                    radiusY: r,
                },
                &br,
                width,
                None,
            );
        }
    }
}

pub fn draw_text_s(
    dc: &ID2D1DeviceContext5,
    text: &str,
    fmt: &IDWriteTextFormat,
    rect: Rect,
    color: D2D1_COLOR_F,
) {
    let wide = HSTRING::from(text);
    unsafe {
        if let Ok(br) = dc.CreateSolidColorBrush(&color, None) {
            let rt: &ID2D1RenderTarget = dc;
            rt.DrawText(
                wide.as_wide(),
                fmt,
                &rect.d2d(),
                &br,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
    }
}

pub fn make_grad_brush(
    dc: &ID2D1DeviceContext5,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    c0: D2D1_COLOR_F,
    c1: D2D1_COLOR_F,
) -> windows::core::Result<ID2D1LinearGradientBrush> {
    let stops = [
        D2D1_GRADIENT_STOP {
            position: 0.0,
            color: c0,
        },
        D2D1_GRADIENT_STOP {
            position: 1.0,
            color: c1,
        },
    ];
    unsafe {
        let rt: &ID2D1RenderTarget = dc;
        let coll = rt.CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)?;
        let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
            startPoint: D2D_POINT_2F { x: x0, y: y0 },
            endPoint: D2D_POINT_2F { x: x1, y: y1 },
        };
        dc.CreateLinearGradientBrush(&props, None, &coll)
    }
}

/// Draws a sleek Fluent 2 / Apple glass container card.
pub fn draw_card(dc: &ID2D1DeviceContext5, rect: Rect, theme: &Theme) {
    fill_rr(dc, rect, 12.0, theme.card_bg);
    stroke_rr(dc, rect, 12.0, 1.0, theme.card_border);
}

/// Draws a rounded 30x30 icon badge + title + subtitle row inside a settings card.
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
    let icon_box = Rect {
        x: row.x + 14.0,
        y: row.y + (row.h - 32.0) * 0.5,
        w: 32.0,
        h: 32.0,
    };
    fill_rr(dc, icon_box, 8.5, theme.active_bg);
    svg.draw(
        dc,
        icon,
        icon_box.x + 16.0,
        icon_box.y + 16.0,
        16.5,
        theme.accent_hex,
        0.95,
    );

    let tx = icon_box.x + 44.0;
    let tw = (row.w - 66.0 - right_reserve).max(80.0);
    let title_y = row.y + (row.h - 38.0).max(12.0) * 0.5;
    draw_text_s(
        dc,
        title,
        fmt_title,
        Rect {
            x: tx,
            y: title_y,
            w: tw,
            h: 20.0,
        },
        theme.text_primary,
    );
    draw_text_s(
        dc,
        subtitle,
        fmt_sub,
        Rect {
            x: tx,
            y: title_y + 19.0,
            w: tw,
            h: 18.0,
        },
        theme.text_secondary,
    );
}

/// Draws a sleek Fluent 2 dropdown selector button.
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
    fill_rr(dc, rect, 8.0, bg);
    stroke_rr(
        dc,
        rect,
        8.0,
        if open { 1.4 } else { 1.0 },
        if open { theme.accent } else { theme.card_border },
    );
    draw_text_s(
        dc,
        selected_label,
        fmt,
        Rect {
            x: rect.x + 12.0,
            y: rect.y,
            w: (rect.w - 34.0).max(20.0),
            h: rect.h,
        },
        theme.text_primary,
    );
    svg.draw(
        dc,
        IconKind::ChevronDown,
        rect.x + rect.w - 15.0,
        rect.y + rect.h * 0.5,
        13.0,
        if open {
            theme.accent_hex
        } else {
            theme.icon_muted
        },
        0.92,
    );
}

/// Draws a floating Fluent 2 dropdown popup menu (call LAST in render so it overlays all cards).
#[allow(clippy::too_many_arguments)]
pub fn draw_dropdown_popup(
    dc: &ID2D1DeviceContext5,
    svg: &mut SvgIconCache,
    popup_rect: Rect,
    options: &[&str],
    selected_idx: usize,
    hovered_idx: Option<usize>,
    theme: &Theme,
    fmt: &IDWriteTextFormat,
) {
    // Opaque-tinted glass backdrop so underlying text never bleeds through
    let bg = if theme.dark {
        rgba(0.08, 0.10, 0.15, 0.97)
    } else {
        rgba(0.98, 0.99, 1.0, 0.98)
    };
    fill_rr(dc, popup_rect, 10.0, bg);
    stroke_rr(dc, popup_rect, 10.0, 1.1, theme.card_border);

    let pad = 4.0;
    let item_h = 32.0;
    for (i, label) in options.iter().enumerate() {
        let ir = Rect {
            x: popup_rect.x + pad,
            y: popup_rect.y + pad + (i as f32) * item_h,
            w: popup_rect.w - pad * 2.0,
            h: item_h,
        };
        let is_sel = i == selected_idx;
        let is_hov = hovered_idx == Some(i);
        if is_sel {
            fill_rr(dc, ir, 7.0, theme.active_bg);
        } else if is_hov {
            fill_rr(dc, ir, 7.0, theme.hover_bg);
        }
        draw_text_s(
            dc,
            label,
            fmt,
            Rect {
                x: ir.x + 10.0,
                y: ir.y,
                w: ir.w - 30.0,
                h: ir.h,
            },
            if is_sel {
                theme.text_primary
            } else {
                theme.text_secondary
            },
        );
        if is_sel {
            svg.draw(
                dc,
                IconKind::Check,
                ir.x + ir.w - 14.0,
                ir.y + ir.h * 0.5,
                13.0,
                theme.accent_hex,
                1.0,
            );
        }
    }
}

/// Draws a modern Fluent 2 / macOS pill toggle switch.
pub fn draw_toggle(
    dc: &ID2D1DeviceContext5,
    rect: Rect,
    checked: bool,
    hovered: bool,
    theme: &Theme,
) {
    let r = rect.h * 0.5;
    unsafe {
        if checked {
            if let Ok(br) = make_grad_brush(
                dc,
                rect.x,
                rect.y,
                rect.x + rect.w,
                rect.y + rect.h,
                theme.accent,
                theme.accent_2,
            ) {
                dc.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: rect.d2d(),
                        radiusX: r,
                        radiusY: r,
                    },
                    &br,
                );
            }
        } else {
            let bg = if hovered {
                theme.hover_bg
            } else {
                theme.pill_bg
            };
            fill_rr(dc, rect, r, bg);
            stroke_rr(dc, rect, r, 1.1, theme.card_border);
        }

        let pad = 3.0;
        let knob_r = (rect.h - pad * 2.0) * 0.5 + if hovered { 0.6 } else { 0.0 };
        let kx = if checked {
            rect.x + rect.w - pad - knob_r
        } else {
            rect.x + pad + knob_r
        };
        let ky = rect.y + rect.h * 0.5;

        // Subtle knob shadow
        if let Ok(sh) = dc.CreateSolidColorBrush(&rgba(0.0, 0.0, 0.0, 0.24), None) {
            dc.FillEllipse(
                &D2D1_ELLIPSE {
                    point: D2D_POINT_2F { x: kx, y: ky + 1.0 },
                    radiusX: knob_r,
                    radiusY: knob_r,
                },
                &sh,
            );
        }
        let knob_color = if checked || theme.dark {
            rgba(1.0, 1.0, 1.0, 0.98)
        } else {
            rgba(0.35, 0.42, 0.54, 0.90)
        };
        if let Ok(kb) = dc.CreateSolidColorBrush(&knob_color, None) {
            dc.FillEllipse(
                &D2D1_ELLIPSE {
                    point: D2D_POINT_2F { x: kx, y: ky },
                    radiusX: knob_r,
                    radiusY: knob_r,
                },
                &kb,
            );
        }
    }
}

/// Draws a precision slider + glowing thumb + numeric value badge.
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
    let bar_h = 5.0;
    let bar_rect = Rect {
        x: track_rect.x,
        y: cy - bar_h * 0.5,
        w: track_rect.w,
        h: bar_h,
    };

    fill_rr(dc, bar_rect, 2.5, theme.pill_bg);

    let fill_w = (bar_rect.w * ratio).max(4.0);
    unsafe {
        if let Ok(br) = make_grad_brush(
            dc,
            bar_rect.x,
            bar_rect.y,
            bar_rect.x + fill_w,
            bar_rect.y,
            theme.accent,
            theme.accent_2,
        ) {
            dc.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: bar_rect.x,
                        top: bar_rect.y,
                        right: bar_rect.x + fill_w,
                        bottom: bar_rect.y + bar_h,
                    },
                    radiusX: 2.5,
                    radiusY: 2.5,
                },
                &br,
            );
        }

        let kx = bar_rect.x + bar_rect.w * ratio;
        if hovered || dragging {
            let halo_c = rgba(theme.accent.r, theme.accent.g, theme.accent.b, 0.30);
            if let Ok(hb) = dc.CreateSolidColorBrush(&halo_c, None) {
                dc.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: D2D_POINT_2F { x: kx, y: cy },
                        radiusX: 11.5,
                        radiusY: 11.5,
                    },
                    &hb,
                );
            }
        }
        let thumb_r = if dragging { 8.0 } else if hovered { 7.5 } else { 6.5 };
        if let Ok(outer) = dc.CreateSolidColorBrush(&rgba(1.0, 1.0, 1.0, 0.98), None) {
            dc.FillEllipse(
                &D2D1_ELLIPSE {
                    point: D2D_POINT_2F { x: kx, y: cy },
                    radiusX: thumb_r,
                    radiusY: thumb_r,
                },
                &outer,
            );
        }
        if let Ok(inner) = dc.CreateSolidColorBrush(&theme.accent, None) {
            dc.FillEllipse(
                &D2D1_ELLIPSE {
                    point: D2D_POINT_2F { x: kx, y: cy },
                    radiusX: thumb_r * 0.52,
                    radiusY: thumb_r * 0.52,
                },
                &inner,
            );
        }
    }

    // Tabular value badge right of slider
    let badge = Rect {
        x: track_rect.x + track_rect.w + 12.0,
        y: cy - 11.0,
        w: 52.0,
        h: 22.0,
    };
    fill_rr(dc, badge, 6.0, theme.pill_bg);
    draw_text_s(dc, value_label, fmt_badge, badge, theme.text_primary);
}

/// Draws a 2-option Segmented Control pill.
#[allow(clippy::too_many_arguments)]
pub fn draw_segmented(
    dc: &ID2D1DeviceContext5,
    rect: Rect,
    labels: [&str; 2],
    active_idx: usize,
    hovered_idx: Option<usize>,
    theme: &Theme,
    fmt: &IDWriteTextFormat,
) {
    fill_rr(dc, rect, 9.0, theme.pill_bg);
    stroke_rr(dc, rect, 9.0, 1.0, theme.card_border);

    let pad = 3.0;
    let seg_w = (rect.w - pad * 2.0) * 0.5;
    for (i, label) in labels.iter().enumerate() {
        let sr = Rect {
            x: rect.x + pad + (i as f32) * seg_w,
            y: rect.y + pad,
            w: seg_w,
            h: rect.h - pad * 2.0,
        };
        if i == active_idx {
            unsafe {
                if let Ok(br) = make_grad_brush(
                    dc,
                    sr.x,
                    sr.y,
                    sr.x + sr.w,
                    sr.y + sr.h,
                    theme.accent,
                    theme.accent_2,
                ) {
                    dc.FillRoundedRectangle(
                        &D2D1_ROUNDED_RECT {
                            rect: sr.d2d(),
                            radiusX: 6.5,
                            radiusY: 6.5,
                        },
                        &br,
                    );
                }
            }
            draw_text_s(dc, label, fmt, sr, rgba(1.0, 1.0, 1.0, 0.98));
        } else {
            if hovered_idx == Some(i) {
                fill_rr(dc, sr, 6.5, theme.hover_bg);
            }
            draw_text_s(dc, label, fmt, sr, theme.text_secondary);
        }
    }
}

/// Draws a visual Material Preview Card (Solid / Acrylic) with borderless pill preview.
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
    fill_rr(dc, rect, 12.0, bg);
    stroke_rr(
        dc,
        rect,
        12.0,
        if selected { 1.8 } else { 1.0 },
        if selected {
            theme.accent
        } else {
            theme.card_border
        },
    );

    // Mini wallpaper preview viewport inside card
    let pv = Rect {
        x: rect.x + 12.0,
        y: rect.y + 10.0,
        w: rect.w - 24.0,
        h: 64.0,
    };
    unsafe {
        let (c0, c1) = match material {
            GlassMaterial::Acrylic => (rgba(0.10, 0.36, 0.70, 0.92), rgba(0.32, 0.24, 0.72, 0.92)),
            GlassMaterial::Solid => (rgba(0.18, 0.24, 0.36, 0.92), rgba(0.10, 0.13, 0.22, 0.95)),
        };
        if let Ok(bg_br) = make_grad_brush(dc, pv.x, pv.y, pv.x + pv.w, pv.y + pv.h, c0, c1) {
            dc.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: pv.d2d(),
                    radiusX: 8.5,
                    radiusY: 8.5,
                },
                &bg_br,
            );
        }

        // Colorful background orbs inside preview to showcase Acrylic translucency vs Solid fill
        if let Ok(orb1) = dc.CreateSolidColorBrush(&rgba(0.96, 0.48, 0.70, 0.55), None) {
            dc.FillEllipse(
                &D2D1_ELLIPSE {
                    point: D2D_POINT_2F {
                        x: pv.x + pv.w * 0.30,
                        y: pv.y + pv.h * 0.44,
                    },
                    radiusX: 26.0,
                    radiusY: 18.0,
                },
                &orb1,
            );
        }
        if let Ok(orb2) = dc.CreateSolidColorBrush(&rgba(0.22, 0.84, 0.96, 0.52), None) {
            dc.FillEllipse(
                &D2D1_ELLIPSE {
                    point: D2D_POINT_2F {
                        x: pv.x + pv.w * 0.72,
                        y: pv.y + pv.h * 0.54,
                    },
                    radiusX: 24.0,
                    radiusY: 16.0,
                },
                &orb2,
            );
        }

        // Mini Dynamic Island Pill centered inside preview (borderless & shadowless!)
        let mp = Rect {
            x: pv.x + (pv.w - 118.0) * 0.5,
            y: pv.y + 18.0,
            w: 118.0,
            h: 28.0,
        };
        match material {
            GlassMaterial::Acrylic => {
                fill_rr(dc, mp, 14.0, rgba(0.06, 0.08, 0.12, 0.62));
            }
            GlassMaterial::Solid => {
                fill_rr(dc, mp, 14.0, rgba(0.03, 0.035, 0.05, 0.99));
            }
        }
        // Mini orb & bars inside preview pill
        fill_rr(
            dc,
            Rect {
                x: mp.x + 6.0,
                y: mp.y + 6.0,
                w: 16.0,
                h: 16.0,
            },
            5.0,
            rgba(0.38, 0.78, 1.0, 0.95),
        );
        for (i, h) in [7.0f32, 14.0, 10.0, 6.0].iter().enumerate() {
            fill_rr(
                dc,
                Rect {
                    x: mp.x + mp.w - 26.0 + (i as f32) * 4.8,
                    y: mp.y + (mp.h - h) * 0.5,
                    w: 2.6,
                    h: *h,
                },
                1.3,
                rgba(0.95, 0.98, 1.0, 0.92),
            );
        }
    }

    // Selected checkmark badge
    if selected {
        let cx = rect.x + rect.w - 22.0;
        let cy = rect.y + 22.0;
        unsafe {
            if let Ok(br) = dc.CreateSolidColorBrush(&theme.accent, None) {
                dc.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: D2D_POINT_2F { x: cx, y: cy },
                        radiusX: 9.0,
                        radiusY: 9.0,
                    },
                    &br,
                );
            }
        }
        svg.draw(dc, IconKind::Check, cx, cy, 12.0, 0xFFFFFF, 1.0);
    }

    draw_text_s(
        dc,
        material.label_zh(),
        fmt_title,
        Rect {
            x: rect.x + 12.0,
            y: pv.y + pv.h + 10.0,
            w: rect.w - 24.0,
            h: 20.0,
        },
        theme.text_primary,
    );
    draw_text_s(
        dc,
        material.subtitle_zh(),
        fmt_sub,
        Rect {
            x: rect.x + 12.0,
            y: pv.y + pv.h + 30.0,
            w: rect.w - 24.0,
            h: 18.0,
        },
        theme.text_secondary,
    );
}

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
        unsafe {
            if let Ok(br) = make_grad_brush(
                dc,
                rect.x,
                rect.y,
                rect.x + rect.w,
                rect.y + rect.h,
                theme.accent,
                theme.accent_2,
            ) {
                dc.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: rect.d2d(),
                        radiusX: 9.0,
                        radiusY: 9.0,
                    },
                    &br,
                );
            }
        }
        if hovered {
            fill_rr(dc, rect, 9.0, rgba(1.0, 1.0, 1.0, 0.12));
        }
        svg.draw(
            dc,
            icon,
            rect.x + 20.0,
            rect.y + rect.h * 0.5,
            15.0,
            0xFFFFFF,
            0.96,
        );
        draw_text_s(
            dc,
            label,
            fmt,
            Rect {
                x: rect.x + 26.0,
                y: rect.y,
                w: rect.w - 30.0,
                h: rect.h,
            },
            rgba(1.0, 1.0, 1.0, 0.98),
        );
    } else {
        fill_rr(
            dc,
            rect,
            9.0,
            if hovered {
                theme.hover_bg
            } else {
                theme.card_bg
            },
        );
        stroke_rr(dc, rect, 9.0, 1.0, theme.card_border);
        svg.draw(
            dc,
            icon,
            rect.x + 20.0,
            rect.y + rect.h * 0.5,
            15.0,
            theme.icon_primary,
            0.88,
        );
        draw_text_s(
            dc,
            label,
            fmt,
            Rect {
                x: rect.x + 26.0,
                y: rect.y,
                w: rect.w - 30.0,
                h: rect.h,
            },
            theme.text_primary,
        );
    }
}
