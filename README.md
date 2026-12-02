<div align="center">

<img src="assets/wacisland.svg" width="88" height="88" alt="Wacisland 图标">

# Wacisland

**第三代 Windows 原生灵动岛**

把正在播放的音乐放在屏幕顶部。亚克力磨砂、实时频谱和展开播控，由 Rust 与 Windows 原生图形管线驱动。

[下载 Windows x64 版](https://github.com/GEORGEWWWU/Wacisland/releases/latest) · [媒体与外观](#媒体与外观) · [实机性能](#实机性能) · [源码构建](#源码构建)

Windows 10 / 11 · 556 KiB 便携版 · MIT

</div>

## 媒体与外观

| 形态 | 显示与操作 |
| --- | --- |
| **媒体常态** | 封面、歌名和五段实时频谱。胶囊随歌名宽度伸缩，受屏幕宽度约束。 |
| **媒体展开态** | 查看曲目、歌手和媒体来源。支持播放、暂停、切歌和拖动进度，具体操作取决于媒体应用。 |
| **待机** | 显示日期和时间，或保留空白胶囊。展开后可直达设置。 |

- **材质与主题**　实时桌面亚克力或实体纯色。灵动岛、设置窗口和托盘菜单共用浅色、深色或跟随系统主题。
- **交互与缩放**　可分别指定展开、收起的触发方式与延迟。胶囊外的区域支持点击穿透。缩放默认跟随屏幕 DPI，也可手动设为 100%–250%。
- **音频与媒体**　通过 Windows SMTC 读取媒体会话。WASAPI 回环采样通过 2048 点 FFT 生成从低到高的五段频谱。

## 第三代渲染架构

| 路线 | 界面与合成 |
| --- | --- |
| WebView / Electron | 采用浏览器引擎构建界面。 |
| .NET / Skia 等桌面方案 | 使用桌面运行时和通用绘图库，硬件加速取决于实现。 |
| **Wacisland** | 使用 Rust、Direct3D 11、Direct2D 1.3、DirectWrite 和 Windows.UI.Composition。硬件模式下，界面绘制、亚克力和形态过渡采用 **100% GPU 硬件加速**的渲染管线。 |

默认渲染节奏跟随桌面刷新率，也可开启性能模式降低负载。硬件设备初始化失败时，程序可回退到 Windows WARP。设置窗口按需创建，关闭时释放窗口和交换链资源。

## 实机性能

**v0.1.0 发布版实测**　亚克力媒体常态、网易云音乐播放中、设置窗口关闭、性能模式关闭。Windows 11 25H2 与 AMD Radeon RX 5700 XT 上，约 12 秒采样的平均 CPU 占用为 **2.90%**，私有工作集中位数为 **6.57 MiB**。

下表为早期构建的基准记录，测试显示器刷新率为 280 Hz。内存列采用进程私有工作集。

| 场景 | 实测帧率 | CPU | 私有工作集 | GPU |
| --- | ---: | ---: | ---: | ---: |
| 亚克力 · 原生高刷 | 281.3 FPS | 3.12% | 4.21 MB | 7.42% |
| 实体纯色 · 性能模式 | 52.5 FPS | 0.98% | 3.19 MB | 1.15% |
| 亚克力 · 设置窗口开启 | 280.0 FPS | 3.71% | 9.05 MB | 8.33% |

完整测试条件和功能验收记录见 [实测报告](TEST_REPORT.md)。

## 快速开始

1. 从 [Releases](https://github.com/GEORGEWWWU/Wacisland/releases/latest) 下载 `Wacisland-Windows-amd64.exe`。
2. 在 Windows 10（1903 或更新版本）或 Windows 11 的 x64 设备上双击运行。程序为单文件便携版。
3. 播放音乐后，可在屏幕顶部查看媒体胶囊。左键点击托盘图标打开设置，右键点击托盘图标或灵动岛打开快捷菜单。

使用 `--settings` 参数可直接打开设置。配置和日志分别保存在程序同目录的 `wacisland.json` 和 `logs/wacisland.log`。

## 源码构建

使用 Rust MSVC 工具链（`x86_64-pc-windows-msvc`）、Visual Studio Build Tools 和 Windows SDK。

```powershell
git clone https://github.com/GEORGEWWWU/Wacisland.git
cd Wacisland
cargo build --release --locked
```

生成文件位于 `target\release\Wacisland.exe`。

<details>
<summary>源码导航</summary>

| 路径 | 职责 |
| --- | --- |
| [src/main.rs](src/main.rs) | 单实例、消息循环和 GPU 设备恢复 |
| [src/gfx](src/gfx) | D3D11、Direct2D、DirectWrite 和亚克力合成 |
| [src/island](src/island) | 形态布局、媒体视图、动画与命中裁剪 |
| [src/smtc.rs](src/smtc.rs) · [src/audio.rs](src/audio.rs) | 媒体会话、播放控制与频谱采集 |
| [src/settings](src/settings) · [src/tray.rs](src/tray.rs) | 设置窗口与托盘菜单 |
| [src/config.rs](src/config.rs) · [src/logger.rs](src/logger.rs) | 配置、日志轮转和崩溃记录 |
| [src/physics.rs](src/physics.rs) · [build.rs](build.rs) | 弹簧运动、应用图标与 Windows 资源 |

</details>

## 开发者与许可

由 **Ryenryen** 独立设计与开发，采用 MIT 许可。

[个人主页](https://georgewu.top) · [博客](https://blog.georgewu.top) · [MIT License](LICENSE)
