// Wacisland 本地桥接后台脚本：支持点击图标锁定单标签页与纯净音频捕抓，转发至 127.0.0.1
const BRIDGE_URL = "http://127.0.0.1:__WACISLAND_PORT__/event";
const BRIDGE_TOKEN = "__WACISLAND_TOKEN__";
const FETCH_TIMEOUT_MS = 1200, BASE_BACKOFF_MS = 1000, MAX_BACKOFF_MS = 30000, ACTIVE_TAB_HOLD_MS = 3000;
const MAX_QUEUED_FRAMES = 32;

let backoffMs = 0, nextRetryAt = 0, inFlight = false, pendingPayload = null;
let activePlayingTabId = null, lastPlayingAt = 0;
let pinnedTabId = null, tabAudioActive = false, queuedFrames = [];

function failBackoff() {
  backoffMs = backoffMs ? Math.min(backoffMs * 2, MAX_BACKOFF_MS) : BASE_BACKOFF_MS;
  nextRetryAt = Date.now() + backoffMs;
  pendingPayload = null;
}

async function postSnapshot(payload) {
  if (Date.now() < nextRetryAt) return;
  if (inFlight) {
    // 合并未发出的单标签页音频帧，避免被最新心跳覆盖丢帧
    if (pendingPayload?.vocalFrames?.length && payload.vocalFrames?.length) {
      payload.vocalFrames = pendingPayload.vocalFrames.concat(payload.vocalFrames).slice(-MAX_QUEUED_FRAMES);
    } else if (pendingPayload?.vocalFrames?.length) {
      payload.vocalFrames = pendingPayload.vocalFrames;
    }
    pendingPayload = payload;
    return;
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
          backoffMs = 0; nextRetryAt = 0;
        } else {
          failBackoff(); break;
        }
      } catch (_) {
        failBackoff(); break;
      } finally {
        clearTimeout(timer);
      }
      current = pendingPayload;
      pendingPayload = null;
    }
  } finally {
    inFlight = false;
  }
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
  try {
    chrome.runtime.sendMessage({ target: "wacisland_offscreen", type: "stop_tab_audio" }, () => {
      void chrome.runtime.lastError;
    });
  } catch (_) {}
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

async function unpinCurrentTab() {
  const prev = pinnedTabId;
  pinnedTabId = null;
  await stopTabAudio();
  if (prev !== null) await setBadge(prev, "", "#16a34a");
}

async function pinTabWithAudio(tabId) {
  if (pinnedTabId !== null && pinnedTabId !== tabId) {
    await unpinCurrentTab();
  }
  pinnedTabId = tabId;
  queuedFrames = [];
  let audioOk = false;
  try {
    if (chrome.tabCapture?.getMediaStreamId && await ensureOffscreen()) {
      const streamId = await chrome.tabCapture.getMediaStreamId({ targetTabId: tabId });
      if (streamId) {
        chrome.runtime.sendMessage({ target: "wacisland_offscreen", type: "start_tab_audio", tabId, streamId }, () => {
          void chrome.runtime.lastError;
        });
        audioOk = true;
      }
    }
  } catch (_) {}
  tabAudioActive = audioOk;
  await setBadge(tabId, audioOk ? "ON" : "PIN", audioOk ? "#16a34a" : "#2563eb");
  try {
    chrome.tabs.sendMessage(tabId, { type: "wacisland_force_sync" }, () => { void chrome.runtime.lastError; });
  } catch (_) {}
}

chrome.action?.onClicked.addListener(async (tab) => {
  const tabId = tab?.id;
  if (tabId == null) return;
  if (pinnedTabId === tabId) {
    await unpinCurrentTab();
  } else {
    await pinTabWithAudio(tabId);
  }
});

chrome.tabs?.onRemoved.addListener((tabId) => {
  if (tabId === pinnedTabId) { void unpinCurrentTab(); }
  if (tabId === activePlayingTabId) { activePlayingTabId = null; }
});

chrome.runtime.onMessage.addListener((msg, sender) => {
  try {
    if (msg?.type === "wacisland_tab_vocal_frames") {
      if (pinnedTabId !== null && msg.tabId === pinnedTabId && Array.isArray(msg.frames) && msg.frames.length) {
        tabAudioActive = true;
        queuedFrames = queuedFrames.concat(msg.frames).slice(-MAX_QUEUED_FRAMES);
      }
      return;
    }
    const payload = msg?.type === "wacisland_bridge_event" ? msg.payload : null;
    if (!payload) return;
    const tabId = sender?.tab?.id ?? null, now = Date.now();

    if (pinnedTabId !== null) {
      if (tabId !== pinnedTabId) return;
      payload.pinned = true;
      payload.hasTabAudio = tabAudioActive;
      if (queuedFrames.length) {
        payload.vocalFrames = queuedFrames;
        queuedFrames = [];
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
    postSnapshot(payload);
  } catch (_) {}
});
