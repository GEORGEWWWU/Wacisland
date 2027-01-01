// Wacisland 单标签页纯净音频分析离屏脚本（直通输出不静音，10Hz 计算人声特征）
(() => {
  "use strict";

  const FRAME_MS = 100, FLUSH_EVERY = 4, FFT_SIZE = 1024;
  let audioCtx = null, mediaStream = null, timerId = null, activeTabId = null, batch = [];

  function stopCapture() {
    if (timerId) { clearInterval(timerId); timerId = null; }
    batch = [];
    activeTabId = null;
    if (mediaStream) {
      try { mediaStream.getTracks().forEach((t) => t.stop()); } catch (_) {}
      mediaStream = null;
    }
    if (audioCtx) {
      try { audioCtx.close(); } catch (_) {}
      audioCtx = null;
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
    stopCapture();
    activeTabId = tabId;
    try {
      const stream = await navigator.mediaDevices.getUserMedia({
        audio: {
          mandatory: {
            chromeMediaSource: "tab",
            chromeMediaSourceId: streamId,
          },
        },
        video: false,
      });
      const ctx = new AudioContext();
      if (ctx.state === "suspended") await ctx.resume().catch(() => {});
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
      const bLo = Math.max(1, Math.round(300 / binHz));
      const bHi = Math.min(freqDb.length - 1, Math.round(3400 / binHz));

      mediaStream = stream;
      audioCtx = ctx;
      timerId = setInterval(() => {
        try {
          anL.getFloatTimeDomainData(timeL);
          anR.getFloatTimeDomainData(timeR);
          anMono.getFloatFrequencyData(freqDb);

          let sumSq = 0, midSq = 0, sideSq = 0;
          for (let i = 0; i < FFT_SIZE; i++) {
            const l = timeL[i], r = timeR[i];
            sumSq += 0.5 * (l * l + r * r);
            const m = 0.5 * (l + r), s = 0.5 * (l - r);
            midSq += m * m;
            sideSq += s * s;
          }
          const rms = Math.sqrt(sumSq / FFT_SIZE);
          const midSide = midSq + sideSq > 1e-10 ? midSq / (midSq + sideSq) : 0.5;

          let totalP = 0, vocalP = 0, logSum = 0, vocalCnt = 0;
          for (let b = 1; b < freqDb.length; b++) {
            const db = freqDb[b];
            const p = Number.isFinite(db) && db > -120 ? Math.pow(10, db / 10) : 1e-12;
            totalP += p;
            if (b >= bLo && b <= bHi) {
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
      }, FRAME_MS);
    } catch (_) {
      stopCapture();
    }
  }

  chrome.runtime.onMessage.addListener((msg) => {
    if (msg?.target !== "wacisland_offscreen") return;
    if (msg.type === "start_tab_audio" && msg.streamId && msg.tabId != null) {
      startCapture(msg.tabId, msg.streamId);
    } else if (msg.type === "stop_tab_audio") {
      stopCapture();
    }
  });
})();
