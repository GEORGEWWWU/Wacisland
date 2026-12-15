use crate::widgets::WidgetKind;

pub(super) const RELAY_HEADER_Y: f32 = 308.0;
pub(super) const RELAY_TOP: f32 = 326.0;
pub(super) const FEATURE_HEADER_Y: f32 = 400.0;
pub(super) const FEATURE_TOP: f32 = 418.0;
pub(super) const STEP: f32 = 32.0;
pub(super) const ROW_H: f32 = 30.0;
const GRIP_FADE_DURATION: f32 = 0.2;

pub(super) struct Sidebar {
    pub order: Vec<WidgetKind>,
    pub y: [f32; WidgetKind::COUNT],
    pub grip_alpha: [f32; WidgetKind::COUNT],
    pub floating: Option<WidgetKind>,
    pub dragging: bool,
    pub lift: f32,
    grab: f32,
}

impl Sidebar {
    pub fn new(order: &[WidgetKind]) -> Self {
        let mut normalized = Vec::with_capacity(WidgetKind::COUNT);
        for kind in order
            .iter()
            .copied()
            .chain(WidgetKind::DEFAULT_SIDEBAR_ORDER)
        {
            if !normalized.contains(&kind) {
                normalized.push(kind);
            }
        }
        let mut y = [0.0; WidgetKind::COUNT];
        let mut relay_i = 0usize;
        let mut feat_i = 0usize;
        for &kind in &normalized {
            if kind.is_relay_section() {
                y[kind.index()] = RELAY_TOP + relay_i as f32 * STEP;
                relay_i += 1;
            } else {
                y[kind.index()] = FEATURE_TOP + feat_i as f32 * STEP;
                feat_i += 1;
            }
        }
        Self {
            order: normalized,
            y,
            grip_alpha: [0.0; WidgetKind::COUNT],
            floating: None,
            dragging: false,
            lift: 0.0,
            grab: 0.0,
        }
    }

    pub fn begin(&mut self, kind: WidgetKind, pointer: f32) {
        self.floating = Some(kind);
        self.dragging = true;
        self.grab = pointer - self.y[kind.index()];
    }

    pub fn move_to(&mut self, pointer: f32) {
        let Some(kind) = self.floating.filter(|_| self.dragging) else {
            return;
        };
        let is_relay = kind.is_relay_section();
        let group_positions: Vec<usize> = self
            .order
            .iter()
            .enumerate()
            .filter_map(|(idx, &k)| (k.is_relay_section() == is_relay).then_some(idx))
            .collect();
        if group_positions.is_empty() {
            return;
        }
        let top = if is_relay { RELAY_TOP } else { FEATURE_TOP };
        let max_slot = group_positions.len() - 1;
        let y = (pointer - self.grab).clamp(top, top + max_slot as f32 * STEP);
        self.y[kind.index()] = y;
        let target_slot = (((y - top) / STEP).round() as usize).min(max_slot);
        let old_group_slot = group_positions
            .iter()
            .position(|&pos| self.order[pos] == kind)
            .unwrap();
        if old_group_slot != target_slot {
            let mut group_kinds: Vec<WidgetKind> = group_positions
                .iter()
                .map(|&pos| self.order[pos])
                .collect();
            let moved = group_kinds.remove(old_group_slot);
            group_kinds.insert(target_slot, moved);
            for (pos, k) in group_positions.into_iter().zip(group_kinds) {
                self.order[pos] = k;
            }
        }
    }

    pub fn finish(&mut self) {
        self.dragging = false;
    }

    pub fn cancel(&mut self, saved: &[WidgetKind]) {
        self.order = Self::new(saved).order;
        self.finish();
    }

    pub fn advance(&mut self, dt: f32, hovered: Option<WidgetKind>) -> bool {
        let clamped_dt = dt.clamp(0.0, 0.05);
        let t = 1.0 - (-24.0 * clamped_dt).exp();
        let mut moving = false;
        let mut relay_i = 0usize;
        let mut feat_i = 0usize;
        for &kind in &self.order {
            let target = if kind.is_relay_section() {
                let ty = RELAY_TOP + relay_i as f32 * STEP;
                relay_i += 1;
                ty
            } else {
                let ty = FEATURE_TOP + feat_i as f32 * STEP;
                feat_i += 1;
                ty
            };
            if self.dragging && self.floating == Some(kind) {
                continue;
            }
            let y = &mut self.y[kind.index()];
            *y += (target - *y) * t;
            if (target - *y).abs() < 0.05 {
                *y = target;
            } else {
                moving = true;
            }
        }
        let target = if self.dragging { 1.0 } else { 0.0 };
        self.lift += (target - self.lift) * t;
        if (target - self.lift).abs() < 0.005 {
            self.lift = target;
        } else {
            moving = true;
        }
        let fade_step = clamped_dt / GRIP_FADE_DURATION;
        for &kind in &WidgetKind::ALL {
            let show_grip = hovered == Some(kind) || (self.dragging && self.floating == Some(kind));
            let target_alpha = if show_grip { 1.0 } else { 0.0 };
            let alpha = &mut self.grip_alpha[kind.index()];
            if (*alpha - target_alpha).abs() <= fade_step + 0.0005 {
                *alpha = target_alpha;
            } else if *alpha < target_alpha {
                *alpha = (*alpha + fade_step).min(1.0);
                moving = true;
            } else {
                *alpha = (*alpha - fade_step).max(0.0);
                moving = true;
            }
        }
        if !moving && !self.dragging {
            self.floating = None;
        }
        moving
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn drag_crosses_multiple_slots_and_settles_without_overshoot() {
        let mut s = Sidebar::new(&WidgetKind::ALL);
        s.begin(WidgetKind::Resource, FEATURE_TOP + 12.0);
        s.move_to(10000.0);
        let feat_order: Vec<WidgetKind> = s
            .order
            .iter()
            .copied()
            .filter(|k| !k.is_relay_section())
            .collect();
        assert_eq!(
            feat_order,
            [
                WidgetKind::Network,
                WidgetKind::Weather,
                WidgetKind::Battery,
                WidgetKind::Calendar,
                WidgetKind::Clock,
                WidgetKind::AiQuota,
                WidgetKind::Resource
            ]
        );
        assert_eq!(s.y[WidgetKind::Resource.index()], FEATURE_TOP + 6.0 * STEP);
        s.advance(1.0 / 60.0, None);
        assert!(s.y[WidgetKind::Network.index()] > FEATURE_TOP);
        s.finish();
        for _ in 0..120 {
            s.advance(1.0 / 60.0, None);
        }
        assert!(!s.advance(1.0 / 60.0, None));
        assert!(s.floating.is_none());
        assert_eq!(s.y[WidgetKind::Network.index()], FEATURE_TOP);
    }

    #[test]
    fn relay_section_reorders_independently_of_feature_section() {
        let mut s = Sidebar::new(&WidgetKind::DEFAULT_SIDEBAR_ORDER);
        assert_eq!(s.y[WidgetKind::FileRelay.index()], RELAY_TOP);
        assert_eq!(s.y[WidgetKind::Clipboard.index()], RELAY_TOP + STEP);
        s.begin(WidgetKind::FileRelay, RELAY_TOP + 10.0);
        s.move_to(RELAY_TOP + STEP + 10.0);
        let relay_order: Vec<WidgetKind> = s
            .order
            .iter()
            .copied()
            .filter(|k| k.is_relay_section())
            .collect();
        assert_eq!(relay_order, [WidgetKind::Clipboard, WidgetKind::FileRelay]);
    }

    #[test]
    fn hover_grip_bar_fades_in_and_out_over_200ms() {
        let mut s = Sidebar::new(&WidgetKind::ALL);
        let idx = WidgetKind::Weather.index();
        assert_eq!(s.grip_alpha[idx], 0.0);
        assert!(s.advance(0.05, Some(WidgetKind::Weather)));
        assert!(s.advance(0.05, Some(WidgetKind::Weather)));
        assert!((s.grip_alpha[idx] - 0.5).abs() < 0.01);
        s.advance(0.05, Some(WidgetKind::Weather));
        assert!(!s.advance(0.05, Some(WidgetKind::Weather)));
        assert_eq!(s.grip_alpha[idx], 1.0);
        assert!(s.advance(0.05, None));
        assert!((s.grip_alpha[idx] - 0.75).abs() < 0.01);
        s.advance(0.05, None);
        s.advance(0.05, None);
        assert!(!s.advance(0.05, None));
        assert_eq!(s.grip_alpha[idx], 0.0);
    }

    #[test]
    fn cancel_restores_saved_order_and_normalizes_missing_entries() {
        let mut s = Sidebar::new(&[WidgetKind::Weather, WidgetKind::Weather]);
        assert_eq!(
            s.order,
            [
                WidgetKind::Weather,
                WidgetKind::AiQuota,
                WidgetKind::Clock,
                WidgetKind::Calendar,
                WidgetKind::Resource,
                WidgetKind::Network,
                WidgetKind::Battery,
                WidgetKind::FileRelay,
                WidgetKind::Clipboard
            ]
        );
        s.begin(WidgetKind::Weather, FEATURE_TOP);
        s.move_to(FEATURE_TOP + 2.0 * STEP);
        s.cancel(&[WidgetKind::Weather]);
        assert_eq!(s.order[0], WidgetKind::Weather);
        assert!(!s.dragging);
    }
}
