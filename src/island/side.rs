use windows::core::Result;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_END_CLOSED, D2D1_PATH_SEGMENT_FORCE_UNSTROKED,
    D2D_POINT_2F, D2D_SIZE_F,
};
use windows::Win32::Graphics::Direct2D::{
    ID2D1Factory, ID2D1Geometry, D2D1_ARC_SEGMENT, D2D1_ARC_SIZE_SMALL,
    D2D1_SWEEP_DIRECTION_CLOCKWISE, D2D1_SWEEP_DIRECTION_COUNTER_CLOCKWISE,
};

use super::renderer::Rect;
use crate::config::IslandPosition;

pub(super) const MINI_SIZE: f32 = super::COMPACT_PILL_H;
pub(super) const MINI_MEDIA_H: f32 = MINI_SIZE * 2.0;
pub(super) const MINI_RADIUS: f32 = 8.0;
pub(super) const MINI_BLANK_EXPANDED_W: f32 = 56.0;
pub(super) const SIDE_CANVAS_W: f32 = 460.0;
pub(super) const SIDE_CANVAS_H: f32 = 96.0;
pub(super) const SEAM_FILLET: f32 = 4.0;

pub(super) fn compact_height(show_spectrum: bool) -> f32 {
    if show_spectrum {
        MINI_MEDIA_H
    } else {
        MINI_SIZE
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Side {
    Left,
    Right,
}

impl Side {
    pub(super) fn from_position(position: IslandPosition) -> Option<Self> {
        match position {
            IslandPosition::Left => Some(Self::Left),
            IslandPosition::Right => Some(Self::Right),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct SideShape {
    pub rect: Rect,
    pub radius: f32,
    pub side: Side,
}

impl SideShape {
    pub(super) fn bounds(self) -> Rect {
        Rect {
            y: self.rect.y - SEAM_FILLET,
            h: self.rect.h + 2.0 * SEAM_FILLET,
            ..self.rect
        }
    }

    pub(super) fn geometry(self, factory: &ID2D1Factory) -> Result<ID2D1Geometry> {
        let Rect { x, y, w, h } = self.rect;
        let point = |u: f32, v: f32| D2D_POINT_2F {
            x: x + if self.side == Side::Left { u } else { w - u },
            y: y + v,
        };
        let f = SEAM_FILLET;
        let r = self.radius.min(w - f).min(h * 0.5);
        unsafe {
            let path = factory.CreatePathGeometry()?;
            let sink = path.Open()?;
            let arc = |u, v, radius, convex| {
                sink.AddArc(&D2D1_ARC_SEGMENT {
                    point: point(u, v),
                    size: D2D_SIZE_F {
                        width: radius,
                        height: radius,
                    },
                    rotationAngle: 0.0,
                    sweepDirection: if convex == (self.side == Side::Left) {
                        D2D1_SWEEP_DIRECTION_CLOCKWISE
                    } else {
                        D2D1_SWEEP_DIRECTION_COUNTER_CLOCKWISE
                    },
                    arcSize: D2D1_ARC_SIZE_SMALL,
                });
            };
            sink.BeginFigure(point(0.0, -f), D2D1_FIGURE_BEGIN_FILLED);
            arc(f, 0.0, f, false);
            sink.AddLine(point(w - r, 0.0));
            arc(w, r, r, true);
            sink.AddLine(point(w, h - r));
            arc(w - r, h, r, true);
            sink.AddLine(point(f, h));
            arc(0.0, h + f, f, false);
            // Close the fill beyond the window edge. Only the seven exposed
            // segments participate in the acrylic stroke.
            sink.SetSegmentFlags(D2D1_PATH_SEGMENT_FORCE_UNSTROKED);
            sink.AddLine(point(-2.0, h + f));
            sink.AddLine(point(-2.0, -f));
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            sink.Close()?;
            Ok(path.into())
        }
    }

    pub(super) fn contains(self, x: f32, y: f32, padding: f32) -> bool {
        let Rect {
            x: left,
            y: top,
            w,
            h,
        } = self.rect;
        let u = match self.side {
            Side::Left => x - left,
            Side::Right => left + w - x,
        };
        let v = y - top;
        if v < -SEAM_FILLET - padding || v > h + SEAM_FILLET + padding {
            return false;
        }
        let reach = side_reach(w, h, self.radius, SEAM_FILLET, v - padding, v + padding);
        u >= 0.0 && u <= reach + padding
    }
}

/// Conservative horizontal reach over one pixel row, measured from the seam.
/// The concave fillets flare toward the seam as they approach their outer tips.
pub(super) fn side_reach(w: f32, h: f32, r: f32, f: f32, y0: f32, y1: f32) -> f32 {
    if y1 <= 0.0 || y0 >= h {
        let distance = if y1 <= 0.0 { y1 + f } else { h + f - y0 };
        arc_inset(f, distance.clamp(0.0, f))
    } else {
        let distance = (r - y1).max(y0 - (h - r)).max(0.0);
        w - arc_inset(r, distance.min(r))
    }
}

pub(super) fn arc_inset(radius: f32, distance: f32) -> f32 {
    radius - (radius * radius - distance * distance).max(0.0).sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Direct2D::{
        D2D1CreateFactory, D2D1_FACTORY_TYPE_SINGLE_THREADED,
    };

    #[test]
    fn compact_height_uses_the_horizontal_island_unit() {
        assert_eq!(MINI_SIZE, super::super::COMPACT_PILL_H);
        assert_eq!(compact_height(true), MINI_MEDIA_H);
        assert_eq!(compact_height(false), MINI_SIZE);
    }

    #[test]
    fn mirrored_paths_and_hit_testing_follow_both_reverse_fillets() {
        let factory: ID2D1Factory =
            unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).unwrap() };
        for side in [Side::Left, Side::Right] {
            for (w, h, radius) in [
                (MINI_SIZE, MINI_SIZE, MINI_RADIUS),
                (MINI_SIZE, compact_height(true), MINI_RADIUS),
                (600.0, MINI_MEDIA_H, MINI_SIZE * 0.5),
            ] {
                let shape = SideShape {
                    rect: Rect {
                        x: 2.0,
                        y: 17.25,
                        w,
                        h,
                    },
                    radius,
                    side,
                };
                let geometry = shape.geometry(&factory).unwrap();
                let x_at = |u| shape.rect.x + if side == Side::Left { u } else { w - u };
                for (u, v, expected) in [
                    (0.2, -SEAM_FILLET * 0.5, true),
                    (1.5, -SEAM_FILLET * 0.5, false),
                    (0.2, h + SEAM_FILLET * 0.5, true),
                    (1.5, h + SEAM_FILLET * 0.5, false),
                    (0.5, h / 2.0, true),
                    (w - 1.0, 1.0, false),
                    (w - 0.5, h / 2.0, true),
                    (w - 1.0, h - 1.0, false),
                ] {
                    let point = D2D_POINT_2F {
                        x: x_at(u),
                        y: shape.rect.y + v,
                    };
                    assert_eq!(shape.contains(point.x, point.y, 0.0), expected);
                    assert_eq!(
                        unsafe {
                            geometry
                                .FillContainsPoint(point, None, 0.02)
                                .unwrap()
                                .as_bool()
                        },
                        expected,
                        "{side:?} {w}x{h} at {u},{v}"
                    );
                }
                // The visible border skips its closing edge, even though the
                // fill extends slightly beyond the physical seam for AA.
                let seam = D2D_POINT_2F {
                    x: x_at(-2.0),
                    y: shape.rect.y + h * 0.5,
                };
                assert!(!unsafe {
                    geometry
                        .StrokeContainsPoint(seam, 2.5, None, None, 0.02)
                        .unwrap()
                        .as_bool()
                });
            }
        }
    }
}
