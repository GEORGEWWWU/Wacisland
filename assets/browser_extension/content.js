// Wacisland 网页媒体与页内歌词采集内容脚本（低频节流、表驱动、完全静默）
(() => {
  "use strict";

  const PLAYING_MS = 650, PAUSED_MS = 5000, COOLDOWN_MS = 120, MAX_CHAPTERS = 64, MAX_LYRICS = 200;
  const MEDIA_EVENTS = ["play", "pause", "seeking", "seeked", "ratechange", "loadedmetadata", "durationchange", "emptied"];
  const MUSIC_HOSTS = new Set(["music.youtube.com", "open.spotify.com", "music.163.com", "music.apple.com", "y.qq.com"]);

  const SITES = {
    "music.youtube.com": {
      title: ["ytmusic-player-bar .title"],
      artist: ["ytmusic-player-bar .byline"],
      lyricNodes: "ytmusic-tab-renderer [data-time], ytmusic-tab-renderer [data-start-time]",
    },
    "www.youtube.com": {
      title: ["ytd-watch-metadata h1 yt-formatted-string", "#title h1 yt-formatted-string"],
      artist: ["#upload-info ytd-channel-name a", "ytd-video-owner-renderer #channel-name a"],
    },
    "www.bilibili.com": {
      title: ["h1.video-title"],
      artist: [".up-name", ".staff-name"],
    },
    "open.spotify.com": {
      title: ['[data-testid="context-item-link"]'],
      artist: ['[data-testid="context-item-info-subtitles"]'],
      lyricNodes: '[data-testid="fullscreen-lyric"]',
      activeLyric: '[data-testid="fullscreen-lyric"][data-active="true"], [data-testid="fullscreen-lyric"][aria-current="true"]',
    },
    "music.163.com": {
      title: [".m-playbar .words .name"],
      artist: [".m-playbar .words .by span"],
      lyricNodes: ".listlyric p[data-time], .m-lyric p[data-time]",
      activeLyric: ".listlyric p.z-sel",
    },
    "music.apple.com": {
      lyricNodes: "[data-start-time], .lyrics-line[data-time]",
      activeLyric: ".lyrics-line--active, [class*='lyric'][aria-current='true']",
    },
    "y.qq.com": {
      title: [".player_music__info a", ".song_info__name a"],
      artist: [".song_info__singer a", ".player_music__info .singer_name"],
      lyricNodes: ".song_info__lyric_inner p[data-time]",
      activeLyric: ".song_info__lyric_inner p.on",
    },
  };
  SITES["m.youtube.com"] = SITES["www.youtube.com"];

  let trackedMedia = null, lastSendAt = 0, lastUrl = location.href, lastTrackKey = "", seekSeq = 0;
  let obsTrack = "", obsMap = new Map(), lastActiveText = "";

  const clean = (raw, max) => (typeof raw === "string" ? raw.replace(/\s+/g, " ").trim().slice(0, max) : "");
  const r3 = (n) => Number(n.toFixed(3));
  const queryText = (sels, max) => {
    for (const s of sels || []) {
      const t = clean(document.querySelector(s)?.textContent, max);
      if (t) return t;
    }
    return "";
  };

  function parseClock(text) {
    const m = typeof text === "string" && text.trim().match(/^(?:(\d{1,2}):)?(\d{1,2}):(\d{2}(?:\.\d+)?)$/);
    if (!m) return NaN;
    const secs = (m[1] ? Number(m[1]) : 0) * 3600 + Number(m[2]) * 60 + Number(m[3]);
    return Number.isFinite(secs) ? secs : NaN;
  }

  function parseTimeAttr(val) {
    if (val == null || val === "") return NaN;
    const num = Number(val);
    if (Number.isFinite(num) && num >= 0) return num > 36000 ? num / 1000 : num;
    return parseClock(String(val));
  }

  function extractVideoId(host) {
    try {
      const url = new URL(location.href);
      if (host === "www.youtube.com" || host === "m.youtube.com" || host === "music.youtube.com") {
        const v = url.searchParams.get("v");
        if (v && /^[A-Za-z0-9_-]{11}$/.test(v)) return v;
        const m = url.pathname.match(/^\/(?:shorts|live|embed)\/([A-Za-z0-9_-]{11})/);
        if (m) return m[1];
        if (host === "music.youtube.com") {
          const href = document.querySelector("ytmusic-player-bar a[href*='v=']")?.getAttribute("href") || "";
          const lm = href.match(/[?&]v=([A-Za-z0-9_-]{11})/);
          if (lm) return lm[1];
        }
      } else if (host === "www.bilibili.com") {
        const m = url.pathname.match(/\/video\/(BV[0-9A-Za-z]+|av\d+)/i);
        if (m) {
          const p = url.searchParams.get("p");
          return p && p !== "1" ? `${m[1]}_p${p}` : m[1];
        }
      }
    } catch (_) {}
    return null;
  }

  function findPrimaryMedia() {
    const els = Array.from(document.querySelectorAll("video, audio"));
    try {
      const doc = document.getElementById("g_iframe")?.contentDocument;
      if (doc) els.push(...doc.querySelectorAll("video, audio"));
    } catch (_) {}
    let best = null, bestScore = -1;
    for (const el of els) {
      const score =
        (!el.paused && !el.ended && el.readyState >= 2 ? 100 : 0) +
        (Number.isFinite(el.duration) && el.duration > 0 ? 20 : 0) +
        (el.currentSrc || el.src ? 10 : 0) +
        (el.tagName === "VIDEO" && el.videoWidth > 0 ? 5 : 0);
      if (score > bestScore) { bestScore = score; best = el; }
    }
    return best;
  }

  function detectAd(host, title) {
    if (host.endsWith("youtube.com")) {
      return Boolean(document.querySelector(".html5-video-player.ad-showing, .html5-video-player.ad-interrupting, .ytp-ad-player-overlay, .ytp-ad-player-overlay-layout"));
    }
    if (host === "open.spotify.com") {
      return Boolean(document.querySelector('[data-testid="context-item-info-ad-title"]')) || title === "Advertisement";
    }
    return false;
  }

  function extractDomFallback(host) {
    let currentTime = NaN, duration = NaN, paused = true;
    if (host === "open.spotify.com") {
      currentTime = parseClock(document.querySelector('[data-testid="playback-position"]')?.textContent);
      duration = parseClock(document.querySelector('[data-testid="playback-duration"]')?.textContent);
      const lbl = (document.querySelector('[data-testid="control-button-playpause"]')?.getAttribute("aria-label") || "").toLowerCase();
      if (lbl) paused = !(lbl.includes("pause") || lbl.includes("暂停") || lbl.includes("暫停"));
    } else if (host === "music.163.com") {
      const parts = (document.querySelector(".m-playbar .j-flag.time")?.textContent || "").split("/");
      if (parts.length === 2) { currentTime = parseClock(parts[0]); duration = parseClock(parts[1]); }
      const btn = document.querySelector(".m-playbar .ply");
      if (btn) paused = !btn.classList.contains("pas");
    }
    return { currentTime, duration, paused };
  }

  function extractChapters(host) {
    const out = [];
    try {
      if (host === "www.youtube.com" || host === "m.youtube.com") {
        for (const item of document.querySelectorAll("ytd-macro-markers-list-item-renderer")) {
          if (out.length >= MAX_CHAPTERS) break;
          const t = parseClock(item.querySelector("#time")?.textContent);
          const label = clean(item.querySelector("h4")?.textContent, 120);
          if (Number.isFinite(t) && t >= 0 && label) out.push([r3(t), label]);
        }
      } else if (host === "www.bilibili.com") {
        for (const item of document.querySelectorAll(".bpx-player-ctrl-viewpoint-item")) {
          if (out.length >= MAX_CHAPTERS) break;
          const t = parseTimeAttr(item.getAttribute("data-from") || item.getAttribute("data-time"));
          const label = clean(item.textContent, 120);
          if (Number.isFinite(t) && t >= 0 && label) out.push([r3(t), label]);
        }
      }
    } catch (_) {}
    return out;
  }

  function extractPageLyrics(cfg, trackKey, currentTime) {
    if (obsTrack !== trackKey) { obsTrack = trackKey; obsMap = new Map(); lastActiveText = ""; }
    const lines = [], docs = [document];
    try {
      const fdoc = location.hostname === "music.163.com" ? document.getElementById("g_iframe")?.contentDocument : null;
      if (fdoc) docs.push(fdoc);
      if (cfg?.lyricNodes) {
        for (const doc of docs) {
          for (const node of doc.querySelectorAll(cfg.lyricNodes)) {
            if (lines.length >= MAX_LYRICS) break;
            const rawAttr = location.hostname === "music.apple.com"
              ? node.getAttribute("data-start-time") || node.getAttribute("data-time")
              : node.getAttribute("data-time") || node.getAttribute("data-start-time");
            const t = parseTimeAttr(rawAttr);
            const txt = clean(node.textContent, 160);
            if (Number.isFinite(t) && t >= 0 && txt) lines.push([r3(t), txt]);
          }
          if (lines.length) return lines;
        }
      }
      if (cfg?.activeLyric && Number.isFinite(currentTime) && currentTime >= 0) {
        let active = null;
        for (const doc of docs) { active = doc.querySelector(cfg.activeLyric); if (active) break; }
        const txt = clean(active?.textContent, 160);
        if (txt && txt !== lastActiveText) {
          lastActiveText = txt;
          const k = `${Math.round(currentTime * 10)}:${txt}`;
          if (obsMap.size < MAX_LYRICS && !obsMap.has(k)) obsMap.set(k, [r3(currentTime), txt]);
        }
      }
    } catch (_) {}
    return obsMap.size ? Array.from(obsMap.values()).sort((a, b) => a[0] - b[0]) : lines;
  }

  function buildSnapshot() {
    const host = location.hostname || "";
    const cfg = SITES[host];
    const media = findPrimaryMedia();
    const fb = extractDomFallback(host);
    const hasMedia = media && Number.isFinite(media.currentTime);
    if (!hasMedia && !Number.isFinite(fb.currentTime)) return null;

    const currentTime = Math.max(0, hasMedia ? media.currentTime : fb.currentTime);
    const rawDur = media ? media.duration : NaN;
    const isLive = rawDur === Infinity
      || host === "live.bilibili.com"
      || (host.endsWith("youtube.com") && Boolean(document.querySelector(".ytp-live")));
    const duration = Number.isFinite(rawDur) && rawDur > 0
      ? rawDur
      : Number.isFinite(fb.duration) && fb.duration > 0 ? fb.duration : 0;
    const playbackRate = media && Number.isFinite(media.playbackRate) && media.playbackRate > 0 ? media.playbackRate : 1.0;
    const paused = media ? Boolean(media.paused || media.ended) : fb.paused;
    const seeking = media ? Boolean(media.seeking) : false;

    let title = "", artist = "";
    try {
      const meta = navigator.mediaSession?.metadata;
      if (meta) { title = clean(meta.title, 200); artist = clean(meta.artist, 200); }
    } catch (_) {}
    if (!title) title = queryText(cfg?.title, 200) || clean(
      (document.title || "").replace(/\s*[-–|]\s*(YouTube Music|YouTube|bilibili|哔哩哔哩|Spotify|网易云音乐|Apple Music|QQ音乐).*$/i, ""),
      200
    );
    if (!artist) artist = queryText(cfg?.artist, 200);

    const videoId = extractVideoId(host);
    const trackKey = `${host}|${videoId || ""}|${title}|${artist}`;
    return {
      url: location.href,
      videoId,
      domain: host,
      isMusicSite: MUSIC_HOSTS.has(host),
      title,
      artist,
      currentTime: r3(currentTime),
      duration: r3(duration),
      playbackRate: r3(playbackRate),
      paused,
      seeking,
      seekSeq,
      isLive,
      isAd: detectAd(host, title),
      chapters: extractChapters(host),
      pageLyrics: extractPageLyrics(cfg, trackKey, currentTime),
    };
  }

  function sendSnapshot(force, immediate = false) {
    try {
      if (!chrome?.runtime?.id) return;
      const now = Date.now(), snap = buildSnapshot();
      if (!snap) return;
      const tk = `${snap.videoId || ""}|${snap.title}|${snap.artist}`;
      const changed = tk !== lastTrackKey || location.href !== lastUrl;
      if (!force && !changed) {
        if (now - lastSendAt < (snap.paused ? PAUSED_MS : PLAYING_MS)) return;
        if (snap.paused && document.visibilityState !== "visible") return;
      } else if (!immediate && !changed && now - lastSendAt < COOLDOWN_MS) {
        return;
      }
      lastSendAt = now; lastUrl = location.href; lastTrackKey = tk;
      chrome.runtime.sendMessage({ type: "wacisland_bridge_event", payload: snap }, () => { void chrome.runtime.lastError; });
    } catch (_) {}
  }

  const onMediaEvent = (ev) => {
    const isSeek = ev?.type === "seeking" || ev?.type === "seeked";
    if (isSeek) seekSeq += 1;
    sendSnapshot(true, isSeek || ev?.type === "play" || ev?.type === "pause");
  };
  function bindMedia(el) {
    if (trackedMedia === el) return;
    for (const ev of MEDIA_EVENTS) trackedMedia?.removeEventListener(ev, onMediaEvent);
    trackedMedia = el;
    for (const ev of MEDIA_EVENTS) trackedMedia?.addEventListener(ev, onMediaEvent, { passive: true });
  }

  chrome.runtime?.onMessage?.addListener((msg) => {
    if (msg?.type === "wacisland_force_sync") sendSnapshot(true, true);
  });

  setInterval(() => {
    try {
      const m = findPrimaryMedia();
      if (m !== trackedMedia) { bindMedia(m); if (m) sendSnapshot(true); }
      sendSnapshot(false);
    } catch (_) {}
  }, PLAYING_MS);

  document.addEventListener("visibilitychange", () => { if (document.visibilityState === "visible") sendSnapshot(true); });
  bindMedia(findPrimaryMedia());
  sendSnapshot(true);
})();
