use std::time::{Duration, Instant};
#[derive(Debug, Clone)]
pub struct PlayClock {
    anchor_pos: f64,
    duration: f64,
    anchor_at: Instant,
    playing: bool,
    has_anchor: bool,
}
impl Default for PlayClock {
    fn default() -> Self {
        Self {
            anchor_pos: 0.0,
            duration: 0.0,
            anchor_at: Instant::now(),
            playing: false,
            has_anchor: false,
        }
    }
}
impl PlayClock {
    pub fn anchor(&mut self, position: f64, duration: f64, playing: bool, now: Instant) {
        self.anchor_pos = clamp(position, duration);
        self.duration = if duration.is_finite() && duration > 0.0 {
            duration
        } else {
            0.0
        };
        self.anchor_at = now;
        self.playing = playing;
        self.has_anchor = true;
    }
    pub fn move_to(&mut self, position: f64, now: Instant) {
        if !self.has_anchor {
            return;
        }
        self.anchor_pos = clamp(position, self.duration);
        self.anchor_at = now;
    }
    pub fn set_playing(&mut self, playing: bool, now: Instant) {
        if !self.has_anchor || self.playing == playing {
            self.playing = playing;
            return;
        }
        let live = self.live(now);
        self.anchor_pos = live;
        self.anchor_at = now;
        self.playing = playing;
    }
    pub fn set_duration(&mut self, duration: f64) {
        if duration.is_finite() && duration > 0.0 {
            self.duration = duration;
        }
    }
    pub fn reset(&mut self) {
        self.has_anchor = false;
        self.playing = false;
        self.anchor_pos = 0.0;
        self.duration = 0.0;
    }
    pub fn has_anchor(&self) -> bool {
        self.has_anchor
    }
    pub fn is_playing(&self) -> bool {
        self.playing
    }
    pub fn duration(&self) -> f64 {
        self.duration
    }
    pub fn live(&self, now: Instant) -> f64 {
        if !self.has_anchor {
            return 0.0;
        }
        if !self.playing {
            return self.anchor_pos;
        }
        let elapsed = now.saturating_duration_since(self.anchor_at).as_secs_f64();
        clamp(self.anchor_pos + elapsed, self.duration)
    }
}
fn clamp(position: f64, duration: f64) -> f64 {
    if !position.is_finite() {
        return 0.0;
    }
    let mut value = position.max(0.0);
    if duration.is_finite() && duration > 0.0 && value > duration {
        value = duration;
    }
    value
}
#[derive(Debug, Clone)]
pub struct StaleGuard<T: Clone> {
    grace: Duration,
    last: Option<T>,
    last_at: Option<Instant>,
}
impl<T: Clone> Default for StaleGuard<T> {
    fn default() -> Self {
        Self {
            grace: Duration::from_secs(4),
            last: None,
            last_at: None,
        }
    }
}
impl<T: Clone> StaleGuard<T> {
    pub fn mark_good(&mut self, snapshot: T, now: Instant) {
        self.last = Some(snapshot);
        self.last_at = Some(now);
    }
    pub fn clear(&mut self) {
        self.last = None;
        self.last_at = None;
    }
    pub fn has_recent(&self, now: Instant) -> bool {
        self.last_at
            .is_some_and(|at| now.saturating_duration_since(at) < self.grace)
    }
    pub fn recent(&self, now: Instant) -> Option<T> {
        if !self.has_recent(now) {
            return None;
        }
        self.last.clone()
    }
}
#[derive(Debug, Clone, Copy)]
pub struct DomSample {
    pub sent: Instant,
    pub got: Instant,
    pub sec: f64,
    pub playing: bool,
    pub same_song: bool,
    pub seeked: bool,
}
impl DomSample {
    pub fn usable(&self) -> bool {
        self.sec >= 0.0 && self.playing && self.same_song && !self.seeked
    }
}
#[derive(Debug, Clone, Default)]
pub struct DomClockSync {
    previous: Option<DomSample>,
}
impl DomClockSync {
    pub const DOM_LAG_SECONDS: f64 = 0.30;
    pub fn reset(&mut self) {
        self.previous = None;
    }
    pub fn observe(&mut self, current: DomSample, position: f64) -> Option<f64> {
        let previous = self.previous;
        self.previous = Some(current);
        let previous = previous?;
        if !previous.usable() || !current.usable() {
            return None;
        }
        if (current.sec - previous.sec - 1.0).abs() > f64::EPSILON {
            return None;
        }
        let window = current
            .got
            .saturating_duration_since(previous.sent)
            .as_secs_f64();
        if window <= 0.0 {
            return None;
        }
        let round_trip = current
            .got
            .saturating_duration_since(current.sent)
            .as_secs_f64();
        let width = window.min(1.0 + round_trip);
        let low = current.sec - Self::DOM_LAG_SECONDS;
        let high = low + width;
        if position < low {
            Some(low)
        } else if position > high {
            Some(high)
        } else {
            None
        }
    }
}
