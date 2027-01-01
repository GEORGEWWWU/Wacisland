// Wacisland 本地桥接后台脚本：接收内容脚本快照并静默转发至本地 127.0.0.1
const BRIDGE_URL = "http://127.0.0.1:__WACISLAND_PORT__/event";
const BRIDGE_TOKEN = "__WACISLAND_TOKEN__";
const FETCH_TIMEOUT_MS = 1200, BASE_BACKOFF_MS = 1000, MAX_BACKOFF_MS = 30000, ACTIVE_TAB_HOLD_MS = 3000;

let backoffMs = 0, nextRetryAt = 0, inFlight = false, pendingPayload = null;
let activePlayingTabId = null, lastPlayingAt = 0;

function failBackoff() {
  backoffMs = backoffMs ? Math.min(backoffMs * 2, MAX_BACKOFF_MS) : BASE_BACKOFF_MS;
  nextRetryAt = Date.now() + backoffMs;
  pendingPayload = null;
}

async function postSnapshot(payload) {
  if (Date.now() < nextRetryAt) return;
  if (inFlight) { pendingPayload = payload; return; }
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

chrome.runtime.onMessage.addListener((msg, sender) => {
  try {
    const payload = msg?.type === "wacisland_bridge_event" ? msg.payload : null;
    if (!payload) return;
    const tabId = sender?.tab?.id ?? null, now = Date.now();
    // 多标签页并发时优先保留正在播放的标签页，避免后台暂停页覆盖前台进度
    if (!payload.paused) {
      activePlayingTabId = tabId;
      lastPlayingAt = now;
    } else if (activePlayingTabId !== null && tabId !== null && tabId !== activePlayingTabId && now - lastPlayingAt < ACTIVE_TAB_HOLD_MS) {
      return;
    }
    postSnapshot(payload);
  } catch (_) {}
});
