<p align="center">
  <img src="assets/wacisland.svg" width="96" height="96" alt="Wacisland Logo" />
</p>

<h1 align="center">Wacisland</h1>

<p align="center">
  <strong>极致性能 · 极低内存占用 · 全 GPU 硬件加速的 Windows 11 原生灵动岛</strong>
</p>

<p align="center">
  Pure Rust · Direct3D 11 · Direct2D 1.3 · DirectWrite · Windows.UI.Composition · WinRT SMTC
</p>

---

## ✨ 设计理念与演进

**Wacisland** 延续了 **极致性能、极低内存占用** 的核心理念，彻底告别 WebView 内存膨胀与 CPU 软件渲染卡顿：

| 世代 | 技术架构 | 渲染方式 | 实时背景模糊 & 液态玻璃 | 形态过渡模糊 | 内存占用定位 |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **WebView 世代 (NSD)** | Tauri / WebView2 + Vue | Chromium GPU | CSS `backdrop-filter` | CSS `filter: blur()` | ~200–250 MB |
| **C# + Skia 世代 (NPS)** | .NET + SkiaSharp | CPU 软件渲染为主 | 亚克力受限、液态玻璃难实现 | 无原生层模糊过渡 | ~30–80 MB |
| **Wacisland (Rust 原生)** | **Pure Rust + D3D11 + D2D 1.3 + WinRT Composition** | **100% GPU 硬件加速** | **原生动态圆角裁剪真桌面模糊 + 液态玻璃折射高光** | **GPU `CLSID_D2D1GaussianBlur` 丝滑模糊过渡** | **极低空载内存 + 关窗彻底释放** |

---

## 🚀 核心特性

### 1. 两种纯净无边框无阴影 GPU 材质
- **实体纯色 (Solid)**：极简纯净纯色填充，无外阴影、无描边边框，零桌面背景合成开销。
- **亚克力磨砂 (Acrylic)**：基于 `Windows.UI.Composition` `HostBackdropBrush`（自定义 `IGraphicsEffectD2D1Interop` 高斯模糊 + 饱和度，零 Win2D 依赖），通过 `CompositionRoundedRectangleGeometry` 实时动态圆角裁剪紧跟弹簧变形每一帧。

### 2. 原生高刷无上限 + 性能模式开关
- **默认无帧率上限**：通过 DXGI 硬件 VSync（`Present(1, 0)`）直接贴合显示器原生刷新率（60 / 120 / 144 / 165 / 240 Hz），无 Win32 16ms 定时器上限与抖动；静止无动画时自动阻塞休眠（0% CPU/GPU）。
- **性能模式开关**：一键开启节能降帧（~30 FPS）并跳过离屏模糊，兼顾低配本与续航。
- 展开 / 收起及切歌瞬间启用硬件级 Direct2D `CLSID_D2D1GaussianBlur` 离屏高斯模糊过渡，静止即释放离屏表面。

### 3. 完整 SMTC 媒体控制 + WASAPI 实时音频频谱
- 零 `tokio` 依赖的独立原生 WinRT SMTC 监听线程，完美适配 **网易云音乐、QQ 音乐、Spotify、Apple Music、Edge / Chrome 网页媒体** 等播放器。
- **WASAPI 系统音频回环真频谱**：独立 256 KB 栈线程 + 零分配 256 点 Radix-2 FFT 实时采样 4 个对数频段（低音/中低/人声/高频），无锁原子传递给渲染线程，音频暂停或隐藏时自动停止捕获休眠（0% 空载 CPU）。
- **全链路日志与崩溃捕获**：所有关键系统事件、Rust Panic 与 Win32 SEH 异常实时写入同目录 `logs/wacisland.log`（超 2 MB 自动轮转）。

### 4. 现代 Fluent 2 玻璃设置中心（按需加载）
- 内置原生 Windows 11 实时亚克力玻璃背景与自研 Fluent 2 组件库（可视化材质预览卡片、平滑开关、精度滑块与数值胶囊、分段选择器、实时内存与 GPU 硬件监控面板）。
- 全站采用 Direct2D 1.3 原生硬件 **SVG 矢量图标**，任意 DPI 缩放均锐利清晰。
- **零常驻开销**：关闭设置窗口时立即销毁 HWND 与 DXGI SwapChain 并回收工作集内存。

---

## 🎮 交互操作

| 操作 | 行为 |
| :--- | :--- |
| 鼠标悬停 / 点击灵动岛 | 丝滑展开 / 收起灵动岛（可在设置中切换「悬停展开」或「点击展开」） |
| 点击 / 拖拽展开态进度条 | 实时跳转媒体播放进度 |
| 右键点击灵动岛或托盘图标 | 打开快捷菜单（切换材质、展开/收起、暂时隐藏、打开设置、退出） |
| 左键点击系统托盘图标 | 打开或前置 **Wacisland 设置** 窗口 |

---

## 📦 便携运行与配置

Wacisland 为**单文件便携版**，直接运行 `Wacisland.exe` 即可，无需安装任何运行库（Windows 10 1903+ / Windows 11 原生支持）。

- 配置文件自动保存为同目录下的 `wacisland.json`，随拷随走，不写入系统盘。
- 命令行参数：`Wacisland.exe --settings` 可在启动时直接打开设置窗口。

---

## 🛠️ 从源码构建

### 环境要求
- Windows 10 / 11 (x64)
- Rust 工具链 (`x86_64-pc-windows-msvc`)
- Visual Studio Build Tools (MSVC + Windows 10/11 SDK)

### 编译 Release 便携版

```powershell
cargo build --release
```

编译产物位于 `target\release\Wacisland.exe`（`build.rs` 会自动生成多分辨率 `assets/wacisland.ico` 并嵌入图标与 PerMonitorV2 DPI 清单）。

---

## 📄 架构目录

```text
Wacisland/
├── build.rs                 # 生成多分辨率品牌 .ico 并嵌入 Win32 资源与 DPI 清单
├── assets/
│   ├── wacisland.svg        # 品牌矢量图标
│   └── wacisland.ico        # 多分辨率 Windows 图标 (16..256px)
└── src/
    ├── main.rs              # 单实例互斥锁、Win32 消息循环、窗口调度与内存回收
    ├── config.rs            # 便携 JSON 配置持久化
    ├── physics.rs           # 弹簧物理求解器与缓动工具
    ├── smtc.rs              # 原生 WinRT SMTC 媒体监听、进度插值与封面读取
    ├── tray.rs              # 系统托盘图标与右键菜单
    ├── gfx/
    │   ├── mod.rs           # D3D11 + DXGI + Direct2D 1.3 + DirectWrite + WIC 引擎
    │   ├── backdrop.rs      # Windows.UI.Composition HostBackdropBrush + 零 Win2D 模糊图
    │   └── svg.rs           # Direct2D 1.3 原生 GPU SVG 图标渲染缓存
    ├── island/
    │   ├── mod.rs           # 顶置动态穿透胶囊窗口、悬停/点击/拖拽状态机
    │   └── renderer.rs      # 液态玻璃 / 亚克力 / 曜黑材质、GPU 高斯模糊过渡与媒体视图
    └── settings/
        ├── components.rs    # Fluent 2 现代 GPU 组件库（卡片、滑块、开关、材质预览）
        └── mod.rs           # 按需销毁的现代设置窗口与实时硬件/内存遥测
```

## 📜 License

MIT
