use std::mem::size_of;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Gdi::{ExtCreateRegion, HRGN, RDH_RECTANGLES, RGNDATAHEADER};

use super::renderer::Rect;

/// A binary window region can only keep or discard whole pixels. Keep every pixel
/// touched by the rounded visual so the compositor can supply its fractional alpha.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct PillRegion {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    radius: i32,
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
        }
    }

    pub(super) fn create(self) -> HRGN {
        let left = self.left as f32 / SUBPIXELS;
        let top = self.top as f32 / SUBPIXELS;
        let right = self.right as f32 / SUBPIXELS;
        let bottom = self.bottom as f32 / SUBPIXELS;
        let radius = (self.radius as f32 / SUBPIXELS)
            .min((right - left) * 0.5)
            .min((bottom - top) * 0.5);
        let radius_squared = radius * radius;
        let first_row = (top.floor() as i32).max(0);
        let last_row = bottom.ceil() as i32;
        let mut data = vec![RECT::default(); HEADER_SLOTS];

        for y in first_row..last_row {
            // Use the point in this pixel row closest to the straight part of the
            // pill. The resulting span covers the entire area the curve can touch.
            let distance = (top + radius - (y + 1) as f32)
                .max(y as f32 - (bottom - radius))
                .max(0.0);
            let inset = radius - (radius_squared - distance * distance).max(0.0).sqrt();
            let x0 = ((left + inset).floor() as i32).max(0);
            let x1 = (right - inset).ceil() as i32;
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
    use windows::Win32::Graphics::Gdi::{DeleteObject, PtInRegion};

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
                        let region = PillRegion::new(pill, radius, padding).create();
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
