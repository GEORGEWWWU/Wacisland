use std::mem::size_of;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Gdi::{ExtCreateRegion, HRGN, RDH_RECTANGLES, RGNDATAHEADER};

use super::renderer::Rect;
use super::side::{arc_inset, side_reach, Side};

/// A binary window region can only keep or discard whole pixels. Keep every pixel
/// touched by the rounded visual so the compositor can supply its fractional alpha.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct PillRegion {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    radius: i32,
    side_fillet: i32,
    side: Option<Side>,
}

const SUBPIXELS: f32 = 8.0;
const HEADER_SLOTS: usize = size_of::<RGNDATAHEADER>() / size_of::<RECT>();
const _: () = assert!(HEADER_SLOTS * size_of::<RECT>() == size_of::<RGNDATAHEADER>());
const _: () = assert!(std::mem::align_of::<RECT>() >= std::mem::align_of::<RGNDATAHEADER>());

impl PillRegion {
    pub(super) fn new(pill: Rect, radius: f32, edge_padding: f32) -> Self {
        // Round the envelope outward, including its corner curvature, so cache hits
        // remain safe when the visual moves by less than one quantization unit.
        Self {
            left: ((pill.x - edge_padding) * SUBPIXELS).floor() as i32,
            top: ((pill.y - edge_padding) * SUBPIXELS).floor() as i32,
            right: ((pill.x + pill.w + edge_padding) * SUBPIXELS).ceil() as i32,
            bottom: ((pill.y + pill.h + edge_padding) * SUBPIXELS).ceil() as i32,
            radius: ((radius + edge_padding) * SUBPIXELS).floor() as i32,
            side_fillet: 0,
            side: None,
        }
    }

    pub(super) fn with_side(mut self, side: Side, fillet: f32, seam_px: f32) -> Self {
        self.side = Some(side);
        self.side_fillet = (fillet * SUBPIXELS).ceil() as i32;
        let seam = (seam_px.round() * SUBPIXELS) as i32;
        match side {
            Side::Left => self.left = seam,
            Side::Right => self.right = seam,
        }
        self
    }

    pub(super) fn create(self, data: &mut Vec<RECT>) -> HRGN {
        let left = self.left as f32 / SUBPIXELS;
        let top = self.top as f32 / SUBPIXELS;
        let right = self.right as f32 / SUBPIXELS;
        let bottom = self.bottom as f32 / SUBPIXELS;
        let radius = (self.radius as f32 / SUBPIXELS)
            .min((right - left) * 0.5)
            .min((bottom - top) * 0.5);
        let fillet = self.side_fillet as f32 / SUBPIXELS;
        let first_row = ((top - fillet).floor() as i32).max(0);
        let last_row = (bottom + fillet).ceil() as i32;
        data.clear();
        data.resize(HEADER_SLOTS, RECT::default());

        for y in first_row..last_row {
            // Use the point in this pixel row closest to the straight part of the
            // pill. The resulting span covers the entire area the curve can touch.
            let y0 = y as f32 - top;
            let y1 = y0 + 1.0;
            let (x0, x1) = if let Some(side) = self.side {
                let reach = side_reach(right - left, bottom - top, radius, fillet, y0, y1);
                match side {
                    Side::Left => (left, left + reach),
                    Side::Right => (right - reach, right),
                }
            } else {
                let distance = (radius - y1).max(y0 - (bottom - top - radius)).max(0.0);
                let inset = arc_inset(radius, distance);
                (left + inset, right - inset)
            };
            let x0 = (x0.floor() as i32).max(0);
            let x1 = x1.ceil() as i32;
            if x1 <= x0 {
                continue;
            }
            if data.len() > HEADER_SLOTS {
                let previous = data.last_mut().unwrap();
                if previous.left == x0 && previous.right == x1 && previous.bottom == y {
                    previous.bottom = y + 1;
                    continue;
                }
            }
            data.push(RECT {
                left: x0,
                top: y,
                right: x1,
                bottom: y + 1,
            });
        }

        let count = data.len() - HEADER_SLOTS;
        let header = RGNDATAHEADER {
            dwSize: size_of::<RGNDATAHEADER>() as u32,
            iType: RDH_RECTANGLES,
            nCount: count as u32,
            nRgnSize: (count * size_of::<RECT>()) as u32,
            rcBound: RECT {
                left: (left.floor() as i32).max(0),
                top: first_row,
                right: right.ceil() as i32,
                bottom: last_row,
            },
        };
        // RGNDATA requires the native header followed immediately by sorted RECTs.
        unsafe {
            data.as_mut_ptr().cast::<RGNDATAHEADER>().write(header);
            ExtCreateRegion(
                None,
                (data.len() * size_of::<RECT>()) as u32,
                data.as_ptr().cast(),
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::island::side::{compact_height, MINI_RADIUS, MINI_SIZE, SEAM_FILLET};
    use windows::Win32::Graphics::Gdi::{DeleteObject, PtInRegion};

    #[test]
    fn side_regions_cover_antialiased_fillet_pixels_at_fractional_dpi() {
        let mut buffer = Vec::new();
        for scale in [1.0, 1.25, 1.5, 1.75, 2.5] {
            for side in [Side::Left, Side::Right] {
                let edge = (508.0_f32 * scale).round() as i32;
                let w = MINI_SIZE * scale;
                let pill = Rect {
                    x: if side == Side::Left {
                        0.0
                    } else {
                        edge as f32 - w
                    },
                    y: 38.37 * scale,
                    w,
                    h: compact_height(true) * scale,
                };
                let seam = if side == Side::Left { 0 } else { edge };
                let region = PillRegion::new(pill, MINI_RADIUS * scale, 0.0)
                    .with_side(side, SEAM_FILLET * scale, seam as f32)
                    .create(&mut buffer);
                assert!(!region.is_invalid());
                let seam_x = if side == Side::Left { 0 } else { edge - 1 };
                let away_x = if side == Side::Left { 10 } else { edge - 11 };
                unsafe {
                    for y in [pill.y - 1.25 * scale, pill.y + pill.h + 1.25 * scale] {
                        assert!(PtInRegion(region, seam_x, y.floor() as i32).as_bool());
                        assert!(!PtInRegion(region, away_x, y.floor() as i32).as_bool());
                    }
                    assert!(!PtInRegion(
                        region,
                        seam_x,
                        (pill.y - (SEAM_FILLET + 1.0) * scale - 1.0).floor() as i32
                    )
                    .as_bool());
                    assert!(!PtInRegion(
                        region,
                        if seam == 0 { -1 } else { seam },
                        pill.y as i32 + 8
                    )
                    .as_bool());
                    let _ = DeleteObject(region);
                }
            }
        }
    }

    #[test]
    fn region_keeps_partial_corner_pixels_without_capturing_the_canvas() {
        for scale in [1.0, 1.25, 1.5, 1.75, 2.0, 2.25, 2.5, 3.0, 4.0] {
            for offset in [0.03, 0.49, 0.91] {
                for (w, h, r) in [
                    (72.0, 25.0, 12.5),
                    (150.0, 28.0, 14.0),
                    (326.0, 142.0, 28.0),
                ] {
                    let pill = Rect {
                        x: 61.0 + offset,
                        y: 11.0 + offset,
                        w: w * scale,
                        h: h * scale,
                    };
                    let radius = r * scale;
                    for padding in [0.0, 0.5] {
                        let region = PillRegion::new(pill, radius, padding).create(&mut Vec::new());
                        assert!(!region.is_invalid());
                        unsafe {
                            assert!(!PtInRegion(region, 10, pill.y as i32).as_bool());
                            assert!(!PtInRegion(region, pill.x as i32, pill.y as i32).as_bool());
                            assert!(PtInRegion(
                                region,
                                (pill.x + pill.w * 0.5) as i32,
                                (pill.y + pill.h * 0.5) as i32
                            )
                            .as_bool());
                        }
                        let corners = [
                            (pill.x, pill.y),
                            (pill.x + pill.w - radius, pill.y),
                            (pill.x, pill.y + pill.h - radius),
                            (pill.x + pill.w - radius, pill.y + pill.h - radius),
                        ];
                        let center_x = f64::from(pill.x) + f64::from(pill.w) * 0.5;
                        let center_y = f64::from(pill.y) + f64::from(pill.h) * 0.5;
                        let inner_w = (f64::from(pill.w) * 0.5 - f64::from(radius)).max(0.0);
                        let inner_h = (f64::from(pill.h) * 0.5 - f64::from(radius)).max(0.0);
                        for (x, y) in corners {
                            for py in y.floor() as i32..(y + radius).ceil() as i32 {
                                for px in x.floor() as i32..(x + radius).ceil() as i32 {
                                    // Independent geometric check: the closest point on the
                                    // pixel square to the center of this corner's circle.
                                    let cx = (f64::from(px) + 0.5)
                                        .clamp(center_x - inner_w, center_x + inner_w);
                                    let cy = (f64::from(py) + 0.5)
                                        .clamp(center_y - inner_h, center_y + inner_h);
                                    let nearest_x = cx.clamp(f64::from(px), f64::from(px + 1));
                                    let nearest_y = cy.clamp(f64::from(py), f64::from(py + 1));
                                    if (nearest_x - cx).powi(2) + (nearest_y - cy).powi(2)
                                        < f64::from(radius).powi(2)
                                    {
                                        assert!(
                                            unsafe { PtInRegion(region, px, py).as_bool() },
                                            "pixel ({px}, {py}) at {scale}× [{w}, {h}, {r}], offset {offset}, padding {padding}",
                                        );
                                    }
                                }
                            }
                        }
                        unsafe {
                            let _ = DeleteObject(region);
                        }
                    }
                }
            }
        }
    }
}
