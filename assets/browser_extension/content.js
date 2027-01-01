// Wacisland 网页媒体与页内歌词采集内容脚本（低频节流、完全静默）
(() => {
  "use strict";

  const PLAYING_INTERVAL_MS = 650;
  const PAUSED_HEARTBEAT_MS = 5000;
  const IMMEDIATE_COOLDOWN_MS = 120;
  const MAX_CHAPTERS = 64;
  const MAX_LYRICS = 200;

  let trackedMedia = null;
  let lastSendAt = 0;
  let lastUrl = location.href;
  let lastTrackKey = "";
  let observedLyricsTrack = "";
  let observedLyricsMap = new Map();
  let lastActiveLyricText = "";

  function cleanText(raw, maxLen) {
    if (!raw || typeof raw !== "string") return "";
    const s = raw.replace(/\s+/g, " ").trim();
    return s.length > maxLen ? s.slice(0, maxLen) : s;
  }

  function parseClockToSeconds(text) {
    if (!text || typeof text !== "string") return NaN;
    const m = text.trim().match(/^(?:(\d{1,2}):)?(\d{1,2}):(\d{2}(?:\.\d+)?)$/);
    if (!m) return NaN;
    const h = m[1] ? Number(m[1]) : 0;
    const min = Number(m[2]);
    const sec = Number(m[3]);
    if (!Number.isFinite(h) || !Number.isFinite(min) || !Number.isFinite(sec)) return NaN;
    return h * 3600 + min * 60 + sec;
  }

  function parseTimeAttr(val) {
    if (val == null || val === "") return NaN;
    const num = Number(val);
    if (Number.isFinite(num) && num >= 0) {
      // 超过 36000 视为毫秒时间戳，转换为秒
      return num > 36000 ? num / 1000 : num;
    }
    return parseClockToSeconds(String(val));
  }

  function isMusicHost(host) {
    return (
      host === "music.youtube.com" ||
      host === "open.spotify.com" ||
      host === "music.163.com" ||
      host === "music.apple.com" ||
      host === "y.qq.com"
    );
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
          const link = document.querySelector("ytmusic-player-bar a[href*='v=']");
          if (link) {
            const href = link.getAttribute("href") || "";
            const lm = href.match(/[?&]v=([A-Za-z0-9_-]{11})/);
            if (lm) return lm[1];
          }
        }
        return null;
      }
      if (host === "www.bilibili.com") {
        const m = url.pathname.match(/\/video\/(BV[0-9A-Za-z]+|av\d+)/i);
        if (m) {
          const p = url.searchParams.get("p");
          return p && p !== "1" ? `${m[1]}_p${p}` : m[1];
        }
        return null;
      }
    } catch (_) {}
    return null;
  }

  function collectMediaElements() {
    const list = Array.from(document.querySelectorAll("video, audio"));
    // 网易云音乐网页版部分视图位于同源 iframe#g_iframe 内
    try {
      const frame = document.getElementById("g_iframe");
      if (frame && frame.contentDocument) {
        list.push(...frame.contentDocument.querySelectorAll("video, audio"));
      }
    } catch (_) {}
    return list;
  }

  function findPrimaryMedia() {
    const els = collectMediaElements();
    if (!els.length) return null;

    let best = null;
    let bestScore = -1;
    for (const el of els) {
      let score = 0;
      const hasDur = Number.isFinite(el.duration) && el.duration > 0;
      const playing = !el.paused && !el.ended && el.readyState >= 2;
      if (playing) score += 100;
      if (hasDur) score += 20;
      if (el.currentSrc || el.src) score += 10;
      if (el.tagName === "VIDEO" && el.videoWidth > 0) score += 5;
      if (score > bestScore) {
        bestScore = score;
        best = el;
      }
    }
    return best;
  }

  function detectAd(host, title) {
    if (host === "www.youtube.com" || host === "m.youtube.com" || host === "music.youtube.com") {
      return Boolean(
        document.querySelector(
          ".html5-video-player.ad-showing, .html5-video-player.ad-interrupting, .ytp-ad-player-overlay, .ytp-ad-player-overlay-layout"
        )
      );
    }
    if (host === "open.spotify.com") {
      if (document.querySelector('[data-testid="context-item-info-ad-title"]')) return true;
      return title === "Advertisement";
    }
    return false;
  }

  function extractTitleAndArtist(host) {
    let title = "";
    let artist = "";

    try {
      const meta = navigator.mediaSession && navigator.mediaSession.metadata;
      if (meta) {
        title = cleanText(meta.title, 200);
        artist = cleanText(meta.artist, 200);
      }
    } catch (_) {}

    if (!title) {
      const selectors =
        host === "music.youtube.com"
          ? ["ytmusic-player-bar .title"]
          : host === "www.youtube.com" || host === "m.youtube.com"
          ? ["ytd-watch-metadata h1 yt-formatted-string", "#title h1 yt-formatted-string"]
          : host === "www.bilibili.com"
          ? ["h1.video-title"]
          : host === "open.spotify.com"
          ? ['[data-testid="context-item-link"]']
          : host === "music.163.com"
          ? [".m-playbar .words .name"]
          : host === "y.qq.com"
          ? [".player_music__info a", ".song_info__name a"]
          : [];

      for (const sel of selectors) {
        const el = document.querySelector(sel);
        if (el && el.textContent) {
          title = cleanText(el.textContent, 200);
          if (title) break;
        }
      }
    }

    if (!artist) {
      const selectors =
        host === "music.youtube.com"
          ? ["ytmusic-player-bar .byline"]
          : host === "www.youtube.com" || host === "m.youtube.com"
          ? ["#upload-info ytd-channel-name a", "ytd-video-owner-renderer #channel-name a"]
          : host === "www.bilibili.com"
          ? [".up-name", ".staff-name"]
          : host === "open.spotify.com"
          ? ['[data-testid="context-item-info-subtitles"]']
          : host === "music.163.com"
          ? [".m-playbar .words .by span"]
          : host === "y.qq.com"
          ? [".song_info__singer a", ".player_music__info .singer_name"]
          : [];

      for (const sel of selectors) {
        const el = document.querySelector(sel);
        if (el && el.textContent) {
          artist = cleanText(el.textContent, 200);
          if (artist) break;
        }
      }
    }

    if (!title) {
      title = cleanText(
        (document.title || "").replace(/\s*[-–|]\s*(YouTube Music|YouTube|bilibili|哔哩哔哩|Spotify|网易云音乐|Apple Music|QQ音乐).*$/i, ""),
        200
      );
    }

    return { title, artist };
  }

  function extractDomPlaybackFallback(host) {
    let currentTime = NaN;
    let duration = NaN;
    let paused = true;

    if (host === "open.spotify.com") {
      const posEl = document.querySelector('[data-testid="playback-position"]');
      const durEl = document.querySelector('[data-testid="playback-duration"]');
      const btnEl = document.querySelector('[data-testid="control-button-playpause"]');
      if (posEl) currentTime = parseClockToSeconds(posEl.textContent || "");
      if (durEl) duration = parseClockToSeconds(durEl.textContent || "");
      if (btnEl) {
        const label = (btnEl.getAttribute("aria-label") || "").toLowerCase();
        paused = !(label.includes("pause") || label.includes("暂停") || label.includes("暫停"));
      }
    } else if (host === "music.163.com") {
      const timeEl = document.querySelector(".m-playbar .j-flag.time");
      if (timeEl && timeEl.textContent) {
        const parts = timeEl.textContent.split("/");
        if (parts.length === 2) {
          currentTime = parseClockToSeconds(parts[0]);
          duration = parseClockToSeconds(parts[1]);
        }
      }
      const playBtn = document.querySelector(".m-playbar .ply");
      if (playBtn) {
        paused = !playBtn.classList.contains("pas");
      }
    }

    return { currentTime, duration, paused };
  }

  function extractChapters(host) {
    const chapters = [];
    try {
      if (host === "www.youtube.com" || host === "m.youtube.com") {
        const items = document.querySelectorAll("ytd-macro-markers-list-item-renderer");
        for (const item of items) {
          if (chapters.length >= MAX_CHAPTERS) break;
          const timeEl = item.querySelector("#time");
          const titleEl = item.querySelector("h4");
          if (!timeEl || !titleEl) continue;
          const t = parseClockToSeconds(timeEl.textContent || "");
          const label = cleanText(titleEl.textContent, 120);
          if (Number.isFinite(t) && t >= 0 && label) {
            chapters.push([Number(t.toFixed(3)), label]);
          }
        }
      } else if (host === "www.bilibili.com") {
        const items = document.querySelectorAll(".bpx-player-ctrl-viewpoint-item");
        for (const item of items) {
          if (chapters.length >= MAX_CHAPTERS) break;
          const t = parseTimeAttr(item.getAttribute("data-from") || item.getAttribute("data-time"));
          const label = cleanText(item.textContent, 120);
          if (Number.isFinite(t) && t >= 0 && label) {
            chapters.push([Number(t.toFixed(3)), label]);
          }
        }
      }
    } catch (_) {}
    return chapters;
  }

  function recordObservedActiveLyric(trackKey, currentTime, text) {
    if (!trackKey || !Number.isFinite(currentTime) || currentTime < 0) return;
    const clean = cleanText(text, 160);
    if (!clean) return;
    if (observedLyricsTrack !== trackKey) {
      observedLyricsTrack = trackKey;
      observedLyricsMap = new Map();
      lastActiveLyricText = "";
    }
    if (clean === lastActiveLyricText) return;
    lastActiveLyricText = clean;
    if (observedLyricsMap.size < MAX_LYRICS) {
      const key = `${Math.round(currentTime * 10)}:${clean}`;
      if (!observedLyricsMap.has(key)) {
        observedLyricsMap.set(key, [Number(currentTime.toFixed(3)), clean]);
      }
    }
  }

  function extractPageLyrics(host, trackKey, currentTime) {
    if (observedLyricsTrack !== trackKey) {
      observedLyricsTrack = trackKey;
      observedLyricsMap = new Map();
      lastActiveLyricText = "";
    }

    const lines = [];
    try {
      if (host === "music.163.com") {
        const nodes = document.querySelectorAll(".listlyric p[data-time], .m-lyric p[data-time]");
        for (const p of nodes) {
          if (lines.length >= MAX_LYRICS) break;
          const t = parseTimeAttr(p.getAttribute("data-time"));
          const txt = cleanText(p.textContent, 160);
          if (Number.isFinite(t) && t >= 0 && txt) {
            lines.push([Number(t.toFixed(3)), txt]);
          }
        }
        if (lines.length) return lines;
        const active = document.querySelector(".listlyric p.z-sel");
        if (active) recordObservedActiveLyric(trackKey, currentTime, active.textContent || "");
      } else if (host === "open.spotify.com") {
        const nodes = document.querySelectorAll('[data-testid="fullscreen-lyric"]');
        for (const node of nodes) {
          if (lines.length >= MAX_LYRICS) break;
          const t = parseTimeAttr(
            node.getAttribute("data-time") || node.getAttribute("data-start-time")
          );
          const txt = cleanText(node.textContent, 160);
          if (Number.isFinite(t) && t >= 0 && txt) {
            lines.push([Number(t.toFixed(3)), txt]);
          }
        }
        if (lines.length) return lines;
        const active = document.querySelector(
          '[data-testid="fullscreen-lyric"][data-active="true"], [data-testid="fullscreen-lyric"][aria-current="true"]'
        );
        if (active) recordObservedActiveLyric(trackKey, currentTime, active.textContent || "");
      } else if (host === "music.youtube.com") {
        const synced = document.querySelectorAll(
          "ytmusic-tab-renderer [data-time], ytmusic-tab-renderer [data-start-time]"
        );
        for (const node of synced) {
          if (lines.length >= MAX_LYRICS) break;
          const t = parseTimeAttr(
            node.getAttribute("data-time") || node.getAttribute("data-start-time")
          );
          const txt = cleanText(node.textContent, 160);
          if (Number.isFinite(t) && t >= 0 && txt) {
            lines.push([Number(t.toFixed(3)), txt]);
          }
        }
        if (lines.length) return lines;
      } else if (host === "music.apple.com") {
        const nodes = document.querySelectorAll("[data-start-time], .lyrics-line[data-time]");
        for (const node of nodes) {
          if (lines.length >= MAX_LYRICS) break;
          const t = parseTimeAttr(
            node.getAttribute("data-start-time") || node.getAttribute("data-time")
          );
          const txt = cleanText(node.textContent, 160);
          if (Number.isFinite(t) && t >= 0 && txt) {
            lines.push([Number(t.toFixed(3)), txt]);
          }
        }
        if (lines.length) return lines;
        const active = document.querySelector(".lyrics-line--active, [class*='lyric'][aria-current='true']");
        if (active) recordObservedActiveLyric(trackKey, currentTime, active.textContent || "");
      } else if (host === "y.qq.com") {
        const nodes = document.querySelectorAll(".song_info__lyric_inner p[data-time]");
        for (const p of nodes) {
          if (lines.length >= MAX_LYRICS) break;
          const t = parseTimeAttr(p.getAttribute("data-time"));
          const txt = cleanText(p.textContent, 160);
          if (Number.isFinite(t) && t >= 0 && txt) {
            lines.push([Number(t.toFixed(3)), txt]);
          }
        }
        if (lines.length) return lines;
        const active = document.querySelector(".song_info__lyric_inner p.on");
        if (active) recordObservedActiveLyric(trackKey, currentTime, active.textContent || "");
      }
    } catch (_) {}

    if (observedLyricsMap.size > 0) {
      return Array.from(observedLyricsMap.values()).sort((a, b) => a[0] - b[0]);
    }
    return lines;
  }

  function buildSnapshot() {
    const host = location.hostname || "";
    const media = findPrimaryMedia();
    const fallback = extractDomPlaybackFallback(host);

    const hasMediaTime = media && Number.isFinite(media.currentTime);
    const hasFallbackTime = Number.isFinite(fallback.currentTime);
    if (!media && !hasFallbackTime) {
      return null;
    }

    const currentTime = hasMediaTime
      ? Math.max(0, media.currentTime)
      : hasFallbackTime
      ? Math.max(0, fallback.currentTime)
      : 0;
    const duration =
      media && Number.isFinite(media.duration) && media.duration > 0
        ? media.duration
        : Number.isFinite(fallback.duration) && fallback.duration > 0
        ? fallback.duration
        : 0;
    const playbackRate =
      media && Number.isFinite(media.playbackRate) && media.playbackRate > 0
        ? media.playbackRate
        : 1.0;
    const paused = media ? Boolean(media.paused || media.ended) : fallback.paused;

    const { title, artist } = extractTitleAndArtist(host);
    const videoId = extractVideoId(host);
    const isAd = detectAd(host, title);
    const trackKey = `${host}|${videoId || ""}|${title}|${artist}`;

    return {
      url: location.href,
      videoId,
      domain: host,
      isMusicSite: isMusicHost(host),
      title,
      artist,
      currentTime: Number(currentTime.toFixed(3)),
      duration: Number(duration.toFixed(3)),
      playbackRate: Number(playbackRate.toFixed(3)),
      paused,
      isAd,
      chapters: extractChapters(host),
      pageLyrics: extractPageLyrics(host, trackKey, currentTime),
    };
  }

  function sendSnapshot(force) {
    try {
      if (!chrome || !chrome.runtime || !chrome.runtime.id) return;
      const now = Date.now();
      const snapshot = buildSnapshot();
      if (!snapshot) return;

      const trackKey = `${snapshot.videoId || ""}|${snapshot.title}|${snapshot.artist}`;
      const trackChanged = trackKey !== lastTrackKey;
      const urlChanged = location.href !== lastUrl;

      if (!force && !trackChanged && !urlChanged) {
        const minGap = snapshot.paused ? PAUSED_HEARTBEAT_MS : PLAYING_INTERVAL_MS;
        if (now - lastSendAt < minGap) return;
        if (snapshot.paused && document.visibilityState !== "visible") return;
      } else if (now - lastSendAt < IMMEDIATE_COOLDOWN_MS && !trackChanged && !urlChanged) {
        return;
      }

      lastSendAt = now;
      lastUrl = location.href;
      lastTrackKey = trackKey;

      chrome.runtime.sendMessage(
        { type: "wacisland_bridge_event", payload: snapshot },
        () => {
          // 读取 lastError 防止浏览器输出 Unchecked runtime.lastError
          void chrome.runtime.lastError;
        }
      );
    } catch (_) {}
  }

  function onMediaEvent() {
    sendSnapshot(true);
  }

  function bindMedia(el) {
    if (trackedMedia === el) return;
    if (trackedMedia) {
      for (const ev of ["play", "pause", "seeked", "ratechange", "loadedmetadata", "durationchange", "emptied"]) {
        trackedMedia.removeEventListener(ev, onMediaEvent);
      }
    }
    trackedMedia = el;
    if (trackedMedia) {
      for (const ev of ["play", "pause", "seeked", "ratechange", "loadedmetadata", "durationchange", "emptied"]) {
        trackedMedia.addEventListener(ev, onMediaEvent, { passive: true });
      }
    }
  }

  // 主低频心跳循环：同时负责检测 SPA 切歌与新媒体节点挂载
  setInterval(() => {
    try {
      const media = findPrimaryMedia();
      if (media !== trackedMedia) {
        bindMedia(media);
        if (media) sendSnapshot(true);
      }
      sendSnapshot(false);
    } catch (_) {}
  }, PLAYING_INTERVAL_MS);

  document.addEventListener("visibilitychange", () => {
    if (document.visibilityState === "visible") {
      sendSnapshot(true);
    }
  });

  bindMedia(findPrimaryMedia());
  sendSnapshot(true);
})();
