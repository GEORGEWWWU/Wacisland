// Wacisland 网页媒体与页内歌词采集内容脚本（低频节流、表驱动、按哈希增量发送页内歌词）
(() => {
  "use strict";

  const PLAYING_MS = 650, PAUSED_MS = 5000, COOLDOWN_MS = 120, MAX_LYRICS = 200, MAX_LYRICS_UTF8_BYTES = 40 * 1024;
  const MEDIA_EVENTS = ["play", "pause", "seeking", "seeked", "ratechange", "loadedmetadata", "durationchange", "emptied"];
  const textEncoder = typeof TextEncoder === "function" ? new TextEncoder() : null;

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
  let lastLyricsTrack = "", lastLyricsHash = "";

  const clean = (raw, max) => (typeof raw === "string" ? raw.replace(/\s+/g, " ").trim().slice(0, max) : "");
  const r3 = (n) => Number(n.toFixed(3));
  const queryText = (sels, max) => {
    for (const s of sels || []) {
      const t = clean(document.querySelector(s)?.textContent, max);
      if (t) return t;
    }
    return "";
  };

  function utf8Len(str) {
    if (textEncoder) return textEncoder.encode(str).length;
    return str.length * 3;
  }

  function hashLyrics(lines) {
    let h = 2166136261 >>> 0;
    for (const [t, txt] of lines) {
      const seg = `${t}:${txt}\n`;
      for (let i = 0; i < seg.length; i++) {
        h ^= seg.charCodeAt(i);
        h = Math.imul(h, 16777619) >>> 0;
      }
    }
    return `${lines.length}:${h.toString(16)}`;
  }

  function clampLyricsUtf8(lines) {
    const out = [];
    let bytes = 2; // []
    for (const item of lines) {
      if (out.length >= MAX_LYRICS) break;
      const est = utf8Len(JSON.stringify(item)) + 1;
      if (bytes + est > MAX_LYRICS_UTF8_BYTES) break;
      out.push(item);
      bytes += est;
    }
    return out;
  }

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
          if (lines.length) return clampLyricsUtf8(lines);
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
    const out = obsMap.size ? Array.from(obsMap.values()).sort((a, b) => a[0] - b[0]) : lines;
    return clampLyricsUtf8(out);
  }

  function buildSnapshot(forceLyrics = false) {
    const host = location.hostname || "";
    const cfg = SITES[host];
    const media = findPrimaryMedia();
    const fb = extractDomFallback(host);
    const hasMedia = media && Number.isFinite(media.currentTime);
    if (!hasMedia && !Number.isFinite(fb.currentTime)) return null;

    const currentTime = Math.max(0, hasMedia ? media.currentTime : fb.currentTime);
    const rawDur = media ? media.duration : NaN;
    const isLive = rawDur === Infinity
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
    const snap = {
      url: location.href,
      videoId,
      domain: host,
      title,
      artist,
      currentTime: r3(currentTime),
      duration: r3(duration),
      playbackRate: r3(playbackRate),
      capturedAtMs: Date.now(),
      paused,
      seeking,
      seekSeq,
      isLive,
      isAd: detectAd(host, title),
    };

    // 仅在切歌、强制同步或歌词内容哈希变化时附带 pageLyrics，防重复重传与 413
    const lyricsLines = extractPageLyrics(cfg, trackKey, currentTime);
    const lyricsHash = hashLyrics(lyricsLines);
    if (forceLyrics || trackKey !== lastLyricsTrack || lyricsHash !== lastLyricsHash) {
      lastLyricsTrack = trackKey;
      lastLyricsHash = lyricsHash;
      snap.pageLyrics = lyricsLines;
    }
    return snap;
  }

  function sendSnapshot(force, immediate = false, forceLyrics = false) {
    try {
      if (!chrome?.runtime?.id) return;
      const now = Date.now(), snap = buildSnapshot(forceLyrics);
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
    if (msg?.type === "wacisland_force_sync") {
      lastLyricsHash = "";
      sendSnapshot(true, true, true);
    }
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
  sendSnapshot(true, true, true);
})();
