//! Fixed-size, event-driven navigation drag state. No worker or idle polling.
use crate::widgets::WidgetKind;

pub(super) const TOP: f32 = 311.0;
pub(super) const STEP: f32 = 33.0;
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
        for (i, kind) in normalized.iter().enumerate() {
            y[kind.index()] = TOP + i as f32 * STEP;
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
        let y = (pointer - self.grab).clamp(TOP, TOP + (WidgetKind::COUNT - 1) as f32 * STEP);
        self.y[kind.index()] = y;
        let slot = ((y - TOP) / STEP).round() as usize;
        let old = self.order.iter().position(|&k| k == kind).unwrap();
        if old != slot {
            self.order.remove(old);
            self.order.insert(slot, kind);
        }
    }

    pub fn finish(&mut self) {
        self.dragging = false;
    }

    pub fn cancel(&mut self, saved: &[WidgetKind]) {
        self.order = Self::new(saved).order;
        self.finish();
    }

    /// Exponential easing for drag reordering + 0.2s fade-in/out for hover drag grip bars.
    pub fn advance(&mut self, dt: f32, hovered: Option<WidgetKind>) -> bool {
        let clamped_dt = dt.clamp(0.0, 0.05);
        let t = 1.0 - (-24.0 * clamped_dt).exp();
        let mut moving = false;
        for (slot, kind) in self.order.iter().enumerate() {
            if self.dragging && self.floating == Some(*kind) {
                continue;
            }
            let target = TOP + slot as f32 * STEP;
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
        s.begin(WidgetKind::Resource, TOP + 12.0);
        s.move_to(10000.0);
        assert_eq!(
            s.order,
            [
                WidgetKind::Network,
                WidgetKind::Weather,
                WidgetKind::Clipboard,
                WidgetKind::Battery,
                WidgetKind::Calendar,
                WidgetKind::Resource
            ]
        );
        assert_eq!(s.y[0], TOP + 5.0 * STEP);
        s.advance(1.0 / 60.0, None);
        assert!(s.y[1] > TOP && s.y[1] < TOP + STEP);
        s.finish();
        for _ in 0..120 {
            s.advance(1.0 / 60.0, None);
        }
        assert!(!s.advance(1.0 / 60.0, None));
        assert!(s.floating.is_none());
        assert_eq!(s.y[1], TOP);
    }
    #[test]
    fn hover_grip_bar_fades_in_and_out_over_200ms() {
        let mut s = Sidebar::new(&WidgetKind::ALL);
        let idx = WidgetKind::Weather.index();
        assert_eq!(s.grip_alpha[idx], 0.0);
        // Halfway through 0.2s fade-in (2 steps of 0.05s = 0.1s -> 0.5)
        assert!(s.advance(0.05, Some(WidgetKind::Weather)));
        assert!(s.advance(0.05, Some(WidgetKind::Weather)));
        assert!((s.grip_alpha[idx] - 0.5).abs() < 0.01);
        // Complete 0.2s fade-in
        s.advance(0.05, Some(WidgetKind::Weather));
        assert!(!s.advance(0.05, Some(WidgetKind::Weather)));
        assert_eq!(s.grip_alpha[idx], 1.0);
        // Fade out over 0.2s when hover leaves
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
                WidgetKind::Calendar,
                WidgetKind::Resource,
                WidgetKind::Network,
                WidgetKind::Battery,
                WidgetKind::Clipboard
            ]
        );
        s.begin(WidgetKind::Weather, TOP);
        s.move_to(TOP + 2.0 * STEP);
        s.cancel(&[WidgetKind::Weather]);
        assert_eq!(s.order[0], WidgetKind::Weather);
        assert!(!s.dragging);
    }
}
