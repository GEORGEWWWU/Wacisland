<div align="center">

<br />

<img src="https://github.com/GEORGEWWWU/Wacisland/blob/main/assets/wacisland.svg" width="92" height="92" alt="Wacisland Logo" />

# Wacisland

<p><b>English</b> · <a href="README_ZH.md">简体中文</a></p>

**Next-Gen Native Dynamic Island for Windows · Pure Rust · GPU-Accelerated · 1.9 MB Single Binary**

Media controls, synced lyrics, 9 modular widgets (including AI Agent quota monitoring), system notifications, and an offline companion — all in a zero-Electron, native Direct3D 11 / Direct2D 1.3 pill.<br />
Liquid Glass refraction, real-time desktop Acrylic, and Solid materials driven directly by the Windows GPU pipeline.

<p>
  <a href="https://github.com/GEORGEWWWU/Wacisland/releases/latest"><img src="https://img.shields.io/github/v/release/GEORGEWWWU/Wacisland?style=flat-square&amp;color=18181B&amp;label=release" alt="Release" /></a>
  <img src="https://img.shields.io/badge/Windows-10%20%7C%2011%20x64-0078D4?style=flat-square" alt="Windows 10 / 11 x64" />
  <img src="https://img.shields.io/badge/Rust-D3D11%20%2B%20D2D1.3%20%2B%20HLSL-10B981?style=flat-square" alt="Pure Rust + D3D11 + D2D 1.3 + HLSL" />
  <img src="https://img.shields.io/badge/size-1.9%20MB-6366F1?style=flat-square" alt="1.9 MB Single Binary" />
  <img src="https://img.shields.io/badge/i18n-EN%20%7C%20%E7%AE%80%20%7C%20%E7%B9%81-0EA5E9?style=flat-square" alt="English, Simplified and Traditional Chinese" />
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-52525B?style=flat-square" alt="MIT License" /></a>
</p>

<p>
  <a href="https://github.com/GEORGEWWWU/Wacisland/releases/latest/download/Wacisland-Windows-amd64.exe"><img src="https://img.shields.io/badge/Download%20Portable-Windows%20x64-18181B?style=for-the-badge&amp;logo=windows&amp;logoColor=white" alt="Download Windows x64 Portable" /></a>
  <a href="XiaoyuAPI.md"><img src="https://img.shields.io/badge/Xiaoyu%20Assistant-Docs%20%26%20API-3F3F46?style=for-the-badge" alt="Xiaoyu Assistant Docs & API" /></a>
</p>

<p>
  <a href="#features">Features</a> ·
  <a href="#widgets">Widgets</a> ·
  <a href="#architecture">Architecture</a> ·
  <a href="#benchmarks">Benchmarks</a> ·
  <a href="#quickstart">Quick Start</a> ·
  <a href="#build-source">Build</a> ·
  <a href="#credits">Credits</a>
</p>

<br />

<img width="3840" height="2160" alt="Wacisland Overview" src="https://github.com/user-attachments/assets/49cb94b5-8df8-4753-925f-1a2bdcf8a579" />

<img width="1220" height="99" alt="0 9 0" src="https://github.com/user-attachments/assets/dd84a1be-205c-4b37-9a55-68f9de422c83" />

<img width="1920" height="1080" alt="Wacisland-0 6 0-功能组件-布局搭配" src="https://github.com/user-attachments/assets/0ad426d8-2f66-41a3-aaf6-945b923812ac" />

<img width="1920" height="1080" alt="Wacisland-0 5 0-Liquid-Glass-Poster" src="https://github.com/user-attachments/assets/7ef7e40b-81d3-4634-94a4-ef0bcd7bd433" />


</div>

---

<a name="features"></a>

## Key Features

<table>
  <tr>
    <td width="50%" valign="top">
      <h3>Liquid Glass, Real-Time Acrylic &amp; Solid</h3>
      <p>Choose between <b>Liquid Glass</b> (DXGI Desktop Duplication + precompiled HLSL Snell refraction &amp; specular highlights), real-time desktop <b>Acrylic</b>, or <b>Solid</b>. Native Win10 / Win11 acrylic settings window releases its GPU swap chain the instant you close it.</p>
    </td>
    <td width="50%" valign="top">
      <h3>SMTC Media, FFT Visualizer &amp; Synced Lyrics</h3>
      <p>Real-time Windows SMTC playback sync with seek bar, manual player pinning, and browser tab jump. WASAPI loopback + 2048-point FFT drives a 5-band spectrum. Multi-source synced lyrics support word-by-word karaoke, dual-line translations, and offset tuning.</p>
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <h3>9 Modular Native Widgets</h3>
      <p>AI Agent quota monitor (Claude Code, Codex, Antigravity, WorkBuddy, Cursor), Clock &amp; Pomodoro, native OLE File Relay, Weather with 7 HLSL shaders, CPU/GPU/RAM monitor, Network speed, ICS Calendar, Bluetooth/2.4G Battery, and Clipboard history.</p>
    </td>
    <td width="50%" valign="top">
      <h3>System Toasts &amp; Hardware Events</h3>
      <p>Intercepts Windows Toasts with comet border glow and <code>CustomActivator</code> jump-to-app support. Instant transient pills for Volume, Brightness, Input Language, Caps Lock, Bluetooth/2.4G peripherals, USB drives, Network, and Power.</p>
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <h3>Xiaoyu Assistant (Offline Companion)</h3>
      <p>100% local rule-driven desktop companion — zero LLM overhead, zero extra threads. Features a 3-node floating skeletal rig, 15 expressions, wave-reveal speech, and a <code>DecisionProvider</code> plugin trait. See <a href="XiaoyuAPI.md">XiaoyuAPI.md</a>.</p>
    </td>
    <td width="50%" valign="top">
      <h3>Native i18n, Multi-Monitor &amp; Auto-Update</h3>
      <p>Auto-detects system language (<b>English</b>, <b>Simplified Chinese</b>, <b>Traditional Chinese</b>). Fullscreen auto-hide, click-through mode, 100%–250% DPI scaling, multi-monitor docking (top/bottom/left/right), and safe GitHub Release self-updates.</p>
    </td>
  </tr>
</table>

---

<a name="widgets"></a>

## Built-in Widgets

| Widget | Capabilities |
| --- | --- |
| **AI Agents** | Auto-detects local Claude Code, Codex, Antigravity, WorkBuddy &amp; Cursor quotas and reset timers — zero manual setup. |
| **Clock &amp; Timer** | World clock (22 cities + DST), alarms, stopwatch with laps, countdown timer, and Pomodoro focus cycle. |
| **File Relay** | Native OLE drag-and-drop staging shelf with real system icons and batch drag-out (move or copy). |
| **Weather** | Open-Meteo (free), QWeather, or OpenWeatherMap with 7 precompiled HLSL live weather scenes. |
| **Resources** | Live CPU, per-core matrix, WDDM GPU, VRAM, and RAM telemetry with sparklines. |
| **Network** | Real-time upload/download speeds, peak tracking, and cumulative session traffic. |
| **Calendar** | Local events + ICS / RRULE subscriptions with countdown alerts and monthly view. |
| **Battery** | System battery plus Bluetooth &amp; 2.4G HID wireless peripherals (mouse, keyboard, headset). |
| **Clipboard** | Local text &amp; image history with smart filtering (links, passcodes, images) and optional click-to-paste. |

---

<a name="architecture"></a>

## Third-Generation Native Architecture

| Dimension | Electron / WebView | .NET / Skia | **Wacisland** |
| --- | --- | --- | --- |
| **UI Engine** | Bundled browser engine | Managed runtime | **Pure Rust + Direct2D 1.3 + DirectWrite** |
| **Compositing** | Browser process | Wrapper layer | **Direct3D 11 + Windows.UI.Composition** |
| **Glass &amp; Blur** | CSS / backdrop filters | OS wrapper | **DXGI DDA + HLSL Liquid Glass / Native Acrylic** |
| **Footprint** | 150–300 MB RAM, 100+ MB disk | .NET Runtime | **1.9 MB single `.exe`, 4 Rust crates, 0% idle GPU** |

> [!NOTE]
> All rendering — Liquid Glass refraction, Acrylic blur, comet toast borders, weather VFX, and spring morphing — runs **100% on the GPU** at your monitor's native refresh rate (tested up to **280 Hz**), dropping to **0 FPS / 0% GPU** when idle. Includes a Power Saver mode and automatic WARP software fallback.

---

<a name="benchmarks"></a>

## Engineering Metrics

| Metric | Measured | Details |
| --- | --- | --- |
| **Binary Size** | **1.9 MB** (single `.exe`) | `opt-level = "z"`, `lto = "fat"`, `codegen-units = 1`, `strip = true`, precompiled HLSL |
| **Dependencies** | **4 Rust Crates** | `windows`, `windows-core`, `serde`, `serde_json` — zero WebView, zero external DLLs |
| **Automated Tests** | **196 passed / 0 failed** | `cargo test --locked --release -- --test-threads=1` |
| **High-Refresh Perf** | **280+ FPS** | ~4–11 MB private working set; 0.00 MB memory leak over 1,800-frame GPU stress tests |

---

<a name="quickstart"></a>

## Quick Start

1. Download `Wacisland-Windows-amd64.exe` from [GitHub Releases](https://github.com/GEORGEWWWU/Wacisland/releases/latest).
2. Double-click to run on **Windows 10 (1903+)** or **Windows 11 x64** — no installer required.
3. Settings (`wacisland.json`) and logs (`logs/wacisland.log`) stay portable next to the executable. Pass `--settings` to open Settings directly.

| Action | Behavior |
| --- | --- |
| Hover or click pill | Expand media card, widget panel, or Xiaoyu companion |
| Leave or click outside | Collapse pill with spring physics |
| Drag files onto pill | Stage in File Relay; drag out anywhere to move/copy |
| Left-click tray icon | Open or focus Settings |
| Right-click pill or tray | Open native GPU-rendered quick menu |

---

<a name="build-source"></a>

## Build from Source

Requires Rust MSVC toolchain (`x86_64-pc-windows-msvc`), Visual Studio Build Tools (C++ workload), and Windows SDK.

```powershell
git clone https://github.com/GEORGEWWWU/Wacisland.git
cd Wacisland
cargo build --release --locked
cargo test --locked --release -- --test-threads=1
```

---

<a name="credits"></a>

## Acknowledgements

- [BetterLyrics](https://github.com/jayfunc/BetterLyrics) — reference for lyric search and matching ideas
- [Lyricify Lyrics Helper](https://github.com/WXRIW/Lyricify-Lyrics-Helper) — online lyric search, decryption, and parsing capabilities

## Credits &amp; License

<div align="center">

Designed and engineered by **Ryenryen**. Released under the **MIT License**.

<p>
  <a href="https://georgewu.top"><img src="https://img.shields.io/badge/Website-georgewu.top-18181B?style=flat-square&amp;logo=googlechrome&amp;logoColor=white" alt="Website" /></a>
  <a href="https://blog.georgewu.top"><img src="https://img.shields.io/badge/Blog-blog.georgewu.top-3F3F46?style=flat-square&amp;logo=rss&amp;logoColor=white" alt="Blog" /></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-52525B?style=flat-square" alt="MIT License" /></a>
</p>

If Wacisland makes your Windows desktop feel faster and cleaner, consider giving it a [Star](https://github.com/GEORGEWWWU/Wacisland).

</div>
