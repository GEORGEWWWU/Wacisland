<div align="center">

<br />

<img src="assets/wacisland.svg" width="96" height="96" alt="Wacisland Logo" />

<h1>Wacisland</h1>

<p>
  <strong>第三代 Windows 原生灵动岛 · 100% GPU 硬件加速 · 556 KB 单文件 · 极致低占用</strong>
</p>

<p>
  基于 <strong>Pure Rust</strong>、<strong>Direct3D 11</strong>、<strong>Direct2D 1.3</strong>、<strong>DirectWrite</strong> 与 <strong>Windows.UI.Composition</strong> 从零构建。<br />
  告别 WebView 内存膨胀与 CPU 软件渲染卡顿，为 Windows 10 / 11 带来媲美原生的灵动岛体验。
</p>

<p>
  <a href="https://github.com/GEORGEWWWU/Wacisland/releases">
    <img src="https://img.shields.io/badge/release-v0.1.0-18181B?style=flat-square&logo=github" alt="Release v0.1.0" />
  </a>
  <img src="https://img.shields.io/badge/platform-Windows%2010%20%7C%2011%20(x64)-0078D4?style=flat-square&logo=windows" alt="Windows 10 / 11" />
  <img src="https://img.shields.io/badge/built%20with-Pure%20Rust-DEA584?style=flat-square&logo=rust&logoColor=white" alt="Pure Rust" />
  <img src="https://img.shields.io/badge/render-100%25%20GPU%20(D3D11%20%2B%20D2D1.3)-10B981?style=flat-square" alt="100% GPU" />
  <img src="https://img.shields.io/badge/size-~556%20KB-6366F1?style=flat-square" alt="556 KB" />
  <img src="https://img.shields.io/badge/RAM-3.19%20MB-0EA5E9?style=flat-square" alt="3.19 MB RAM" />
  <a href="LICENSE">
    <img src="https://img.shields.io/badge/license-MIT-52525B?style=flat-square" alt="MIT License" />
  </a>
</p>

<p>
  <a href="#-第三代灵动岛世代对比">世代对比</a> •
  <a href="#-实机基准测试">实机数据</a> •
  <a href="#-核心特性">核心特性</a> •
  <a href="#-快速开始">快速开始</a> •
  <a href="#-从源码构建">从源码构建</a> •
  <a href="#-开发者与致谢">关于作者</a>
</p>

</div>

---

## ⚡ 第三代灵动岛：世代对比

桌面灵动岛工具经历了从重型浏览器内核、跨平台软件绘制，到今天 **Pure Rust + 系统级 GPU 合成管线** 的三代演进：

| 对比维度 | 第一代：WebView / Electron 方案 | 第二代：.NET / C# + Skia 方案 | **第三代：Wacisland (Pure Rust 原生 GPU)** |
| :--- | :--- | :--- | :--- |
| **底层技术栈** | Electron / Tauri (WebView2) + Vue / React | .NET Runtime + SkiaSharp / WPF | **Pure Rust + Direct3D 11 + Direct2D 1.3 + WinRT Composition** |
| **渲染管线** | Chromium 浏览器进程合成 | CPU 软件光栅化为主 | **100% GPU 硬件加速**（零 WebView、零 .NET、零 Tokio） |
| **实时桌面亚克力** | CSS `backdrop-filter`（高开销） | 亚克力圆角裁剪受限 | **原生 `HostBackdropBrush` 动态圆角实时桌面模糊（Win10/11）** |
| **形态过渡动效** | CSS `filter: blur()` 易掉帧 | 无原生高斯模糊层过渡 | **GPU `CLSID_D2D1GaussianBlur` 离屏丝滑过渡** |
| **刷新率支持** | 受限于浏览器帧调度 | 通常锁定 60 FPS | **无上限原生高刷（DwmFlush 同步 60–280 Hz+）+ 节能模式** |
| **内存占用（常态）** | ~180 – 280 MB | ~35 – 80 MB | **3.19 – 4.21 MB（私有工作集）** |
| **安装包 / 单文件体积** | ~15 – 120 MB（含运行时） | ~20 – 70 MB | **仅 ~556 KB（单文件便携，零运行库依赖）** |

---

## 📊 实机基准测试

> **测试平台**：Windows 11 25H2 (Build 26200) · AMD Radeon RX 5700 XT · 1920×1080 @ **280 Hz** · 网易云音乐 (`cloudmusic.exe`) 播放中  
> **测试产物**：`Wacisland-Windows-amd64.exe`（Release LTO 单文件便携版）

| 运行场景 | 材质 | 帧率模式 | 实测帧率 | 私有工作集 (RAM) | CPU 占用 | GPU 占用 | 说明 |
| :--- | :--- | :--- | ---: | ---: | ---: | ---: | :--- |
| **极致节能** | 实体纯色 | 性能模式 | **52.5 FPS** | **3.19 MB** | **0.98%** | **1.15%** | 适合笔记本续航与极简低负载 |
| **满血高刷** | 亚克力磨砂 | 原生无上限 | **281.3 FPS** | **4.21 MB** | **3.12%** | **7.42%** | 贴合 280 Hz 屏原生 VSync，丝般顺滑 |
| **开启设置中心** | 亚克力磨砂 | 原生无上限 | **280.0 FPS** | **9.05 MB** | **3.71%** | **8.33%** | 关窗即销毁 HWND 与 SwapChain，内存瞬间回落 |
| **暂停 / 待机静息** | 任意 | 自动休眠 | **0 FPS** | **~3.2 MB** | **~0.0%** | **~0.0%** | 自动停采 WASAPI 并进入 `GetMessageW` 阻塞休眠 |

<details>
<summary>查看完整实测报告与稳定性说明</summary>

- 启动稳定 2 秒后及关闭设置窗口时自动执行 `ID2D1Device::ClearResources(0)` + `IDXGIDevice3::Trim()` + `EmptyWorkingSet`。
- 每 5 分钟执行一次轻量 GPU 缓存整理，彻底消除长期挂机 COM 泄漏，支持 24/7 稳定常驻。
- 支持 DXGI 设备丢失（`DXGI_ERROR_DEVICE_REMOVED / RESET`）自动热重建渲染管线。
- 详见 [TEST_REPORT.md](TEST_REPORT.md)。

</details>

---

## ✨ 核心特性

<table>
  <tr>
    <td width="50%" valign="top">
      <h3>🎨 100% GPU 双材质 · Win10 / Win11 原生适配</h3>
      <ul>
        <li><strong>亚克力磨砂 (Acrylic)</strong>：基于 <code>Windows.UI.Composition</code> <code>HostBackdropBrush</code> 与零 Win2D 自定义高斯模糊滤镜，实时圆角裁剪紧跟弹簧变形每一帧；Win10 自动启用 DWM / SWCA 亚克力回退。</li>
        <li><strong>实体纯色 (Solid)</strong>：纯净无阴影无边框填充，零背景合成开销。</li>
        <li><strong>全局统一主题</strong>：支持自动实时跟随 Windows 深色 / 浅色模式，灵动岛、设置中心与自绘托盘菜单同色联动。</li>
      </ul>
    </td>
    <td width="50%" valign="top">
      <h3>🎵 动态无上限媒体胶囊 · 5 段真 FFT 频谱</h3>
      <ul>
        <li><strong>长度无固定自适应</strong>：通过 DirectWrite 实测歌名（及未来歌词）宽度，胶囊与 GPU 画布随内容自由伸缩，短歌名紧凑贴合，长歌名完整呈现。</li>
        <li><strong>2048 点 5 段对数频谱</strong>：WASAPI 系统音频回环 + 直流偏置消除 + 2048 点 Radix-2 FFT，覆盖 <code>20 Hz – 11 kHz</code>，最左最低频、最右最高频，零假动画。</li>
        <li><strong>原生 WinRT SMTC</strong>：无缝兼容网易云音乐、QQ 音乐、Spotify、Apple Music、Edge / Chrome 等主流播放器，支持封面取色与进度条拖拽。</li>
      </ul>
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <h3>🖱️ 零幽灵窗口穿透 · 精细交互定制</h3>
      <ul>
        <li><strong>像素级 <code>SetWindowRgn</code> 命中裁剪</strong>：窗口命中区域严格贴合胶囊圆角轮廓，胶囊外 100% 穿透至底层应用，绝不遮挡下方点击。</li>
        <li><strong>解耦展开与收缩</strong>：自由组合悬停 / 点击展开、离开 / 点击岛外收缩及毫秒级延迟。</li>
        <li><strong>自动 / 手动 DPI 缩放</strong>：默认自动适配屏幕 DPI，也可手动指定 <code>100% – 250%</code> Windows DPI 档位实时无损重绘。</li>
      </ul>
    </td>
    <td width="50%" valign="top">
      <h3>🧩 按需销毁设置中心 · 自绘主题托盘菜单</h3>
      <ul>
        <li><strong>Fluent 2 GPU 设置窗口</strong>：自研单色克制组件库 + Direct2D 1.3 矢量 SVG 图标，每项参数独立一键重置，全局恢复默认提供红色双重确认。</li>
        <li><strong>自绘非阻塞托盘菜单</strong>：彻底告别丑陋的系统原生菜单，采用实时亚克力 + 主题同步 GPU 弹出菜单，失焦即销毁零常驻内存。</li>
        <li><strong>便携零污染</strong>：配置持久化至同目录 <code>wacisland.json</code>，运行日志与崩溃堆栈写入 <code>logs/wacisland.log</code>。</li>
      </ul>
    </td>
  </tr>
</table>

---

## 🎮 交互一览

| 操作 | 响应行为 |
| :--- | :--- |
| **悬停 / 点击灵动岛** | 弹簧物理动画丝滑展开或收起（可在设置中切换展开与收缩触发方式） |
| **点击 / 拖拽展开态进度条** | 实时跳转歌曲播放进度 |
| **右键点击灵动岛或托盘图标** | 唤出 GPU 自绘主题托盘菜单（切材质、展开/收起、性能模式、隐藏、日志、退出） |
| **左键点击系统托盘图标** | 打开或前置 **Wacisland 设置中心** |
| **待机展开态齿轮按钮** | 一键直达设置中心 |

---

## 🚀 快速开始

1. 前往 [Releases](https://github.com/GEORGEWWWU/Wacisland/releases) 页面下载对应平台的便携版单文件：
   - Windows (x64 / amd64)：`Wacisland-Windows-amd64.exe`
2. 双击直接运行，无需安装任何运行库（支持 **Windows 10 1903+** 与 **Windows 11**）。
3. 可选启动参数：`Wacisland-Windows-amd64.exe --settings` 启动时直接打开设置中心。

> **便携特性**：所有设置自动保存在程序同目录的 `wacisland.json`，不写注册表，不污染系统盘，删掉文件夹即彻底卸载。

---

## 🛠️ 从源码构建

### 环境要求

- **操作系统**：Windows 10 / 11 (x64)
- **工具链**：Rust (`x86_64-pc-windows-msvc`) + Visual Studio Build Tools (MSVC & Windows 10/11 SDK)

### 编译命令

```powershell
git clone https://github.com/GEORGEWWWU/Wacisland.git
cd Wacisland
cargo build --release
```

编译完成后，单文件便携产物位于 `target\release\Wacisland.exe`（`build.rs` 会自动生成多分辨率 `assets/wacisland.ico` 并嵌入图标与 PerMonitorV2 DPI 清单）。

<details>
<summary>📂 查看项目源码架构目录</summary>

```text
Wacisland/
├── build.rs                   # 自动生成多分辨率 .ico 并嵌入 Win32 图标资源与 DPI 清单
├── assets/
│   ├── wacisland.svg          # 极简黑白品牌矢量图标
│   └── wacisland.ico          # 多分辨率 Windows 图标 (16..256px)
└── src/
    ├── main.rs                # 强隔离单实例、DwmFlush 无上限主循环、窗口与事件调度
    ├── config.rs              # 便携 JSON 全项配置持久化与参数校验
    ├── audio.rs               # WASAPI 系统音频回环 + 零分配 2048 点 5 段对数 FFT 频谱
    ├── smtc.rs                # 原生 WinRT SMTC 媒体监听、封面提取与进度插值
    ├── physics.rs             # 弹簧物理求解器与缓动数学工具
    ├── logger.rs              # 全链路轮转日志与 Panic / SEH 崩溃捕获
    ├── tray.rs                # 系统托盘图标与自绘 GPU 亚克力主题弹出菜单
    ├── gfx/
    │   ├── mod.rs             # D3D11 + DXGI + Direct2D 1.3 + DirectWrite + WIC 核心引擎
    │   ├── backdrop.rs        # Win10/11 HostBackdropBrush 实时亚克力与 SWCA 回退管线
    │   └── svg.rs             # Direct2D 1.3 原生 GPU SVG 矢量图标缓存
    ├── island/
    │   ├── mod.rs             # 动态画布与 SetWindowRgn 像素级穿透胶囊窗口
    │   └── renderer.rs        # 双材质渲染、高斯模糊形态过渡与动态宽度媒体视图
    └── settings/
        ├── components.rs      # Fluent 2 单色克制 GPU 组件库（卡片/滑块/开关/下拉/按钮）
        └── mod.rs             # 按需销毁的现代设置中心与实时性能监控面板
```

</details>

---

## 👤 开发者与致谢

<div align="center">

由 **Ryenryen** 独立设计与开发

<a href="https://georgewu.top">
  <img src="https://img.shields.io/badge/个人主页-georgewu.top-18181B?style=flat-square&logo=googlechrome&logoColor=white" alt="Homepage" />
</a>
<a href="https://blog.georgewu.top">
  <img src="https://img.shields.io/badge/个人博客-blog.georgewu.top-3F3F46?style=flat-square&logo=rss&logoColor=white" alt="Blog" />
</a>

<br />

基于 [MIT License](LICENSE) 开源 · 如果 Wacisland 对你有帮助，欢迎点亮一颗 ⭐ Star！

</div>
