<div align="center">

# 小雨助手（Xiaoyu Assistant）

**Wacisland 原生离线情境伙伴 · 骨骼表现引擎 · 插件决策接口参考**

<p>
  <img src="https://img.shields.io/badge/module-src%2Fxiaoyu-18181B?style=flat-square" alt="Module src/xiaoyu" />
  <img src="https://img.shields.io/badge/version-v1.0.0-005A9E?style=flat-square" alt="Version v1.0.0" />
  <img src="https://img.shields.io/badge/runtime-Offline%20%7C%20Zero--AI-10B981?style=flat-square" alt="Offline Zero-AI" />
  <img src="https://img.shields.io/badge/renderer-Direct2D%201.3%20Vector-6366F1?style=flat-square" alt="Direct2D 1.3 Vector" />
  <a href="README.md"><img src="https://img.shields.io/badge/back-Wacisland%20README-52525B?style=flat-square" alt="Back to README" /></a>
</p>

<p>
  <a href="#overview">概述</a> ·
  <a href="#quickstart">使用方式</a> ·
  <a href="#architecture">系统架构</a> ·
  <a href="#extension-api">预留接口与插件扩展</a> ·
  <a href="#governance">触发与防打扰规范</a> ·
  <a href="#performance">性能契约</a> ·
  <a href="#appendix">参考附录</a>
</p>

</div>

---

<a name="overview"></a>

## 概述

**小雨助手**是内置于 Wacisland 灵动岛待机态的原生桌面伙伴与轻量级情境交互层。它完全由纯 Rust 与 Direct2D 1.3 矢量管线驱动，**不依赖本地或云端大模型，不额外常驻后台线程**，在保持极低内存与 GPU 开销的前提下，为桌面提供有生命感的陪伴体验与实时环境状态播报。

| 能力维度 | 核心特性 |
| --- | --- |
| **三节点浮空骨骼** | 由身体与左右浮空手构成层级骨骼系统（`XiaoyuRig`），所有姿态与视线均经阻尼弹簧解算，双手具备速度耦合惯性与滞后回弹。 |
| **表情与外置特效** | 内置 15 种基础情绪表情、自然单/双眨眼以及 9 种外置矢量特效（怒筋、落雨、星芒、汗滴、感叹/问号、睡眠 Zzz、漂浮爱心），全程不破坏角色本体轮廓。 |
| **自主节律与字幕** | 支持多种随机出场/离场方式、常态微呼吸与巡游、静置 60 秒自动入睡与起床打哈欠/伸懒腰循环，搭配逐字波浪柔焦入场字幕。 |
| **离线情境与可扩展性** | 内置 `OfflineAgent` 复用灵动岛已采集的天气、系统资源、网络、媒体与时段快照；同时通过 `DecisionProvider` 抽象为未来插件与外部技能预留标准接入点。 |

---

<a name="quickstart"></a>

## 使用方式

### 启用与配置

自 v0.4.0 起，新安装的 Wacisland 默认将待机显示内容设为 **小雨助手**。你也可以通过以下两种方式切换：

1. **图形界面**：打开设置窗口 → **媒体与待机** → **待机显示内容**，选择「小雨助手」。
2. **配置文件**：在程序同目录的 `wacisland.json` 中显式指定：

```json
{
  "idle_content": "Xiaoyu"
}
```

### 日常交互与联动行为

| 场景 | 行为表现 |
| --- | --- |
| **首次进入待机** | 以随机方式（大跳登场、悄悄探头或侧滑入场）进入胶囊，并展示启动自我介绍与问候。 |
| **常态待机** | 胶囊维持紧凑宽度（124 DIP），小雨在内部缓慢呼吸、环顾与小幅巡游；触发短句播报时胶囊平滑拓宽并播放逐字波浪字幕。 |
| **展开灵动岛** | 悬停或点击胶囊展开后，小雨放大呈现细节并输出展开态专属问候；若当前存在高优先级情境（如恶劣天气、资源异常），优先播报情境提示。 |
| **静置 60 秒** | 无交互满 60 秒后自动进入深度睡眠（`DeepSleep`），伴随睡眠呼吸与 Zzz 矢量特效；苏醒后会依次执行打哈欠、伸懒腰或主动搭话。 |
| **切换离场** | 当待机内容切换为日期或空白胶囊时，播放跳出或潜出离场动画；完全隐藏后自动释放相关 GPU 几何缓存。 |

> [!TIP]
> 在设置中开启 **实时天气** 并完成城市定位，同时按需启用 **系统资源 / 实时网速** 组件后，小雨助手会在不额外发起网络请求的前提下，自动结合最新天气与本机状态提供自然提醒。

---

<a name="architecture"></a>

## 系统架构

小雨助手采用**决策层、行为层、骨骼层、渲染层**四层解耦设计，插件或外部模块只需与上层接口交互，无需关心底层弹簧物理或 Direct2D 绘制细节。

```mermaid
flowchart LR
    A["数据源<br/>WidgetSnapshot / MediaSnapshot<br/>AppConfig / LocalTime"] --> B["AgentContext"]
    B --> C["DecisionProvider<br/>(OfflineAgent / 未来插件)"]
    C -->|"Option&lt;Reply&gt;"| D["XiaoyuController<br/>状态机 / 节律 / 字幕波浪"]
    D --> E["XiaoyuRig + ExpressionState<br/>3 节点弹簧骨骼 + 15 表情"]
    E --> F["XiaoyuFrame"]
    F --> G["XiaoyuRenderer<br/>Direct2D 1.3 零分配绘制"]
```

### 模块职责

| 模块路径 | 职责 |
| --- | --- |
| [src/xiaoyu/mod.rs](src/xiaoyu/mod.rs) | 统一导出子模块与控制器入口。 |
| [src/xiaoyu/agent.rs](src/xiaoyu/agent.rs) | 定义 `DecisionProvider`、`AgentContext`、`Trigger`、`Reply` 与内置 `OfflineAgent`。 |
| [src/xiaoyu/motion.rs](src/xiaoyu/motion.rs) | `XiaoyuController` 自主行为状态机、入睡/苏醒循环、逐字波浪字幕与上下文桥接。 |
| [src/xiaoyu/expression.rs](src/xiaoyu/expression.rs) | 15 种 `Expression`、9 种 `AccentVfx` 与眨眼状态机 `ExpressionState`。 |
| [src/xiaoyu/rig.rs](src/xiaoyu/rig.rs) | `XiaoyuRig` 三节点层级仿射变换（`Affine2D`）与弹簧惯性解算。 |
| [src/xiaoyu/render.rs](src/xiaoyu/render.rs) | `XiaoyuRenderer` 缓存 `ID2D1PathGeometry` 并输出高帧率无锯齿矢量画面。 |

---

<a name="extension-api"></a>

## 预留接口与插件扩展

Wacisland 在设计小雨助手时，已将**「说什么、表现什么情绪」**与**「如何做动作、如何渲染」**彻底解耦，为后续插件系统（例如独立 `.wacplugin` 扩展、工作流提醒、IDE/构建状态通知或自定义本地 Agent）预留了清晰稳定的扩展面。

### 1. 决策提供者接口（`DecisionProvider`）

定义位于 [src/xiaoyu/agent.rs](src/xiaoyu/agent.rs)。任何外部插件或自定义逻辑，只要实现 `DecisionProvider` trait，即可向小雨助手注入对话文案与对应表情：

```rust
pub struct AgentContext<'a> {
    pub now: Instant,
    pub day: u32,                // 本地日期 YYYYMMDD，例如 20261216
    pub hour: u16,               // 本地小时 0..=23
    pub minute: u16,             // 本地分钟 0..=59
    pub config: &'a AppConfig,   // 当前应用配置只读视图
    pub widgets: &'a WidgetSnapshot, // 天气、CPU/GPU/内存、网速、日程、外设等快照
    pub media: &'a MediaSnapshot,    // 当前 SMTC 媒体播放状态快照
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Trigger {
    /// 环境巡检触发：小雨在待机常态且空闲时主动向决策层询问是否有话可说
    Ambient,
    /// 用户主动触发：用户展开灵动岛或点击小雨时请求即时反馈
    Asked,
}

pub struct Reply {
    pub text: String,            // 展示在常态波浪字幕或展开态问候区的文案
    pub expression: Expression,  // 同步驱动小雨面部表情与对应外置矢量特效
}

pub trait DecisionProvider {
    fn decide(&mut self, context: &AgentContext<'_>, trigger: Trigger) -> Option<Reply>;
}
```

### 2. 自定义插件接入示例

以下示例演示一个构建监控插件如何实现 `DecisionProvider`，在检测到任务完成或用户展开灵动岛时通过小雨进行情绪化播报：

```rust
use crate::xiaoyu::agent::{AgentContext, DecisionProvider, Reply, Trigger};
use crate::xiaoyu::expression::Expression;

pub struct BuildNotifyPlugin {
    pending_notice: Option<(String, Expression)>,
}

impl BuildNotifyPlugin {
    /// 由插件后台异步通道写入状态，不阻塞 UI 渲染线程
    pub fn push_build_result(&mut self, ok: bool, project: &str) {
        self.pending_notice = Some(if ok {
            (format!("{project} 构建完成"), Expression::Sparkle)
        } else {
            (format!("{project} 构建失败，需要看看日志"), Expression::Surprised)
        });
    }
}

impl DecisionProvider for BuildNotifyPlugin {
    fn decide(&mut self, _ctx: &AgentContext<'_>, trigger: Trigger) -> Option<Reply> {
        // 优先消费插件待播报事件（常态或展开均可立即响应）
        if let Some((text, expression)) = self.pending_notice.take() {
            return Some(Reply { text, expression });
        }
        // 无待播报事件时返回 None，交由默认状态机或其他提供者兜底
        match trigger {
            Trigger::Asked | Trigger::Ambient => None,
        }
    }
}
```

### 3. 控制器与状态机交互入口（`XiaoyuController`）

在灵动岛主循环（[src/island/mod.rs](src/island/mod.rs)）中，宿主通过 `XiaoyuController` 驱动小雨并向决策层投递上下文。未来插件宿主或桥接层可通过以下公开方法直接与小雨交互：

| 方法 | 作用与调用时机 |
| --- | --- |
| `offer_context(&mut self, context: &AgentContext<'_>)` | 投递最新环境快照。展开请求触发 `Trigger::Asked` 并写入展开态问候；空闲巡检触发 `Trigger::Ambient` 并自动开启常态波浪字幕（按字数动态计算展示时长 `4.65s–7.5s`）。 |
| `on_expanded_changed(&mut self, expanded: bool)` | 通知小雨灵动岛已展开或收起，立即唤醒睡眠状态、刷新互动计时器并触发展开问候与 `Trigger::Asked`。 |
| `notify_user_activity(&mut self)` | 记录用户活动，重置 60 秒自动入睡计时器；若小雨处于睡眠中则平滑过渡至苏醒动作。 |
| `start_enter(&mut self, compact_pill_w: f32)` | 启动小雨入场动画（或使用 `start_enter_with_style` 指定 `JumpScare` / `SneakCrawl` / `SlidePeek`）。 |
| `start_exit(&mut self)` | 启动离场动画，动画结束后状态机转入 `Hidden` 并通知渲染器释放 GPU 缓存。 |
| `tick(&mut self, dt, compact_w, hour, minute, expanded)` | 推进一帧状态机、弹簧骨骼与表情动画；配合 `wants_high_refresh` 决定是否请求高刷。 |
| `current_expression()` / `active_greeting()` / `expanded_greeting()` | 只读查询当前表情与正在展示的文案，便于插件或测试断言状态同步。 |

### 4. 底层骨骼与姿态接口（`XiaoyuRig`）

对于需要编排专属演出动画的深度插件或内置场景（例如设置窗口启动时的迪士尼风打招呼动画），可直接复用 [src/xiaoyu/rig.rs](src/xiaoyu/rig.rs) 中的姿态目标结构：

```rust
pub struct RigPoseTarget {
    pub body_x: f32,
    pub body_y: f32,
    pub body_rot: f32,
    pub body_sx: f32,
    pub body_sy: f32,
    pub body_shear_y: f32,
    pub gaze_x: f32,
    pub gaze_y: f32,
    pub left_hand: HandTarget,   // { dx, dy, rot, sx, sy }
    pub right_hand: HandTarget,  // { dx, dy, rot, sx, sy }
}
```

将 `RigPoseTarget` 传入 `XiaoyuRig::solve(...)` 即可得到包含 `body`、`left_hand`、`right_hand` 仿射矩阵与特效锚点（`fx_top_right`）的 `SolvedRig`，无需手动处理弹簧阻尼与手部惯性滞后。

### 5. 面向未来外部插件体系的规划

> [!NOTE]
> 当前 v1.0.0 版本已稳定提供进程内 Rust Trait 边界（`xiaoyu::agent::DecisionProvider` 以及 `drop::DropConsumer` 文件拖放消费接口）。

后续插件宿主落地时，外部插件（无论是独立进程 IPC 桥接还是 `.wacplugin` 扩展包）将沿用同一语义协议与小雨通信：

- **指令下发**：插件提交 `{ text, expression, priority }` 结构化消息，由宿主路由至 `DecisionProvider` 聚合链。
- **情绪与动作解耦**：插件只需声明期望的 `Expression`，动作幅度、眨眼节奏、字幕波浪和胶囊防裁切测宽均由 `XiaoyuController` 与 DirectWrite 统一托管。
- **安全隔离**：外部插件不可直接持有 D3D11/D2D1 渲染上下文，避免插件异常导致灵动岛主循环卡顿或设备丢失。

---

<a name="governance"></a>

## 触发与防打扰规范

为保证小雨助手自然耐看、不刷屏、不编造信息，内置 `OfflineAgent` 与控制器共同执行以下防打扰与真实性约束（建议第三方插件遵循相同基线）：

| 约束维度 | `Trigger::Ambient`（常态主动） | `Trigger::Asked`（展开/交互） |
| --- | --- | --- |
| **全局冷却** | 90 秒 | 3 秒 |
| **同主题冷却** | 7200 秒（2 小时） | 60 秒 |
| **状态门槛** | 仅在 `Active` + `IdleBreathe`（持续 ≥ 1.5s）且非睡眠/苏醒/横幅占用时触发 | 只要小雨可见且未离场即可响应 |
| **文案长度建议** | 建议 ≤ 24 汉字（胶囊常态上限 480 DIP，超出可能触发收紧） | 建议 ≤ 32 汉字，确保展开态双行清晰无省略号 |

### 数据真实性原则（Grounded Only）

`OfflineAgent` 在生成任何天气或硬件播报前都会执行严格校验，插件实现同样应当遵守：

- **禁止编造数据**：缺失字段时不得猜测温度、降雨量或资源占用，仅回退至通用提示或返回 `None`。
- **新鲜度校验**：天气快照超过 3600 秒（1 小时）视为过期，不再作为实时提醒依据。
- **数值边界检查**：过滤 `NaN`、无穷大或超出物理合理区间的传感器读数。
- **超小状态足迹**：`OfflineAgent` 实例内存占用严格小于 1 KiB（`size_of::<OfflineAgent>() < 1024`），全部状态栈上分配。

---

<a name="performance"></a>

## 性能契约

Wacisland 面向 60–280 Hz 高刷新率桌面环境运行，小雨子系统与接入插件必须遵守以下工程红线：

1. **决策方法严格非阻塞**：`DecisionProvider::decide` 在主消息/渲染线程同步调用，耗时应控制在微秒级；任何网络请求、磁盘读写或外部 IPC 必须在插件自有异步任务中完成，仅将最新只读快照交由 `decide` 消费。
2. **渲染期零堆分配**：`XiaoyuRenderer` 复用预编译的 `ID2D1PathGeometry` 身体路径与解析胶囊绘制四肢，逐帧更新不创建临时几何或位图对象。
3. **按需高刷与资源回收**：`XiaoyuController::wants_high_refresh` 在小雨静止呼吸时自动降低刷新需求；当小雨完全隐藏后，宿主自动调用 `release_xiaoyu_resources` 释放 GPU 缓存。

---

<a name="appendix"></a>

## 参考附录

<details>
<summary>查看全部 15 种表情（Expression）与 9 种外置特效（AccentVfx）映射</summary>

| `Expression` | 语义 | 关联 `AccentVfx` | 腮红 | 自然眨眼 |
| --- | --- | --- | :---: | :---: |
| `Neutral` | 平静常态 | `None` | — | 支持 |
| `Happy` | 开心微笑 | `None` | 支持 | — |
| `BigSmile` | 大笑 | `None` | 支持 | — |
| `Smug` | 得意 | `None` | — | 支持 |
| `Sparkle` | 星星眼 / 兴奋 | `Sparkles` | 支持 | — |
| `Angry` | 生气 / 鼓嘴 | `AngerVein` | — | 支持 |
| `Sad` | 委屈 / 落雨 | `Raindrops` | — | 支持 |
| `Speechless` | 无语 / 凝视 | `SweatDrop` | — | 支持 |
| `Surprised` | 惊讶 | `Exclamation` | — | 支持 |
| `Sleepy` | 困倦 / 睡眠 | `SleepyZzz` | — | — |
| `Yawn` | 打哈欠 | `None` | — | — |
| `Shy` | 害羞 | `None` | 支持 | 支持 |
| `Curious` | 好奇探问 | `QuestionMark` | — | 支持 |
| `Love` | 喜爱 / 暖心 | `FloatingHearts` | 支持 | — |
| `Playful` | 俏皮眨眼 | `None` | 支持 | — |

</details>

<details>
<summary>查看全部 13 种行为动作（ActionKind）与出入场风格</summary>

- **入场风格（`EnterStyle`）**：`JumpScare`（高跳登场）、`SneakCrawl`（底部悄悄探出）、`SlidePeek { from_left }`（侧缘滑入探头）。
- **离场风格（`ExitStyle`）**：`LeapOut { to_right }`（跃出胶囊）、`SneakOut`（向下潜出）。
- **自主动作（`ActionKind`）**：`IdleBreathe`、`Wander { from_x, to_x }`、`WaveGreet { from_x }`、`JoyJump`、`AngryStomp`、`SadSigh`、`CuriousLook`、`DeepSleep`、`WakeYawn`、`Stretch`、`ShyWiggle`、`SpeechlessFreeze`、`SmugGroove`。
- **字幕波浪阶段（`XiaoyuChatWave`）**：`None` → `Entering`（逐字弹跳 + 柔焦渐入）→ `Holding` → `Exiting`（同步退场与胶囊回缩）。

</details>

<details>
<summary>查看内置 OfflineAgent 23 类情境主题（Topic）</summary>

| 类别 | 覆盖主题 |
| --- | --- |
| **天气预警与体感（13 项）** | `Downpour`（暴雨）、`Storm`（雷暴）、`Rain`（降雨）、`SoonRain`（即将降雨）、`Snow`（降雪）、`Fog`（雾霾/大雾）、`Wind`（大风）、`Cold`（低温）、`Heat`（高温）、`Dry`（干燥）、`Swing`（温差大）、`Pleasant`（天气舒适）、`Weather`（常规天气概况） |
| **时段问候（5 项）** | `Night`（深夜）、`Morning`（早晨）、`Lunch`（午间）、`Afternoon`（下午）、`Evening`（傍晚） |
| **系统与媒体感知（5 项）** | `Cpu`（高 CPU 负载）、`Ram`（高内存占用）、`Network`（网络状态）、`Media`（正在播放媒体）、`Missing`（未配置定位/数据缺失引导） |

</details>
