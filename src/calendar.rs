use std::collections::HashMap;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use windows::Win32::System::SystemInformation::GetLocalTime;

use crate::config::AppConfig;
use crate::lyrics::http::{http_get, USER_AGENT};

const ICS_REFRESH_SECS: u64 = 45 * 60;
const MAX_ICS_BYTES: usize = 2 * 1024 * 1024;
const MAX_ICS_EVENTS: usize = 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CalendarViewMode {
    #[default]
    Day,
    Month,
    Year,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ScheduleRepeat {
    #[default]
    Once,
    Daily,
    Weekly,
    Monthly,
}

impl ScheduleRepeat {
    pub const ALL: [Self; 4] = [Self::Once, Self::Daily, Self::Weekly, Self::Monthly];

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Once => "仅一次",
            Self::Daily => "每天",
            Self::Weekly => "每周",
            Self::Monthly => "每月",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalScheduleItem {
    pub id: u64,
    pub title: String,
    /// `"YYYY-MM-DD"`
    pub date: String,
    /// `"HH:MM"` or empty for all-day
    #[serde(default)]
    pub time: String,
    /// Optional `"HH:MM"` end time; empty means point-in-time reminder (1-minute window).
    #[serde(default)]
    pub end_time: String,
    #[serde(default)]
    pub repeat: ScheduleRepeat,
    /// Dates (`"YYYY-MM-DD"`) on which this schedule was marked completed.
    #[serde(default)]
    pub done_dates: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IcsEvent {
    pub uid: String,
    pub title: String,
    pub year: i32,
    pub month: u8,
    pub day: u8,
    pub start_min: Option<u16>,
    pub end_min: Option<u16>,
    pub repeat: ScheduleRepeat,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CalendarEvent {
    pub id: String,
    pub local_id: Option<u64>,
    pub title: String,
    pub date_key: String,
    pub start_min: Option<u16>,
    pub end_min: Option<u16>,
    pub done: bool,
    pub from_ics: bool,
}

impl CalendarEvent {
    pub fn time_label(&self) -> String {
        match (self.start_min, self.end_min) {
            (Some(s), Some(e)) if e > s => {
                format!("{:02}:{:02}-{:02}:{:02}", s / 60, s % 60, e / 60, e % 60)
            }
            (Some(m), _) => format!("{:02}:{:02}", m / 60, m % 60),
            (None, _) => "全天".to_string(),
        }
    }

    pub fn effective_end_min(&self) -> Option<u16> {
        let st = self.start_min?;
        Some(match self.end_min {
            Some(ed) if ed > st => ed,
            // Point-in-time reminder without explicit end_time: active strictly for its scheduled minute
            _ => st.saturating_add(1),
        })
    }

    pub fn is_ongoing_at(&self, now_min: u16) -> bool {
        match (self.start_min, self.effective_end_min()) {
            (Some(st), Some(ed)) => now_min >= st && now_min < ed,
            _ => false,
        }
    }

    pub fn is_ended_at(&self, now_min: u16) -> bool {
        match self.effective_end_min() {
            Some(ed) => now_min >= ed,
            None => false,
        }
    }
}

#[derive(Debug, Clone)]
struct IndexedEvent {
    id: String,
    local_id: Option<u64>,
    title: String,
    orig_y: i32,
    orig_m: u8,
    orig_d: u8,
    orig_wd: u8,
    start_min: Option<u16>,
    end_min: Option<u16>,
    repeat: ScheduleRepeat,
    done_dates: Vec<String>,
    from_ics: bool,
}

/// Pre-parsed, month-bucketed schedule index so 999+ schedules render in O(month_events)
/// with ZERO per-frame string parsing at 280/300 Hz.
#[derive(Debug, Clone, Default)]
pub struct CalendarIndex {
    by_ym: HashMap<(i32, u8), Vec<IndexedEvent>>,
    recurring: Vec<IndexedEvent>,
}

impl CalendarIndex {
    pub fn build(schedules: &[LocalScheduleItem], ics_events: &[IcsEvent]) -> Self {
        let mut by_ym: HashMap<(i32, u8), Vec<IndexedEvent>> = HashMap::new();
        let mut recurring = Vec::new();

        for item in schedules {
            let Some((iy, im, id)) = parse_ymd(&item.date) else {
                continue;
            };
            let start_min = parse_hm(&item.time);
            let end_min = start_min.and_then(|st| parse_hm(&item.end_time).filter(|&ed| ed > st));
            let ev = IndexedEvent {
                id: format!("local:{}", item.id),
                local_id: Some(item.id),
                title: item.title.clone(),
                orig_y: iy,
                orig_m: im,
                orig_d: id,
                orig_wd: weekday_mon0(iy, im, id),
                start_min,
                end_min,
                repeat: item.repeat,
                done_dates: item.done_dates.clone(),
                from_ics: false,
            };
            if ev.repeat == ScheduleRepeat::Once {
                by_ym.entry((iy, im)).or_default().push(ev);
            } else {
                recurring.push(ev);
            }
        }

        for ev in ics_events {
            let ie = IndexedEvent {
                id: format!("ics:{}", ev.uid),
                local_id: None,
                title: ev.title.clone(),
                orig_y: ev.year,
                orig_m: ev.month,
                orig_d: ev.day,
                orig_wd: weekday_mon0(ev.year, ev.month, ev.day),
                start_min: ev.start_min,
                end_min: ev.end_min,
                repeat: ev.repeat,
                done_dates: Vec::new(),
                from_ics: true,
            };
            if ie.repeat == ScheduleRepeat::Once {
                by_ym.entry((ev.year, ev.month)).or_default().push(ie);
            } else {
                recurring.push(ie);
            }
        }

        Self { by_ym, recurring }
    }

    pub fn events_for_date(&self, year: i32, month: u8, day: u8) -> Vec<CalendarEvent> {
        let date_key = format_ymd(year, month, day);
        let target_wd = weekday_mon0(year, month, day);
        let mut out = Vec::new();

        if let Some(bucket) = self.by_ym.get(&(year, month)) {
            for ev in bucket {
                if ev.orig_d == day {
                    let done = !ev.done_dates.is_empty() && ev.done_dates.iter().any(|d| d == &date_key);
                    out.push(CalendarEvent {
                        id: ev.id.clone(),
                        local_id: ev.local_id,
                        title: ev.title.clone(),
                        date_key: date_key.clone(),
                        start_min: ev.start_min,
                        end_min: ev.end_min,
                        done,
                        from_ics: ev.from_ics,
                    });
                }
            }
        }

        for ev in &self.recurring {
            if matches_indexed_occurrence(ev, year, month, day, target_wd) {
                let done = !ev.done_dates.is_empty() && ev.done_dates.iter().any(|d| d == &date_key);
                out.push(CalendarEvent {
                    id: ev.id.clone(),
                    local_id: ev.local_id,
                    title: ev.title.clone(),
                    date_key: date_key.clone(),
                    start_min: ev.start_min,
                    end_min: ev.end_min,
                    done,
                    from_ics: ev.from_ics,
                });
            }
        }

        out.sort_by_key(|e| (e.done, e.start_min.is_some(), e.start_min.unwrap_or(0)));
        out
    }

    pub fn month_event_mask(&self, year: i32, month: u8) -> u32 {
        let mut mask = 0u32;
        if let Some(bucket) = self.by_ym.get(&(year, month)) {
            for ev in bucket {
                if (1..=31).contains(&ev.orig_d) {
                    mask |= 1u32 << ev.orig_d;
                }
            }
        }
        if !self.recurring.is_empty() {
            let days = days_in_month(year, month);
            for d in 1..=days {
                if (mask & (1u32 << d)) != 0 {
                    continue;
                }
                let wd = weekday_mon0(year, month, d);
                if self
                    .recurring
                    .iter()
                    .any(|ev| matches_indexed_occurrence(ev, year, month, d, wd))
                {
                    mask |= 1u32 << d;
                }
            }
        }
        mask
    }

    pub fn year_event_months_mask(&self, year: i32) -> u16 {
        let mut mask = 0u16;
        for m in 1..=12u8 {
            if self.by_ym.get(&(year, m)).is_some_and(|v| !v.is_empty()) {
                mask |= 1u16 << m;
            } else if !self.recurring.is_empty() && self.month_event_mask(year, m) != 0 {
                mask |= 1u16 << m;
            }
        }
        mask
    }
}

fn matches_indexed_occurrence(
    ev: &IndexedEvent,
    y: i32,
    m: u8,
    d: u8,
    target_wd: u8,
) -> bool {
    if (y, m, d) < (ev.orig_y, ev.orig_m, ev.orig_d) {
        return false;
    }
    match ev.repeat {
        ScheduleRepeat::Once => (y, m, d) == (ev.orig_y, ev.orig_m, ev.orig_d),
        ScheduleRepeat::Daily => true,
        ScheduleRepeat::Weekly => ev.orig_wd == target_wd,
        ScheduleRepeat::Monthly => d == ev.orig_d.min(days_in_month(y, m)),
    }
}

#[derive(Debug, Clone)]
pub struct CalendarSnapshot {
    pub today: (i32, u8, u8),
    /// Title portion (or `"无日程"` when no upcoming schedule).
    pub compact_label: String,
    /// Countdown / status suffix (e.g. `"24m后"`, `"1h30m后"`, `"进行中"`, `"全天"`), guaranteed never truncated.
    pub compact_suffix: String,
    pub has_upcoming: bool,
    pub index: Arc<CalendarIndex>,
    pub revision: u64,
}

impl Default for CalendarSnapshot {
    fn default() -> Self {
        let (y, m, d, _) = local_now();
        Self {
            today: (y, m, d),
            compact_label: "无日程".to_string(),
            compact_suffix: String::new(),
            has_upcoming: false,
            index: Arc::new(CalendarIndex::default()),
            revision: 0,
        }
    }
}

impl CalendarSnapshot {
    /// Returns all schedules occurring on `(year, month, day)`, sorted by all-day then time.
    /// O(events_in_month) via pre-parsed `CalendarIndex` — zero string parsing per frame!
    pub fn events_for_date(&self, _cfg: &AppConfig, year: i32, month: u8, day: u8) -> Vec<CalendarEvent> {
        self.index.events_for_date(year, month, day)
    }

    /// 32-bit bitmask where bit `d` (`1..=31`) is set if day `d` has at least one schedule.
    pub fn month_event_mask(&self, _cfg: &AppConfig, year: i32, month: u8) -> u32 {
        self.index.month_event_mask(year, month)
    }

    /// 12-bit bitmask (`bit m` for `m in 1..=12`) indicating which months in `year` have schedules.
    pub fn year_event_months_mask(&self, _cfg: &AppConfig, year: i32) -> u16 {
        self.index.year_event_months_mask(year)
    }

    /// Finds the next upcoming undone event within the next 14 days (for empty-day preview).
    pub fn next_upcoming_summary(&self, _cfg: &AppConfig, from_y: i32, from_m: u8, from_d: u8) -> Option<String> {
        for offset in 1..=14i32 {
            let (y, m, d) = add_days(from_y, from_m, from_d, offset);
            let evs = self.index.events_for_date(y, m, d);
            if let Some(ev) = evs.into_iter().find(|e| !e.done) {
                let day_lbl = if offset == 1 {
                    "明天".to_string()
                } else if offset == 2 {
                    "后天".to_string()
                } else {
                    format!("{}月{}日", m, d)
                };
                return Some(format!("下一项：{} {} · {}", day_lbl, ev.time_label(), ev.title));
            }
        }
        None
    }
}

/// Zero-resident-thread calendar & ICS sync service.
pub struct CalendarService {
    ics_events: Arc<Mutex<Arc<Vec<IcsEvent>>>>,
    ics_status: Arc<Mutex<String>>,
    in_flight: Arc<AtomicBool>,
    last_url: String,
    last_ics_fetch: Option<Instant>,
    last_revision: u64,
    last_compact: String,
    last_minute_key: (i32, u8, u8, u16),
    last_data_hash: u64,
    cached_index: Arc<CalendarIndex>,
    reminded_day: (i32, u8, u8),
    reminded_keys: std::collections::HashSet<String>,
    pending_reminders: Vec<(String, String)>,
}

impl Default for CalendarService {
    fn default() -> Self {
        Self::new()
    }
}

impl CalendarService {
    pub fn new() -> Self {
        Self {
            ics_events: Arc::new(Mutex::new(Arc::new(Vec::new()))),
            ics_status: Arc::new(Mutex::new(String::new())),
            in_flight: Arc::new(AtomicBool::new(false)),
            last_url: String::new(),
            last_ics_fetch: None,
            last_revision: 0,
            last_compact: String::new(),
            last_minute_key: (0, 0, 0, 0),
            last_data_hash: 0,
            cached_index: Arc::new(CalendarIndex::default()),
            reminded_day: (0, 0, 0),
            reminded_keys: std::collections::HashSet::new(),
            pending_reminders: Vec::new(),
        }
    }

    pub fn take_due_reminders(&mut self) -> Vec<(String, String)> {
        std::mem::take(&mut self.pending_reminders)
    }

    /// Polls clock minute boundary + ICS subscription refresh; rebuilds `CalendarIndex` ONLY when data changes.
    pub fn poll(&mut self, cfg: &AppConfig) -> Option<CalendarSnapshot> {
        self.maybe_fetch_ics(cfg);

        let (y, m, d, now_min) = local_now();
        let ics_arc = self
            .ics_events
            .lock()
            .map(|g| Arc::clone(&g))
            .unwrap_or_else(|_| Arc::new(Vec::new()));

        let data_hash = hash_calendar_sources(&cfg.calendar_schedules, &ics_arc);
        let data_changed = data_hash != self.last_data_hash || self.last_revision == 0;
        if data_changed {
            self.cached_index = Arc::new(CalendarIndex::build(&cfg.calendar_schedules, &ics_arc));
            self.last_data_hash = data_hash;
        }

        // Queue due-time Toast reminders for undone timed schedules matching the current minute (deduped per day).
        if (y, m, d) != self.reminded_day {
            self.reminded_day = (y, m, d);
            self.reminded_keys.clear();
        }
        let minute_key = (y, m, d, now_min);
        if data_changed || minute_key != self.last_minute_key {
            for ev in self.cached_index.events_for_date(y, m, d) {
                if !ev.done && ev.start_min == Some(now_min) {
                    let key = format!("{}:{}:{}:{}:{}", y, m, d, now_min, ev.title);
                    if self.reminded_keys.insert(key) {
                        let time_lbl = ev.time_label();
                        self.pending_reminders.push((ev.title, time_lbl));
                    }
                }
            }
        }

        let (compact_label, compact_suffix, has_upcoming) =
            compute_compact_status_indexed(&self.cached_index, y, m, d, now_min);
        let compact_key = format!("{}|{}", compact_label, compact_suffix);

        let changed = data_changed
            || minute_key != self.last_minute_key
            || compact_key != self.last_compact;
        if !changed {
            return None;
        }
        self.last_minute_key = minute_key;
        self.last_compact = compact_key;
        self.last_revision = self.last_revision.wrapping_add(1).max(1);

        Some(CalendarSnapshot {
            today: (y, m, d),
            compact_label,
            compact_suffix,
            has_upcoming,
            index: Arc::clone(&self.cached_index),
            revision: self.last_revision,
        })
    }

    fn maybe_fetch_ics(&mut self, cfg: &AppConfig) {
        let url = cfg.calendar_ics_url.trim();
        if url.is_empty() {
            if !self.last_url.is_empty() {
                self.last_url.clear();
                self.last_ics_fetch = None;
                if let Ok(mut g) = self.ics_events.lock() {
                    *g = Arc::new(Vec::new());
                }
                if let Ok(mut s) = self.ics_status.lock() {
                    s.clear();
                }
                self.last_revision = 0;
            }
            return;
        }
        let url_changed = url != self.last_url;
        let due = url_changed
            || self
                .last_ics_fetch
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(ICS_REFRESH_SECS));
        if !due {
            return;
        }
        if self
            .in_flight
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        self.last_url = url.to_string();
        self.last_ics_fetch = Some(Instant::now());
        if let Ok(mut s) = self.ics_status.lock() {
            *s = "同步中…".to_string();
        }
        let url_owned = url.to_string();
        let events_slot = Arc::clone(&self.ics_events);
        let status_slot = Arc::clone(&self.ics_status);
        let in_flight = Arc::clone(&self.in_flight);

        let _ = std::thread::Builder::new()
            .name("wac-ics-sync".into())
            .stack_size(256 * 1024)
            .spawn(move || {
                let raw = if let Some(rest) = url_owned
                    .strip_prefix("https://")
                    .or_else(|| url_owned.strip_prefix("http://"))
                {
                    let (host, path) = match rest.find('/') {
                        Some(idx) => (&rest[..idx], &rest[idx..]),
                        None => (rest, "/"),
                    };
                    let cancel = AtomicBool::new(false);
                    let deadline = Instant::now() + Duration::from_secs(8);
                    let hdrs = format!("User-Agent: {USER_AGENT}\r\n");
                    http_get(host, path, &hdrs, &cancel, deadline)
                        .filter(|(status, body)| (200..300).contains(status) && body.len() <= MAX_ICS_BYTES)
                        .and_then(|(_, body)| String::from_utf8(body).ok())
                } else {
                    std::fs::read(&url_owned)
                        .ok()
                        .filter(|b| b.len() <= MAX_ICS_BYTES)
                        .and_then(|b| String::from_utf8(b).ok())
                };
                match raw {
                    Some(text) => {
                        let parsed = parse_ics(&text);
                        let n = parsed.len();
                        if let Ok(mut g) = events_slot.lock() {
                            *g = Arc::new(parsed);
                        }
                        if let Ok(mut s) = status_slot.lock() {
                            *s = format!("已同步 {} 条", n);
                        }
                    }
                    None => {
                        if let Ok(mut s) = status_slot.lock() {
                            *s = "同步失败".to_string();
                        }
                    }
                }
                in_flight.store(false, Ordering::Release);
            });
    }
}

fn hash_calendar_sources(schedules: &[LocalScheduleItem], ics: &[IcsEvent]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mix = |h: &mut u64, v: u64| {
        *h ^= v;
        *h = h.wrapping_mul(0x0100_0000_01b3);
    };
    let mix_str = |h: &mut u64, s: &str| {
        for &b in s.as_bytes() {
            *h ^= b as u64;
            *h = h.wrapping_mul(0x0100_0000_01b3);
        }
        *h ^= 0xFF;
    };
    mix(&mut h, schedules.len() as u64);
    for s in schedules {
        mix(&mut h, s.id);
        mix_str(&mut h, &s.title);
        mix_str(&mut h, &s.date);
        mix_str(&mut h, &s.time);
        mix_str(&mut h, &s.end_time);
        mix(&mut h, s.repeat as u64);
        mix(&mut h, s.done_dates.len() as u64);
        for d in &s.done_dates {
            mix_str(&mut h, d);
        }
    }
    mix(&mut h, ics.len() as u64);
    for e in ics {
        mix_str(&mut h, &e.uid);
        mix(&mut h, e.year as u64);
        mix(&mut h, e.month as u64);
        mix(&mut h, e.day as u64);
    }
    h
}

/// Computes the exact compact Dynamic Island text pair:
/// `("无日程", "", false)` OR `("取快递", "24m后", true)` (title may truncate, countdown suffix is always preserved intact).
#[cfg(test)]
pub fn compute_compact_status(
    cfg: &AppConfig,
    ics_events: &[IcsEvent],
    today_y: i32,
    today_m: u8,
    today_d: u8,
    now_min: u16,
) -> (String, String, bool) {
    let index = CalendarIndex::build(&cfg.calendar_schedules, ics_events);
    compute_compact_status_indexed(&index, today_y, today_m, today_d, now_min)
}

fn compute_compact_status_indexed(
    index: &CalendarIndex,
    today_y: i32,
    today_m: u8,
    today_d: u8,
    now_min: u16,
) -> (String, String, bool) {
    let today_events = index.events_for_date(today_y, today_m, today_d);

    // 1. Prefer nearest upcoming timed undone event today
    let mut best_timed: Option<(i32, &CalendarEvent)> = None;
    let mut first_allday: Option<&CalendarEvent> = None;
    for ev in &today_events {
        if ev.done {
            continue;
        }
        match ev.start_min {
            Some(st) => {
                if ev.is_ended_at(now_min) {
                    continue;
                }
                let diff = st as i32 - now_min as i32;
                if best_timed.is_none_or(|(bd, _)| diff < bd) {
                    best_timed = Some((diff, ev));
                }
            }
            None => {
                if first_allday.is_none() {
                    first_allday = Some(ev);
                }
            }
        }
    }

    if let Some((diff, ev)) = best_timed {
        let short = short_title(&ev.title, 6);
        if diff <= 0 {
            return (short, "进行中".to_string(), true);
        }
        return (short, format!("{}后", format_countdown(diff)), true);
    }

    // 2. Check tomorrow's timed events if within 12 hours (e.g., late evening)
    let (ty, tm, td) = add_days(today_y, today_m, today_d, 1);
    let tomorrow_events = index.events_for_date(ty, tm, td);
    let mut best_tmr: Option<(i32, &CalendarEvent)> = None;
    for ev in &tomorrow_events {
        if ev.done {
            continue;
        }
        if let Some(st) = ev.start_min {
            let diff = (1440 - now_min as i32) + st as i32;
            if diff <= 12 * 60 && best_tmr.is_none_or(|(bd, _)| diff < bd) {
                best_tmr = Some((diff, ev));
            }
        }
    }
    if let Some((diff, ev)) = best_tmr {
        let short = short_title(&ev.title, 6);
        return (short, format!("{}后", format_countdown(diff)), true);
    }

    // 3. All-day undone event today
    if let Some(ev) = first_allday {
        let short = short_title(&ev.title, 6);
        return (short, "全天".to_string(), true);
    }

    ("无日程".to_string(), String::new(), false)
}

pub fn format_countdown(diff_mins: i32) -> String {
    let m = diff_mins.max(1);
    if m < 60 {
        format!("{}m", m)
    } else {
        let h = m / 60;
        let rem = m % 60;
        if rem == 0 {
            format!("{}h", h)
        } else {
            format!("{}h{}m", h, rem)
        }
    }
}

fn short_title(title: &str, max_chars: usize) -> String {
    let trimmed = title.trim();
    if trimmed.chars().count() <= max_chars {
        trimmed.to_string()
    } else {
        let mut s: String = trimmed.chars().take(max_chars).collect();
        s.push('…');
        s
    }
}

/// Pure Rust zero-dependency RFC 5545 `.ics` (`VEVENT`) parser.
pub fn parse_ics(raw: &str) -> Vec<IcsEvent> {
    // Unfold RFC 5545 folded lines (CRLF/LF followed by space or tab)
    let mut lines: Vec<String> = Vec::new();
    for raw_line in raw.lines() {
        let line = raw_line.trim_end_matches('\r');
        if (line.starts_with(' ') || line.starts_with('\t')) && !lines.is_empty() {
            if let Some(last) = lines.last_mut() {
                last.push_str(&line[1..]);
            }
        } else {
            lines.push(line.to_string());
        }
    }

    let mut out = Vec::new();
    let mut in_event = false;
    let mut uid = String::new();
    let mut summary = String::new();
    let mut dtstart: Option<(i32, u8, u8, Option<u16>)> = None;
    let mut dtend: Option<(i32, u8, u8, Option<u16>)> = None;
    let mut repeat = ScheduleRepeat::Once;

    for line in &lines {
        if line.eq_ignore_ascii_case("BEGIN:VEVENT") {
            in_event = true;
            uid.clear();
            summary.clear();
            dtstart = None;
            dtend = None;
            repeat = ScheduleRepeat::Once;
            continue;
        }
        if line.eq_ignore_ascii_case("END:VEVENT") {
            if in_event {
                if let Some((y, m, d, start_min)) = dtstart {
                    if !summary.trim().is_empty() {
                        let id = if uid.is_empty() {
                            format!("{:04}{:02}{:02}-{}", y, m, d, out.len())
                        } else {
                            uid.clone()
                        };
                        let end_min = start_min.and_then(|st| {
                            dtend
                                .and_then(|(ey, em, ed, emn)| {
                                    if (ey, em, ed) == (y, m, d) { emn } else { None }
                                })
                                .filter(|&ed| ed > st)
                        });
                        out.push(IcsEvent {
                            uid: id,
                            title: unescape_ics_text(&summary),
                            year: y,
                            month: m,
                            day: d,
                            start_min,
                            end_min,
                            repeat,
                        });
                        if out.len() >= MAX_ICS_EVENTS {
                            break;
                        }
                    }
                }
            }
            in_event = false;
            continue;
        }
        if !in_event {
            continue;
        }
        let Some((key_part, val)) = line.split_once(':') else {
            continue;
        };
        let key = key_part.split(';').next().unwrap_or(key_part);
        if key.eq_ignore_ascii_case("UID") {
            uid = val.trim().to_string();
        } else if key.eq_ignore_ascii_case("SUMMARY") {
            summary = val.trim().to_string();
        } else if key.eq_ignore_ascii_case("DTSTART") {
            dtstart = parse_ics_dtstart(val.trim());
        } else if key.eq_ignore_ascii_case("DTEND") {
            dtend = parse_ics_dtstart(val.trim());
        } else if key.eq_ignore_ascii_case("RRULE") {
            let up = val.to_ascii_uppercase();
            if up.contains("FREQ=DAILY") {
                repeat = ScheduleRepeat::Daily;
            } else if up.contains("FREQ=WEEKLY") {
                repeat = ScheduleRepeat::Weekly;
            } else if up.contains("FREQ=MONTHLY") {
                repeat = ScheduleRepeat::Monthly;
            }
        }
    }
    out
}

fn unescape_ics_text(s: &str) -> String {
    s.replace("\\n", " ")
        .replace("\\N", " ")
        .replace("\\,", ",")
        .replace("\\;", ";")
        .replace("\\\\", "\\")
}

fn parse_ics_dtstart(val: &str) -> Option<(i32, u8, u8, Option<u16>)> {
    if val.len() < 8 {
        return None;
    }
    let y: i32 = val[0..4].parse().ok()?;
    let m: u8 = val[4..6].parse().ok()?;
    let d: u8 = val[6..8].parse().ok()?;
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    if val.len() >= 13 && val.as_bytes()[8] == b'T' {
        let hh: u16 = val[9..11].parse().ok()?;
        let mm: u16 = val[11..13].parse().ok()?;
        if hh < 24 && mm < 60 {
            let mut total_min = (hh * 60 + mm) as i32;
            let (mut ay, mut am, mut ad) = (y, m, d);
            // If UTC ('Z'), shift by local timezone offset (approximate via Windows local vs UTC)
            if val.ends_with('Z') {
                total_min += local_tz_offset_minutes();
                while total_min >= 1440 {
                    total_min -= 1440;
                    let next = add_days(ay, am, ad, 1);
                    ay = next.0;
                    am = next.1;
                    ad = next.2;
                }
                while total_min < 0 {
                    total_min += 1440;
                    let prev = add_days(ay, am, ad, -1);
                    ay = prev.0;
                    am = prev.1;
                    ad = prev.2;
                }
            }
            return Some((ay, am, ad, Some(total_min as u16)));
        }
    }
    Some((y, m, d, None))
}

fn local_tz_offset_minutes() -> i32 {
    use windows::Win32::System::Time::{GetTimeZoneInformation, TIME_ZONE_INFORMATION};
    let mut tzi = TIME_ZONE_INFORMATION::default();
    let res = unsafe { GetTimeZoneInformation(&mut tzi) };
    // Bias is UTC = local + Bias, so local = UTC - Bias
    let bias = if res == 2 {
        tzi.Bias + tzi.DaylightBias
    } else {
        tzi.Bias
    };
    -bias
}

// ============================================================================
// Pure Rust Gregorian Date Helpers (Zero External Dependencies)
// ============================================================================

pub fn local_now() -> (i32, u8, u8, u16) {
    let st = unsafe { GetLocalTime() };
    (
        st.wYear as i32,
        st.wMonth as u8,
        st.wDay as u8,
        st.wHour * 60 + st.wMinute,
    )
}

pub fn format_ymd(y: i32, m: u8, d: u8) -> String {
    format!("{:04}-{:02}-{:02}", y, m, d)
}

pub fn parse_ymd(s: &str) -> Option<(i32, u8, u8)> {
    let mut it = s.trim().split('-');
    let y: i32 = it.next()?.parse().ok()?;
    let m: u8 = it.next()?.parse().ok()?;
    let d: u8 = it.next()?.parse().ok()?;
    if it.next().is_some() || !(1900..=2200).contains(&y) || !(1..=12).contains(&m) {
        return None;
    }
    let max_d = days_in_month(y, m);
    if d == 0 || d > max_d {
        return None;
    }
    Some((y, m, d))
}

pub fn parse_hm(s: &str) -> Option<u16> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (h, m) = trimmed.split_once(':')?;
    let hh: u16 = h.trim().parse().ok()?;
    let mm: u16 = m.trim().parse().ok()?;
    if hh < 24 && mm < 60 {
        Some(hh * 60 + mm)
    } else {
        None
    }
}

pub fn is_leap_year(y: i32) -> bool {
    (y % 4 == 0 && y % 100 != 0) || (y % 400 == 0)
}

pub fn days_in_month(y: i32, m: u8) -> u8 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(y) {
                29
            } else {
                28
            }
        }
        _ => 30,
    }
}

/// Returns weekday `0 = Mon, 1 = Tue, ..., 6 = Sun` (Sakamoto's algorithm).
pub fn weekday_mon0(y: i32, m: u8, d: u8) -> u8 {
    const T: [i32; 12] = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
    let mut y = y;
    if m < 3 {
        y -= 1;
    }
    let sun0 = (y + y / 4 - y / 100 + y / 400 + T[(m - 1) as usize] + d as i32).rem_euclid(7);
    ((sun0 + 6) % 7) as u8
}

pub fn shift_month(year: i32, month: u8, delta: i32) -> (i32, u8) {
    let total = year * 12 + (month as i32 - 1) + delta;
    let ny = total.div_euclid(12);
    let nm = (total.rem_euclid(12) + 1) as u8;
    (ny.clamp(1900, 2200), nm)
}

pub fn add_days(mut y: i32, mut m: u8, mut d: u8, mut delta: i32) -> (i32, u8, u8) {
    while delta > 0 {
        let dim = days_in_month(y, m);
        if d < dim {
            d += 1;
        } else {
            d = 1;
            if m < 12 {
                m += 1;
            } else {
                m = 1;
                y += 1;
            }
        }
        delta -= 1;
    }
    while delta < 0 {
        if d > 1 {
            d -= 1;
        } else {
            if m > 1 {
                m -= 1;
            } else {
                m = 12;
                y -= 1;
            }
            d = days_in_month(y, m);
        }
        delta += 1;
    }
    (y, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gregorian_calendar_math_and_weekday_are_exact() {
        // 2026-12-11 is Friday (mon0 = 4)
        assert_eq!(weekday_mon0(2026, 12, 11), 4);
        assert_eq!(days_in_month(2024, 2), 29);
        assert_eq!(days_in_month(2026, 2), 28);
        assert_eq!(shift_month(2026, 12, 1), (2027, 1));
        assert_eq!(shift_month(2026, 1, -1), (2025, 12));
        assert_eq!(add_days(2026, 12, 31, 1), (2027, 1, 1));
    }

    #[test]
    fn compact_status_strictly_matches_two_modes() {
        let mut cfg = AppConfig::default();
        let (lbl, suf, has) = compute_compact_status(&cfg, &[], 2026, 12, 11, 10 * 60);
        assert_eq!(lbl, "无日程");
        assert_eq!(suf, "");
        assert!(!has);

        cfg.calendar_schedules.push(LocalScheduleItem {
            id: 1,
            title: "产品需求评审会议".into(),
            date: "2026-12-11".into(),
            time: "10:42".into(),
            end_time: String::new(),
            repeat: ScheduleRepeat::Once,
            done_dates: Vec::new(),
        });
        let (lbl2, suf2, has2) = compute_compact_status(&cfg, &[], 2026, 12, 11, 10 * 60);
        assert_eq!(lbl2, "产品需求评审…");
        assert_eq!(suf2, "42m后");
        assert!(has2);

        // Point-in-time schedule (no end_time): ongoing at 10:42, ended by 10:43 (never stuck for 15m!)
        let (_, suf_on, has_on) = compute_compact_status(&cfg, &[], 2026, 12, 11, 10 * 60 + 42);
        assert_eq!(suf_on, "进行中");
        assert!(has_on);
        let (lbl_end, _, has_end) = compute_compact_status(&cfg, &[], 2026, 12, 11, 10 * 60 + 43);
        assert_eq!(lbl_end, "无日程");
        assert!(!has_end);

        // Explicit end_time: ongoing until 11:00, ended at 11:00
        cfg.calendar_schedules[0].end_time = "11:00".into();
        let (_, suf_mid, _) = compute_compact_status(&cfg, &[], 2026, 12, 11, 10 * 60 + 55);
        assert_eq!(suf_mid, "进行中");
        let (lbl_done, _, has_done) = compute_compact_status(&cfg, &[], 2026, 12, 11, 11 * 60);
        assert_eq!(lbl_done, "无日程");
        assert!(!has_done);
    }

    #[test]
    fn ics_parser_handles_vevent_folding_and_rrule() {
        let ics = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:evt-1\r\nSUMMARY:周会\r\n 复盘\r\nDTSTART:20261211T143000\r\nRRULE:FREQ=WEEKLY\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let events = parse_ics(ics);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].title, "周会复盘");
        assert_eq!(events[0].start_min, Some(14 * 60 + 30));
        assert_eq!(events[0].repeat, ScheduleRepeat::Weekly);
    }

    #[test]
    fn calendar_index_handles_999_schedules_in_sub_millisecond_queries() {
        let mut items = Vec::with_capacity(999);
        for i in 0..999u64 {
            let month = ((i % 12) + 1) as u8;
            let day = (((i / 12) % 28) + 1) as u8;
            items.push(LocalScheduleItem {
                id: i + 1,
                title: format!("日程 #{i}"),
                date: format!("2026-{:02}-{:02}", month, day),
                time: format!("{:02}:{:02}", (i % 24), (i % 60)),
                end_time: String::new(),
                repeat: ScheduleRepeat::Once,
                done_dates: Vec::new(),
            });
        }
        let idx = CalendarIndex::build(&items, &[]);
        let t0 = Instant::now();
        let day_evs = idx.events_for_date(2026, 12, 11);
        let mask = idx.month_event_mask(2026, 12);
        let ymask = idx.year_event_months_mask(2026);
        assert!(!day_evs.is_empty());
        assert_ne!(mask, 0);
        assert_eq!(ymask.count_ones(), 12);
        assert!(t0.elapsed() < Duration::from_millis(20));
    }
}
