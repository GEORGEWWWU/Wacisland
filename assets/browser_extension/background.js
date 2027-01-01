// Wacisland 本地桥接后台脚本：接收内容脚本快照并静默转发至本地 127.0.0.1
const BRIDGE_URL = "http://127.0.0.1:__WACISLAND_PORT__/event";
const BRIDGE_TOKEN = "__WACISLAND_TOKEN__";

const FETCH_TIMEOUT_MS = 1200;
const BASE_BACKOFF_MS = 1000;
const MAX_BACKOFF_MS = 30000;
const ACTIVE_TAB_HOLD_MS = 3000;

let backoffMs = 0;
let nextRetryAt = 0;
let inFlight = false;
let pendingPayload = null;
let activePlayingTabId = null;
let lastPlayingAt = 0;

async function postSnapshot(payload) {
  const now = Date.now();
  if (now < nextRetryAt) {
    return;
  }
  if (inFlight) {
    pendingPayload = payload;
    return;
  }

  inFlight = true;
  let current = payload;

  try {
    while (current) {
      if (Date.now() < nextRetryAt) {
        pendingPayload = null;
        break;
      }

      const controller = new AbortController();
      const timer = setTimeout(() => {
        try {
          controller.abort();
        } catch (_) {}
      }, FETCH_TIMEOUT_MS);

      try {
        const res = await fetch(BRIDGE_URL, {
          method: "POST",
          headers: {
            "Content-Type": "application/json",
            "X-Wacisland-Token": BRIDGE_TOKEN,
          },
          body: JSON.stringify(current),
          signal: controller.signal,
          cache: "no-store",
        });

        if (res && res.ok) {
          backoffMs = 0;
          nextRetryAt = 0;
        } else {
          backoffMs = backoffMs ? Math.min(backoffMs * 2, MAX_BACKOFF_MS) : BASE_BACKOFF_MS;
          nextRetryAt = Date.now() + backoffMs;
          pendingPayload = null;
          break;
        }
      } catch (_) {
        backoffMs = backoffMs ? Math.min(backoffMs * 2, MAX_BACKOFF_MS) : BASE_BACKOFF_MS;
        nextRetryAt = Date.now() + backoffMs;
        pendingPayload = null;
        break;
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

chrome.runtime.onMessage.addListener((msg, sender) => {
  try {
    if (!msg || msg.type !== "wacisland_bridge_event" || !msg.payload) {
      return;
    }

    const payload = msg.payload;
    const tabId = sender && sender.tab ? sender.tab.id : null;
    const now = Date.now();

    // 多标签页并发时优先保留正在播放的标签页，避免后台暂停页覆盖前台播放进度
    if (!payload.paused) {
      activePlayingTabId = tabId;
      lastPlayingAt = now;
    } else if (
      activePlayingTabId !== null &&
      tabId !== null &&
      tabId !== activePlayingTabId &&
      now - lastPlayingAt < ACTIVE_TAB_HOLD_MS
    ) {
      return;
    }

    postSnapshot(payload);
  } catch (_) {}
});
