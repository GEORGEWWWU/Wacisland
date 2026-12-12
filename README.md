<div align="center">

<br />

<img src="https://github.com/GEORGEWWWU/Wacisland/blob/main/assets/wacisland.svg" width="96" height="96" alt="Wacisland 图标" />

# Wacisland

**第三代 Windows 原生灵动岛 · 原生 GPU 渲染 · 单文件便携**

把正在播放的音乐放在屏幕顶部。亚克力磨砂、实时频谱和展开播控，由 Rust 与 Windows 原生图形管线驱动。

<p>
  <a href="https://github.com/GEORGEWWWU/Wacisland/releases/latest"><img src="https://img.shields.io/github/v/release/GEORGEWWWU/Wacisland?style=flat-square&amp;logo=github&amp;color=18181B" alt="最新发行版" /></a>
  <img src="https://img.shields.io/badge/platform-Windows%2010%20%7C%2011%20x64-0078D4?style=flat-square&amp;logo=windows" alt="Windows 10 / 11 x64" />
  <img src="https://img.shields.io/badge/built%20with-Pure%20Rust-DEA584?style=flat-square&amp;logo=rust&amp;logoColor=white" alt="Pure Rust" />
  <img src="https://img.shields.io/badge/render-D3D11%20%2B%20D2D1.3-10B981?style=flat-square" alt="Direct3D 11 + Direct2D 1.3" />
  <img src="https://img.shields.io/badge/v0.2.0-707.5%20KiB-6366F1?style=flat-square" alt="v0.2.0 便携版 707.5 KiB" />
  <a href="#benchmarks"><img src="https://img.shields.io/badge/v0.1.0%20RAM-6.57%20MiB-0EA5E9?style=flat-square" alt="v0.1.0 实测私有工作集中位数 6.57 MiB" /></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-52525B?style=flat-square" alt="MIT License" /></a>
</p>

<p>
  <a href="https://github.com/GEORGEWWWU/Wacisland/releases/latest/download/Wacisland-Windows-amd64.exe"><img src="https://img.shields.io/badge/下载-Windows%20x64-0078D4?style=for-the-badge&amp;logo=windows&amp;logoColor=white" alt="下载 Windows x64 便携版" /></a>
</p>

<p>
  <a href="#features">核心特性</a> •
  <a href="#architecture">世代对比</a> •
  <a href="#benchmarks">实机性能</a> •
  <a href="#quickstart">快速开始</a> •
  <a href="#build-source">源码构建</a> •
  <a href="#credits">开发者</a>
</p>

<img width="1920" height="1080" alt="Wacisland-0 7 0-双行歌词" src="https://github.com/user-attachments/assets/16a4cd92-cab7-4b25-a995-095e8647c0af" />

<img width="1920" height="1080" alt="Wacisland-0 6 0-功能组件-布局搭配" src="https://github.com/user-attachments/assets/2d2e3dba-427e-4807-a9c4-1b43a2b1f393" />

<img width="1920" height="1080" alt="Wacisland-0 5 0-Liquid-Glass-Poster" src="https://github.com/user-attachments/assets/7b5674df-d3bc-42d3-a758-a2137898eaff" />



</div>

---

<a name="features"></a>

## ✨ 核心特性

<table>
  <tr>
    <td width="50%" valign="top">
      <h3>🎨 原生双材质</h3>
      <p>实时桌面亚克力与实体纯色。灵动岛、设置窗口和托盘菜单共用浅色、深色或系统主题。</p>
    </td>
    <td width="50%" valign="top">
      <h3>🎵 媒体与实时频谱</h3>
      <p>通过 Windows SMTC 读取媒体会话。WASAPI 回环采样与 2048 点 FFT 驱动五段实时频谱。</p>
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <h3>🖱️ 交互与缩放</h3>
      <p>分别调节展开和收起方式、延迟与变形回弹。胶囊外点击穿透，支持系统 DPI 与 100%–250% 手动缩放。</p>
    </td>
    <td width="50%" valign="top">
      <h3>🧩 设置与托盘</h3>
      <p>设置窗口按需创建，关闭时释放窗口和交换链资源。托盘菜单可快速切换材质、性能模式与显示状态。</p>
    </td>
  </tr>
</table>

### 媒体形态

| 形态 | 显示与操作 |
| --- | --- |
| **媒体常态** | 封面、歌名和五段实时频谱。胶囊随歌名宽度伸缩，受屏幕宽度约束。 |
| **媒体展开态** | 查看曲目、歌手和媒体来源。支持播放、暂停、切歌和拖动进度，具体操作取决于媒体应用。 |
| **待机** | 显示日期和时间，或保留空白胶囊。展开后可直达设置。 |

### 媒体增强（CDP 数据源）

在「媒体与待机 → 媒体增强」中开启后，可分别连接**网易云音乐（9222）**、**酷狗音乐（12233）**、**哔哩哔哩（9333）** 的本机 CDP 调试端口，**只为这三家客户端补充精确的播放时间轴**（位置 / 时长），并附带 B 站死会话判定。标题、歌手、封面、媒体会话选择、播放控制与歌词来源等其余逻辑完全保持原生 SMTC 行为，其它软件不受影响。

- **自动接管（始终开启、不可关闭）**：检测到网易云 / 哔哩哔哩正在运行但调试端口未开时，自动带 `--remote-debugging-port` 参数重启一次；酷狗没有命令行开关，会在检测到客户端运行时自动弹出一次管理员授权并修补 `libcef.dll`（也可在卡片上手动点「修复」），修复后可复用备份回滚；
- 三个端口刻意分开（9222 / 12233 / 9333），互不冲突；
- B 站附带**死会话判定**：关闭视频后客户端不注销 SMTC 会话时，依据在线 DS-OUS 规则（与 NPS 同源，`api.georgewu.top/nps-dsous/v1/rules`）在数拍内过滤残留会话，并自动回退到缓存或内置规则；
- 「更新数据源」按钮可随时拉取最新规则，失败会保留上一份规则并在卡片上提示；
- 播放控制仍复用系统 SMTC，本功能只读数据，不会改写播放器。

---

<a name="architecture"></a>

## ⚡ 第三代渲染架构

| 维度 | WebView / Electron | .NET / Skia | **Wacisland** |
| --- | --- | --- | --- |
| 界面 | 浏览器引擎 | 桌面运行时与通用绘图库 | **Rust + Direct2D 1.3 + DirectWrite** |
| 绘制与合成 | 由浏览器引擎管理 | 取决于绘图后端和实现 | **Direct3D 11 + Windows.UI.Composition** |
| 桌面模糊与过渡 | 取决于宿主窗口和 Web 技术 | 取决于系统合成和绘图库接入 | **原生亚克力 + GPU 高斯模糊过渡** |

硬件模式下，界面绘制、亚克力和形态过渡采用 **100% GPU 硬件加速**。默认跟随桌面刷新率，可开启性能模式降低负载。硬件设备初始化失败时可回退到 Windows WARP。

---

<a name="benchmarks"></a>

## 📊 实机性能

**v0.1.0 发布版实测**　亚克力媒体常态、网易云音乐播放中、设置窗口关闭、性能模式关闭。Windows 11 25H2 与 AMD Radeon RX 5700 XT 上，约 12 秒采样的平均 CPU 占用为 **2.90%**，私有工作集中位数为 **6.57 MiB**。

<details>
<summary>展开早期高刷基准</summary>

下表为早期构建的基准记录，测试显示器刷新率为 280 Hz。内存列采用进程私有工作集。

| 场景 | 实测帧率 | CPU | 私有工作集 | GPU |
| --- | ---: | ---: | ---: | ---: |
| 亚克力 · 原生高刷 | 281.3 FPS | 3.12% | 4.21 MB | 7.42% |
| 实体纯色 · 性能模式 | 52.5 FPS | 0.98% | 3.19 MB | 1.15% |
| 亚克力 · 设置窗口开启 | 280.0 FPS | 3.71% | 9.05 MB | 8.33% |

</details>

---

<a name="quickstart"></a>

## 🚀 快速开始

1. 从 [Releases](https://github.com/GEORGEWWWU/Wacisland/releases/latest) 下载 `Wacisland-Windows-amd64.exe`。
2. 在 Windows 10（1903 或更新版本）或 Windows 11 的 x64 设备上双击运行。程序为单文件便携版。
3. 播放音乐后，可在屏幕顶部查看媒体胶囊。

使用 `--settings` 参数可直接打开设置。配置和日志分别保存在程序同目录的 `wacisland.json` 和 `logs/wacisland.log`。

在「媒体与待机 → 自动隐藏操作」中，可选择「切换至待机」（默认，无媒体时显示待机内容）、「暂停媒体后隐藏」（暂停、停止或无媒体时隐藏，播放后恢复），或「无媒体时隐藏」（暂停时保留媒体卡片）。旧版待机开关会自动迁移为对应选项。

系统感知提示复用充电、电量提示的胶囊、材质与弹簧动画：切换输入法显示系统名称，音量变化显示扬声器与音量条，USB 存储卷插拔显示卷名和盘符，网络连接变化显示网络名称。启动只建立状态基线，不补报已有设备；拔出和断开时保留之前缓存的名称。连续调整音量更新同一提示，多卷设备和网络切换合并显示。手动隐藏与全屏隐藏仍优先。

小雨助手支持轻量离线情境交互。在「媒体与待机 → 待机显示内容」选择「小雨助手」后，它会在自然聊天时结合已有天气和时段关心你；展开小雨时，可轮换听取当前天气，以及已开启组件提供的资源、网络状态。开启「实时天气」并完成定位后，问候可以带上城市，例如“屯昌正在下雨，带上伞再出门呀~”。天气良好时也会邀请你看看窗外。

小雨只读取灵动岛已经取得的数据，不新增天气请求；缺失或超过一小时的天气不用于提醒，预报会明确说“可能”。普通情境提醒至少间隔90秒，同类天气提醒约两小时内不重复，早晨、饭点、下午、傍晚与夜间问候按天去重。它使用本地规则，没有AI模型或额外后台线程；`src/xiaoyu/agent.rs` 中的 `DecisionProvider`、`AgentContext` 和 `Reply` 为后续决策方式预留了接口。

先手动启动新版 Wacisland，随后可在项目目录的 PowerShell 中运行以下命令。预览只发送测试提示，不会更改输入法、音量、磁盘或网络；也不会启动新的常驻实例。

```powershell
$app = '.\dist\Wacisland-Windows-amd64.exe'
& $app --preview-system input '微信输入法'
& $app --preview-system volume 65
& $app --preview-system mute
& $app --preview-system usb-in '我的U盘 (E:)'
& $app --preview-system usb-out '我的U盘 (E:)'
& $app --preview-system network-on '家庭 Wi-Fi'
& $app --preview-system network-off '家庭 Wi-Fi'
& $app --preview-power charging 82
& $app --preview-power unplugged 68
& $app --preview-power low 15
# 每隔 4 秒依次预览以上所有提示
.\scripts\Test-SystemNotices.ps1 -Kind all
```

监听使用 [Core Audio 音量回调](https://learn.microsoft.com/en-us/windows/win32/api/endpointvolume/nn-endpointvolume-iaudioendpointvolumecallback)、[NLM 网络事件](https://learn.microsoft.com/en-us/windows/win32/api/netlistmgr/nn-netlistmgr-inetworkevents)、Win32 卷设备广播及前台线程 TSF/键盘接口，无新增轮询线程。

启动时默认自动检查更新。在「通用设置」中可以关闭自动检查或手动检查更新。「跳过」仅关闭本次提示，「忽略此版本」会跳过该版本的启动提示，手动检查仍可安装。下载使用 Windows 系统代理。下载期间可以取消，安装后应用会自动重启，启动验证失败时会尝试恢复旧版。便携配置沿用原目录中的 `wacisland.json`。

### 🎮 交互一览

| 操作 | 响应 |
| --- | --- |
| 悬停或点击胶囊 | 按设置展开灵动岛。 |
| 鼠标离开或点击岛外 | 按设置收起灵动岛。 |
| 点击或拖动进度条 | 媒体应用支持定位时跳转进度。 |
| 左键点击托盘图标 | 打开设置。 |
| 右键点击灵动岛或托盘图标 | 打开快捷菜单。 |

---

<a name="build-source"></a>

## 🛠️ 源码构建

使用 Rust MSVC 工具链（`x86_64-pc-windows-msvc`）、Visual Studio Build Tools 和 Windows SDK。

```powershell
git clone https://github.com/GEORGEWWWU/Wacisland.git
cd Wacisland
cargo build --release --locked
```

生成文件位于 `target\release\Wacisland.exe`。

### 📦 打包发布

仓库内置 `scripts/package.ps1`，一条命令完成构建、校验与产物整理。前置条件与上面的源码构建相同：Rust MSVC 工具链、Visual Studio Build Tools（C++ 工作负载）和 Windows SDK。

```powershell
powershell -ExecutionPolicy Bypass -File scripts\package.ps1
```

脚本按「预检 → 构建 → PE 与体积校验 → 备份旧产物 → 暂存后原子替换 → 生成校验和与构建清单」执行。编译参数沿用 `Cargo.toml` 与 `.cargo/config.toml`，产物与 `cargo build --release --locked` 一致，不改变运行时行为。

| 产物 | 说明 |
| --- | --- |
| `dist\Wacisland.exe` | 便携版，双击运行；`wacisland.json` 与 `logs\` 生成在同目录 |
| `dist\release\Wacisland-Windows-amd64.exe` | 发布用命名 |
| `dist\release\SHA256SUMS.txt` · `BUILD_INFO.txt` | 校验和与构建清单（版本、提交、工具链、profile） |
| `dist\.backup\` | 旧产物回滚副本，默认保留 3 份 |

| 参数 | 作用 |
| --- | --- |
| `-Clean` | 先清理本 crate 产物，保留依赖缓存 |
| `-Zip` | 额外生成 `Wacisland-v<版本>-Windows-amd64.zip` |
| `-SmokeTest` | 启动 5 秒，校验 GPU 初始化日志并采样私有工作集 |
| `-SkipBuild` | 跳过编译，只校验与整理已有产物 |
| `-KeepBackups <n>` | 回滚副本保留数量，默认 3；0 表示全部删除 |

缺少 MSVC 链接器或 Windows SDK 时，脚本在预检阶段直接退出并给出安装命令，不会拖到编译末尾才报错。需要安装时执行：

```powershell
winget install Microsoft.VisualStudio.2022.BuildTools --override "--quiet --wait --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"
```

<details>
<summary>📂 查看源码导航</summary>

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

---

<a name="credits"></a>

## 👤 开发者与许可

<div align="center">

由 **Ryenryen** 独立设计与开发，采用 MIT 许可。

<p>
  <a href="https://georgewu.top"><img src="https://img.shields.io/badge/个人主页-georgewu.top-18181B?style=flat-square&amp;logo=googlechrome&amp;logoColor=white" alt="个人主页" /></a>
  <a href="https://blog.georgewu.top"><img src="https://img.shields.io/badge/个人博客-blog.georgewu.top-3F3F46?style=flat-square&amp;logo=rss&amp;logoColor=white" alt="个人博客" /></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-52525B?style=flat-square" alt="MIT License" /></a>
</p>

如果 Wacisland 对你有帮助，欢迎点亮一颗 ⭐ [Star](https://github.com/GEORGEWWWU/Wacisland)。

</div>
