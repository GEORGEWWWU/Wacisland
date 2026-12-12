//! Playback clock helpers.
//!
//! The algorithms mirror the NPS media-CDP plugins, which in turn translate
//! `VTB-LINK/Metabox-Nexus-PlayerCap` (MIT, Copyright (c) 2026 VTB-LINK):
//! `player/liveposition.go` (anchor + wall clock) and
//! `player/cloudmusic/domsync.go` (whole-second DOM jump sync, upstream issue #77).

use std::time::{Duration, Instant};

/// Anchor + wall clock continuous position. `duration` is clamped so the timeline can
/// never overshoot the track length.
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

    /// Re-anchor only the position (seek detection / DOM sync), keeping play state.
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

/// Grace buffer for a client that temporarily stops answering CDP evaluations.
/// A successful evaluation that reports "no session" must call `clear()` immediately:
/// failure means a connection hiccup, success-without-media means the user really stopped.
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

/// One sample of the whole-second DOM time row.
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

/// Whole-second DOM rows only jump once per second; this turns the staircase into a
/// narrow correction band so the host's timeline stays smooth.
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
        // Only a clean +1 jump identifies "the row ticked between these two evaluations".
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn play_clock_freezes_on_pause_and_clamps_to_duration() {
        let start = Instant::now();
        let mut clock = PlayClock::default();
        clock.anchor(10.0, 30.0, true, start);
        assert!((clock.live(start + Duration::from_secs(2)) - 12.0).abs() < 1e-6);
        clock.set_playing(false, start + Duration::from_secs(2));
        assert!((clock.live(start + Duration::from_secs(5)) - 12.0).abs() < 1e-6);
        clock.set_playing(true, start + Duration::from_secs(5));
        assert!((clock.live(start + Duration::from_secs(40)) - 30.0).abs() < 1e-6);
    }

    #[test]
    fn stale_guard_accepts_recent_samples_and_expires() {
        let now = Instant::now();
        let mut guard = StaleGuard::<u32>::default();
        guard.mark_good(7, now - Duration::from_secs(1));
        assert_eq!(guard.recent(now), Some(7));
        assert!(guard.recent(now + Duration::from_secs(10)).is_none());
        guard.clear();
        assert!(!guard.has_recent(now));
    }

    #[test]
    fn dom_clock_sync_only_corrects_a_clean_one_second_jump() {
        let start = Instant::now();
        let mut sync = DomClockSync::default();
        let first = DomSample {
            sent: start,
            got: start + Duration::from_millis(20),
            sec: 10.0,
            playing: true,
            same_song: true,
            seeked: false,
        };
        assert!(sync.observe(first, 10.2).is_none());
        let second = DomSample {
            sent: start + Duration::from_millis(500),
            got: start + Duration::from_millis(540),
            sec: 11.0,
            playing: true,
            same_song: true,
            seeked: false,
        };
        // 10.2s clock, DOM just ticked to 11s: target band is [10.7, 10.7 + w].
        assert_eq!(sync.observe(second, 10.2), Some(10.7));
        let jumped = DomSample { sec: 20.0, ..second };
        assert!(sync.observe(jumped, 10.7).is_none());
    }
}
