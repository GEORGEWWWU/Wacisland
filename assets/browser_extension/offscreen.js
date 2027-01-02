// Wacisland 单标签页纯净音频分析离屏脚本（直通输出不静音，10Hz 计算与 Rust 口径一致的人声特征）
(() => {
  "use strict";

  const FRAME_MS = 100, FLUSH_EVERY = 4, FFT_SIZE = 2048;
  let audioCtx = null, mediaStream = null, timerId = null, activeTabId = null, batch = [];
  let captureGen = 0, sampleTickFn = null;

  function notifyStartResult(tabId, ok, error = "") {
    if (tabId == null) return;
    try {
      chrome.runtime.sendMessage({ type: "wacisland_tab_audio_started", tabId, ok, error }, () => {
        void chrome.runtime.lastError;
      });
    } catch (_) {}
  }

  async function stopCapture() {
    captureGen += 1;
    if (timerId) { clearInterval(timerId); timerId = null; }
    sampleTickFn = null;
    batch = [];
    activeTabId = null;
    const stream = mediaStream;
    mediaStream = null;
    if (stream) {
      try { stream.getTracks().forEach((t) => t.stop()); } catch (_) {}
    }
    const ctx = audioCtx;
    audioCtx = null;
    if (ctx) {
      try { await ctx.close(); } catch (_) {}
    }
  }

  function flushBatch() {
    if (!batch.length || activeTabId == null) return;
    const frames = batch;
    batch = [];
    try {
      chrome.runtime.sendMessage({ type: "wacisland_tab_vocal_frames", tabId: activeTabId, frames }, () => {
        void chrome.runtime.lastError;
      });
    } catch (_) {}
  }

  async function startCapture(tabId, streamId) {
    await stopCapture();
    const gen = ++captureGen;
    activeTabId = tabId;
    let stream = null, ctx = null;
    try {
      stream = await navigator.mediaDevices.getUserMedia({
        audio: {
          mandatory: {
            chromeMediaSource: "tab",
            chromeMediaSourceId: streamId,
          },
        },
        video: false,
      });
      if (gen !== captureGen) {
        try { stream.getTracks().forEach((t) => t.stop()); } catch (_) {}
        return;
      }
      ctx = new AudioContext();
      if (ctx.state === "suspended") await ctx.resume().catch(() => {});
      if (gen !== captureGen) {
        try { stream.getTracks().forEach((t) => t.stop()); } catch (_) {}
        try { await ctx.close(); } catch (_) {}
        return;
      }
      const src = ctx.createMediaStreamSource(stream);
      // 直通系统输出保证网页正常发声、绝不静音
      src.connect(ctx.destination);

      const splitter = ctx.createChannelSplitter(2);
      const anL = ctx.createAnalyser(), anR = ctx.createAnalyser(), anMono = ctx.createAnalyser();
      anL.fftSize = FFT_SIZE; anR.fftSize = FFT_SIZE; anMono.fftSize = FFT_SIZE;
      anMono.smoothingTimeConstant = 0.0;
      src.connect(splitter);
      splitter.connect(anL, 0);
      splitter.connect(anR, 1);
      src.connect(anMono);

      const timeL = new Float32Array(FFT_SIZE);
      const timeR = new Float32Array(FFT_SIZE);
      const freqDb = new Float32Array(anMono.frequencyBinCount);
      const binHz = ctx.sampleRate / FFT_SIZE;
      // 频段范围严格对齐 Rust compute_vocal_spectral_features：300-3400Hz / 80-11000Hz
      const fullLo = Math.max(1, Math.min(freqDb.length - 1, Math.floor(80 / binHz)));
      const fullHi = Math.max(fullLo + 1, Math.min(freqDb.length, Math.ceil(11000 / binHz)));
      const bLo = Math.max(fullLo, Math.min(freqDb.length - 1, Math.floor(300 / binHz)));
      const bHi = Math.max(bLo + 1, Math.min(fullHi, Math.ceil(3400 / binHz)));

      mediaStream = stream;
      audioCtx = ctx;
      stream.getTracks().forEach((t) => {
        t.addEventListener("ended", () => {
          if (gen === captureGen && activeTabId === tabId) {
            void stopCapture();
            notifyStartResult(tabId, false, "track_ended");
          }
        }, { once: true });
      });

      sampleTickFn = () => {
        try {
          anL.getFloatTimeDomainData(timeL);
          anR.getFloatTimeDomainData(timeR);
          anMono.getFloatFrequencyData(freqDb);

          // rms 使用 mid 通道，与 Rust VocalAccumulator 口径一致
          let midSq = 0, sideSq = 0;
          for (let i = 0; i < FFT_SIZE; i++) {
            const l = timeL[i], r = timeR[i];
            const m = 0.5 * (l + r), s = 0.5 * (l - r);
            midSq += m * m;
            sideSq += s * s;
          }
          const rms = Math.sqrt(midSq / FFT_SIZE);
          const midSide = midSq + sideSq > 1e-10 ? midSq / (midSq + sideSq) : 0.5;

          let totalP = 0, vocalP = 0, logSum = 0, vocalCnt = 0;
          for (let b = fullLo; b < fullHi; b++) {
            const db = freqDb[b];
            const p = Number.isFinite(db) && db > -120 ? Math.pow(10, db / 10) : 1e-12;
            totalP += p;
            if (b >= bLo && b < bHi) {
              vocalP += p;
              logSum += Math.log(Math.max(p, 1e-12));
              vocalCnt++;
            }
          }
          const vocalRatio = totalP > 1e-12 ? Math.min(1, Math.max(0, vocalP / totalP)) : 0;
          const arith = vocalCnt > 0 ? Math.max(vocalP / vocalCnt, 1e-12) : 1e-12;
          const flatness = vocalCnt > 0 ? Math.min(1, Math.max(0, Math.exp(logSum / vocalCnt) / arith)) : 1;

          batch.push([
            Date.now(),
            Number(rms.toFixed(4)),
            Number(vocalRatio.toFixed(4)),
            Number(midSide.toFixed(4)),
            Number(flatness.toFixed(4)),
          ]);
          if (batch.length >= FLUSH_EVERY) flushBatch();
        } catch (_) {}
      };
      timerId = setInterval(sampleTickFn, FRAME_MS);
      notifyStartResult(tabId, true);
    } catch (err) {
      if (gen === captureGen) {
        await stopCapture();
        notifyStartResult(tabId, false, err ? String(err.message || err) : "capture_failed");
      } else {
        if (stream) { try { stream.getTracks().forEach((t) => t.stop()); } catch (_) {} }
        if (ctx) { try { await ctx.close(); } catch (_) {} }
      }
    }
  }

  chrome.runtime.onMessage.addListener((msg, _sender, sendResponse) => {
    if (msg?.target !== "wacisland_offscreen") return;
    if (msg.type === "start_tab_audio" && msg.streamId && msg.tabId != null) {
      void startCapture(msg.tabId, msg.streamId);
    } else if (msg.type === "pause_tab_audio") {
      // 仅停止采集定时器，保持 AudioContext 直通以免用户恢复播放时断音
      if (timerId) { clearInterval(timerId); timerId = null; }
      batch = [];
    } else if (msg.type === "resume_tab_audio") {
      batch = [];
      if (!timerId && sampleTickFn && audioCtx) {
        if (audioCtx.state === "suspended") void audioCtx.resume().catch(() => {});
        timerId = setInterval(sampleTickFn, FRAME_MS);
      }
    } else if (msg.type === "stop_tab_audio") {
      // 等待 MediaStreamTrack 与 AudioContext 彻底释放后再回复，避免强关 offscreen 导致崩溃
      void stopCapture().finally(() => {
        try { sendResponse({ ok: true }); } catch (_) {}
      });
      return true;
    }
  });
})();
