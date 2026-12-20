use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Arc, Mutex,
};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use windows::Win32::System::SystemInformation::GetLocalTime;

use crate::config::AppConfig;
use crate::logger;
use crate::lyrics::http::http_get_with_limit;

const ICS_REFRESH_SECS: u64 = 45 * 60;
const MAX_ICS_BYTES: usize = 4 * 1024 * 1024;
const MAX_ICS_LINE_BYTES: usize = 16 * 1024;
const MAX_ICS_PARSE_EVENTS: usize = 20_000;
const MAX_ICS_SCANNED_VEVENTS: usize = 100_000;
const MAX_ICS_OVERRIDES: usize = 4096;
const MAX_ICS_OVERRIDE_DATES_PER_UID: usize = 512;
const MAX_ICS_EVENTS: usize = 2000;
const MAX_ICS_RECURRENCE_SCAN_STEPS: u64 = 200_000;
const ICS_PAST_RETENTION_DAYS: i32 = 365;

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
    pub date: String,
    #[serde(default)]
    pub time: String,
    #[serde(default)]
    pub end_time: String,
    #[serde(default)]
    pub repeat: ScheduleRepeat,
    #[serde(default)]
    pub done_dates: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IcsFreq { Daily, Weekly, Monthly, Yearly }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IcsRecurrence {
    pub freq: IcsFreq,
    pub interval: u16,
    pub until: Option<(i32, u8, u8, Option<u16>)>, // inclusive local date/min
    pub count: Option<u32>,
    pub byday: [u16; 7],      // per weekday (0=Mon..6=Sun): bit0=any, 1..5=+1..+5, 6..10=-1..-5
    pub bymonthday_pos: u32,  // bit d => +d (1..=31)
    pub bymonthday_neg: u32,  // bit k => -k (1..=31)
    pub bymonth_mask: u16,    // bit m => month 1..=12; 0 = unspecified
    pub wkst: u8,             // 0=Mon..6=Sun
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
    pub span_days: u16,
    pub repeat: ScheduleRepeat,
    pub recurrence: Option<IcsRecurrence>,
    pub exdates: Vec<(i32, u8, u8)>,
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
    orig_days: i32,
    orig_wd: u8,
    start_min: Option<u16>,
    end_min: Option<u16>,
    span_days: u16,
    repeat: ScheduleRepeat,
    ics_recurrence: Option<IcsRecurrence>,
    exdates: Vec<i32>,
    done_dates: Vec<String>,
    from_ics: bool,
}

impl IndexedEvent {
    fn to_calendar_event(&self, date_key: &str, check_done: bool) -> CalendarEvent {
        let done = check_done
            && !self.done_dates.is_empty()
            && self.done_dates.iter().any(|d| d == date_key);
        CalendarEvent {
            id: self.id.clone(),
            local_id: self.local_id,
            title: self.title.clone(),
            date_key: date_key.to_string(),
            start_min: self.start_min,
            end_min: self.end_min,
            done,
            from_ics: self.from_ics,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct CalendarIndex {
    by_ym: HashMap<(i32, u8), Vec<IndexedEvent>>,
    spans: Vec<IndexedEvent>,
    recurring: Vec<IndexedEvent>,
}

impl CalendarIndex {
    pub fn build(schedules: &[LocalScheduleItem], ics_events: &[IcsEvent]) -> Self {
        let mut by_ym: HashMap<(i32, u8), Vec<IndexedEvent>> = HashMap::new();
        let mut spans = Vec::new();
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
                orig_days: ymd_to_days(iy, im, id),
                orig_wd: weekday_mon0(iy, im, id),
                start_min,
                end_min,
                span_days: 1,
                repeat: item.repeat,
                ics_recurrence: None,
                exdates: Vec::new(),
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
            let span = ev.span_days.clamp(1, 366);
            let recurring_ev = ev.recurrence.is_some() || ev.repeat != ScheduleRepeat::Once;
            let orig_days = ymd_to_days(ev.year, ev.month, ev.day);
            let mut exdates = Vec::with_capacity(ev.exdates.len());
            for &(y, m, d) in &ev.exdates {
                let td = ymd_to_days(y, m, d);
                let i = exdates.partition_point(|&x| x < td);
                if exdates.get(i) != Some(&td) { exdates.insert(i, td); }
            }
            if !recurring_ev && span == 1 && exdates.binary_search(&orig_days).is_ok() { continue; }
            let ie = IndexedEvent {
                id: format!("ics:{}", ev.uid),
                local_id: None,
                title: ev.title.clone(),
                orig_y: ev.year,
                orig_m: ev.month,
                orig_d: ev.day,
                orig_days,
                orig_wd: weekday_mon0(ev.year, ev.month, ev.day),
                start_min: ev.start_min,
                end_min: ev.end_min,
                span_days: span,
                repeat: ev.repeat,
                ics_recurrence: ev.recurrence,
                exdates,
                done_dates: Vec::new(),
                from_ics: true,
            };
            if recurring_ev { recurring.push(ie); }
            else if span > 1 { spans.push(ie); }
            else { by_ym.entry((ev.year, ev.month)).or_default().push(ie); }
        }

        Self { by_ym, spans, recurring }
    }

    pub fn events_for_date(&self, year: i32, month: u8, day: u8) -> Vec<CalendarEvent> {
        let date_key = format_ymd(year, month, day);
        let target_wd = weekday_mon0(year, month, day);
        let target_days = ymd_to_days(year, month, day);
        let mut out = Vec::new();

        if let Some(bucket) = self.by_ym.get(&(year, month)) {
            for ev in bucket {
                if ev.orig_d == day {
                    out.push(ev.to_calendar_event(&date_key, true));
                }
            }
        }

        for ev in &self.spans {
            if target_days >= ev.orig_days
                && target_days < ev.orig_days + ev.span_days as i32
                && ev.exdates.binary_search(&target_days).is_err()
            {
                out.push(ev.to_calendar_event(&date_key, false));
            }
        }

        for ev in &self.recurring {
            if matches_indexed_occurrence(ev, year, month, day, target_wd) {
                out.push(ev.to_calendar_event(&date_key, true));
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
        if !self.spans.is_empty() {
            let m_start = ymd_to_days(year, month, 1);
            let m_end = m_start + days_in_month(year, month) as i32 - 1;
            for ev in &self.spans {
                let (lo, hi) = (ev.orig_days.max(m_start), (ev.orig_days + ev.span_days as i32 - 1).min(m_end));
                if lo > hi { continue; }
                if ev.exdates.is_empty() { mask |= (((1u64 << (hi - lo + 1) as u32) - 1) << (lo - m_start + 1) as u32) as u32; }
                else { for td in lo..=hi { if ev.exdates.binary_search(&td).is_err() { mask |= 1u32 << (td - m_start + 1); } } }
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
            } else if (!self.spans.is_empty() || !self.recurring.is_empty()) && self.month_event_mask(year, m) != 0 {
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
    if let Some(rec) = ev.ics_recurrence {
        return (0..ev.span_days.clamp(1, 31)).any(|back| {
            let (sy, sm, sd, swd) = if back == 0 { (y, m, d, target_wd) } else { let (py, pm, pd) = add_days(y, m, d, -(back as i32)); (py, pm, pd, weekday_mon0(py, pm, pd)) };
            matches_ics_recurrence_start(ev, &rec, sy, sm, sd, swd)
        });
    }
    match ev.repeat {
        ScheduleRepeat::Once => (y, m, d) == (ev.orig_y, ev.orig_m, ev.orig_d),
        ScheduleRepeat::Daily => true,
        ScheduleRepeat::Weekly => ev.orig_wd == target_wd,
        ScheduleRepeat::Monthly => d == ev.orig_d.min(days_in_month(y, m)),
    }
}

fn byday_weekday_mask(byday: &[u16; 7]) -> u8 {
    (0..7u8).fold(0u8, |m, wd| m | (u8::from(byday[wd as usize] != 0) << wd))
}

fn ics_month_days_mask(y: i32, m: u8, orig_d: u8, r: &IcsRecurrence) -> u32 {
    let dim = days_in_month(y, m);
    let valid = (((1u64 << dim) - 1) << 1) as u32;
    let md = (r.bymonthday_pos != 0 || r.bymonthday_neg != 0).then(|| {
        let neg = (r.bymonthday_neg & valid).reverse_bits();
        (r.bymonthday_pos & valid) | if dim == 31 { neg << 1 } else { neg >> (30 - dim) }
    });
    let bd = (r.byday != [0; 7]).then(|| {
        let (mut mask, first_wd) = (0u32, weekday_mon0(y, m, 1));
        for d in 1..=dim {
            let (wd, pos, neg) = ((first_wd + d - 1) % 7, (d - 1) / 7 + 1, (dim - d) / 7 + 6);
            if (r.byday[wd as usize] & (1u16 | (1u16 << pos) | (1u16 << neg))) != 0 { mask |= 1u32 << d; }
        }
        mask
    });
    match (md, bd) { (Some(a), Some(b)) => a & b, (a, b) => a.or(b).unwrap_or(if orig_d <= dim { 1u32 << orig_d } else { 0 }) }
}

fn matches_ics_recurrence_start(ev: &IndexedEvent, r: &IcsRecurrence, y: i32, m: u8, d: u8, target_wd: u8) -> bool {
    let target_days = ymd_to_days(y, m, d);
    if target_days < ev.orig_days || ev.exdates.binary_search(&target_days).is_ok() { return false; }
    if let Some((uy, um, ud, umin)) = r.until {
        if (y, m, d) > (uy, um, ud) || ((y, m, d) == (uy, um, ud) && ev.start_min.zip(umin).is_some_and(|(st, umv)| st > umv)) { return false; }
    }
    if r.freq != IcsFreq::Yearly && r.bymonth_mask != 0 && (r.bymonth_mask & (1u16 << m)) == 0 { return false; }
    let interval = r.interval.max(1) as i64;
    let count_wds = |base: i32, from: i32, to: i32, mask: u8| -> u32 { (from..=to).filter(|&o| (mask & (1u8 << (base + o).rem_euclid(7))) != 0).count() as u32 };
    let count_month = |cy: i32, cm: u8, min_d: u8, max_d: u8| -> u32 {
        let mut cmask = ics_month_days_mask(cy, cm, ev.orig_d, r);
        if min_d > 1 { cmask &= !((1u32 << min_d) - 1); }
        if max_d < 31 { cmask &= (((1u64 << max_d) - 1) << 1) as u32; }
        cmask.count_ones()
    };
    let plain = r.byday == [0; 7] && r.bymonthday_pos == 0 && r.bymonthday_neg == 0 && r.bymonth_mask == 0;
    match r.freq {
        IcsFreq::Daily => {
            let (delta, wd_mask) = (target_days as i64 - ev.orig_days as i64, byday_weekday_mask(&r.byday));
            if delta < 0 || delta % interval != 0 || (wd_mask != 0 && (wd_mask & (1u8 << target_wd)) == 0) { return false; }
            let Some(count) = r.count else { return true; };
            let occ = if wd_mask == 0 && r.bymonth_mask == 0 { (delta / interval).saturating_add(1).min(u32::MAX as i64) as u32 }
            else if interval == 1 && r.bymonth_mask == 0 { (((delta + 1) / 7) as u64).saturating_mul(wd_mask.count_ones() as u64).min(u32::MAX as u64) as u32 + count_wds(ev.orig_wd as i32, 0, ((delta + 1) % 7) as i32 - 1, wd_mask) }
            else {
                let mut occ = 0u32;
                let max_k = (delta / interval) as u64;
                if max_k >= MAX_ICS_RECURRENCE_SCAN_STEPS { return false; }
                for k in 0..=max_k {
                    let step_days = (ev.orig_days as i64).saturating_add((k as i64).saturating_mul(interval));
                    let wd_ok = wd_mask == 0 || (wd_mask & (1u8 << (ev.orig_wd as i64 + (k as i64).saturating_mul(interval)).rem_euclid(7))) != 0;
                    let bm_ok = r.bymonth_mask == 0 || (step_days >= i32::MIN as i64 && step_days <= i32::MAX as i64 && (r.bymonth_mask & (1u16 << days_to_ymd(step_days as i32).1)) != 0);
                    if wd_ok && bm_ok {
                        occ = occ.saturating_add(1);
                        if occ > count { return false; }
                    }
                }
                occ
            };
            occ <= count
        }
        IcsFreq::Weekly => {
            let mask = match byday_weekday_mask(&r.byday) { 0 => 1u8 << ev.orig_wd, m => m };
            let wkst = r.wkst.min(6) as i32;
            let (orig_off, tgt_off) = ((ev.orig_wd as i32 - wkst).rem_euclid(7), (target_wd as i32 - wkst).rem_euclid(7));
            let weeks_diff = ((target_days as i64 - tgt_off as i64) - (ev.orig_days as i64 - orig_off as i64)) / 7;
            if (mask & (1u8 << target_wd)) == 0 || weeks_diff < 0 || weeks_diff % interval != 0 { return false; }
            let Some(count) = r.count else { return true; };
            let wk_steps = (weeks_diff / interval) as u64;
            let occ = if r.bymonth_mask == 0 {
                if wk_steps == 0 { count_wds(wkst, orig_off, tgt_off, mask) } else {
                    count_wds(wkst, orig_off, 6, mask)
                        .saturating_add((wk_steps - 1).saturating_mul(mask.count_ones() as u64).min(u32::MAX as u64) as u32)
                        .saturating_add(count_wds(wkst, 0, tgt_off, mask))
                }
            } else {
                if wk_steps >= MAX_ICS_RECURRENCE_SCAN_STEPS { return false; }
                let mut occ = 0u32;
                let base_wk_days = ev.orig_days as i64 - orig_off as i64;
                for ws in 0..=wk_steps {
                    let (lo, hi) = (if ws == 0 { orig_off } else { 0 }, if ws == wk_steps { tgt_off } else { 6 });
                    let wk_start_days = base_wk_days.saturating_add((ws as i64).saturating_mul(interval).saturating_mul(7));
                    for o in lo..=hi {
                        if (mask & (1u8 << (wkst + o).rem_euclid(7))) != 0 {
                            let cur_days = wk_start_days.saturating_add(o as i64);
                            if cur_days < i32::MIN as i64 || cur_days > i32::MAX as i64 { return false; }
                            let (_, cm, _) = days_to_ymd(cur_days as i32);
                            if (r.bymonth_mask & (1u16 << cm)) != 0 {
                                occ = occ.saturating_add(1);
                                if occ > count { return false; }
                            }
                        }
                    }
                }
                occ
            };
            occ <= count
        }
        IcsFreq::Monthly => {
            let interval_i32 = interval.min(i32::MAX as i64) as i32;
            let months_diff = (y - ev.orig_y) * 12 + (m as i32 - ev.orig_m as i32);
            if months_diff < 0 || months_diff % interval_i32 != 0 || (ics_month_days_mask(y, m, ev.orig_d, r) & (1u32 << d)) == 0 { return false; }
            let Some(count) = r.count else { return true; };
            if plain && ev.orig_d <= 28 { return (months_diff / interval_i32) as u32 + 1 <= count; }
            let mut occ = 0u32;
            for step in (0..=months_diff).step_by(interval_i32 as usize) {
                let (cy, cm) = shift_month(ev.orig_y, ev.orig_m, step);
                if r.bymonth_mask != 0 && (r.bymonth_mask & (1u16 << cm)) == 0 { continue; }
                occ = occ.saturating_add(count_month(cy, cm, if step == 0 { ev.orig_d } else { 1 }, if step == months_diff { d } else { 31 }));
                if occ > count { return false; }
            }
            occ <= count
        }
        IcsFreq::Yearly => {
            let interval_i32 = interval.min(i32::MAX as i64) as i32;
            let (years_diff, months_mask) = (y - ev.orig_y, if r.bymonth_mask != 0 { r.bymonth_mask } else { 1u16 << ev.orig_m });
            if years_diff < 0 || years_diff % interval_i32 != 0 || (months_mask & (1u16 << m)) == 0 || (ics_month_days_mask(y, m, ev.orig_d, r) & (1u32 << d)) == 0 { return false; }
            let Some(count) = r.count else { return true; };
            if plain && !(ev.orig_m == 2 && ev.orig_d == 29) { return (years_diff / interval_i32) as u32 + 1 <= count; }
            let mut occ = 0u32;
            for cy in (ev.orig_y..=y).step_by(interval_i32 as usize) {
                for cm in 1..=12u8 {
                    if (months_mask & (1u16 << cm)) == 0 || (cy == ev.orig_y && cm < ev.orig_m) { continue; }
                    if cy == y && cm > m { break; }
                    occ = occ.saturating_add(count_month(cy, cm, if cy == ev.orig_y && cm == ev.orig_m { ev.orig_d } else { 1 }, if cy == y && cm == m { d } else { 31 }));
                    if occ > count { return false; }
                }
            }
            occ <= count
        }
    }
}

#[derive(Debug, Clone)]
pub struct CalendarSnapshot {
    pub today: (i32, u8, u8),
    pub compact_label: String,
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
    pub fn events_for_date(&self, _cfg: &AppConfig, year: i32, month: u8, day: u8) -> Vec<CalendarEvent> {
        self.index.events_for_date(year, month, day)
    }

    pub fn month_event_mask(&self, _cfg: &AppConfig, year: i32, month: u8) -> u32 {
        self.index.month_event_mask(year, month)
    }

    pub fn year_event_months_mask(&self, _cfg: &AppConfig, year: i32) -> u16 {
        self.index.year_event_months_mask(year)
    }

    pub fn next_upcoming_summary(&self, _cfg: &AppConfig, from_y: i32, from_m: u8, from_d: u8) -> Option<String> {
        for offset in 1..=14i32 {
            let (y, m, d) = add_days(from_y, from_m, from_d, offset);
            let evs = self.index.events_for_date(y, m, d);
            if let Some(ev) = evs.into_iter().find(|e| !e.done) {
                let day_lbl = if offset == 1 {
                    crate::i18n::pick("明天", "Tmrw").to_string()
                } else if offset == 2 {
                    crate::i18n::pick("后天", "In 2d").to_string()
                } else if crate::i18n::is_english() {
                    format!("{m:02}/{d:02}")
                } else {
                    format!("{}月{}日", m, d)
                };
                return Some(if crate::i18n::is_english() {
                    format!("Next: {} {} · {}", day_lbl, ev.time_label(), ev.title)
                } else {
                    format!("下一项：{} {} · {}", day_lbl, ev.time_label(), ev.title)
                });
            }
        }
        None
    }
}

pub struct CalendarService {
    ics_events: Arc<Mutex<Arc<Vec<IcsEvent>>>>,
    ics_gen: Arc<AtomicU64>,
    fetch_epoch: Arc<AtomicU64>,
    in_flight: Arc<AtomicBool>,
    last_url: String,
    last_ics_fetch: Option<Instant>,
    last_revision: u64,
    last_compact: String,
    last_minute_key: (i32, u8, u8, u16),
    last_ics_gen: u64,
    last_local_hash: u64,
    last_lang_en: bool,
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
            ics_gen: Arc::new(AtomicU64::new(0)),
            fetch_epoch: Arc::new(AtomicU64::new(0)),
            in_flight: Arc::new(AtomicBool::new(false)),
            last_url: String::new(),
            last_ics_fetch: None,
            last_revision: 0,
            last_compact: String::new(),
            last_minute_key: (0, 0, 0, 0),
            last_ics_gen: 0,
            last_local_hash: 0,
            last_lang_en: crate::i18n::is_english(),
            cached_index: Arc::new(CalendarIndex::default()),
            reminded_day: (0, 0, 0),
            reminded_keys: std::collections::HashSet::new(),
            pending_reminders: Vec::new(),
        }
    }

    pub fn take_due_reminders(&mut self) -> Vec<(String, String)> {
        std::mem::take(&mut self.pending_reminders)
    }

    pub fn poll(&mut self, cfg: &AppConfig) -> Option<CalendarSnapshot> {
        self.maybe_fetch_ics(cfg);

        let (y, m, d, now_min) = local_now();
        let minute_key = (y, m, d, now_min);
        let ics_gen = self.ics_gen.load(Ordering::Acquire);
        let local_hash = hash_local_schedules(&cfg.calendar_schedules);
        let lang_en = crate::i18n::is_english();
        let data_changed = self.last_revision == 0
            || ics_gen != self.last_ics_gen
            || local_hash != self.last_local_hash;
        if !data_changed && minute_key == self.last_minute_key && lang_en == self.last_lang_en {
            return None;
        }
        if data_changed {
            let ics_arc = self
                .ics_events
                .lock()
                .map(|g| Arc::clone(&g))
                .unwrap_or_else(|_| Arc::new(Vec::new()));
            self.cached_index = Arc::new(CalendarIndex::build(&cfg.calendar_schedules, &ics_arc));
            self.last_ics_gen = ics_gen;
            self.last_local_hash = local_hash;
        }

        if (y, m, d) != self.reminded_day {
            self.reminded_day = (y, m, d);
            self.reminded_keys.clear();
        }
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
            || compact_key != self.last_compact
            || lang_en != self.last_lang_en;
        self.last_lang_en = lang_en;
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
                // 先递增 fetch_epoch 再清空，保证进行中的旧线程回写时会被丢弃
                self.fetch_epoch.fetch_add(1, Ordering::AcqRel);
                if let Ok(mut g) = self.ics_events.lock() {
                    *g = Arc::new(Vec::new());
                }
                self.ics_gen.fetch_add(1, Ordering::Release);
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
        let my_epoch = self.fetch_epoch.fetch_add(1, Ordering::AcqRel) + 1;
        let url_owned = url.to_string();
        let events_slot = Arc::clone(&self.ics_events);
        let gen_slot = Arc::clone(&self.ics_gen);
        let epoch_slot = Arc::clone(&self.fetch_epoch);
        let in_flight = Arc::clone(&self.in_flight);

        let _ = std::thread::Builder::new()
            .name("wac-ics-sync".into())
            .stack_size(256 * 1024)
            .spawn(move || {
                let raw = if let Some((host, port, secure, path)) = parse_ics_http_url(&url_owned) {
                    let cancel = AtomicBool::new(false);
                    let deadline = Instant::now() + Duration::from_secs(15);
                    let req_path: Cow<'_, str> = if path.starts_with('/') {
                        Cow::Borrowed(path)
                    } else {
                        Cow::Owned(format!("/{path}"))
                    };
                    // 严格要求 200 且正文为有效 VCALENDAR，防止 204/206 或错误页清空日历
                    http_get_with_limit(host, port, secure, &req_path, "", &cancel, deadline, MAX_ICS_BYTES)
                        .filter(|(status, body)| *status == 200 && !body.is_empty() && body.len() <= MAX_ICS_BYTES)
                        .and_then(|(_, body)| String::from_utf8(body).ok())
                        .filter(|text| is_valid_ics_vcalendar(text))
                } else {
                    read_local_ics_bounded(&url_owned, MAX_ICS_BYTES)
                        .filter(|text| is_valid_ics_vcalendar(text))
                };
                match raw {
                    Some(text) => {
                        let (raw_bytes, (ty, tm, td, _)) = (text.len(), local_now());
                        let cutoff = ymd_to_days(ty, tm, td) - ICS_PAST_RETENTION_DAYS;
                        let all = parse_ics_with_cutoff(&text, Some(cutoff));
                        drop(text);
                        let raw_count = all.len();
                        let parsed = prune_ics_events(all, (ty, tm, td));
                        let n = parsed.len();
                        if commit_ics_if_current(&events_slot, &gen_slot, &epoch_slot, my_epoch, parsed) {
                            logger::info("CALENDAR", &format!("ICS synced: {raw_bytes}B, parsed {raw_count}, kept {n}"));
                        } else {
                            logger::info("CALENDAR", "ICS sync discarded (URL cleared or superseded)");
                        }
                    }
                    None => {
                        logger::warn("CALENDAR", "ICS sync failed (network error, invalid VCALENDAR, timeout, or >4MB)");
                    }
                }
                unsafe { let _ = windows::Win32::System::ProcessStatus::EmptyWorkingSet(windows::Win32::System::Threading::GetCurrentProcess()); }
                in_flight.store(false, Ordering::Release);
            });
    }
}

fn is_valid_ics_vcalendar(text: &str) -> bool {
    let trimmed = text.strip_prefix('\u{feff}').unwrap_or(text).trim();
    const MARKER: &[u8] = b"BEGIN:VCALENDAR";
    !trimmed.is_empty()
        && trimmed
            .as_bytes()
            .windows(MARKER.len())
            .any(|w| w.eq_ignore_ascii_case(MARKER))
}

fn read_local_ics_bounded(path: &str, max_bytes: usize) -> Option<String> {
    use std::io::Read;
    let file = std::fs::File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > max_bytes as u64 {
        return None;
    }
    let mut buf = Vec::with_capacity((meta.len() as usize).min(128 * 1024));
    file.take((max_bytes + 1) as u64).read_to_end(&mut buf).ok()?;
    if buf.is_empty() || buf.len() > max_bytes {
        return None;
    }
    String::from_utf8(buf).ok()
}

fn commit_ics_if_current(
    events_slot: &Mutex<Arc<Vec<IcsEvent>>>,
    gen_slot: &AtomicU64,
    epoch_slot: &AtomicU64,
    expected_epoch: u64,
    parsed: Vec<IcsEvent>,
) -> bool {
    let Ok(mut g) = events_slot.lock() else {
        return false;
    };
    if epoch_slot.load(Ordering::Acquire) != expected_epoch {
        return false;
    }
    *g = Arc::new(parsed);
    gen_slot.fetch_add(1, Ordering::Release);
    true
}

fn parse_ics_http_url(url: &str) -> Option<(&str, u16, bool, &str)> {
    let strip_ci = |p: &str| url.get(..p.len()).filter(|s| s.eq_ignore_ascii_case(p)).map(|_| &url[p.len()..]);
    let (secure, rest) = strip_ci("https://").or_else(|| strip_ci("webcal://")).or_else(|| strip_ci("webcals://"))
        .map(|r| (true, r)).or_else(|| strip_ci("http://").map(|r| (false, r)))?;
    let rest = rest.split('#').next().unwrap_or(rest);
    let ((auth, path), def_port) = (rest.find(['/', '?']).map_or((rest, "/"), |i| (&rest[..i], &rest[i..])), if secure { 443 } else { 80 });
    let (host, port) = if let Some(v6) = auth.strip_prefix('[') {
        let end = v6.find(']')?;
        (&v6[..end], if v6[end + 1..].is_empty() { def_port } else { v6[end + 1..].strip_prefix(':')?.parse::<u16>().ok()? })
    } else if let Some((h, ps)) = auth.rsplit_once(':') { (h, ps.parse::<u16>().ok()?) } else { (auth, def_port) };
    (!host.is_empty() && port != 0).then_some((host, port, secure, path))
}

fn hash_local_schedules(schedules: &[LocalScheduleItem]) -> u64 {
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
    h
}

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
        return (short, if crate::i18n::is_english() { format!("in {}", format_countdown(diff)) } else { format!("{}后", format_countdown(diff)) }, true);
    }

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
        return (short, if crate::i18n::is_english() { format!("in {}", format_countdown(diff)) } else { format!("{}后", format_countdown(diff)) }, true);
    }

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

fn insert_unique_ymd(v: &mut Vec<(i32, u8, u8)>, d: (i32, u8, u8)) { let i = v.partition_point(|x| x < &d); if v.get(i) != Some(&d) { v.insert(i, d); } }

fn is_ics_kept_field_line(line: &str) -> bool {
    let key_part = line.split_once(':').map_or(line, |(k, _)| k);
    let key = key_part.split(';').next().unwrap_or(key_part).trim();
    key.eq_ignore_ascii_case("BEGIN")
        || key.eq_ignore_ascii_case("END")
        || key.eq_ignore_ascii_case("UID")
        || key.eq_ignore_ascii_case("SUMMARY")
        || key.eq_ignore_ascii_case("DTSTART")
        || key.eq_ignore_ascii_case("DTEND")
        || key.eq_ignore_ascii_case("RECURRENCE-ID")
        || key.eq_ignore_ascii_case("STATUS")
        || key.eq_ignore_ascii_case("EXDATE")
        || key.eq_ignore_ascii_case("RRULE")
}

fn push_capped_utf8(dst: &mut String, src: &str, max_bytes: usize) {
    let remain = max_bytes.saturating_sub(dst.len());
    if remain == 0 {
        return;
    }
    if src.len() <= remain {
        dst.push_str(src);
        return;
    }
    let mut end = remain;
    while end > 0 && !src.is_char_boundary(end) {
        end -= 1;
    }
    dst.push_str(&src[..end]);
}

#[allow(dead_code)]
pub fn parse_ics(raw: &str) -> Vec<IcsEvent> {
    parse_ics_with_cutoff(raw, None)
}

fn parse_ics_with_cutoff(raw: &str, cutoff_days: Option<i32>) -> Vec<IcsEvent> {
    let raw = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let mut out: Vec<IcsEvent> = Vec::new();
    let mut overrides: HashMap<String, Vec<(i32, u8, u8)>> = HashMap::new();
    let (mut in_event, mut depth, mut cancelled, mut stopped) = (false, 0u32, false, false);
    let mut scanned_vevents = 0usize;
    let (mut uid, mut summary, mut cur) = (String::new(), String::new(), String::with_capacity(256));
    let (mut dtstart, mut dtend, mut rec_id, mut recurrence) = (None, None::<(i32, u8, u8, Option<u16>)>, None, None::<IcsRecurrence>);
    let mut exdates: Vec<(i32, u8, u8)> = Vec::new();
    let mut flush = |line: &str| -> bool {
        if line.eq_ignore_ascii_case("BEGIN:VEVENT") {
            (in_event, depth, cancelled) = (true, 0, false);
            uid.clear(); summary.clear(); exdates.clear();
            (dtstart, dtend, rec_id, recurrence) = (None, None, None, None);
        } else if line.eq_ignore_ascii_case("END:VEVENT") {
            if in_event {
                scanned_vevents = scanned_vevents.saturating_add(1);
                if let Some(rd) = rec_id.filter(|_| !uid.is_empty()) {
                    if let Some(rds) = overrides.get_mut(&uid) {
                        if rds.len() < MAX_ICS_OVERRIDE_DATES_PER_UID {
                            rds.push(rd);
                        }
                    } else if overrides.len() < MAX_ICS_OVERRIDES {
                        overrides.insert(uid.clone(), vec![rd]);
                    }
                }
                if let Some((y, m, d, start_min)) = dtstart.filter(|_| !cancelled && !summary.trim().is_empty()) {
                    let (end_min, span_days) = match (start_min, dtend) {
                        (Some(st), Some((ey, em, ed, emn))) if (ey, em, ed) == (y, m, d) => (emn.filter(|&e| e > st), 1),
                        (Some(_), Some((ey, em, ed, _))) if (ey, em, ed) > (y, m, d) => (Some(23 * 60 + 59), 1),
                        (None, Some((ey, em, ed, _))) => (None, (ymd_to_days(ey, em, ed) - ymd_to_days(y, m, d)).clamp(1, 366) as u16),
                        _ => (None, 1),
                    };
                    let start_days = ymd_to_days(y, m, d);
                    let max_end = estimate_max_end_days(start_days, span_days, recurrence);
                    let skip_expired = cutoff_days.is_some_and(|cutoff| {
                        max_end.is_some_and(|e| e < cutoff)
                    });
                    if !skip_expired {
                        let id = match (&uid[..], rec_id) {
                            ("", _) => format!("{:04}{:02}{:02}-{}", y, m, d, out.len()),
                            (u, Some((ry, rm, rd))) => format!("{}@{:04}{:02}{:02}", u, ry, rm, rd),
                            (u, None) => u.to_string(),
                        };
                        let repeat = match recurrence.map(|r| r.freq) {
                            Some(IcsFreq::Daily) => ScheduleRepeat::Daily, Some(IcsFreq::Weekly) => ScheduleRepeat::Weekly,
                            Some(IcsFreq::Monthly) => ScheduleRepeat::Monthly, _ => ScheduleRepeat::Once,
                        };
                        out.push(IcsEvent { uid: id, title: unescape_ics_text(&summary), year: y, month: m, day: d, start_min, end_min, span_days, repeat, recurrence, exdates: std::mem::take(&mut exdates) });
                        if out.len() >= MAX_ICS_PARSE_EVENTS { (in_event, depth) = (false, 0); return true; }
                    }
                }
                if scanned_vevents >= MAX_ICS_SCANNED_VEVENTS {
                    (in_event, depth) = (false, 0);
                    return true;
                }
            }
            (in_event, depth) = (false, 0);
        } else if in_event {
            if line.get(..6).is_some_and(|s| s.eq_ignore_ascii_case("BEGIN:")) { depth += 1; }
            else if line.get(..4).is_some_and(|s| s.eq_ignore_ascii_case("END:")) { depth = depth.saturating_sub(1); }
            else if depth == 0 {
                if let Some((key_part, val)) = line.split_once(':') {
                    let (key, val) = (key_part.split(';').next().unwrap_or(key_part), val.trim());
                    if key.eq_ignore_ascii_case("UID") { uid.clear(); uid.push_str(val); }
                    else if key.eq_ignore_ascii_case("SUMMARY") { summary.clear(); summary.push_str(val); }
                    else if key.eq_ignore_ascii_case("DTSTART") { dtstart = parse_ics_dtstart(val); }
                    else if key.eq_ignore_ascii_case("DTEND") { dtend = parse_ics_dtstart(val); }
                    else if key.eq_ignore_ascii_case("RECURRENCE-ID") { rec_id = parse_ics_dtstart(val).map(|(ry, rm, rd, _)| (ry, rm, rd)); }
                    else if key.eq_ignore_ascii_case("STATUS") && val.eq_ignore_ascii_case("CANCELLED") { cancelled = true; }
                    else if key.eq_ignore_ascii_case("EXDATE") { for t in val.split(',') { if let Some((ey, em, ed, _)) = parse_ics_dtstart(t.trim()) { insert_unique_ymd(&mut exdates, (ey, em, ed)); } } }
                    else if key.eq_ignore_ascii_case("RRULE") { recurrence = parse_ics_rrule(val); }
                }
            }
        }
        false
    };
    let mut skipping_folded = false;
    for raw_line in raw.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.starts_with(' ') || line.starts_with('\t') {
            if !skipping_folded && !cur.is_empty() {
                push_capped_utf8(&mut cur, &line[1..], MAX_ICS_LINE_BYTES);
            }
        } else {
            if !cur.is_empty() {
                stopped = flush(&cur);
                cur.clear();
                if stopped {
                    break;
                }
            }
            if is_ics_kept_field_line(line) {
                skipping_folded = false;
                push_capped_utf8(&mut cur, line, MAX_ICS_LINE_BYTES);
            } else {
                // 非白名单字段（如超长 DESCRIPTION/ATTACH）及其后续折行直接丢弃
                skipping_folded = true;
            }
        }
    }
    if !cur.is_empty() && !stopped { let _ = flush(&cur); }
    if !overrides.is_empty() {
        for ev in out.iter_mut().filter(|e| e.recurrence.is_some()) {
            if let Some(rds) = overrides.get(&ev.uid) {
                for &rd in rds {
                    insert_unique_ymd(&mut ev.exdates, rd);
                }
            }
        }
    }
    out
}

fn parse_ics_rrule(val: &str) -> Option<IcsRecurrence> {
    let (mut freq, mut interval, mut until, mut count) = (None, 1u16, None, None);
    let (mut byday, mut bymonthday_pos, mut bymonthday_neg, mut bymonth_mask, mut wkst) = ([0u16; 7], 0u32, 0u32, 0u16, 0u8);
    for (k, v) in val.split(';').filter_map(|p| p.split_once('=')) {
        let (k, v) = (k.trim(), v.trim());
        if k.eq_ignore_ascii_case("FREQ") {
            freq = if v.eq_ignore_ascii_case("DAILY") { Some(IcsFreq::Daily) } else if v.eq_ignore_ascii_case("WEEKLY") { Some(IcsFreq::Weekly) }
                else if v.eq_ignore_ascii_case("MONTHLY") { Some(IcsFreq::Monthly) } else if v.eq_ignore_ascii_case("YEARLY") { Some(IcsFreq::Yearly) } else { return None };
        } else if k.eq_ignore_ascii_case("INTERVAL") { if let Ok(n) = v.parse::<u16>().map(|n| n.max(1)) { interval = n; } }
        else if k.eq_ignore_ascii_case("UNTIL") { until = parse_ics_dtstart(v); }
        else if k.eq_ignore_ascii_case("COUNT") { count = v.parse::<u32>().ok().filter(|&n| n >= 1); }
        else if k.eq_ignore_ascii_case("BYDAY") {
            for t in v.split(',').map(str::trim) {
                let Some(split) = t.len().checked_sub(2).filter(|&i| t.is_char_boundary(i)) else { continue; };
                let (ord_s, day_s) = t.split_at(split);
                let Some(wd) = parse_ics_weekday(day_s) else { continue; };
                let slot = if ord_s.is_empty() { 0u8 } else if let Some(o) = ord_s.parse::<i8>().ok().filter(|&o| (-5..=5).contains(&o) && o != 0) { if o > 0 { o as u8 } else { (5 - o) as u8 } } else { continue; };
                byday[wd as usize] |= 1u16 << slot;
            }
        } else if k.eq_ignore_ascii_case("BYMONTHDAY") { for d in v.split(',').filter_map(|t| t.trim().parse::<i8>().ok()) { if (1..=31).contains(&d) { bymonthday_pos |= 1u32 << d; } else if (-31..=-1).contains(&d) { bymonthday_neg |= 1u32 << (-d); } } }
        else if k.eq_ignore_ascii_case("BYMONTH") { for m in v.split(',').filter_map(|t| t.trim().parse::<u8>().ok()).filter(|m| (1..=12).contains(m)) { bymonth_mask |= 1u16 << m; } }
        else if k.eq_ignore_ascii_case("WKST") { if let Some(wd) = parse_ics_weekday(v) { wkst = wd; } }
    }
    Some(IcsRecurrence { freq: freq?, interval, until, count, byday, bymonthday_pos, bymonthday_neg, bymonth_mask, wkst })
}

fn parse_ics_weekday(s: &str) -> Option<u8> { ["MO", "TU", "WE", "TH", "FR", "SA", "SU"].iter().position(|d| d.eq_ignore_ascii_case(s)).map(|i| i as u8) }

pub fn prune_ics_events(events: Vec<IcsEvent>, today: (i32, u8, u8)) -> Vec<IcsEvent> {
    let (today_days, cutoff) = (ymd_to_days(today.0, today.1, today.2), ymd_to_days(today.0, today.1, today.2) - ICS_PAST_RETENTION_DAYS);
    let mut active: Vec<(u64, IcsEvent)> = events.into_iter().filter_map(|ev| {
        let start = ymd_to_days(ev.year, ev.month, ev.day);
        let max_end = estimate_ics_max_end_days(&ev, start);
        if max_end.is_some_and(|e| e < cutoff) { return None; }
        let open_rec = ev.recurrence.is_some() && max_end.is_none_or(|d| d >= today_days);
        let dist = if open_rec { 0 } else if today_days < start { start - today_days } else { (today_days - max_end.unwrap_or(start)).max(0) };
        Some(((u64::from(!open_rec) << 32) | (dist as u32 as u64), ev))
    }).collect();
    if active.len() > MAX_ICS_EVENTS {
        active.select_nth_unstable_by_key(MAX_ICS_EVENTS, |&(k, _)| k);
        active.truncate(MAX_ICS_EVENTS);
    }
    active.into_iter().map(|(_, ev)| ev).collect()
}

fn estimate_ics_max_end_days(ev: &IcsEvent, start_days: i32) -> Option<i32> {
    estimate_max_end_days(start_days, ev.span_days, ev.recurrence)
}

fn estimate_max_end_days(
    start_days: i32,
    span_days: u16,
    recurrence: Option<IcsRecurrence>,
) -> Option<i32> {
    let span = span_days.max(1) as i32 - 1;
    let Some(r) = recurrence else { return Some(start_days + span); };
    let until_d = r.until.map(|(uy, um, ud, _)| ymd_to_days(uy, um, ud) + span);
    let count_d = r.count.map(|c| {
        let unit: i64 = match r.freq {
            IcsFreq::Daily if r.byday == [0; 7] && r.bymonth_mask == 0 => 1, IcsFreq::Daily | IcsFreq::Weekly if r.bymonth_mask == 0 => 7,
            IcsFreq::Monthly if r.byday == [0; 7] && r.bymonth_mask == 0 && r.bymonthday_pos < (1 << 29) && r.bymonthday_neg < (1 << 29) => 31,
            IcsFreq::Monthly if r.bymonth_mask == 0 => 125, _ => 366,
        };
        (start_days as i64).saturating_add((c as i64).saturating_mul(r.interval.max(1) as i64 * unit) + span as i64 + 7).min(i32::MAX as i64) as i32
    });
    match (until_d, count_d) { (Some(a), Some(b)) => Some(a.min(b)), (a, b) => a.or(b) }
}

fn unescape_ics_text(s: &str) -> String {
    s.replace("\\n", " ")
        .replace("\\N", " ")
        .replace("\\,", ",")
        .replace("\\;", ";")
        .replace("\\\\", "\\")
}

fn parse_ics_dtstart(val: &str) -> Option<(i32, u8, u8, Option<u16>)> {
    let y: i32 = val.get(0..4)?.parse().ok()?;
    let m: u8 = val.get(4..6)?.parse().ok()?;
    let d: u8 = val.get(6..8)?.parse().ok()?;
    if !(1900..=2200).contains(&y) || !(1..=12).contains(&m) || d == 0 || d > days_in_month(y, m) {
        return None;
    }
    if val.as_bytes().get(8).is_some_and(|b| matches!(b, b'T' | b't')) {
        if val.len() < 13 {
            return None;
        }
        let hh: u16 = val.get(9..11)?.parse().ok()?;
        let mm: u16 = val.get(11..13)?.parse().ok()?;
        if hh >= 24 || mm >= 60 {
            return None;
        }
        let mut total_min = (hh * 60 + mm) as i32;
        let (mut ay, mut am, mut ad) = (y, m, d);
        if val.ends_with(['Z', 'z']) {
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
    Some((y, m, d, None))
}

fn local_tz_offset_minutes() -> i32 {
    use windows::Win32::System::Time::{GetTimeZoneInformation, TIME_ZONE_INFORMATION};
    let mut tzi = TIME_ZONE_INFORMATION::default();
    let res = unsafe { GetTimeZoneInformation(&mut tzi) };
    let bias = if res == 2 {
        tzi.Bias + tzi.DaylightBias
    } else {
        tzi.Bias
    };
    -bias
}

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

pub fn add_days(y: i32, m: u8, d: u8, delta: i32) -> (i32, u8, u8) {
    days_to_ymd(ymd_to_days(y, m, d) + delta)
}

pub fn days_to_ymd(days: i32) -> (i32, u8, u8) {
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    ((y + i64::from(m <= 2)) as i32, m as u8, d as u8)
}

pub fn ymd_to_days(y: i32, m: u8, d: u8) -> i32 {
    let (y, mp) = (y - i32::from(m <= 2), m as i32 + if m > 2 { -3 } else { 9 });
    let (era, doy) = (y.div_euclid(400), (153 * mp + 2) / 5 + d as i32 - 1);
    let yoe = y - era * 400;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gregorian_calendar_math_and_weekday_are_exact() {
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

        let (_, suf_on, has_on) = compute_compact_status(&cfg, &[], 2026, 12, 11, 10 * 60 + 42);
        assert_eq!(suf_on, "进行中");
        assert!(has_on);
        let (lbl_end, _, has_end) = compute_compact_status(&cfg, &[], 2026, 12, 11, 10 * 60 + 43);
        assert_eq!(lbl_end, "无日程");
        assert!(!has_end);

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

    #[test]
    fn ics_rrule_rfc5545_spans_hash_prune_and_urls() {
        let ics = concat!(
            "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:d3\r\nSUMMARY:三日出差\r\nDTSTART:20261210T090000\r\nRRULE:FREQ=DAILY;COUNT=3\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nUID:wm\r\nSUMMARY:双周一三课\r\nDTSTART:20261207T140000\r\nRRULE:FREQ=WEEKLY;INTERVAL=2;BYDAY=MO,WE;COUNT=3\r\nEND:VEVENT\r\n",
            "BEGIN:VEVENT\r\nUID:wu\r\nSUMMARY:短期周报\r\nDTSTART:20261204T160000\r\nRRULE:FREQ=WEEKLY;UNTIL=20261211T235959\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nUID:mo\r\nSUMMARY:月末周五\r\nDTSTART:20261127T110000\r\nRRULE:FREQ=MONTHLY;BYDAY=-1FR;COUNT=2\r\nEND:VEVENT\r\n",
            "BEGIN:VEVENT\r\nUID:m5\r\nSUMMARY:第五周一\r\nDTSTART:20260330T090000\r\nRRULE:FREQ=MONTHLY;BYDAY=5MO;COUNT=3\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nUID:m2\r\nSUMMARY:二周一三\r\nDTSTART:20261210T090000\r\nRRULE:FREQ=MONTHLY;BYDAY=2MO,2WE;COUNT=4\r\nEND:VEVENT\r\n",
            "BEGIN:VEVENT\r\nUID:m1\r\nSUMMARY:首月跳过\r\nDTSTART:20261215T090000\r\nRRULE:FREQ=MONTHLY;BYDAY=1MO;COUNT=2\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nUID:mn\r\nSUMMARY:倒数31\r\nDTSTART:20260101T090000\r\nRRULE:FREQ=MONTHLY;BYMONTHDAY=-31;COUNT=2\r\nEND:VEVENT\r\n",
            "BEGIN:VEVENT\r\nUID:md\r\nSUMMARY:双月日\r\nDTSTART:20261201T090000\r\nRRULE:FREQ=MONTHLY;BYMONTHDAY=1,15\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nUID:mb\r\nSUMMARY:混序星期\r\nDTSTART:20261201T090000\r\nRRULE:FREQ=MONTHLY;BYDAY=1MO,3FR\r\nEND:VEVENT\r\n",
            "BEGIN:VEVENT\r\nUID:yq\r\nSUMMARY:季度报\r\nDTSTART;VALUE=DATE:20260315\r\nRRULE:FREQ=YEARLY;BYMONTH=3,6,9,12\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nUID:st\r\nSUMMARY:站会\r\nDTSTART:20261210T100000\r\nRRULE:FREQ=DAILY;COUNT=5\r\nEXDATE:20261211T100000\r\nBEGIN:VALARM\r\nSUMMARY:Reminder\r\nEND:VALARM\r\nEND:VEVENT\r\n",
            "BEGIN:VEVENT\r\nUID:st\r\nRECURRENCE-ID:20261212T100000\r\nSUMMARY:站会改期\r\nDTSTART:20261212T150000\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nUID:cx\r\nSUMMARY:已取消\r\nSTATUS:CANCELLED\r\nDTSTART:20261212T110000\r\nEND:VEVENT\r\n",
            "BEGIN:VEVENT\r\nUID:tr\r\nSUMMARY:长期项目\r\nDTSTART;VALUE=DATE:20260101\r\nDTEND;VALUE=DATE:20270101\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n",
        );
        let idx = CalendarIndex::build(&[], &parse_ics(ics));
        let has = |y, m, d, t: &str| idx.events_for_date(y, m, d).iter().any(|e| e.title == t);
        assert!(has(2026, 12, 10, "三日出差") && has(2026, 12, 12, "三日出差") && !has(2026, 12, 13, "三日出差") && has(2026, 12, 7, "双周一三课") && has(2026, 12, 9, "双周一三课") && has(2026, 12, 21, "双周一三课") && !has(2026, 12, 23, "双周一三课"));
        assert!(has(2026, 12, 4, "短期周报") && has(2026, 12, 11, "短期周报") && !has(2026, 12, 18, "短期周报") && has(2026, 11, 27, "月末周五") && has(2026, 12, 25, "月末周五") && !has(2027, 1, 29, "月末周五"));
        assert!(has(2026, 3, 30, "第五周一") && has(2026, 6, 29, "第五周一") && has(2026, 8, 31, "第五周一") && !has(2026, 11, 30, "第五周一") && has(2026, 12, 14, "二周一三") && has(2027, 2, 8, "二周一三") && !has(2027, 2, 10, "二周一三"));
        assert!(!has(2026, 12, 7, "首月跳过") && has(2027, 1, 4, "首月跳过") && has(2027, 2, 1, "首月跳过") && !has(2027, 3, 1, "首月跳过") && has(2026, 1, 1, "倒数31") && has(2026, 3, 1, "倒数31") && !has(2026, 5, 1, "倒数31"));
        assert!(has(2026, 12, 1, "双月日") && has(2026, 12, 15, "双月日") && !has(2026, 12, 2, "双月日") && has(2026, 12, 7, "混序星期") && has(2026, 12, 18, "混序星期") && !has(2026, 12, 21, "混序星期"));
        assert!(has(2026, 3, 15, "季度报") && has(2026, 6, 15, "季度报") && has(2026, 9, 15, "季度报") && has(2026, 12, 15, "季度报") && !has(2026, 1, 15, "季度报"));
        assert!(has(2026, 12, 10, "站会") && !has(2026, 12, 11, "站会") && !has(2026, 12, 12, "已取消") && idx.events_for_date(2026, 12, 12).iter().filter(|e| e.title.contains("站会")).count() == 1);
        assert!(idx.spans.len() == 1 && has(2026, 1, 1, "长期项目") && has(2026, 12, 31, "长期项目") && !has(2027, 1, 1, "长期项目") && idx.year_event_months_mask(2026).count_ones() == 12);
        assert_eq!((parse_ics_http_url("http://cal.local:8080/a.ics"), parse_ics_http_url("HTTP://cal.local/a.ics"), parse_ics_http_url("WEBCAL://ex.com/b.ics"), parse_ics_http_url("https://[::1]:8443/c.ics")),
            (Some(("cal.local", 8080, false, "/a.ics")), Some(("cal.local", 80, false, "/a.ics")), Some(("ex.com", 443, true, "/b.ics")), Some(("::1", 8443, true, "/c.ics"))));
        let edge_ics = "\u{feff}BEGIN:VEVENT\r\nUID:wb\r\nSUMMARY:冬夏周一\r\nDTSTART:20260105T090000\r\nRRULE:FREQ=WEEKLY;BYMONTH=1,7;COUNT=6\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nUID:mb1\r\nSUMMARY:每年一月\r\nDTSTART:20220115T090000\r\nRRULE:FREQ=MONTHLY;BYMONTH=1;COUNT=6\r\nEND:VEVENT\r\n";
        let edge_kept = prune_ics_events(parse_ics(edge_ics), (2026, 12, 12));
        assert_eq!(edge_kept.len(), 2);
        let edge_idx = CalendarIndex::build(&[], &edge_kept);
        assert!(edge_idx.events_for_date(2026, 7, 6).iter().any(|e| e.title == "冬夏周一"));
        assert!(edge_idx.events_for_date(2026, 7, 13).iter().any(|e| e.title == "冬夏周一"));
        assert!(!edge_idx.events_for_date(2026, 7, 20).iter().any(|e| e.title == "冬夏周一"));
        let mut hist = String::from("BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:n1\r\nSUMMARY:今日\r\nDTSTART:20261212T100000\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nUID:r1\r\nSUMMARY:周会\r\nDTSTART:20200106T100000\r\nRRULE:FREQ=WEEKLY\r\nEND:VEVENT\r\n");
        for i in 0..1500 { hist.push_str(&format!("BEGIN:VEVENT\r\nUID:o{i}\r\nSUMMARY:旧{i}\r\nDTSTART:20200101T090000\r\nRRULE:FREQ=DAILY;COUNT=2\r\nEND:VEVENT\r\n")); }
        assert_eq!(prune_ics_events(parse_ics(&hist), (2026, 12, 12)).len(), 2);
    }

    #[test]
    fn ics_malformed_non_ascii_never_panics() {
        let bad = concat!(
            "BEGIN:VCALENDAR\r\n",
            "BEGIN:VEVENT\r\n",
            "中文开头行无冒号\r\n",
            "端:值\r\n",
            "UID:bad-1\r\n",
            "SUMMARY:畸形测试\r\n",
            "DTSTART:2026中文11T上午点\r\n",
            "DTEND:二〇二六年十二月十一日\r\n",
            "RRULE:FREQ=WEEKLY;BYDAY=周一,二,MO\r\n",
            "END:VEVENT\r\n",
            "BEGIN:VEVENT\r\n",
            "UID:bad-2\r\n",
            "SUMMARY:时间非ASCII\r\n",
            "DTSTART:20261211T中文时间\r\n",
            "END:VEVENT\r\n",
            "BEGIN:VEVENT\r\n",
            "UID:ok-1\r\n",
            "SUMMARY:正常事件\r\n",
            "DTSTART:20261211T093000\r\n",
            "RRULE:FREQ=WEEKLY;BYDAY=周五,FR\r\n",
            "END:VEVENT\r\n",
            "END:VCALENDAR\r\n",
        );
        let events = parse_ics(bad);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].uid, "ok-1");
        assert_eq!(events[0].start_min, Some(9 * 60 + 30));
    }

    #[test]
    fn days_to_ymd_roundtrips_and_matches_step_math() {
        let mut cur = (1900i32, 1u8, 1u8);
        let mut day_num = ymd_to_days(cur.0, cur.1, cur.2);
        // 完整跨越 300+ 年含平年、4年闰、100年非闰(1900/2100)、400年闰(2000)
        for _ in 0..115_000 {
            assert_eq!(days_to_ymd(day_num), cur);
            assert_eq!(ymd_to_days(cur.0, cur.1, cur.2), day_num);
            let dim = days_in_month(cur.0, cur.1);
            cur = if cur.2 < dim {
                (cur.0, cur.1, cur.2 + 1)
            } else if cur.1 < 12 {
                (cur.0, cur.1 + 1, 1)
            } else {
                (cur.0 + 1, 1, 1)
            };
            day_num += 1;
        }
        assert_eq!(add_days(2024, 2, 28, 1), (2024, 2, 29));
        assert_eq!(add_days(2024, 3, 1, -1), (2024, 2, 29));
        assert_eq!(add_days(2000, 1, 1, -1), (1999, 12, 31));
        assert_eq!(add_days(2026, 12, 11, -365 * 20), (2006, 12, 16));
    }

    #[test]
    fn parse_ics_with_cutoff_and_host_query_url_work() {
        let ics = concat!(
            "BEGIN:VCALENDAR\r\n",
            "BEGIN:VEVENT\r\nUID:old-once\r\nSUMMARY:过期单次\r\nDTSTART:20200101T090000\r\nEND:VEVENT\r\n",
            "BEGIN:VEVENT\r\nUID:new-once\r\nSUMMARY:近期单次\r\nDTSTART:20261210T090000\r\nEND:VEVENT\r\n",
            "BEGIN:VEVENT\r\nUID:rec-1\r\nSUMMARY:老周会\r\nDTSTART:20200106T090000\r\nRRULE:FREQ=WEEKLY\r\nEND:VEVENT\r\n",
            "BEGIN:VEVENT\r\nUID:rec-1\r\nRECURRENCE-ID:20200113T090000\r\nSUMMARY:过期改期\r\nDTSTART:20200114T100000\r\nEND:VEVENT\r\n",
            "END:VCALENDAR\r\n",
        );
        let cutoff = ymd_to_days(2026, 12, 12) - ICS_PAST_RETENTION_DAYS;
        let parsed = parse_ics_with_cutoff(ics, Some(cutoff));
        assert_eq!(parsed.len(), 2);
        assert!(parsed.iter().any(|e| e.uid == "new-once"));
        let rec = parsed.iter().find(|e| e.uid == "rec-1").unwrap();
        assert!(rec.exdates.contains(&(2020, 1, 13)));

        assert_eq!(
            parse_ics_http_url("https://cal.example.com?token=abc"),
            Some(("cal.example.com", 443, true, "?token=abc"))
        );
        assert_eq!(
            parse_ics_http_url("http://cal.example.com:8080?a=1/2#frag"),
            Some(("cal.example.com", 8080, false, "?a=1/2"))
        );
    }

    #[test]
    fn ics_rejects_bad_dates_folded_noise_and_stale_epoch_writes() {
        // 非法年份、月日越界与畸形时间不可静默降级为全天事件
        assert_eq!(parse_ics_dtstart("18991231"), None);
        assert_eq!(parse_ics_dtstart("22010101"), None);
        assert_eq!(parse_ics_dtstart("20260229"), None);
        assert_eq!(parse_ics_dtstart("20261211T990000"), None);
        assert_eq!(parse_ics_dtstart("20261211T12"), None);
        assert_eq!(parse_ics_dtstart("20261211T093000"), Some((2026, 12, 11, Some(9 * 60 + 30))));

        assert!(is_valid_ics_vcalendar("\u{feff}BEGIN:VCALENDAR\r\nEND:VCALENDAR"));
        assert!(!is_valid_ics_vcalendar(""));
        assert!(!is_valid_ics_vcalendar("<html>error</html>"));

        // 超长非白名单折行与已过期有限重复事件均应被跳过
        let mut big = String::from("BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:old-fin\r\nSUMMARY:过期重复\r\nDTSTART:20200101T090000\r\nRRULE:FREQ=DAILY;COUNT=3\r\nDESCRIPTION:");
        for _ in 0..400 {
            big.push_str("\r\n ");
            big.push_str(&"x".repeat(128));
        }
        big.push_str("\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nUID:keep-1\r\nSUMMARY:有效事件\r\nDTSTART:20261211T100000\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n");
        let cutoff = ymd_to_days(2026, 12, 12) - ICS_PAST_RETENTION_DAYS;
        let parsed = parse_ics_with_cutoff(&big, Some(cutoff));
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].uid, "keep-1");

        // fetch_epoch 不匹配时禁止旧线程回写复活已清空的日历
        let events_slot = Mutex::new(Arc::new(Vec::new()));
        let gen_slot = AtomicU64::new(0);
        let epoch_slot = AtomicU64::new(2);
        assert!(!commit_ics_if_current(&events_slot, &gen_slot, &epoch_slot, 1, parsed.clone()));
        assert!(events_slot.lock().unwrap().is_empty());
        assert_eq!(gen_slot.load(Ordering::Acquire), 0);
        assert!(commit_ics_if_current(&events_slot, &gen_slot, &epoch_slot, 2, parsed));
        assert_eq!(events_slot.lock().unwrap().len(), 1);
        assert_eq!(gen_slot.load(Ordering::Acquire), 1);
    }
}
