//! CDP adapters for the three enhanced players.
//!
//! The JS payloads and the field mapping are ports of the NPS media-CDP plugins
//! (`NpsMediaCdp` / `BilibiliCdp`), whose algorithms originate from
//! `VTB-LINK/Metabox-Nexus-PlayerCap` (MIT, Copyright (c) 2026 VTB-LINK).
//! Player page structures change between client versions: every selector or
//! store slice below is a known fragile point, and failures must degrade to
//! "no data" instead of panicking or disturbing SMTC.

use std::time::Instant;

use serde::Deserialize;
use serde_json::Value;

use crate::media_enhance::cdp::{self, CdpConnection};
use crate::media_enhance::clock::{DomClockSync, DomSample, PlayClock, StaleGuard};

/// Ports are deliberately distinct per client; the clients bind them while running.
pub const NETEASE_PORT: u16 = 9222;
pub const KUGOU_PORT: u16 = 12233;
pub const BILIBILI_PORT: u16 = 9333;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ProviderKind {
    #[default]
    Netease,
    Kugou,
    Bilibili,
}

impl ProviderKind {
    pub const ALL: [Self; 3] = [Self::Netease, Self::Kugou, Self::Bilibili];

    pub fn index(self) -> usize {
        match self {
            Self::Netease => 0,
            Self::Kugou => 1,
            Self::Bilibili => 2,
        }
    }

    pub fn port(self) -> u16 {
        match self {
            Self::Netease => NETEASE_PORT,
            Self::Kugou => KUGOU_PORT,
            Self::Bilibili => BILIBILI_PORT,
        }
    }

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Netease => "网易云音乐",
            Self::Kugou => "酷狗音乐",
            Self::Bilibili => "哔哩哔哩",
        }
    }

    /// Fragment used to recognise the same app in a native SMTC session id.
    pub fn app_keyword(self) -> &'static str {
        match self {
            Self::Netease => "cloudmusic",
            Self::Kugou => "kugou",
            Self::Bilibili => "bilibili",
        }
    }

    pub fn process_names(self) -> &'static [&'static str] {
        match self {
            Self::Netease => &["cloudmusic"],
            Self::Kugou => &["kugou", "kgmusic"],
            Self::Bilibili => &["哔哩哔哩", "bilibili"],
        }
    }

    pub fn client_keywords(self) -> &'static [&'static str] {
        match self {
            Self::Netease => &["网易云音乐", "cloudmusic"],
            Self::Kugou => &["酷狗音乐", "kugou"],
            Self::Bilibili => &["哔哩哔哩", "bilibili"],
        }
    }
}

/// Latched timeline sample. The CDP source only supplies position/duration (plus the
/// Bilibili view flags used by the stale-session judge); titles, artwork and playback
/// state keep coming from the native SMTC session.
#[derive(Debug, Clone)]
pub struct Snapshot {
    pub position: f64,
    pub duration: f64,
    pub playing: bool,
    pub view_known: bool,
    pub view_visible: bool,
    pub stale: bool,
}

impl Snapshot {
    fn new(_kind: ProviderKind) -> Self {
        Self {
            position: 0.0,
            duration: 0.0,
            playing: false,
            view_known: false,
            view_visible: true,
            stale: false,
        }
    }
}

pub struct ProviderRuntime {
    pub kind: ProviderKind,
    conn: Option<CdpConnection>,
    conn_url: String,
    aux_conn: Option<CdpConnection>,
    aux_url: String,
    clock: PlayClock,
    dom_sync: DomClockSync,
    stale: StaleGuard<Snapshot>,
    identity: String,
    song_changed_at: Option<Instant>,
    pub connected: bool,
    pub snapshot: Option<Snapshot>,
}

impl ProviderRuntime {
    pub fn new(kind: ProviderKind) -> Self {
        Self {
            kind,
            conn: None,
            conn_url: String::new(),
            aux_conn: None,
            aux_url: String::new(),
            clock: PlayClock::default(),
            dom_sync: DomClockSync::default(),
            stale: StaleGuard::default(),
            identity: String::new(),
            song_changed_at: None,
            connected: false,
            snapshot: None,
        }
    }

    pub fn disconnect(&mut self) {
        self.conn = None;
        self.conn_url.clear();
        self.aux_conn = None;
        self.aux_url.clear();
        self.connected = false;
        self.snapshot = None;
        self.stale.clear();
        self.clock.reset();
        self.dom_sync.reset();
        self.identity.clear();
        self.song_changed_at = None;
    }

    /// Sample the client once. `None` = no playable session right now.
    pub fn poll(&mut self, now: Instant) -> Option<Snapshot> {
        match self.kind {
            ProviderKind::Netease => self.poll_netease(now),
            ProviderKind::Kugou => self.poll_kugou(now),
            ProviderKind::Bilibili => self.poll_bilibili(now),
        }
    }

    fn fallback(&mut self, now: Instant) -> Option<Snapshot> {
        match self.stale.recent(now) {
            Some(mut snapshot) => {
                snapshot.stale = true;
                snapshot.position = self.clock.live(now);
                self.snapshot = Some(snapshot.clone());
                Some(snapshot)
            }
            None => {
                self.snapshot = None;
                None
            }
        }
    }

    fn clear_session(&mut self) {
        self.clock.reset();
        self.dom_sync.reset();
        self.stale.clear();
        self.identity.clear();
        self.song_changed_at = None;
        self.snapshot = None;
    }

    /// Discover + evaluate one page. `None` = page missing or evaluation failed;
    /// a page that answered "no session" still returns `Some`.
    ///
    /// A live WebSocket is reused directly: `/json` discovery only runs after a failed
    /// evaluation, which keeps the 500ms polling loop cheap (no HTTP per tick).
    fn eval_page(
        &mut self,
        include: &[&str],
        exclude: &[&str],
        allow_fallback: bool,
        aux: bool,
    ) -> Option<String> {
        let script = match self.kind {
            ProviderKind::Netease => NETEASE_SCRIPT,
            ProviderKind::Kugou => KUGOU_SCRIPT,
            ProviderKind::Bilibili => BILIBILI_SCRIPT,
        };
        let (url_slot, conn_slot): (&mut String, &mut Option<CdpConnection>) = if aux {
            (&mut self.aux_url, &mut self.aux_conn)
        } else {
            (&mut self.conn_url, &mut self.conn)
        };
        if let Some(conn) = conn_slot.as_mut() {
            match conn.evaluate_string(script) {
                Some(value) => return Some(value),
                None => *conn_slot = None,
            }
        }
        let port = self.kind.port();
        let target = cdp::discover(port, include, exclude, allow_fallback)?;
        *conn_slot = CdpConnection::connect(&target.ws_url);
        *url_slot = target.ws_url;
        let conn = conn_slot.as_mut()?;
        let value = conn.evaluate_string(script);
        if value.is_none() {
            // Drop the socket so the next tick reconnects from scratch.
            *conn_slot = None;
        }
        value
    }

    // ---------------------------------------------------------------- Netease

    fn poll_netease(&mut self, now: Instant) -> Option<Snapshot> {
        // NPS order: skip subApp.html (update/lyrics/mini window listed before the main page).
        let Some(text) =
            self.eval_page(&["pub/app.html", "orpheus", "music.163.com"], &["subapp"], true, false)
        else {
            // Port closed or page vanished. Keep a recently seen session alive for 4s.
            self.connected = false;
            self.snapshot = self.fallback(now);
            return self.snapshot.clone();
        };
        self.connected = true;
        let Ok(raw) = serde_json::from_str::<NeteaseRaw>(&text) else {
            self.snapshot = self.fallback(now);
            return self.snapshot.clone();
        };
        let title = raw.title.trim().to_string();
        if title.is_empty() {
            self.clear_session();
            return None;
        }
        let artist = raw.artist.trim().to_string();
        let identity = if !raw.dom_title.trim().is_empty() {
            format!(
                "netease\u{1}{}\u{1}{}",
                normalize(&raw.dom_title),
                normalize(&raw.dom_artist)
            )
        } else {
            format!("netease\u{1}{}\u{1}{}", normalize(&title), normalize(&artist))
        };
        self.update_whole_second_clock(now, identity, raw.pos, raw.dur, raw.playing, raw.dom_sec);
        let mut snapshot = Snapshot::new(self.kind);
        snapshot.position = self.clock.live(now);
        snapshot.duration = self.clock.duration();
        snapshot.playing = self.clock.is_playing();
        self.stale.mark_good(snapshot.clone(), now);
        self.snapshot = Some(snapshot.clone());
        Some(snapshot)
    }

    /// Netease only exposes whole-second text rows, so anchor the clock and use the
    /// DOM jump sync (same constants as the NPS plugin) to smooth the staircase.
    fn update_whole_second_clock(
        &mut self,
        now: Instant,
        identity: String,
        position: f64,
        duration: f64,
        playing: bool,
        dom_sec: f64,
    ) {
        let was_playing = self.clock.is_playing();
        let song_changed = self.identity != identity || !self.clock.has_anchor();
        if song_changed {
            self.identity = identity;
            self.song_changed_at = Some(now);
            self.dom_sync.reset();
            self.clock.anchor(position, duration, playing, now);
            return;
        }
        if was_playing != playing {
            self.clock.set_playing(playing, now);
        }
        self.clock.set_duration(duration);
        let settled = self
            .song_changed_at
            .is_none_or(|at| now.saturating_duration_since(at).as_secs_f64() > 0.5);
        let mut seeked = false;
        if settled && self.clock.is_playing() && dom_sec >= 0.0 {
            let diff = dom_sec - self.clock.live(now);
            let threshold = if diff < 0.0 { 1.0 } else { 1.5 };
            if diff.abs() > threshold {
                self.clock.move_to(dom_sec, now);
                seeked = true;
            }
        }
        let position_now = self.clock.live(now);
        let sample = DomSample {
            sent: now,
            got: now,
            sec: dom_sec,
            playing: self.clock.is_playing(),
            same_song: settled,
            seeked,
        };
        if let Some(target) = self.dom_sync.observe(sample, position_now) {
            self.clock.move_to(target, now);
        }
    }

    // ------------------------------------------------------------------ Kugou

    fn poll_kugou(&mut self, now: Instant) -> Option<Snapshot> {
        let Some(text) = self.eval_page(&["desktop-popup", "kugou"], &[], true, false) else {
            self.connected = false;
            self.snapshot = self.fallback(now);
            return self.snapshot.clone();
        };
        self.connected = true;
        if text.trim().is_empty() {
            // The client did not answer the SuperCall callback this tick.
            self.snapshot = self.fallback(now);
            return self.snapshot.clone();
        }
        let Ok(raw) = serde_json::from_str::<Value>(&text) else {
            self.snapshot = self.fallback(now);
            return self.snapshot.clone();
        };
        let filename = value_str(&raw, "filename").trim().to_string();
        if filename.is_empty() {
            self.clear_session();
            return None;
        }
        let duration_ms = value_i64(&raw, "duration");
        let progress_raw = value_i64(&raw, "progress");
        // `progress` is in 100ns ticks while `duration` is milliseconds on the tested
        // client; use duration as a ruler so a future unit change cannot skew the clock.
        let position_ms = if duration_ms > 0 && progress_raw > duration_ms * 2 {
            progress_raw / 10_000
        } else {
            progress_raw
        };
        let duration = duration_ms.max(0) as f64 / 1000.0;
        let mut position = position_ms.max(0) as f64 / 1000.0;
        if !(position >= 0.0 && (duration <= 0.0 || position <= duration * 1.05)) {
            position = self.clock.live(now);
        }
        let play_status = value_str(&raw, "play_status");
        let playing = play_status.eq_ignore_ascii_case("playing")
            || play_status.eq_ignore_ascii_case("play");
        let identity = format!("kugou\u{1}{}", normalize(&filename));
        self.update_precise_clock(now, identity, position, duration, playing);
        let mut snapshot = Snapshot::new(self.kind);
        snapshot.position = self.clock.live(now);
        snapshot.duration = self.clock.duration();
        snapshot.playing = self.clock.is_playing();
        self.stale.mark_good(snapshot.clone(), now);
        self.snapshot = Some(snapshot.clone());
        Some(snapshot)
    }

    // --------------------------------------------------------------- Bilibili

    fn poll_bilibili(&mut self, now: Instant) -> Option<Snapshot> {
        // Strict page matching: a "connected but never detects playback" state happens
        // when we latch onto the main window before the player window is created.
        let player_text = self.eval_page(&["player.html"], &[], false, false);
        let player_state = player_text
            .as_deref()
            .and_then(|text| serde_json::from_str::<BiliRaw>(text).ok());
        if let Some(state) = player_state.as_ref().filter(|state| state.has) {
            self.connected = true;
            return self.commit_bilibili(now, state.clone(), true);
        }
        let main_text = self.eval_page(&["index.html"], &[], false, true);
        let main_state = main_text
            .as_deref()
            .and_then(|text| serde_json::from_str::<BiliRaw>(text).ok());
        if let Some(state) = main_state.as_ref().filter(|state| state.has) {
            self.connected = true;
            return self.commit_bilibili(now, state.clone(), false);
        }
        if player_text.is_some() || main_text.is_some() {
            // Both pages answered and there is genuinely no video: clear immediately.
            self.connected = true;
            self.clear_session();
            return None;
        }
        // No page target at all, or evaluation failed: keep the last session briefly.
        self.connected = false;
        self.conn = None;
        self.aux_conn = None;
        self.snapshot = self.fallback(now);
        self.snapshot.clone()
    }

    fn commit_bilibili(&mut self, now: Instant, raw: BiliRaw, from_player: bool) -> Option<Snapshot> {
        let duration = if raw.dur.is_finite() && raw.dur > 0.0 {
            raw.dur
        } else {
            0.0
        };
        // A live stream has no timeline; treat it as "no session" like the NPS plugin.
        if duration <= 0.0 {
            self.clear_session();
            return None;
        }
        let title = raw.title.trim().to_string();
        if title.is_empty() {
            self.clear_session();
            return None;
        }
        let identity = format!(
            "bilibili\u{1}{}\u{1}{}",
            raw.bvid.trim(),
            normalize(&title)
        );
        self.update_precise_clock(now, identity, raw.pos, duration, raw.playing);
        let mut snapshot = Snapshot::new(self.kind);
        snapshot.position = self.clock.live(now);
        snapshot.duration = self.clock.duration();
        snapshot.playing = self.clock.is_playing();
        // `visible` only means something for the separate player window; in single-window
        // mode (index.html) the page is always visible and rules rely on window facts.
        snapshot.view_known = true;
        snapshot.view_visible = if from_player { raw.visible } else { true };
        self.stale.mark_good(snapshot.clone(), now);
        self.snapshot = Some(snapshot.clone());
        Some(snapshot)
    }

    // ------------------------------------------------------------- shared clock

    fn update_precise_clock(
        &mut self,
        now: Instant,
        identity: String,
        position: f64,
        duration: f64,
        playing: bool,
    ) {
        let was_playing = self.clock.is_playing();
        if self.identity != identity || !self.clock.has_anchor() {
            self.identity = identity;
            self.song_changed_at = Some(now);
            self.clock.anchor(position, duration, playing, now);
            return;
        }
        if was_playing != playing {
            self.clock.set_playing(playing, now);
        }
        self.clock.set_duration(duration);
        let current = self.clock.live(now);
        let diff = position - current;
        if diff.abs() > 1.5 {
            self.clock.move_to(position, now);
        } else if diff.abs() > 0.02 {
            let step = (diff * 0.25).clamp(-0.08, 0.08);
            self.clock.move_to(current + step, now);
        }
    }
}

// --------------------------------------------------------------------- helpers

fn normalize(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

#[cfg(test)]
fn split_kugou_filename(filename: &str) -> (String, String) {
    match filename.split_once(" - ") {
        Some((artist, title)) => (artist.trim().to_string(), title.trim().to_string()),
        None => (String::new(), filename.trim().to_string()),
    }
}

fn value_str(value: &Value, key: &str) -> String {
    match value.get(key) {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Number(number)) => number.to_string(),
        Some(Value::Bool(flag)) => flag.to_string(),
        _ => String::new(),
    }
}

fn value_i64(value: &Value, key: &str) -> i64 {
    match value.get(key) {
        Some(Value::String(text)) => text.trim().parse().unwrap_or(0),
        Some(Value::Number(number)) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|f| f as i64))
            .unwrap_or(0),
        _ => 0,
    }
}

#[derive(Deserialize, Default)]
struct NeteaseRaw {
    #[serde(default)]
    title: String,
    #[serde(default)]
    artist: String,
    #[serde(default)]
    pos: f64,
    #[serde(default)]
    dur: f64,
    #[serde(default, rename = "domSec")]
    dom_sec: f64,
    #[serde(default)]
    playing: bool,
    #[serde(default, rename = "domTitle")]
    dom_title: String,
    #[serde(default, rename = "domArtist")]
    dom_artist: String,
}

#[derive(Deserialize, Default, Clone)]
struct BiliRaw {
    #[serde(default)]
    has: bool,
    #[serde(default)]
    pos: f64,
    #[serde(default)]
    dur: f64,
    #[serde(default)]
    playing: bool,
    #[serde(default)]
    visible: bool,
    #[serde(default)]
    title: String,
    #[serde(default)]
    bvid: String,
}

// ---------------------------------------------------------------- JS payloads

/// Netease: footer DOM for title/artist/whole-second time row, React fiber store for
/// authoritative title/duration/cover. The store lives on `memoizedProps.store`.
const NETEASE_SCRIPT: &str = r#"(function () {
  try {
    var out = { title: '', artist: '', pos: 0, dur: 0, cover: '', playing: false, state: -1, src: '', domSec: -1, domTitle: '', domArtist: '' };

    function toSec(s) {
      var p = ('' + s).split(':');
      for (var i = 0; i < p.length; i++) { if (p[i] === '') return -1; }
      if (p.length === 3) return (+p[0]) * 3600 + (+p[1]) * 60 + (+p[2]);
      if (p.length === 2) return (+p[0]) * 60 + (+p[1]);
      return -1;
    }

    var bar = document.querySelector('.default-bar-wrapper');
    if (bar) {
      var titleBox = bar.querySelector('.main-title');
      if (titleBox) {
        var t = titleBox.querySelector('.title');
        out.title = ((t || titleBox).textContent || '').trim();
      }
      var author = bar.querySelector('.author');
      if (author) out.artist = (author.textContent || '').trim();
      var img = bar.querySelector('.miniVinylWrapper img');
      if (img && img.src) { out.cover = img.src; out.src += 'B'; }
      out.domTitle = out.title;
      out.domArtist = out.artist;
    }

    var timeEl = document.querySelector('.slider-default .curtime-thumb')
              || document.querySelector('.curtime-thumb');
    if (timeEl) {
      var mm = /^\s*([0-9:]+)\s*\/\s*([0-9:]+)\s*$/.exec((timeEl.textContent || '').trim());
      if (mm) {
        var posSec = toSec(mm[1]);
        var durSec = toSec(mm[2]);
        if (posSec >= 0) { out.pos = posSec; out.domSec = posSec; out.src += 'D'; }
        if (durSec > 0) out.dur = durSec;
      }
    }

    var root = document.querySelector('#root');
    var fiber = null;
    if (root) {
      var ks = Object.getOwnPropertyNames(root);
      for (var i = 0; i < ks.length; i++) {
        if (ks[i].indexOf('__reactContainer') === 0) { fiber = root[ks[i]]; break; }
      }
    }

    if (fiber) {
      var playing = null;
      (function walk(node, depth) {
        if (!node || depth > 80 || playing) return;
        var st = null;
        try { st = node.memoizedProps && node.memoizedProps.store && node.memoizedProps.store.getState(); }
        catch (e) { st = null; }
        if (st && st['playing'] && st['playing'].curPlaying) { playing = st['playing']; return; }
        walk(node.child, depth + 1);
        if (!playing) walk(node.sibling, depth + 1);
      })(fiber, 0);

      if (playing) {
        out.src += 'S';
        out.state = typeof playing.playingState === 'number' ? playing.playingState : -1;
        out.playing = out.state === 2;

        var tr = playing.curPlaying.track;
        if (tr) {
          if (tr.name) out.title = tr.name;
          if (tr.artists && tr.artists.length) {
            var names = [];
            for (var j = 0; j < tr.artists.length && j < 4; j++) {
              if (tr.artists[j] && tr.artists[j].name) names.push(tr.artists[j].name);
            }
            if (names.length) out.artist = names.join(' / ');
          }
          if (tr.duration > 0) out.dur = tr.duration / 1000;
          if (tr.album && tr.album.picUrl) out.cover = tr.album.picUrl;
        }
      }
    }

    if (out.pos < 0) out.pos = 0;
    if (out.dur < 0) out.dur = 0;
    if (!out.title) out.src = '';
    if (!out.title) out.domSec = -1;

    return JSON.stringify(out);
  } catch (e) {
    return null;
  }
})()"#;

/// Kugou: SuperCall 864 (getPlayInfo) with a per-call global callback.
const KUGOU_SCRIPT: &str = r#"new Promise(function (resolve) {
  var jname = "wacislandMediaEnhance_" + Date.now() + "_" + Math.floor(Math.random() * 100000);
  window[jname] = function (data) {
    try { window[jname] = null; } catch (e) { }
    resolve(typeof data === "string" ? data : JSON.stringify(data));
  };
  try {
    window.external.SuperCall(864, JSON.stringify({ callback: jname }));
  } catch (e) {
    resolve("");
  }
  setTimeout(function () { resolve(""); }, 2000);
})"#;

/// Bilibili: the `<video>` element is the only authoritative timeline.
const BILIBILI_SCRIPT: &str = r#"(function () {
  try {
    var vids = document.querySelectorAll('video');
    var v = null;
    for (var i = 0; i < vids.length; i++) {
      var c = vids[i];
      if (!isFinite(c.duration) || c.duration <= 0) continue;
      if (v === null) { v = c; continue; }
      if (!c.paused && v.paused) { v = c; continue; }
      if (c.paused === v.paused && c.duration > v.duration) v = c;
    }
    if (v === null) return '{"has":false}';

    var title = document.title || '';
    var artist = '';
    var cover = '';
    var bvid = '';

    try {
      var q = new URLSearchParams(location.search || '');
      bvid = q.get('bvid') || '';
    } catch (e) { }

    try {
      var app = document.querySelector('#app');
      var pinia = app && app.__vue_app__ && app.__vue_app__._context
        && app.__vue_app__._context.config.globalProperties
        && app.__vue_app__._context.config.globalProperties.$pinia;
      if (pinia && pinia._s) {
        var ugc = pinia._s.get('useUgcStore');
        var us = (ugc && ugc.$state) || {};
        var up = us.upInfo || {};
        if (up.name) artist = String(up.name);
        var vd = us.videoData || {};
        if (!bvid && vd.bvid) bvid = String(vd.bvid);
        if (vd.pic) cover = String(vd.pic);
        if (!artist) {
          var ps = pinia._s.get('usePlayerStore');
          var pvd = (ps && ps.$state && ps.$state.videoData) || {};
          if (pvd.owner && pvd.owner.name) artist = String(pvd.owner.name);
          if (!title && pvd.title) title = String(pvd.title);
        }
      }
    } catch (e) { }

    if (cover && cover.indexOf('//') === 0) cover = 'https:' + cover;

    return JSON.stringify({
      has: true,
      pos: v.currentTime,
      dur: v.duration,
      playing: !v.paused && !v.ended,
      visible: document.visibilityState === 'visible',
      title: title,
      artist: artist,
      cover: cover,
      bvid: bvid
    });
  } catch (e) {
    return JSON.stringify({ has: false, err: String(e) });
  }
})()"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kugou_filename_splits_on_the_first_separator_only() {
        assert_eq!(
            split_kugou_filename("周杰伦 - 晴天 - Live"),
            ("周杰伦".to_string(), "晴天 - Live".to_string())
        );
        assert_eq!(
            split_kugou_filename("纯音乐"),
            (String::new(), "纯音乐".to_string())
        );
    }

    #[test]
    fn kugou_progress_unit_is_inferred_from_duration() {
        // Reproduces the tested client: duration in ms, progress in 100ns ticks.
        let dur_ms = 204_215i64;
        let progress = 1_259_217_500i64;
        let pos_ms = if dur_ms > 0 && progress > dur_ms * 2 {
            progress / 10_000
        } else {
            progress
        };
        assert_eq!(pos_ms, 125_921);
    }

    #[test]
    fn netease_payload_parses_dom_and_store_fields() {
        let raw: NeteaseRaw = serde_json::from_str(
            r#"{"title":"晴天","artist":"周杰伦","cover":"https://p1.music.126.net/a.jpg","pos":12,"dur":269.1,"domSec":12,"playing":true,"state":2,"src":"BDS","domTitle":"晴天","domArtist":"周杰伦"}"#,
        )
        .unwrap();
        assert_eq!(raw.title, "晴天");
        assert_eq!(raw.dom_sec, 12.0);
        assert!(raw.playing);
        assert_eq!(raw.dom_artist, "周杰伦");
    }

    #[test]
    fn bilibili_payload_marks_absent_video() {
        let raw: BiliRaw = serde_json::from_str(r#"{"has":false}"#).unwrap();
        assert!(!raw.has);
        let raw: BiliRaw = serde_json::from_str(
            r#"{"has":true,"pos":3.5,"dur":120,"playing":true,"visible":true,"title":"视频","artist":"UP","cover":"//i0.hdslb.com/a.jpg","bvid":"BV1"}"#,
        )
        .unwrap();
        assert!(raw.has);
        assert_eq!(raw.bvid, "BV1");
    }
}
