use crate::physics::Spring;

#[cfg(test)]
pub const BODY_HALF_W: f32 = 1.04;
pub const HAND_REST_X: f32 = 1.32;
pub const HAND_REST_Y: f32 = 0.24;
pub const HAND_RADIUS_X: f32 = 0.155;
pub const HAND_RADIUS_Y: f32 = 0.124;
pub const EYE_REST_X: f32 = 0.325;
pub const EYE_REST_Y: f32 = -0.166;
pub const EYE_HALF_W: f32 = 0.134;
pub const EYE_HALF_H: f32 = 0.297;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Affine2D {
    pub m11: f32,
    pub m12: f32,
    pub m21: f32,
    pub m22: f32,
    pub dx: f32,
    pub dy: f32,
}

impl Affine2D {
    #[inline]
    pub fn srt(sx: f32, sy: f32, rot: f32, tx: f32, ty: f32) -> Self {
        Self::srt_skew_y(sx, sy, rot, 0.0, tx, ty)
    }

    #[inline]
    pub fn srt_skew_y(sx: f32, sy: f32, rot: f32, shear_y: f32, tx: f32, ty: f32) -> Self {
        let (s, c) = rot.sin_cos();
        Self {
            m11: sx * c - sy * shear_y * s,
            m12: sx * s + sy * shear_y * c,
            m21: -sy * s,
            m22: sy * c,
            dx: tx,
            dy: ty,
        }
    }

    #[inline]
    pub fn transform_point(self, x: f32, y: f32) -> (f32, f32) {
        (
            x * self.m11 + y * self.m21 + self.dx,
            x * self.m12 + y * self.m22 + self.dy,
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HandTarget {
    pub dx: f32,
    pub dy: f32,
    pub rot: f32,
    pub sx: f32,
    pub sy: f32,
}

impl Default for HandTarget {
    fn default() -> Self {
        Self {
            dx: 0.0,
            dy: 0.0,
            rot: 0.0,
            sx: 1.0,
            sy: 1.0,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct RigPoseTarget {
    pub body_x: f32,
    pub body_y: f32,
    pub body_rot: f32,
    pub body_sx: f32,
    pub body_sy: f32,
    pub body_shear_y: f32,
    pub gaze_x: f32,
    pub gaze_y: f32,
    pub left_hand: HandTarget,
    pub right_hand: HandTarget,
}

impl Default for RigPoseTarget {
    fn default() -> Self {
        Self {
            body_x: 0.0,
            body_y: 0.0,
            body_rot: 0.0,
            body_sx: 1.0,
            body_sy: 1.0,
            body_shear_y: 0.0,
            gaze_x: 0.0,
            gaze_y: 0.0,
            left_hand: HandTarget::default(),
            right_hand: HandTarget::default(),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct SolvedRig {
    pub unit_dip: f32,
    pub body: Affine2D,
    pub left_hand: Affine2D,
    pub right_hand: Affine2D,
    pub body_center: (f32, f32),
    pub fx_top_right: (f32, f32),
    pub gaze: (f32, f32),
}

pub struct XiaoyuRig {
    body_rot: Spring,
    body_sx: Spring,
    body_sy: Spring,
    body_shear_y: Spring,
    gaze_x: Spring,
    gaze_y: Spring,

    prev_body_x: f32,
    prev_body_y: f32,
    has_prev_pos: bool,

    lh_dx: Spring,
    lh_dy: Spring,
    lh_rot: Spring,
    lh_sx: f32,
    lh_sy: f32,

    rh_dx: Spring,
    rh_dy: Spring,
    rh_rot: Spring,
    rh_sx: f32,
    rh_sy: f32,

    lag_x: f32,
    lag_y: f32,
}

impl XiaoyuRig {
    pub fn new() -> Self {
        Self {
            body_rot: Spring::new(0.0, 210.0, 0.20),
            body_sx: Spring::new(1.0, 260.0, 0.24),
            body_sy: Spring::new(1.0, 260.0, 0.24),
            body_shear_y: Spring::new(0.0, 220.0, 0.20),
            gaze_x: Spring::new(0.0, 160.0, 0.12),
            gaze_y: Spring::new(0.0, 160.0, 0.12),
            prev_body_x: 0.0,
            prev_body_y: 0.0,
            has_prev_pos: false,
            lh_dx: Spring::new(0.0, 185.0, 0.22),
            lh_dy: Spring::new(0.0, 185.0, 0.24),
            lh_rot: Spring::new(0.0, 200.0, 0.18),
            lh_sx: 1.0,
            lh_sy: 1.0,
            rh_dx: Spring::new(0.0, 185.0, 0.22),
            rh_dy: Spring::new(0.0, 185.0, 0.24),
            rh_rot: Spring::new(0.0, 200.0, 0.18),
            rh_sx: 1.0,
            rh_sy: 1.0,
            lag_x: 0.0,
            lag_y: 0.0,
        }
    }

    pub fn snap_to(&mut self, target: &RigPoseTarget) {
        self.body_rot.set_target(target.body_rot);
        self.body_rot.snap_to_target();
        self.body_sx.set_target(target.body_sx);
        self.body_sx.snap_to_target();
        self.body_sy.set_target(target.body_sy);
        self.body_sy.snap_to_target();
        self.body_shear_y.set_target(target.body_shear_y);
        self.body_shear_y.snap_to_target();
        self.gaze_x.set_target(target.gaze_x);
        self.gaze_x.snap_to_target();
        self.gaze_y.set_target(target.gaze_y);
        self.gaze_y.snap_to_target();

        self.prev_body_x = target.body_x;
        self.prev_body_y = target.body_y;
        self.has_prev_pos = true;
        self.lag_x = 0.0;
        self.lag_y = 0.0;

        self.lh_dx.set_target(target.left_hand.dx);
        self.lh_dx.snap_to_target();
        self.lh_dy.set_target(target.left_hand.dy);
        self.lh_dy.snap_to_target();
        self.lh_rot.set_target(target.left_hand.rot);
        self.lh_rot.snap_to_target();
        self.lh_sx = target.left_hand.sx;
        self.lh_sy = target.left_hand.sy;

        self.rh_dx.set_target(target.right_hand.dx);
        self.rh_dx.snap_to_target();
        self.rh_dy.set_target(target.right_hand.dy);
        self.rh_dy.snap_to_target();
        self.rh_rot.set_target(target.right_hand.rot);
        self.rh_rot.snap_to_target();
        self.rh_sx = target.right_hand.sx;
        self.rh_sy = target.right_hand.sy;
    }

    pub fn step_and_solve(
        &mut self,
        dt: f32,
        target: &RigPoseTarget,
        stage_origin_x: f32,
        stage_origin_y: f32,
        unit_dip: f32,
    ) -> SolvedRig {
        let dt = dt.clamp(0.0005, 0.05);
        let safe_unit = unit_dip.max(2.0);

        let (vx_u, vy_u) = if self.has_prev_pos {
            (
                (target.body_x - self.prev_body_x) / (dt * safe_unit),
                (target.body_y - self.prev_body_y) / (dt * safe_unit),
            )
        } else {
            self.has_prev_pos = true;
            (0.0, 0.0)
        };
        self.prev_body_x = target.body_x;
        self.prev_body_y = target.body_y;

        let target_lag_x = (-vx_u * 0.038).clamp(-0.28, 0.28);
        let target_lag_y = (-vy_u * 0.044).clamp(-0.34, 0.34);
        let lag_alpha = 1.0 - (-14.0 * dt).exp();
        self.lag_x += (target_lag_x - self.lag_x) * lag_alpha;
        self.lag_y += (target_lag_y - self.lag_y) * lag_alpha;

        self.body_rot.set_target(target.body_rot);
        self.body_sx.set_target(target.body_sx.clamp(0.68, 1.38));
        self.body_sy.set_target(target.body_sy.clamp(0.68, 1.38));
        self.body_shear_y.set_target(target.body_shear_y.clamp(-0.28, 0.28));
        self.gaze_x.set_target(target.gaze_x.clamp(-1.0, 1.0));
        self.gaze_y.set_target(target.gaze_y.clamp(-1.0, 1.0));

        self.body_rot.update(dt, 0.0008);
        self.body_sx.update(dt, 0.0008);
        self.body_sy.update(dt, 0.0008);
        self.body_shear_y.update(dt, 0.0008);
        self.gaze_x.update(dt, 0.001);
        self.gaze_y.update(dt, 0.001);

        self.lh_dx.set_target(target.left_hand.dx + self.lag_x);
        self.lh_dy.set_target(target.left_hand.dy + self.lag_y);
        self.lh_rot.set_target(target.left_hand.rot);
        self.lh_dx.update(dt, 0.001);
        self.lh_dy.update(dt, 0.001);
        self.lh_rot.update(dt, 0.001);
        self.lh_sx += (target.left_hand.sx.clamp(0.6, 1.4) - self.lh_sx) * lag_alpha;
        self.lh_sy += (target.left_hand.sy.clamp(0.6, 1.4) - self.lh_sy) * lag_alpha;

        self.rh_dx.set_target(target.right_hand.dx + self.lag_x);
        self.rh_dy.set_target(target.right_hand.dy + self.lag_y);
        self.rh_rot.set_target(target.right_hand.rot);
        self.rh_dx.update(dt, 0.001);
        self.rh_dy.update(dt, 0.001);
        self.rh_rot.update(dt, 0.001);
        self.rh_sx += (target.right_hand.sx.clamp(0.6, 1.4) - self.rh_sx) * lag_alpha;
        self.rh_sy += (target.right_hand.sy.clamp(0.6, 1.4) - self.rh_sy) * lag_alpha;

        self.solve_current(stage_origin_x, stage_origin_y, target.body_x, target.body_y, safe_unit)
    }

    pub fn solve_current(
        &self,
        stage_origin_x: f32,
        stage_origin_y: f32,
        body_x: f32,
        body_y: f32,
        unit_dip: f32,
    ) -> SolvedRig {
        let u = unit_dip.max(2.0);
        let cx = stage_origin_x + body_x;
        let cy = stage_origin_y + body_y;

        let body = Affine2D::srt_skew_y(
            u * self.body_sx.value,
            u * self.body_sy.value,
            self.body_rot.value,
            self.body_shear_y.value,
            cx,
            cy,
        );

        let follow_rot = self.body_rot.value * 0.45;
        let (fs, fc) = follow_rot.sin_cos();

        let body_expand_push = (self.body_sx.value - 1.0).max(0.0) * 0.90;

        let lh_local_x = (-HAND_REST_X - body_expand_push) + self.lh_dx.value;
        let lh_local_y = HAND_REST_Y + self.lh_dy.value;
        let lh_world_x = cx + (lh_local_x * fc - lh_local_y * fs) * u;
        let lh_world_y = cy + (lh_local_x * fs + lh_local_y * fc) * u;
        let left_hand = Affine2D::srt(
            u * self.lh_sx,
            u * self.lh_sy,
            follow_rot + self.lh_rot.value,
            lh_world_x,
            lh_world_y,
        );

        let rh_local_x = (HAND_REST_X + body_expand_push) + self.rh_dx.value;
        let rh_local_y = HAND_REST_Y + self.rh_dy.value;
        let rh_world_x = cx + (rh_local_x * fc - rh_local_y * fs) * u;
        let rh_world_y = cy + (rh_local_x * fs + rh_local_y * fc) * u;
        let right_hand = Affine2D::srt(
            u * self.rh_sx,
            u * self.rh_sy,
            follow_rot + self.rh_rot.value,
            rh_world_x,
            rh_world_y,
        );

        let fx_top_right = body.transform_point(1.12, -0.82);

        SolvedRig {
            unit_dip: u,
            body,
            left_hand,
            right_hand,
            body_center: (cx, cy),
            fx_top_right,
            gaze: (self.gaze_x.value, self.gaze_y.value),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hands_remain_floating_outside_body_even_under_landing_squash() {
        let mut rig = XiaoyuRig::new();
        let target = RigPoseTarget {
            body_sx: 1.24,
            body_sy: 0.80,
            ..Default::default()
        };
        rig.snap_to(&target);
        let solved = rig.solve_current(100.0, 20.0, 0.0, 0.0, 10.0);

        let body_right_edge = solved.body.transform_point(BODY_HALF_W, 0.0).0;
        let right_hand_inner_edge = solved.right_hand.transform_point(-HAND_RADIUS_X, 0.0).0;
        assert!(
            right_hand_inner_edge > body_right_edge,
            "right hand should stay floating outside body: hand_inner={right_hand_inner_edge:.2} vs body_right={body_right_edge:.2}"
        );

        let body_left_edge = solved.body.transform_point(-BODY_HALF_W, 0.0).0;
        let left_hand_inner_edge = solved.left_hand.transform_point(HAND_RADIUS_X, 0.0).0;
        assert!(
            left_hand_inner_edge < body_left_edge,
            "left hand should stay floating outside body: hand_inner={left_hand_inner_edge:.2} vs body_left={body_left_edge:.2}"
        );
    }

    #[test]
    fn floating_hands_exhibit_secondary_inertia_when_body_moves_rapidly() {
        let mut rig = XiaoyuRig::new();
        let mut target = RigPoseTarget::default();
        rig.snap_to(&target);

        target.body_x = 12.0;
        let solved = rig.step_and_solve(1.0 / 60.0, &target, 100.0, 20.0, 10.0);
        let ideal_rh_x = 100.0 + 12.0 + HAND_REST_X * 10.0;
        assert!(
            solved.right_hand.dx < ideal_rh_x,
            "expected inertial trail behind rightward move: {} < {}",
            solved.right_hand.dx,
            ideal_rh_x
        );
    }
}
