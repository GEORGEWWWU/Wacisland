<div align="center">

<br />

<img src="https://github.com/GEORGEWWWU/Wacisland/blob/main/assets/wacisland.svg" width="92" height="92" alt="Wacisland Logo" />

# Wacisland

<p><b>简体中文</b> · <a href="README.md">English</a></p>

**第三代 Windows 原生灵动岛 · 纯 Rust · 原生 GPU 渲染 · 单文件便携**

将媒体播控、双行歌词、九大灵动组件、系统与微信通知以及离线小雨助手融于屏幕顶部。<br />
液态玻璃、实时桌面亚克力与实体纯色，完全由 Windows 原生图形管线驱动。

<p>
  <a href="https://github.com/GEORGEWWWU/Wacisland/releases/latest"><img src="https://img.shields.io/github/v/release/GEORGEWWWU/Wacisland?style=flat-square&amp;color=18181B&amp;label=release" alt="Release" /></a>
  <img src="https://img.shields.io/badge/Windows-10%20%7C%2011%20x64-0078D4?style=flat-square" alt="Windows 10 / 11 x64" />
  <img src="https://img.shields.io/badge/Rust-D3D11%20%2B%20D2D1.3%20%2B%20HLSL-10B981?style=flat-square" alt="Pure Rust + D3D11 + D2D 1.3 + HLSL" />
  <img src="https://img.shields.io/badge/size-1.82%20MiB-6366F1?style=flat-square" alt="1.82 MiB" />
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-52525B?style=flat-square" alt="MIT License" /></a>
</p>

<p>
  <a href="https://github.com/GEORGEWWWU/Wacisland/releases/latest/download/Wacisland-Windows-amd64.exe"><img src="https://img.shields.io/badge/下载便携版-Windows%20x64-18181B?style=for-the-badge&amp;logo=windows&amp;logoColor=white" alt="下载 Windows x64 便携版" /></a>
  <a href="XiaoyuAPI.md"><img src="https://img.shields.io/badge/小雨助手-文档与插件接口-3F3F46?style=for-the-badge" alt="小雨助手文档与插件接口" /></a>
</p>

<p>
  <a href="#features">核心特性</a> ·
  <a href="#modes">形态与组件</a> ·
  <a href="#architecture">渲染架构</a> ·
  <a href="#benchmarks">工程指标</a> ·
  <a href="#quickstart">快速开始</a> ·
  <a href="#build-source">源码构建</a> ·
  <a href="#credits">开发者</a>
</p>

<br />

<img width="3840" height="2160" alt="Wacisland v1.0.0 Overview" src="https://github.com/user-attachments/assets/49cb94b5-8df8-4753-925f-1a2bdcf8a579" />

</div>

---

<a name="features"></a>

## 核心特性

<table>
  <tr>
    <td width="50%" valign="top">
      <h3>原生三材质与亚克力设置</h3>
      <p>支持<b>液态玻璃</b>（DXGI 桌面复制 + HLSL 折射高光）、<b>实时桌面亚克力</b>与<b>实体纯色</b>，均支持独立边框与透明度调节。设置窗口全版本支持 Win10 / Win11 实时亚克力，首开呈现小雨骨骼打招呼与 45° 扫光启动动画，关窗即释放 GPU 交换链资源。</p>
    </td>
    <td width="50%" valign="top">
      <h3>媒体播控、频谱与双行歌词</h3>
      <p>基于原生 Windows SMTC 实时同步播放状态与进度，支持手动指定源与浏览器标签精准跳转；WASAPI 回环采样与 2048 点 FFT 驱动五段频谱；多源歌词匹配支持逐字卡拉 OK、双行翻译与时间轴偏移微调。</p>
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <h3>九大可编排灵动组件</h3>
      <p>覆盖 AI Agent 额度监控、时钟计时、原生 OLE 文件中转站、实时天气、系统资源、实时网速、日历日程、外设电量与剪贴板历史。支持自由启停与拖拽排序，全量 DirectWrite 真实测宽。</p>
    </td>
    <td width="50%" valign="top">
      <h3>系统通知、微信提醒与全局感知</h3>
      <p>接管系统 Toast 并支持桌面应用 <code>CustomActivator</code> COM 精准跳转；内置<b>零注入合规微信新消息毫秒级提醒</b>（兼容 3.x / 4.0）；支持输入法、音量、亮度、大小写锁定、蓝牙 / 2.4G 外设、USB、网络与电源瞬态胶囊。</p>
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <h3>小雨助手（离线情境伙伴）</h3>
      <p>纯本地规则驱动，无 AI 模型与额外后台线程。内置三节点浮空骨骼、15 种表情与逐字波浪字幕，复用天气、资源、网络与时段快照提供自然问候与播报，并预留 <code>DecisionProvider</code> 插件接口。详见 <a href="XiaoyuAPI.md">小雨助手技术文档</a>。</p>
    </td>
    <td width="50%" valign="top">
      <h3>交互定制、多屏适配与自更新</h3>
      <p>独立调节展开 / 收起触发方式、延迟与弹簧物理参数；胶囊外点击穿透，支持多显示器定位、全屏自动隐藏、100%–250% DPI 缩放以及 GitHub Release 自动检查与静默回滚更新。</p>
    </td>
  </tr>
</table>

---

<a name="modes"></a>

## 形态与组件

| 形态 | 显示与交互 |
| --- | --- |
| **媒体常态 / 歌词态** | 封面、歌名、五段实时频谱或单 / 双行滚动歌词，胶囊宽度随内容自适应伸缩。 |
| **媒体展开态** | 完整封面、曲目、歌手、来源与进度条；支持播控、拖动定位与跳转至来源应用或浏览器标签。 |
| **功能组件翼 / 面板** | 顶栏紧凑展示已启用的组件入口，悬停、点击或拖入文件自动展开对应交互面板。 |
| **通知与系统感知** | 系统 Toast（含彗星流光动效）、微信新消息提醒，以及音量 / 亮度 / 输入法 / 外设 / 电源等瞬态胶囊。 |
| **待机与小雨助手** | 支持小雨助手、日期时间、空白胶囊待机或按设置自动隐藏；展开可直达设置或听取情境播报。 |

<details>
<summary>展开查看全部九大内置功能组件</summary>

| 组件 | 核心能力 |
| --- | --- |
| **Agent 监控** | 自动识别 Antigravity、Codex、Claude Code、WorkBuddy、Cursor 额度与运行状态。 |
| **时钟计时** | 集成世界时钟、闹钟、秒表、倒计时与番茄钟。 |
| **文件中转站** | 原生 OLE 文件拖入暂存、8 宫格真实系统图标预览与批量拖出。 |
| **实时天气** | 城市定位与全天气 7 支微型 HLSL 立体动效。 |
| **系统资源** | 实时监控 CPU、GPU 与内存占用。 |
| **实时网速** | 上下行吞吐实时采样与紧凑展示。 |
| **日历日程** | 支持 ICS / RRULE 日程解析与提醒。 |
| **外设电量** | 蓝牙与 2.4G 外设电量实时读取。 |
| **剪贴板历史** | 本地剪贴板记录检索，支持按需开启点击直插粘贴。 |

</details>

---

<a name="architecture"></a>

## 第三代渲染架构

| 维度 | WebView / Electron | .NET / Skia | **Wacisland (v1.0.0)** |
| --- | --- | --- | --- |
| **界面引擎** | 浏览器引擎 | 托管运行时与通用绘图库 | **Pure Rust + Direct2D 1.3 + DirectWrite** |
| **图形与合成** | 由浏览器进程管理 | 取决于绘图后端与封装 | **Direct3D 11 + Windows.UI.Composition** |
| **材质与特效** | 依赖宿主窗口与 Web 滤镜 | 依赖系统合成接口封装 | **DXGI DDA + HLSL 液态玻璃 / 原生亚克力 / GPU 模糊** |
| **运行时依赖** | 浏览器内核与大量脚本依赖 | .NET Runtime | **单文件便携，仅 4 个核心 Rust Crate** |

> [!NOTE]
> 硬件模式下，界面绘制、液态玻璃折射、亚克力模糊、Toast 彗星流光与弹簧形态过渡均采用 **100% GPU 硬件加速**。默认跟随桌面刷新率，可开启性能模式降低负载；硬件设备初始化失败时自动回退至 Windows WARP。

---

<a name="benchmarks"></a>

## 工程指标与性能

| 指标 | v1.0.0 实测 | 说明 |
| --- | --- | --- |
| **单文件体积** | **1.82 MiB**（1,913,344 B） | `opt-level = "z"` + `lto = "fat"` + `codegen-units = 1` + `strip = true` + 编译期 HLSL 剥离压缩 |
| **运行时依赖** | **4 个 Crate** | `windows`、`windows-core`、`serde`、`serde_json`（无 WebView，无外部 DLL） |
| **源码规模** | **55 个模块** | 完整渲染管线、7 支天气 HLSL 引擎、9 大组件、OLE 拖放、歌词匹配、通知接管与单测 |
| **自动化验证** | **193 项通过 / 0 失败** | `cargo test --locked --release -- --test-threads=1`（另含 7 项硬件 / 联网手动基准） |

<details>
<summary>展开历史实机性能基准（v0.1.0 早期采样）</summary>

- **v0.1.0 发布版实测**：亚克力媒体常态、网易云音乐播放中、设置窗口关闭、性能模式关闭。Windows 11 25H2 + AMD Radeon RX 5700 XT，约 12 秒采样平均 CPU **2.90%**，私有工作集中位数 **6.57 MiB**。
- **早期 280 Hz 高刷记录**（内存列为进程私有工作集）：

| 场景 | 实测帧率 | CPU | 私有工作集 | GPU |
| --- | ---: | ---: | ---: | ---: |
| 亚克力 · 原生高刷 | 281.3 FPS | 3.12% | 4.21 MB | 7.42% |
| 实体纯色 · 性能模式 | 52.5 FPS | 0.98% | 3.19 MB | 1.15% |
| 亚克力 · 设置窗口开启 | 280.0 FPS | 3.71% | 9.05 MB | 8.33% |

</details>

---

<a name="quickstart"></a>

## 快速开始

1. 从 [GitHub Releases](https://github.com/GEORGEWWWU/Wacisland/releases/latest) 下载 `Wacisland-Windows-amd64.exe`。
2. 在 Windows 10（1903 及以上）或 Windows 11 x64 设备上双击运行，无需安装。
3. 配置文件 `wacisland.json` 与日志 `logs/wacisland.log` 保存在程序同目录；传入 `--settings` 可直接唤起设置窗口。

### 交互一览

| 操作 | 响应 |
| --- | --- |
| 悬停或点击胶囊 | 按设置展开灵动岛或对应组件面板。 |
| 鼠标离开或点击岛外 | 按设置收起灵动岛。 |
| 点击或拖动进度条 | 媒体应用支持定位时跳转播放进度。 |
| 点击通知弹窗 | 跳转至来源应用（支持 `CustomActivator` 精准激活与微信窗口唤醒）。 |
| 左键点击托盘图标 | 打开或聚焦设置窗口。 |
| 右键点击灵动岛或托盘图标 | 打开快捷菜单。 |

<details>
<summary>常用功能与配置说明</summary>

- **自动隐藏与待机**：在「媒体与待机 → 自动隐藏操作」中可选择「切换至待机」「暂停媒体后隐藏」或「无媒体时隐藏」。
- **微信新消息提醒**：开启系统通知接管后自动生效，全程不注入进程、不读取内存与聊天内容，通过系统窗口闪烁与音频会话事件毫秒级触发提醒。
- **剪贴板点击直插**：在「通用设置」中按需开启「点击剪贴板条目后自动粘贴」（默认关闭），开启后点击条目自动写入并粘贴到上一个活动窗口。
- **小雨助手**：默认启用，亦可在「媒体与待机 → 待机显示内容」中切换；开启「实时天气」并定位后可在问候中播报本地天气与提醒。完整机制与插件扩展接口请参阅 [XiaoyuAPI.md](XiaoyuAPI.md)。
- **自动检查更新**：默认随启动检查 GitHub Release，可在「通用设置」中关闭或手动检查；下载遵循 Windows 系统代理，安装失败自动回滚旧版。

</details>

<details>
<summary>系统感知提示预览命令（PowerShell）</summary>

先启动 Wacisland，再在项目目录中执行以下命令发送预览提示（仅展示效果，不修改系统状态）：

```powershell
$app = '.\dist\Wacisland-Windows-amd64.exe'
& $app --preview-system input '微信输入法'
& $app --preview-system volume 65
& $app --preview-system mute
& $app --preview-system brightness 75
& $app --preview-system caps-on
& $app --preview-system caps-off
& $app --preview-system bt-in 'AirPods Pro'
& $app --preview-system bt-out 'AirPods Pro'
& $app --preview-system usb-in '我的U盘 (E:)'
& $app --preview-system usb-out '我的U盘 (E:)'
& $app --preview-system network-on '家庭 Wi-Fi'
& $app --preview-system network-off '家庭 Wi-Fi'
& $app --preview-power charging 82
& $app --preview-power unplugged 68
& $app --preview-power low 15
# 每隔 4 秒依次预览全部提示
.\scripts\Test-SystemNotices.ps1 -Kind all
```

系统监听基于 Core Audio 音量回调、`RegisterPowerSettingNotification` 亮度通知、低级键盘大小写事件、蓝牙 / 2.4G 设备变更回调、NLM 网络事件、Win32 卷设备广播与前台线程 TSF / 键盘接口，无常驻轮询线程。

</details>

---

<a name="build-source"></a>

## 源码构建

环境要求：Rust MSVC 工具链（`x86_64-pc-windows-msvc`）、Visual Studio Build Tools（C++ 工作负载）与 Windows SDK。

```powershell
git clone https://github.com/GEORGEWWWU/Wacisland.git
cd Wacisland
cargo build --release --locked
```

构建产物位于 `target\release\Wacisland.exe`。运行完整 Release 单元测试：

```powershell
cargo test --locked --release -- --test-threads=1
```

<details>
<summary>一键打包发布（scripts/package.ps1）</summary>

执行「预检 → 构建 → PE 与体积校验 → 备份旧产物 → 原子替换 → 校验和与构建清单」完整发布流程：

```powershell
powershell -ExecutionPolicy Bypass -File scripts\package.ps1
```

| 参数 | 作用 |
| --- | --- |
| `-Clean` | 仅清理本 crate 产物，保留依赖缓存 |
| `-Zip` | 额外生成 `Wacisland-v<版本>-Windows-amd64.zip` |
| `-SmokeTest` | 启动 5 秒并校验 GPU 初始化日志与私有工作集 |
| `-SkipBuild` | 跳过编译，仅校验与整理已有产物 |
| `-KeepBackups <n>` | 历史回滚副本保留数量，默认 3（0 为全部清理） |

</details>

<details>
<summary>源码与文档目录导航</summary>

| 路径 | 职责 |
| --- | --- |
| [XiaoyuAPI.md](XiaoyuAPI.md) | 小雨助手功能说明、渲染架构与预留插件扩展接口文档 |
| [src/main.rs](src/main.rs) | 单实例、主消息循环、ShellHook 与 GPU 设备恢复 |
| [src/gfx](src/gfx) | D3D11、Direct2D 1.3、DirectWrite、液态玻璃 / 彗星流光 HLSL 着色器与 SVG 图标 |
| [src/island](src/island) | 灵动岛布局、渲染、侧翼组件与命中区域裁剪 |
| [src/widgets.rs](src/widgets.rs) | 功能组件汇总渲染与资源 / 网速遥测 |
| [src/smtc.rs](src/smtc.rs) · [src/audio.rs](src/audio.rs) | SMTC 媒体会话、播控与 WASAPI FFT 频谱采集 |
| [src/lyrics](src/lyrics) | 多源歌词抓取、LRC / 逐字解析、打分匹配与缓存 |
| [src/toast.rs](src/toast.rs) | 系统 Toast 监听、`CustomActivator` 跳转与微信零注入提醒 |
| [src/settings](src/settings) · [src/tray.rs](src/tray.rs) | 亚克力设置窗口、启动动画、搜索、输入法光标跟随与托盘菜单 |
| [src/xiaoyu](src/xiaoyu) | 小雨助手离线情境决策、骨骼动作、表情与渲染 |
| [src/drop.rs](src/drop.rs) · [src/file_relay.rs](src/file_relay.rs) · [src/ai_monitor.rs](src/ai_monitor.rs) · [src/clock.rs](src/clock.rs) | 原生 OLE 文件拖入 / 拖出、文件中转站 8 宫格、多平台 Agent 监控与时钟计时 |
| [src/weather.rs](src/weather.rs) · [src/weather_vfx](src/weather_vfx) · [src/calendar.rs](src/calendar.rs) · [src/battery.rs](src/battery.rs) · [src/clipboard.rs](src/clipboard.rs) | 天气定位、全天气 7 支微型 HLSL 动效、ICS 日程、蓝牙 / 2.4G 外设电量与本地剪贴板历史 |
| [src/system_events.rs](src/system_events.rs) · [src/power.rs](src/power.rs) · [src/desktop.rs](src/desktop.rs) · [src/display.rs](src/display.rs) | 系统感知提示、电源事件、全屏检测与多显示器适配 |
| [src/update](src/update) | GitHub Release 检查、代理下载、自更新弹窗与安全回滚 |
| [src/config.rs](src/config.rs) · [src/logger.rs](src/logger.rs) · [src/physics.rs](src/physics.rs) · [build.rs](build.rs) | 配置持久化、日志轮转、弹簧物理与着色器 / 资源构建 |

</details>

---

<a name="credits"></a>

## 致谢

- [BetterLyrics](https://github.com/jayfunc/BetterLyrics) —— 歌词检索与匹配思路参考
- [Lyricify Lyrics Helper](https://github.com/WXRIW/Lyricify-Lyrics-Helper) —— 在线歌词搜索、解密与解析能力

---

## 开发者与许可

<div align="center">

由 **Ryenryen** 独立设计与开发，采用 MIT 许可。

<p>
  <a href="https://georgewu.top"><img src="https://img.shields.io/badge/个人主页-georgewu.top-18181B?style=flat-square&amp;logo=googlechrome&amp;logoColor=white" alt="个人主页" /></a>
  <a href="https://blog.georgewu.top"><img src="https://img.shields.io/badge/个人博客-blog.georgewu.top-3F3F46?style=flat-square&amp;logo=rss&amp;logoColor=white" alt="个人博客" /></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-52525B?style=flat-square" alt="MIT License" /></a>
</p>

如果 Wacisland 对你有帮助，欢迎在 GitHub 点亮 [Star](https://github.com/GEORGEWWWU/Wacisland)。

</div>
