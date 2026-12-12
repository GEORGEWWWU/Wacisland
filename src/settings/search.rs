use super::SettingsTab;

// Settings in page/row order; visible() mirrors the page render conditions.
pub(super) const ITEMS: &[(SettingsTab, &str, &str)] = &[
    (
        SettingsTab::General,
        "开机自启",
        "登录 Windows 后自动启动 Wacisland",
    ),
    (
        SettingsTab::General,
        "性能模式",
        "开启后节能降帧并跳过离屏模糊",
    ),
    (
        SettingsTab::General,
        "全屏时隐藏",
        "全屏游戏、视频或独占全屏期间隐藏灵动岛，退出全屏后恢复",
    ),
    (
        SettingsTab::General,
        "截图时隐藏",
        "从 Windows 屏幕捕获画面中排除灵动岛，桌面上仍可操作",
    ),
    (
        SettingsTab::General,
        "界面字体",
        "同时应用于灵动岛与设置界面，即时生效",
    ),
    (
        SettingsTab::General,
        "启动时自动检查更新",
        "发现新版时弹窗提示",
    ),
    (SettingsTab::General, "检查更新", "立即检查新版本"),
    (
        SettingsTab::General,
        "系统通知",
        "在灵动岛上以紧凑卡片显示 Windows 系统通知",
    ),
    (
        SettingsTab::General,
        "通知提示音",
        "收到系统通知时播放的提示音",
    ),
    (
        SettingsTab::General,
        "提示音音量",
        "调节系统通知提示音的播放音量",
    ),
    (
        SettingsTab::General,
        "流光边框特效",
        "收到系统通知时在灵动岛外侧显示彗星流光边框特效",
    ),
    (SettingsTab::Appearance, "材质", "纯色 亚克力 液态玻璃"),
    (
        SettingsTab::Appearance,
        "亚克力模糊强度",
        "调节桌面实时高斯模糊半径",
    ),
    (
        SettingsTab::Appearance,
        "亚克力着墨浓度",
        "平衡背景通透度与前景文字的清晰对比度",
    ),
    (
        SettingsTab::Appearance,
        "亚克力边框",
        "调节灵动岛白色描边的透明度",
    ),
    (
        SettingsTab::Appearance,
        "背景叠层",
        "调节暗/浅色背景叠层透明度",
    ),
    (
        SettingsTab::Appearance,
        "上下高光",
        "开启并调节顶部主高光与底部次高光",
    ),
    (
        SettingsTab::Appearance,
        "内边缘折射",
        "开启并调节胶囊内边缘真实折射强度",
    ),
    (
        SettingsTab::Appearance,
        "放大镜效果",
        "开启并调节液态玻璃凸透镜放大倍率",
    ),
    (
        SettingsTab::Appearance,
        "背景透明度",
        "调节实体纯色背景图层的透明度",
    ),
    (
        SettingsTab::Appearance,
        "展开与切歌模糊过渡",
        "形态切换时启用 GPU 高斯模糊淡入淡出效果",
    ),
    (
        SettingsTab::Appearance,
        "封面流光取色",
        "仅将专辑封面的主色用于灵动岛背景流光",
    ),
    (
        SettingsTab::Appearance,
        "主题外观",
        "灵动岛与设置窗口同步浅色、深色或跟随系统",
    ),
    (
        SettingsTab::Appearance,
        "灵动岛自动缩放",
        "开启时自动适配当前屏幕 DPI；关闭后可手动指定 Windows DPI 缩放比例",
    ),
    (
        SettingsTab::Appearance,
        "灵动岛手动缩放",
        "手动指定 Windows DPI 缩放百分比",
    ),
    (
        SettingsTab::Media,
        "实时同步歌词",
        "媒体常态单行同步显示实时歌词，展开态不显示歌词",
    ),
    (
        SettingsTab::Media,
        "逐字歌词",
        "卡拉OK扫描逐字高亮，与所有歌词过渡效果及延迟调整兼容",
    ),
    (
        SettingsTab::Media,
        "双行歌词",
        "有译文时显示译文，无译文时显示下一句；无第二行时自动退回原高度",
    ),
    (
        SettingsTab::Media,
        "歌词延迟调整",
        "正值提前显示，负值延后显示（每次步进 0.1s）",
    ),
    (SettingsTab::Media, "歌词源选择", ""),
    (
        SettingsTab::Media,
        "手动歌词源",
        "选择 QQ 音乐、网易云音乐、LRCLIB、酷狗音乐或酷我音乐",
    ),
    (SettingsTab::Media, "歌词过渡效果", ""),
    (
        SettingsTab::Media,
        "自动选择媒体会话",
        "自动优先跟踪正在播放的音乐与媒体会话",
    ),
    (
        SettingsTab::Media,
        "手动选择媒体会话",
        "可勾选多个目标，自动跟随其中正在播放的会话",
    ),
    (
        SettingsTab::Media,
        "胶囊态显示歌曲标题",
        "关闭后呈现紧凑的纯封面与频谱胶囊",
    ),
    (
        SettingsTab::Media,
        "WASAPI 实时音频频谱",
        "系统音频回环零分配 FFT 实时采样频段律动",
    ),
    (
        SettingsTab::Media,
        "媒体增强",
        "通过 CDP 读取网易云、酷狗、哔哩哔哩的精确播放数据；其他软件仍走系统媒体会话",
    ),
    (
        SettingsTab::Media,
        "网易云音乐 (CDP)",
        "连接 127.0.0.1:9222 读取网易云播放进度与封面",
    ),
    (
        SettingsTab::Media,
        "酷狗音乐 (CDP)",
        "连接 127.0.0.1:12233 读取酷狗播放进度与封面",
    ),
    (
        SettingsTab::Media,
        "哔哩哔哩 (CDP)",
        "连接 127.0.0.1:9333 读取 B 站视频进度与死会话判定",
    ),
    (
        SettingsTab::Media,
        "修复酷狗调试端口",
        "修补 libcef.dll 以打开 12233 调试端口，需要一次管理员授权",
    ),
    (
        SettingsTab::Media,
        "B 站死会话判定",
        "关闭视频后自动过滤残留的系统媒体会话，规则可在线更新",
    ),
    (
        SettingsTab::Media,
        "更新数据源",
        "与 NPS 同源的死会话在线规则：api.georgewu.top/nps-dsous/v1/rules",
    ),
    (
        SettingsTab::Media,
        "自动隐藏操作",
        "无媒体时显示所选待机内容",
    ),
    (
        SettingsTab::Media,
        "待机显示内容",
        "日期与时间、纯空白胶囊或小雨助手",
    ),
    (
        SettingsTab::Media,
        "时间与日期",
        "选择待机时间制式与灵动岛日期时间布局样式",
    ),
    (SettingsTab::Layout, "目标显示器", "选择灵动岛所在屏幕"),
    (
        SettingsTab::Layout,
        "鼠标穿透",
        "悬停灵动岛时瞬间穿透操作下层窗口，并渐隐暂避",
    ),
    (
        SettingsTab::Layout,
        "功能组件展开",
        "关闭后悬停或点击任意位置均只展开媒体控制或待机显示",
    ),
    (
        SettingsTab::Layout,
        "展开方式",
        "悬停或点击展开，可调节悬停展开延迟",
    ),
    (SettingsTab::Layout, "展开延迟", "悬停展开等待时间"),
    (
        SettingsTab::Layout,
        "收缩方式",
        "离开或点击岛外收缩，可调节离开收缩延迟",
    ),
    (SettingsTab::Layout, "收缩延迟", "离开后收缩等待时间"),
    (
        SettingsTab::Layout,
        "灵动岛位置",
        "选择顶部、底部或贴附在屏幕两侧",
    ),
    (SettingsTab::Layout, "屏幕底部距离", "调整屏幕底部偏移"),
    (SettingsTab::Layout, "屏幕顶部距离", "调整屏幕顶部偏移"),
    (
        SettingsTab::Layout,
        "展开面板宽度",
        "用于顶部和底部，侧边宽度随歌词伸缩",
    ),
    (
        SettingsTab::Layout,
        "弹簧动画劲度",
        "数值越高，展开和收缩的动作越快",
    ),
    (
        SettingsTab::Layout,
        "变形回弹幅度",
        "数值越高，展开和收缩到位后的回弹越明显",
    ),
    (SettingsTab::About, "源码仓库 (GitHub)", "Ryenryen"),
    (SettingsTab::About, "个人主页", "打开作者主页"),
    (SettingsTab::About, "个人博客", "打开作者博客"),
    (SettingsTab::About, "打开配置目录", "查看配置文件"),
    (SettingsTab::About, "打开运行日志", "查看程序日志"),
    (SettingsTab::About, "恢复默认设置", ""),
    (
        SettingsTab::WidgetResource,
        "开启资源监控",
        "在灵动岛右侧独立显示 CPU、GPU 与内存占用，不改变灵动岛高度",
    ),
    (
        SettingsTab::WidgetResource,
        "显示 CPU 占用",
        "实时采样处理器总占用率（圆环显示 C）",
    ),
    (
        SettingsTab::WidgetResource,
        "显示 GPU 占用",
        "WDDM 硬件引擎实时采样显卡占用率（圆环显示 G）",
    ),
    (SettingsTab::WidgetResource, "监控显卡", ""),
    (
        SettingsTab::WidgetResource,
        "显示内存占用",
        "实时采样物理内存占用百分比（圆环显示 R）",
    ),
    (
        SettingsTab::WidgetResource,
        "灵动岛显示样式",
        "选择资源监控在灵动岛上的形态与布局",
    ),
    (
        SettingsTab::WidgetResource,
        "展开态卡片布局",
        "悬停或点击资源区域时展开的详细硬件卡片样式",
    ),
    (
        SettingsTab::WidgetResource,
        "组件排序",
        "灵动岛组件显示顺序",
    ),
    (
        SettingsTab::WidgetNetwork,
        "开启网络监控",
        "在灵动岛右侧独立显示实时上传与下载速度，不改变灵动岛高度",
    ),
    (
        SettingsTab::WidgetNetwork,
        "显示下载速度",
        "实时显示当前活跃网卡的下行吞吐速率",
    ),
    (
        SettingsTab::WidgetNetwork,
        "显示上传速度",
        "实时显示当前活跃网卡的上行吞吐速率",
    ),
    (SettingsTab::WidgetNetwork, "灵动岛显示样式", ""),
    (
        SettingsTab::WidgetNetwork,
        "展开态卡片布局",
        "悬停或点击网络区域时展开的流量与吞吐卡片样式",
    ),
    (SettingsTab::WidgetNetwork, "组件排序", "灵动岛组件显示顺序"),
    (
        SettingsTab::WidgetWeather,
        "开启天气显示",
        "每 30 分钟自动更新一次，极低额度消耗且不改变灵动岛高度",
    ),
    (
        SettingsTab::WidgetWeather,
        "天气数据来源",
        "默认 Open-Meteo 免费直连；如需和风/付费源请切换并填 Key",
    ),
    (
        SettingsTab::WidgetWeather,
        "和风 API Host",
        "和风控制台专属域名（如 devapi.qweather.com）",
    ),
    (
        SettingsTab::WidgetWeather,
        "和风 API Key",
        "点击输入框粘贴（Ctrl+V）并按回车生效",
    ),
    (
        SettingsTab::WidgetWeather,
        "OpenWeatherMap Key",
        "需用户自备付费/个人 Key，点击粘贴（Ctrl+V）生效",
    ),
    (
        SettingsTab::WidgetWeather,
        "定位城市",
        "自动定位（出口 IP）",
    ),
    (
        SettingsTab::WidgetWeather,
        "灵动岛主显示组合",
        "自由选择图标、城市、天气状况与温度的搭配形态",
    ),
    (
        SettingsTab::WidgetWeather,
        "附加气象数据",
        "可叠加显示湿度、风速或体感温度",
    ),
    (
        SettingsTab::WidgetWeather,
        "展开态天气卡片布局",
        "悬停或点击天气区域时展开的动态气象卡片样式",
    ),
    (SettingsTab::WidgetWeather, "组件排序", "灵动岛组件显示顺序"),
    (
        SettingsTab::WidgetClipboard,
        "开启剪贴板",
        "零轮询监听本机剪贴板历史，支持固定、一键回贴与滚轮浏览",
    ),
    (
        SettingsTab::WidgetClipboard,
        "历史保留条数",
        "自动淘汰最早的未固定记录，始终保持极低内存占用",
    ),
    (
        SettingsTab::WidgetClipboard,
        "灵动岛显示样式",
        "选择剪贴板在灵动岛常态下的极简黑白形态",
    ),
    (
        SettingsTab::WidgetClipboard,
        "展开态卡片布局",
        "悬停、点击或翻页至剪贴板时的平面黑白卡片布局",
    ),
    (SettingsTab::WidgetClipboard, "组件排序", "灵动岛组件显示顺序"),
    (
        SettingsTab::WidgetBattery,
        "开启设备电量",
        "自动读取本机电池、蓝牙外设及全品牌 2.4G HID 无线设备电量",
    ),
    (
        SettingsTab::WidgetBattery,
        "灵动岛显示样式",
        "低电设备自动优先上岛提醒，选择常态电量呈现形态",
    ),
    (
        SettingsTab::WidgetBattery,
        "展开态卡片布局",
        "悬停、点击或翻页至设备电量时的有光 Bento 卡片样式",
    ),
    (SettingsTab::WidgetBattery, "组件排序", "灵动岛组件显示顺序"),
    (
        SettingsTab::WidgetCalendar,
        "开启日历日程",
        "常态仅显示「无日程」或「距XXX… 42m」，超大展开态双栏管理日历与日程",
    ),
    (
        SettingsTab::WidgetCalendar,
        "ICS 日历订阅（可选）",
        "粘贴 iCloud / Outlook / 飞书 / 钉钉 .ics 链接或本地文件路径",
    ),
    (
        SettingsTab::WidgetCalendar,
        "本地日程管理",
        "快速新增、重复与管理本地日程",
    ),
    (SettingsTab::WidgetCalendar, "组件排序", "灵动岛组件显示顺序"),
];

/// Visibility means rendered on the page, including rows reached by scrolling.
/// A disabled control is still visible; do not confuse it with an omitted row.
pub(super) fn visible(cfg: &crate::config::AppConfig, tab: SettingsTab, title: &str) -> bool {
    use crate::config::{GlassMaterial, IdleContent, IslandPosition, LyricSourceMode, ToastSound};
    use crate::weather::WeatherProvider;
    match (tab, title) {
        (SettingsTab::General, "通知提示音" | "流光边框特效") => cfg.toast_enabled,
        (SettingsTab::General, "提示音音量") => {
            cfg.toast_enabled && cfg.toast_sound != ToastSound::Mute
        }
        (SettingsTab::Appearance, "亚克力模糊强度" | "亚克力着墨浓度" | "亚克力边框") => {
            cfg.material == GlassMaterial::Acrylic
        }
        (SettingsTab::Appearance, "背景叠层" | "上下高光" | "内边缘折射" | "放大镜效果") => {
            cfg.material == GlassMaterial::LiquidGlass
        }
        (SettingsTab::Appearance, "背景透明度") => cfg.material == GlassMaterial::Solid,
        (SettingsTab::Appearance, "灵动岛手动缩放") => !cfg.auto_scale,
        (
            SettingsTab::Media,
            "逐字歌词" | "双行歌词" | "歌词延迟调整" | "歌词源选择" | "歌词过渡效果",
        ) => cfg.lyrics_enabled,
        (SettingsTab::Media, "手动歌词源") => {
            cfg.lyrics_enabled && cfg.lyrics_source_mode == LyricSourceMode::Manual
        }
        (SettingsTab::Media, "手动选择媒体会话") => !cfg.smtc_auto_select,
        (SettingsTab::Media, "媒体增强") => true,
        (
            SettingsTab::Media,
            "网易云音乐 (CDP)"
            | "酷狗音乐 (CDP)"
            | "哔哩哔哩 (CDP)"
            | "B 站死会话判定"
            | "更新数据源",
        ) => cfg.media_enhance_enabled,
        (SettingsTab::Media, "修复酷狗调试端口") => {
            cfg.media_enhance_enabled && cfg.media_enhance_kugou
        }
        (SettingsTab::Media, "待机显示内容") => cfg.auto_hide_action.keeps_idle(),
        (SettingsTab::Media, "时间与日期") => {
            cfg.auto_hide_action.keeps_idle()
                && !cfg.island_position.is_side()
                && cfg.idle_content == IdleContent::Time
        }
        (SettingsTab::Layout, "屏幕底部距离") => {
            cfg.island_position == IslandPosition::Bottom
        }
        (SettingsTab::Layout, "屏幕顶部距离") => cfg.island_position == IslandPosition::Top,
        (SettingsTab::WidgetResource, "开启资源监控") => true,
        (SettingsTab::WidgetResource, _) => cfg.resource_widget_enabled,
        (SettingsTab::WidgetNetwork, "开启网络监控") => true,
        (SettingsTab::WidgetNetwork, _) => cfg.network_widget_enabled,
        (SettingsTab::WidgetWeather, "开启天气显示") => true,
        (SettingsTab::WidgetWeather, "和风 API Host" | "和风 API Key") => {
            cfg.weather_widget_enabled && cfg.weather_provider == WeatherProvider::QWeather
        }
        (SettingsTab::WidgetWeather, "OpenWeatherMap Key") => {
            cfg.weather_widget_enabled && cfg.weather_provider == WeatherProvider::OpenWeatherMap
        }
        (SettingsTab::WidgetWeather, _) => cfg.weather_widget_enabled,
        (SettingsTab::WidgetClipboard, "开启剪贴板") => true,
        (SettingsTab::WidgetClipboard, _) => cfg.clipboard_widget_enabled,
        (SettingsTab::WidgetBattery, "开启设备电量") => true,
        (SettingsTab::WidgetBattery, _) => cfg.battery_widget_enabled,
        (SettingsTab::WidgetCalendar, "开启日历日程") => true,
        (SettingsTab::WidgetCalendar, _) => cfg.calendar_widget_enabled,
        _ => true,
    }
}

pub(super) fn normalize(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_alphanumeric() || c.is_whitespace())
        .flat_map(char::to_lowercase)
        .take(96)
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

pub(super) fn matches(query: &str, title: &str, description: &str) -> bool {
    let text = format!("{title} {description}").to_lowercase();
    query.split_whitespace().all(|word| text.contains(word))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn search_matches_chinese_and_case_without_special_symbols() {
        assert_eq!(normalize(" CPU! @占用 "), "cpu 占用");
        assert!(matches("cpu 占用", "显示 CPU 占用", "处理器"));
        assert!(!matches("cpu 天气", "CPU", "处理器"));
        assert!(normalize("!@#$%").is_empty());
        let mut seen = std::collections::HashSet::new();
        for (tab, t, _) in ITEMS {
            assert!(seen.insert((*tab as u32, *t)));
        }
        let first = ITEMS
            .iter()
            .find(|(_, t, d)| matches("歌词", t, d))
            .unwrap();
        assert_eq!(first.1, "实时同步歌词");
    }
}

/// Two soft pulses, followed by a complete fade; never leaves a border behind.
pub(super) fn highlight_alpha(age: f32) -> f32 {
    if !(0.0..1.6).contains(&age) {
        return 0.0;
    }
    let pulse = 0.45 + 0.55 * (age * std::f32::consts::PI / 0.8).cos().powi(2);
    pulse * ((1.6 - age) / 0.3).clamp(0.0, 1.0)
}
#[cfg(test)]
mod highlight_tests {
    #[test]
    fn pulse_is_bounded_and_expires() {
        assert_eq!(super::highlight_alpha(1.6), 0.0);
        assert_eq!(super::highlight_alpha(2.0), 0.0);
        for i in 0..160 {
            assert!((0.0..=1.0).contains(&super::highlight_alpha(i as f32 / 100.0)));
        }
    }
}

#[cfg(test)]
mod visibility_tests {
    use super::*;
    use crate::config::{
        AppConfig, AutoHideAction, GlassMaterial, IdleContent, IslandPosition, LyricSourceMode,
        ToastSound,
    };
    use crate::weather::WeatherProvider;
    #[test]
    fn hidden_rows_follow_current_material_and_feature_modes() {
        let mut cfg = AppConfig::default();
        for material in [
            GlassMaterial::Solid,
            GlassMaterial::Acrylic,
            GlassMaterial::LiquidGlass,
        ] {
            cfg.material = material;
            assert_eq!(
                visible(&cfg, SettingsTab::Appearance, "亚克力边框"),
                material == GlassMaterial::Acrylic
            );
            assert_eq!(
                visible(&cfg, SettingsTab::Appearance, "背景透明度"),
                material == GlassMaterial::Solid
            );
            assert_eq!(
                visible(&cfg, SettingsTab::Appearance, "放大镜效果"),
                material == GlassMaterial::LiquidGlass
            );
        }
        cfg.lyrics_enabled = false;
        cfg.lyrics_source_mode = LyricSourceMode::Manual;
        assert!(!visible(&cfg, SettingsTab::Media, "手动歌词源"));
        cfg.lyrics_enabled = true;
        assert!(visible(&cfg, SettingsTab::Media, "手动歌词源"));
        cfg.lyrics_source_mode = LyricSourceMode::Auto;
        assert!(!visible(&cfg, SettingsTab::Media, "手动歌词源"));
        cfg.toast_enabled = false;
        assert!(!visible(&cfg, SettingsTab::General, "通知提示音"));
        assert!(!visible(&cfg, SettingsTab::General, "流光边框特效"));
        cfg.toast_enabled = true;
        cfg.toast_sound = ToastSound::Mute;
        assert!(visible(&cfg, SettingsTab::General, "通知提示音"));
        assert!(visible(&cfg, SettingsTab::General, "流光边框特效"));
        assert!(!visible(&cfg, SettingsTab::General, "提示音音量"));
        cfg.auto_scale = true;
        assert!(!visible(&cfg, SettingsTab::Appearance, "灵动岛手动缩放"));
    }
    #[test]
    fn provider_position_and_idle_visibility_preserve_scrollable_and_disabled_rows() {
        let mut cfg = AppConfig::default();
        cfg.weather_widget_enabled = true;
        for provider in [
            WeatherProvider::OpenMeteo,
            WeatherProvider::QWeather,
            WeatherProvider::OpenWeatherMap,
        ] {
            cfg.weather_provider = provider;
            assert_eq!(
                visible(&cfg, SettingsTab::WidgetWeather, "和风 API Key"),
                provider == WeatherProvider::QWeather
            );
            assert_eq!(
                visible(&cfg, SettingsTab::WidgetWeather, "OpenWeatherMap Key"),
                provider == WeatherProvider::OpenWeatherMap
            );
        }
        cfg.island_position = IslandPosition::Bottom;
        assert!(!visible(&cfg, SettingsTab::Layout, "屏幕顶部距离"));
        assert!(visible(&cfg, SettingsTab::Layout, "屏幕底部距离"));
        cfg.idle_content = IdleContent::Time;
        cfg.auto_hide_action = AutoHideAction::SwitchToIdle;
        assert!(visible(&cfg, SettingsTab::Media, "时间与日期"));
        cfg.auto_hide_action = AutoHideAction::HideWhenPaused;
        assert!(!visible(&cfg, SettingsTab::Media, "待机显示内容"));
        assert!(!visible(&cfg, SettingsTab::Media, "时间与日期"));
        cfg.resource_widget_enabled = false;
        assert!(visible(&cfg, SettingsTab::WidgetResource, "开启资源监控"));
        assert!(!visible(&cfg, SettingsTab::WidgetResource, "显示 CPU 占用"));
        cfg.weather_widget_enabled = false;
        assert!(visible(&cfg, SettingsTab::WidgetWeather, "开启天气显示"));
        assert!(!visible(&cfg, SettingsTab::WidgetWeather, "组件排序"));
        cfg.weather_widget_enabled = true;
        assert!(visible(&cfg, SettingsTab::WidgetWeather, "组件排序"));
    }
}
