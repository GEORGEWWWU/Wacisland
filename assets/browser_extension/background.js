// Wacisland 本地桥接后台脚本：支持点击图标锁定单标签页与纯净音频捕抓，转发至 127.0.0.1
const BRIDGE_URL = "http://127.0.0.1:__WACISLAND_PORT__/event";
const BRIDGE_TOKEN = "__WACISLAND_TOKEN__";
const FETCH_TIMEOUT_MS = 1200, BASE_BACKOFF_MS = 1000, MAX_BACKOFF_MS = 30000, ACTIVE_TAB_HOLD_MS = 3000;
const MAX_QUEUED_FRAMES = 32, AUDIO_SETTLE_DROP_MS = 450, BUFFER_SETTLE_DROP_MS = 250;
const MAX_PENDING_ACTIONS = 8, PAUSE_SLEEP_MS = 10000, TAB_AUDIO_START_TIMEOUT_MS = 4000;
const SESSION_KEY = "wacisland_bridge_state";

let backoffMs = 0, nextRetryAt = 0, inFlight = false, pendingPayload = null, pendingActions = [];
let activePlayingTabId = null, lastPlayingAt = 0;
let pinnedTabId = null, tabAudioActive = false, queuedFrames = [], audioDropUntilMs = 0;
let pinnedTabPaused = false, pinnedPausedSince = 0, offscreenTimerPaused = false, pinStartGen = 0;
let restorePromise = null, pinOpChain = Promise.resolve();
const tabTrackState = new Map();

function discardStaleTabAudio(dropMs = AUDIO_SETTLE_DROP_MS) {
  queuedFrames = [];
  if (pendingPayload?.vocalFrames) delete pendingPayload.vocalFrames;
  if (dropMs > 0) audioDropUntilMs = Math.max(audioDropUntilMs, Date.now() + dropMs);
}

function runPinOp(fn) {
  const next = pinOpChain.then(fn, fn);
  pinOpChain = next.catch(() => {});
  return next;
}

function resetBackoff() {
  backoffMs = 0;
  nextRetryAt = 0;
}

function failBackoff() {
  backoffMs = backoffMs ? Math.min(backoffMs * 2, MAX_BACKOFF_MS) : BASE_BACKOFF_MS;
  nextRetryAt = Date.now() + backoffMs;
  // 仅丢弃普通心跳，绝不销毁 pendingActions 中的 unpin/tab_removed 控制事件
  pendingPayload = null;
}

function enqueueAction(payload) {
  if (pendingActions.length >= MAX_PENDING_ACTIONS) {
    pendingActions.shift();
  }
  pendingActions.push(payload);
}

function sendOffscreenTimerControl(type) {
  try {
    chrome.runtime.sendMessage({ target: "wacisland_offscreen", type }, () => {
      void chrome.runtime.lastError;
    });
  } catch (_) {}
}

function saveState() {
  try {
    chrome.storage?.session?.set({ [SESSION_KEY]: { pinnedTabId, tabAudioActive } });
  } catch (_) {}
}

function ensureStateRestored() {
  if (!restorePromise) {
    restorePromise = (async () => {
      try {
        const res = await chrome.storage?.session?.get(SESSION_KEY);
        const saved = res?.[SESSION_KEY];
        if (saved && typeof saved === "object") {
          pinnedTabId = typeof saved.pinnedTabId === "number" ? saved.pinnedTabId : null;
          tabAudioActive = Boolean(saved.tabAudioActive) && pinnedTabId !== null;
        }
        // 若 offscreen 文档已被回收，自愈回退为仅锁定模式；否则补亮 ON 徽章
        if (tabAudioActive) {
          if (!(await chrome.offscreen?.hasDocument?.())) {
            tabAudioActive = false;
            if (pinnedTabId !== null) {
              await setBadge(pinnedTabId, "PIN", "#2563eb");
            }
            saveState();
          } else if (pinnedTabId !== null) {
            await setBadge(pinnedTabId, "ON", "#16a34a");
          }
        }
      } catch (_) {}
    })();
  }
  return restorePromise;
}

async function postSnapshot(payload) {
  if (payload.action) {
    // 控制事件始终先入独立队列，不被普通心跳覆盖且不受单次退避销毁
    if (inFlight || Date.now() < nextRetryAt) {
      enqueueAction(payload);
      return;
    }
  } else {
    if (Date.now() < nextRetryAt) return;
    if (inFlight) {
      // 仅在连续播放同曲且未 seek/缓冲时合并未发出的音频帧，防止把旧位置残帧拼到新位置
      const canMergeAudio =
        pendingPayload &&
        !payload.seeking &&
        !payload.paused &&
        !payload.buffering &&
        payload.seekSeq === pendingPayload.seekSeq &&
        payload.videoId === pendingPayload.videoId &&
        payload.title === pendingPayload.title;
      if (canMergeAudio && pendingPayload.vocalFrames?.length) {
        payload.vocalFrames = payload.vocalFrames?.length
          ? pendingPayload.vocalFrames.concat(payload.vocalFrames).slice(-MAX_QUEUED_FRAMES)
          : pendingPayload.vocalFrames;
      }
      // 保留尚未发出的页内歌词快照
      if (!payload.pageLyrics && pendingPayload?.pageLyrics) {
        payload.pageLyrics = pendingPayload.pageLyrics;
      }
      pendingPayload = payload;
      return;
    }
  }
  inFlight = true;
  let current = payload;
  try {
    while (current && Date.now() >= nextRetryAt) {
      const ctrl = new AbortController();
      const timer = setTimeout(() => { try { ctrl.abort(); } catch (_) {} }, FETCH_TIMEOUT_MS);
      try {
        const res = await fetch(BRIDGE_URL, {
          method: "POST",
          headers: { "Content-Type": "application/json", "X-Wacisland-Token": BRIDGE_TOKEN },
          body: JSON.stringify(current),
          signal: ctrl.signal,
          cache: "no-store",
        });
        if (res?.ok) {
          resetBackoff();
        } else {
          if (current.action) pendingActions.unshift(current);
          failBackoff(); break;
        }
      } catch (_) {
        if (current.action) pendingActions.unshift(current);
        failBackoff(); break;
      } finally {
        clearTimeout(timer);
      }
      if (pendingActions.length) {
        current = pendingActions.shift();
      } else {
        current = pendingPayload;
        pendingPayload = null;
      }
    }
  } finally {
    inFlight = false;
  }
}

async function notifyRustAction(action, tabId) {
  resetBackoff();
  const payload = { action };
  if (tabId != null) payload.tabId = tabId;
  await postSnapshot(payload);
}

async function ensureOffscreen() {
  if (await chrome.offscreen?.hasDocument?.()) return true;
  try {
    await chrome.offscreen.createDocument({
      url: "offscreen.html",
      reasons: ["USER_MEDIA"],
      justification: "Analyze single-tab audio envelope for local Wacisland lyrics alignment",
    });
    return true;
  } catch (_) {
    return false;
  }
}

async function stopTabAudio() {
  tabAudioActive = false;
  queuedFrames = [];
  audioDropUntilMs = 0;
  pinnedTabPaused = false;
  pinnedPausedSince = 0;
  offscreenTimerPaused = false;
  saveState();
  let hasDoc = false;
  try {
    hasDoc = Boolean(await chrome.offscreen?.hasDocument?.());
  } catch (_) {}
  if (!hasDoc) return;
  // 先等待 offscreen 释放音轨与 AudioContext（附 300ms 超时兜底），再关闭离屏文档
  await new Promise((resolve) => {
    let settled = false;
    const done = () => {
      if (!settled) { settled = true; clearTimeout(timer); resolve(); }
    };
    const timer = setTimeout(done, 300);
    try {
      chrome.runtime.sendMessage({ target: "wacisland_offscreen", type: "stop_tab_audio" }, () => {
        void chrome.runtime.lastError;
        done();
      });
    } catch (_) {
      done();
    }
  });
  try {
    if (await chrome.offscreen?.hasDocument?.()) {
      await chrome.offscreen.closeDocument();
    }
  } catch (_) {}
}

async function setBadge(tabId, text, color) {
  try {
    await chrome.action.setBadgeText({ tabId, text });
    if (color) await chrome.action.setBadgeBackgroundColor({ tabId, color });
  } catch (_) {}
}

async function setTitle(tabId, title) {
  try {
    await chrome.action.setTitle({ tabId, title });
  } catch (_) {}
}

async function unpinCurrentTab(action = "unpin") {
  const prev = pinnedTabId;
  pinnedTabId = null;
  await stopTabAudio();
  if (prev !== null) {
    await setBadge(prev, "", "#16a34a");
    await setTitle(prev, "Wacisland：点击锁定/解锁当前音乐标签页与纯净音频");
    await notifyRustAction(action, prev);
  }
}

async function pinTabWithAudio(tabId) {
  resetBackoff();
  if (pinnedTabId !== null && pinnedTabId !== tabId) {
    await unpinCurrentTab("unpin");
  }
  pinnedTabId = tabId;
  tabAudioActive = false;
  queuedFrames = [];
  audioDropUntilMs = 0;
  pinnedTabPaused = false;
  pinnedPausedSince = 0;
  offscreenTimerPaused = false;
  const startGen = ++pinStartGen;
  saveState();
  // 先显示 PIN，等待 offscreen 实际采集成效确认后再切至 ON
  await setBadge(tabId, "PIN", "#2563eb");
  await setTitle(tabId, "Wacisland：已锁定标签页，正在启动单页纯净音频…");
  let dispatchOk = false;
  try {
    if (chrome.tabCapture?.getMediaStreamId && await ensureOffscreen()) {
      const streamId = await chrome.tabCapture.getMediaStreamId({ targetTabId: tabId });
      if (streamId) {
        chrome.runtime.sendMessage({ target: "wacisland_offscreen", type: "start_tab_audio", tabId, streamId }, () => {
          void chrome.runtime.lastError;
        });
        dispatchOk = true;
      }
    }
  } catch (_) {}
  if (!dispatchOk) {
    await setTitle(tabId, "Wacisland：已锁定标签页（单页音频启动失败，回退系统音频）");
  } else {
    // 4s 启动超时回退提示，防止 offscreen 静默失败一直停在“正在启动…”
    setTimeout(() => {
      if (pinStartGen === startGen && pinnedTabId === tabId && !tabAudioActive) {
        void setTitle(tabId, "Wacisland：单页音频启动超时，已回退系统音频");
      }
    }, TAB_AUDIO_START_TIMEOUT_MS);
  }
  try {
    chrome.tabs.sendMessage(tabId, { type: "wacisland_force_sync" }, () => { void chrome.runtime.lastError; });
  } catch (_) {}
}

chrome.action?.onClicked.addListener((tab) => {
  const tabId = tab?.id;
  if (tabId == null) return;
  void runPinOp(async () => {
    await ensureStateRestored();
    resetBackoff();
    if (pinnedTabId === tabId) {
      await unpinCurrentTab("unpin");
    } else {
      await pinTabWithAudio(tabId);
    }
  });
});

chrome.tabs?.onRemoved.addListener(async (tabId) => {
  await ensureStateRestored();
  const tracked = tabTrackState.delete(tabId) || tabId === activePlayingTabId;
  if (tabId === pinnedTabId) {
    await runPinOp(async () => {
      if (tabId === pinnedTabId) await unpinCurrentTab("tab_removed");
    });
  } else if (tracked) {
    if (tabId === activePlayingTabId) activePlayingTabId = null;
    await notifyRustAction("tab_removed", tabId);
  }
});

chrome.runtime.onMessage.addListener((msg, sender) => {
  void (async () => {
    try {
      await ensureStateRestored();
      if (msg?.type === "wacisland_tab_audio_started") {
        if (pinnedTabId !== null && msg.tabId === pinnedTabId) {
          tabAudioActive = Boolean(msg.ok);
          saveState();
          if (tabAudioActive) {
            await setBadge(pinnedTabId, "ON", "#16a34a");
            await setTitle(pinnedTabId, "Wacisland：已锁定单标签页与纯净音频（点击解锁）");
          } else {
            await setBadge(pinnedTabId, "PIN", "#2563eb");
            await setTitle(pinnedTabId, "Wacisland：单页音频采集失败，已回退系统音频");
            queuedFrames = [];
          }
          try {
            chrome.tabs.sendMessage(pinnedTabId, { type: "wacisland_force_sync" }, () => { void chrome.runtime.lastError; });
          } catch (_) {}
        }
        return;
      }
      if (msg?.type === "wacisland_tab_vocal_frames") {
        if (pinnedTabId !== null && msg.tabId === pinnedTabId && Array.isArray(msg.frames) && msg.frames.length) {
          if (!tabAudioActive) {
            tabAudioActive = true;
            saveState();
            void setBadge(pinnedTabId, "ON", "#16a34a");
          }
          // 锁定分页处于暂停或缓冲期间直接丢弃静音残帧，防止恢复播放时回灌 3.2s 静音
          if (pinnedTabPaused) return;
          const fresh = audioDropUntilMs > 0
            ? msg.frames.filter((f) => Array.isArray(f) && f[0] >= audioDropUntilMs)
            : msg.frames;
          if (fresh.length) {
            queuedFrames = queuedFrames.concat(fresh).slice(-MAX_QUEUED_FRAMES);
          }
        }
        return;
      }
      const payload = msg?.type === "wacisland_bridge_event" ? msg.payload : null;
      if (!payload) return;
      const tabId = sender?.tab?.id ?? null, now = Date.now();

      // 切歌或拖动进度条时立即重置 30s 退避，并识别 seek/切歌边界
      let trackChanged = false, didSeek = Boolean(payload.seeking);
      if (tabId !== null) {
        const tk = `${payload.videoId || ""}|${payload.title || ""}|${payload.artist || ""}`;
        const prev = tabTrackState.get(tabId);
        const curSeek = Number(payload.seekSeq) || 0;
        trackChanged = Boolean(prev && prev.tk !== tk);
        if (prev && curSeek !== prev.seekSeq) didSeek = true;
        if (!prev || trackChanged || didSeek) {
          resetBackoff();
          tabTrackState.set(tabId, { tk, seekSeq: curSeek });
        }
      }

      if (pinnedTabId !== null) {
        if (tabId !== pinnedTabId) return;
        payload.pinned = true;
        payload.hasTabAudio = tabAudioActive;
        if (trackChanged || didSeek) {
          pinnedTabPaused = Boolean(payload.paused || payload.buffering);
          pinnedPausedSince = payload.paused ? now : 0;
          if (!payload.paused && offscreenTimerPaused && tabAudioActive) {
            offscreenTimerPaused = false;
            sendOffscreenTimerControl("resume_tab_audio");
          }
          discardStaleTabAudio(AUDIO_SETTLE_DROP_MS);
        } else if (payload.paused || payload.buffering) {
          pinnedTabPaused = true;
          if (payload.paused) {
            if (!pinnedPausedSince) pinnedPausedSince = now;
            // 持续暂停 > 10s 暂停 offscreen 采集定时器，避免永久阻止 MV3 Service Worker 休眠
            if (tabAudioActive && !offscreenTimerPaused && now - pinnedPausedSince >= PAUSE_SLEEP_MS) {
              offscreenTimerPaused = true;
              sendOffscreenTimerControl("pause_tab_audio");
            }
          }
          discardStaleTabAudio(BUFFER_SETTLE_DROP_MS);
        } else {
          // 从暂停/缓冲恢复播放的边缘：重开 offscreen 定时器并清掉过渡静音残帧
          const resumed = pinnedTabPaused;
          pinnedTabPaused = false;
          pinnedPausedSince = 0;
          if (offscreenTimerPaused && tabAudioActive) {
            offscreenTimerPaused = false;
            sendOffscreenTimerControl("resume_tab_audio");
          }
          if (resumed) {
            discardStaleTabAudio(BUFFER_SETTLE_DROP_MS);
          } else if (tabAudioActive && queuedFrames.length) {
            payload.vocalFrames = queuedFrames;
            queuedFrames = [];
          }
        }
      } else {
        // 未锁定时忽略直播页，避免边看直播边听歌时进度被直播抢占
        if (payload.isLive) return;
        payload.pinned = false;
        payload.hasTabAudio = false;
        if (!payload.paused) {
          activePlayingTabId = tabId;
          lastPlayingAt = now;
        } else if (activePlayingTabId !== null && tabId !== null && tabId !== activePlayingTabId && now - lastPlayingAt < ACTIVE_TAB_HOLD_MS) {
          return;
        }
      }
      if (tabId !== null) payload.tabId = tabId;
      await postSnapshot(payload);
    } catch (_) {}
  })();
});
