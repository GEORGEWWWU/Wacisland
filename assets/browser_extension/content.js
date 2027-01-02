// Wacisland 网页媒体与页内歌词采集内容脚本（低频节流、表驱动、按哈希增量发送页内歌词）
(() => {
  "use strict";

  const PLAYING_MS = 650, PAUSED_MS = 5000, COOLDOWN_MS = 120, MAX_LYRICS = 200, MAX_LYRICS_UTF8_BYTES = 40 * 1024;
  // 移除 durationchange：避免 YouTube/B 站 MSE 分片与直播高频触发重度 DOM 扫描
  const MEDIA_EVENTS = ["play", "pause", "seeking", "seeked", "waiting", "stalled", "playing", "canplay", "ratechange", "loadedmetadata", "emptied"];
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
    },
    "music.163.com": {
      title: [".m-playbar .words .name"],
      artist: [".m-playbar .words .by span"],
      lyricNodes: ".listlyric p[data-time], .m-lyric p[data-time]",
    },
    "music.apple.com": {
      lyricNodes: "[data-start-time], .lyrics-line[data-time]",
    },
    "y.qq.com": {
      title: [".player_music__info a", ".song_info__name a"],
      artist: [".song_info__singer a", ".player_music__info .singer_name"],
      lyricNodes: ".song_info__lyric_inner p[data-time]",
    },
  };
  SITES["m.youtube.com"] = SITES["www.youtube.com"];

  let trackedMedia = null, lastSendAt = 0, lastUrl = location.href, lastTrackKey = "", seekSeq = 0;
  let lastIsLive = false, isBuffering = false, lastScanAt = 0, pollTimer = null, destroyed = false;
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
    // 要求 score > 0，防止页面上的无 src 空 <video>/<audio> 节点遮蔽 Spotify/网易云 DOM Fallback
    let best = null, bestScore = 0;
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

  function extractPageLyrics(cfg) {
    if (!cfg?.lyricNodes) return [];
    const lines = [], docs = [document];
    try {
      const fdoc = location.hostname === "music.163.com" ? document.getElementById("g_iframe")?.contentDocument : null;
      if (fdoc) docs.push(fdoc);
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
    } catch (_) {}
    return [];
  }

  function buildSnapshot(forceLyrics = false, knownMedia = undefined) {
    const host = location.hostname || "";
    const cfg = SITES[host];
    const media = knownMedia !== undefined ? knownMedia : findPrimaryMedia();
    const fb = extractDomFallback(host);
    const hasMedia = media && Number.isFinite(media.currentTime);
    if (!hasMedia && !Number.isFinite(fb.currentTime)) return null;

    const currentTime = Math.max(0, hasMedia ? media.currentTime : fb.currentTime);
    const rawDur = media ? media.duration : NaN;
    const isLive = rawDur === Infinity
      || (host.endsWith("youtube.com") && Boolean(document.querySelector(".ytp-live")));
    lastIsLive = isLive;
    const duration = Number.isFinite(rawDur) && rawDur > 0
      ? rawDur
      : Number.isFinite(fb.duration) && fb.duration > 0 ? fb.duration : 0;
    const playbackRate = media && Number.isFinite(media.playbackRate) && media.playbackRate > 0 ? media.playbackRate : 1.0;
    const paused = media ? Boolean(media.paused || media.ended) : fb.paused;
    const seeking = media ? Boolean(media.seeking) : false;
    const buffering = media ? Boolean(!paused && !seeking && (isBuffering || media.readyState < 3)) : false;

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
      buffering,
      seekSeq,
      isLive,
      isAd: detectAd(host, title),
    };

    // 仅计算待发送歌词与哈希，实际状态更新推迟至确认发出后，避免节流丢弃导致歌词永久失联
    const lyricsLines = extractPageLyrics(cfg);
    const lyricsHash = hashLyrics(lyricsLines);
    const needLyrics = forceLyrics || trackKey !== lastLyricsTrack || lyricsHash !== lastLyricsHash;
    if (needLyrics) {
      snap.pageLyrics = lyricsLines;
    }
    return { snap, trackKey, lyricsHash, needLyrics };
  }

  function sendSnapshot(force, immediate = false, forceLyrics = false, knownMedia = undefined) {
    if (destroyed) return;
    try {
      if (!chrome?.runtime?.id) { teardown(); return; }
      const now = Date.now(), urlChanged = location.href !== lastUrl;
      // 节流前置：非强制且未切页时，跳过背景/暂停/直播低频窗口，避免无谓 DOM 扫描
      if (!force && !urlChanged) {
        const refMedia = knownMedia !== undefined ? knownMedia : (trackedMedia?.isConnected ? trackedMedia : null);
        const fastPaused = refMedia ? Boolean(refMedia.paused || refMedia.ended) : false;
        if (fastPaused && document.visibilityState !== "visible") return;
        const interval = (fastPaused || lastIsLive) ? PAUSED_MS : PLAYING_MS;
        if (now - lastSendAt < interval) return;
      } else if (!immediate && !urlChanged && now - lastSendAt < COOLDOWN_MS) {
        return;
      }
      const built = buildSnapshot(forceLyrics, knownMedia);
      if (!built) return;
      const { snap, trackKey, lyricsHash, needLyrics } = built;
      const tk = `${snap.videoId || ""}|${snap.title}|${snap.artist}`;
      const changed = tk !== lastTrackKey || urlChanged;
      if (!force && !changed) {
        if (snap.paused && document.visibilityState !== "visible") return;
        const interval = (snap.paused || snap.isLive) ? PAUSED_MS : PLAYING_MS;
        if (now - lastSendAt < interval) return;
      }
      lastSendAt = now; lastUrl = location.href; lastTrackKey = tk;
      if (needLyrics) {
        lastLyricsTrack = trackKey;
        lastLyricsHash = lyricsHash;
      }
      chrome.runtime.sendMessage({ type: "wacisland_bridge_event", payload: snap }, () => { void chrome.runtime.lastError; });
    } catch (_) {
      if (!chrome?.runtime?.id) teardown();
    }
  }

  const onMediaEvent = (ev) => {
    const t = ev?.type;
    const isSeek = t === "seeking" || t === "seeked";
    if (isSeek) seekSeq += 1;
    if (t === "waiting" || t === "stalled") isBuffering = true;
    else if (t === "playing" || t === "canplay" || t === "pause" || t === "emptied") isBuffering = false;
    const immediate = isSeek || t === "play" || t === "pause" || t === "waiting" || t === "playing";
    sendSnapshot(true, immediate, false, trackedMedia);
  };
  const onVisibilityChange = () => {
    if (document.visibilityState === "visible") sendSnapshot(true);
  };
  const onRuntimeMessage = (msg) => {
    if (msg?.type === "wacisland_force_sync") {
      lastLyricsHash = "";
      sendSnapshot(true, true, true);
    }
  };
  function bindMedia(el) {
    if (trackedMedia === el) return;
    for (const ev of MEDIA_EVENTS) trackedMedia?.removeEventListener(ev, onMediaEvent);
    trackedMedia = el;
    isBuffering = false;
    for (const ev of MEDIA_EVENTS) trackedMedia?.addEventListener(ev, onMediaEvent, { passive: true });
  }
  function teardown() {
    if (destroyed) return;
    destroyed = true;
    if (pollTimer) { clearInterval(pollTimer); pollTimer = null; }
    bindMedia(null);
    document.removeEventListener("visibilitychange", onVisibilityChange);
    try { chrome.runtime?.onMessage?.removeListener(onRuntimeMessage); } catch (_) {}
  }

  chrome.runtime?.onMessage?.addListener(onRuntimeMessage);

  pollTimer = setInterval(() => {
    if (destroyed) return;
    if (!chrome?.runtime?.id) { teardown(); return; }
    try {
      const now = Date.now(), urlChanged = location.href !== lastUrl;
      const hidden = document.visibilityState !== "visible";
      // 已绑定活跃媒体节点时跳过每轮 querySelectorAll 重复扫描；暂停/背景仍按 PAUSED_MS 探测重建节点
      if (trackedMedia && trackedMedia.isConnected && !urlChanged) {
        const paused = Boolean(trackedMedia.paused || trackedMedia.ended);
        if (paused && now - lastScanAt >= PAUSED_MS) {
          lastScanAt = now;
          const m = findPrimaryMedia();
          if (m !== trackedMedia) { bindMedia(m); if (m) sendSnapshot(true, false, false, m); return; }
        }
        if (paused && hidden) return;
        sendSnapshot(false, false, false, trackedMedia);
        return;
      }
      if (hidden && !urlChanged && now - lastScanAt < PAUSED_MS) return;
      lastScanAt = now;
      const m = findPrimaryMedia();
      if (m !== trackedMedia) { bindMedia(m); if (m) { sendSnapshot(true, false, false, m); return; } }
      sendSnapshot(false, false, false, m);
    } catch (_) {
      if (!chrome?.runtime?.id) teardown();
    }
  }, PLAYING_MS);

  document.addEventListener("visibilitychange", onVisibilityChange);
  bindMedia(findPrimaryMedia());
  sendSnapshot(true, true, true, trackedMedia);
})();
