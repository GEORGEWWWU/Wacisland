use super::SettingsTab;

pub(super) const ITEMS: &[(SettingsTab, &str, &str)] = &[
    (
        SettingsTab::General,
        "季节性点缀",
        "为灵动岛换上冬日限定装扮，积雪与飘雪随形态自适应",
    ),
    (
        SettingsTab::General,
        "开机自启",
        "开机登录系统后自动运行",
    ),
    (
        SettingsTab::General,
        "性能模式",
        "降低刷新率并关闭复杂特效，更省电省资源",
    ),
    (SettingsTab::General, "全屏时隐藏", "不隐藏、游戏模式自动忽略鼠标或全屏全部隐藏"),
    (SettingsTab::General, "游戏进程名单", "全屏游戏默认自动生效；仅在窗口化或识别失效时再勾选添加"),
    (
        SettingsTab::General,
        "截图时隐藏",
        "截图或录屏时自动隐藏，不影响桌面上正常点击",
    ),
    (
        SettingsTab::General,
        "界面语言",
        "自定义灵动岛与设置窗口的显示语言",
    ),
    (
        SettingsTab::General,
        "界面字体",
        "自定义灵动岛与设置窗口的显示字体",
    ),
    (
        SettingsTab::General,
        "启动时自动检查更新",
        "打开软件时自动检查新版本并提醒",
    ),
    (SettingsTab::General, "检查更新", "立即检查新版本"),
    (
        SettingsTab::General,
        "更新通道",
        "选择仅接收正式版，或同时接收 Beta 测试版",
    ),
    (
        SettingsTab::General,
        "系统通知",
        "在灵动岛上以卡片形式弹出系统通知",
    ),
    (
        SettingsTab::General,
        "通知提示音",
        "收到新通知时播放的声音样式",
    ),
    (
        SettingsTab::General,
        "提示音音量",
        "调整新通知提示音的音量大小",
    ),
    (
        SettingsTab::General,
        "流光边框特效",
        "收到通知时在灵动岛边缘亮起一圈流光",
    ),
    (SettingsTab::Appearance, "材质", "纯色 亚克力 液态玻璃"),
    (
        SettingsTab::Appearance,
        "亚克力模糊强度",
        "调整磨砂背景的模糊程度",
    ),
    (
        SettingsTab::Appearance,
        "亚克力着墨浓度",
        "调整背景遮罩深浅，让文字更清晰",
    ),
    (
        SettingsTab::Appearance,
        "亚克力边框",
        "控制灵动岛外边缘细线的显示与明暗",
    ),
    (
        SettingsTab::Appearance,
        "外边框",
        "控制灵动岛外边缘细线的显示与明暗",
    ),
    (
        SettingsTab::Appearance,
        "背景叠层",
        "调整玻璃底色的深浅透明度",
    ),
    (
        SettingsTab::Appearance,
        "上下高光",
        "调整玻璃顶部与底部的反光亮度",
    ),
    (
        SettingsTab::Appearance,
        "内边缘折射",
        "调整玻璃边缘折射背景画面的强度",
    ),
    (
        SettingsTab::Appearance,
        "放大镜效果",
        "调整玻璃边缘放大背景画面的程度",
    ),
    (
        SettingsTab::Appearance,
        "背景透明度",
        "调整纯色背景的透明程度",
    ),
    (
        SettingsTab::Appearance,
        "展开与切歌模糊过渡",
        "展开收起或切歌时加入柔和的模糊过渡动画",
    ),
    (
        SettingsTab::Appearance,
        "封面流光取色",
        "自动提取专辑封面主色作为灵动岛背景光晕",
    ),
    (
        SettingsTab::Appearance,
        "主题外观",
        "切换浅色、深色或跟随系统主题",
    ),
    (
        SettingsTab::Appearance,
        "灵动岛自动缩放",
        "自动适配屏幕缩放比例，关闭后可手动调整大小",
    ),
    (
        SettingsTab::Appearance,
        "灵动岛手动缩放",
        "手动调整灵动岛的整体显示大小",
    ),
    (
        SettingsTab::Media,
        "实时同步歌词",
        "听歌时在灵动岛上实时滚动显示歌词",
    ),
    (
        SettingsTab::Media,
        "逐字歌词",
        "按演唱进度逐字高亮歌词",
    ),
    (
        SettingsTab::Media,
        "双行歌词",
        "同时显示译文或下一句歌词",
    ),
    (
        SettingsTab::Media,
        "歌词延迟调整",
        "歌词快了就减，慢了就加，每次微调 0.1 秒",
    ),
    (SettingsTab::Media, "歌词源选择", ""),
    (
        SettingsTab::Media,
        "手动歌词源",
        "指定获取歌词的音乐平台",
    ),
    (SettingsTab::Media, "歌词过渡效果", ""),
    (
        SettingsTab::Media,
        "浏览器歌词自动对齐",
        "针对浏览器视频自动智能匹配与声学对齐歌词",
    ),
    (
        SettingsTab::Media,
        "浏览器网址增强（SponsorBlock / 字幕锚定）",
        "切歌时单次读取浏览器网址，用于跳过非音乐片段与字幕锚定",
    ),
    (
        SettingsTab::Media,
        "浏览器扩展精准同步",
        "连接本地浏览器扩展，获取精准播放进度与网页歌词",
    ),
    (
        SettingsTab::Media,
        "一键安装浏览器扩展",
        "自动生成扩展并复制目录路径，打开浏览器扩展页",
    ),
    (
        SettingsTab::Media,
        "自动选择媒体会话",
        "自动跟随当前正在播放的音乐或视频",
    ),
    (
        SettingsTab::Media,
        "手动选择媒体会话",
        "只跟随勾选的播放器，有多个时优先正在播放的",
    ),
    (
        SettingsTab::Media,
        "胶囊态显示歌曲标题",
        "收起时显示歌名，关闭后只保留封面与律动条",
    ),
    (
        SettingsTab::Media,
        "实时音频频谱",
        "跟随音乐节奏实时跳动的音律频谱条",
    ),
    (
        SettingsTab::Media,
        "媒体播放时隐藏小组件",
        "播放媒体时自动收起灵动岛小组件，可勾选保留项",
    ),
    (
        SettingsTab::Media,
        "自动隐藏操作",
        "没有播放媒体时显示待机内容",
    ),
    (
        SettingsTab::Media,
        "待机显示内容",
        "日期与时间、纯空白胶囊或小雨助手",
    ),
    (
        SettingsTab::Media,
        "时间与日期",
        "设置待机时钟的制式与日期显示格式",
    ),
    (SettingsTab::Layout, "目标显示器", "选择灵动岛所在屏幕"),
    (
        SettingsTab::Layout,
        "鼠标穿透",
        "鼠标移到灵动岛上时自动淡出并点穿下方窗口",
    ),
    (
        SettingsTab::Layout,
        "功能组件展开",
        "关闭后悬停或点击只展开媒体或待机卡片",
    ),
    (
        SettingsTab::Layout,
        "展开方式",
        "设置悬停还是点击展开，并可调整等待时间",
    ),
    (SettingsTab::Layout, "展开延迟", "悬停展开等待时间"),
    (
        SettingsTab::Layout,
        "收缩方式",
        "设置移开还是点击空白处收起，并可调整等待时间",
    ),
    (SettingsTab::Layout, "收缩延迟", "离开后收缩等待时间"),
    (
        SettingsTab::Layout,
        "灵动岛位置",
        "选择灵动岛停靠在屏幕顶部、底部或左右两侧",
    ),
    (SettingsTab::Layout, "屏幕底部距离", "调整屏幕底部偏移"),
    (SettingsTab::Layout, "屏幕顶部距离", "调整屏幕顶部偏移"),
    (
        SettingsTab::Layout,
        "展开面板宽度",
        "调整顶部和底部模式下的展开卡片宽度",
    ),
    (
        SettingsTab::Layout,
        "弹簧动画劲度",
        "数值越大，展开与收起的速度越快",
    ),
    (
        SettingsTab::Layout,
        "变形回弹幅度",
        "数值越大，到位后的弹性回弹越明显",
    ),
    (
        SettingsTab::Layout,
        "显示 / 隐藏灵动岛",
        "全局快捷键一键隐藏或恢复显示灵动岛",
    ),
    (
        SettingsTab::Layout,
        "展开 / 收起灵动岛",
        "全局快捷键一键呼出展开卡片或收起胶囊",
    ),
    (SettingsTab::About, "源码仓库", "Ryenryen"),
    (SettingsTab::About, "个人主页", "打开作者主页"),
    (SettingsTab::About, "个人博客", "打开作者博客"),
    (SettingsTab::About, "打开配置目录", "查看配置文件"),
    (SettingsTab::About, "配置导出与导入", "导出或导入 wacisland.json，便于备份与分享配置"),
    (SettingsTab::About, "打开运行日志", "查看程序日志"),
    (SettingsTab::About, "恢复默认设置", ""),
    (
        SettingsTab::WidgetResource,
        "开启资源监控",
        "在灵动岛上实时查看处理器、显卡和内存占用",
    ),
    (
        SettingsTab::WidgetResource,
        "显示 CPU 占用",
        "实时显示处理器总使用率",
    ),
    (
        SettingsTab::WidgetResource,
        "显示 GPU 占用",
        "实时显示显卡使用率",
    ),
    (SettingsTab::WidgetResource, "监控显卡", ""),
    (
        SettingsTab::WidgetResource,
        "显示内存占用",
        "实时显示系统内存使用率",
    ),
    (
        SettingsTab::WidgetResource,
        "灵动岛显示样式",
        "选择收起时在灵动岛上的展示样式",
    ),
    (
        SettingsTab::WidgetResource,
        "展开态卡片布局",
        "选择展开后详细硬件面板的排版样式",
    ),
    (
        SettingsTab::WidgetResource,
        "组件排序",
        "灵动岛组件显示顺序",
    ),
    (
        SettingsTab::WidgetNetwork,
        "开启网络监控",
        "在灵动岛上实时查看当前网速",
    ),
    (
        SettingsTab::WidgetNetwork,
        "显示下载速度",
        "实时显示当前网络的下载速度",
    ),
    (
        SettingsTab::WidgetNetwork,
        "显示上传速度",
        "实时显示当前网络的上传速度",
    ),
    (SettingsTab::WidgetNetwork, "灵动岛显示样式", ""),
    (
        SettingsTab::WidgetNetwork,
        "展开态卡片布局",
        "选择展开后流量详情面板的排版样式",
    ),
    (SettingsTab::WidgetNetwork, "组件排序", "灵动岛组件显示顺序"),
    (
        SettingsTab::WidgetWeather,
        "开启天气显示",
        "每 30 分钟自动更新一次实时天气与预报",
    ),
    (
        SettingsTab::WidgetWeather,
        "天气数据来源",
        "默认使用免费的 Open-Meteo，也可切换其他天气服务",
    ),
    (
        SettingsTab::WidgetWeather,
        "和风 API Host",
        "填写和风天气控制台提供的专属域名",
    ),
    (
        SettingsTab::WidgetWeather,
        "和风 API Key",
        "点击输入框粘贴密钥后按回车保存",
    ),
    (
        SettingsTab::WidgetWeather,
        "OpenWeatherMap Key",
        "填写个人密钥后按回车保存",
    ),
    (
        SettingsTab::WidgetWeather,
        "定位城市",
        "默认按当前网络自动定位，也可手动搜索切换城市",
    ),
    (
        SettingsTab::WidgetWeather,
        "灵动岛主显示组合",
        "自定义灵动岛上显示的图标、城市、天气和温度",
    ),
    (
        SettingsTab::WidgetWeather,
        "附加气象数据",
        "在主天气旁额外显示湿度、风速或体感温度",
    ),
    (
        SettingsTab::WidgetWeather,
        "展开态天气卡片布局",
        "选择展开后天气详情卡片的排版样式",
    ),
    (SettingsTab::WidgetWeather, "组件排序", "灵动岛组件显示顺序"),
    (
        SettingsTab::WidgetClipboard,
        "开启剪贴板",
        "自动记录复制过的文字和图片，点击即可快速使用",
    ),
    (
        SettingsTab::WidgetClipboard,
        "剪贴板点击自动粘贴",
        "点击剪贴板记录后自动粘贴到当前输入框",
    ),
    (
        SettingsTab::WidgetClipboard,
        "历史保留条数",
        "超出条数后自动清理最早的未固定记录",
    ),
    (
        SettingsTab::WidgetClipboard,
        "灵动岛显示样式",
        "选择收起时剪贴板的展示样式",
    ),
    (
        SettingsTab::WidgetClipboard,
        "展开态卡片布局",
        "选择展开后历史记录列表的排版样式",
    ),
    (SettingsTab::WidgetClipboard, "组件排序", "灵动岛组件显示顺序"),
    (
        SettingsTab::WidgetBattery,
        "开启设备电量",
        "实时查看电脑电池及蓝牙、无线外设的剩余电量",
    ),
    (
        SettingsTab::WidgetBattery,
        "灵动岛显示样式",
        "低电量设备会优先提醒，可选择收起时的展示样式",
    ),
    (
        SettingsTab::WidgetBattery,
        "展开态卡片布局",
        "选择展开后设备电量面板的排版样式",
    ),
    (SettingsTab::WidgetBattery, "组件排序", "灵动岛组件显示顺序"),
    (
        SettingsTab::WidgetCalendar,
        "开启日历日程",
        "在灵动岛上提醒即将到来的日程，展开可查看月历",
    ),
    (
        SettingsTab::WidgetCalendar,
        "日历订阅",
        "粘贴 iCloud、Outlook、飞书或钉钉的订阅链接，也支持本地文件",
    ),
    (
        SettingsTab::WidgetCalendar,
        "本地日程管理",
        "快速新增、重复与管理本地日程",
    ),
    (SettingsTab::WidgetCalendar, "组件排序", "灵动岛组件显示顺序"),
    (
        SettingsTab::WidgetClock,
        "开启时钟计时",
        "支持世界时钟、闹钟、秒表与番茄钟倒计时",
    ),
    (
        SettingsTab::WidgetClock,
        "灵动岛显示样式",
        "选择收起时在灵动岛上展示的时钟样式",
    ),
    (
        SettingsTab::WidgetClock,
        "闹钟与计时提示音",
        "闹钟或倒计时结束时播放提示音",
    ),
    (
        SettingsTab::WidgetClock,
        "闹钟铃声",
        "内置 7 款高响度铃声，也可选用本地自定义音频",
    ),
    (
        SettingsTab::WidgetClock,
        "自定义本地音频",
        "支持 WAV / MP3 / M4A / AAC / FLAC / WMA / OGG",
    ),
    (
        SettingsTab::WidgetClock,
        "闹钟音量",
        "独立调整闹钟与倒计时铃声响度，松手自动试听",
    ),
    (
        SettingsTab::WidgetClock,
        "世界时钟城市",
        "搜索并管理 150+ 全球主流城市与默认显示",
    ),
    (
        SettingsTab::WidgetClock,
        "番茄钟专注时长",
        "设置每轮专注倒计时的分钟数",
    ),
    (
        SettingsTab::WidgetClock,
        "番茄钟短休息时长",
        "设置专注结束后的短休息分钟数",
    ),
    (
        SettingsTab::WidgetClock,
        "番茄钟长休息时长",
        "设置每四轮专注后的长休息分钟数",
    ),
    (
        SettingsTab::WidgetClock,
        "自动进入下一阶段",
        "番茄钟每阶段结束后自动开始下一阶段",
    ),
    (SettingsTab::WidgetClock, "组件排序", "灵动岛组件显示顺序"),
    (
        SettingsTab::WidgetAiQuota,
        "开启 Agent 监控",
        "自动识别本机 Antigravity、Codex、Claude、WorkBuddy 额度与刷新时间",
    ),
    (
        SettingsTab::WidgetAiQuota,
        "灵动岛显示样式",
        "选择收起时在灵动岛上展示的额度形态",
    ),
    (
        SettingsTab::WidgetAiQuota,
        "展开卡片样式",
        "选择展开后默认查看单平台双窗详情或多平台总览",
    ),
    (
        SettingsTab::WidgetAiQuota,
        "自动刷新频率",
        "设置后台自动扫描与拉取各平台额度的间隔时间",
    ),
    (SettingsTab::WidgetAiQuota, "组件排序", "灵动岛组件显示顺序"),
    (
        SettingsTab::WidgetFileRelay,
        "开启文件中转站",
        "把文件拖入灵动岛即可暂存路径并保持展开，拖出时直接搬运到新位置",
    ),
    (
        SettingsTab::WidgetFileRelay,
        "灵动岛显示样式",
        "选择收起时在灵动岛上展示的中转站形态",
    ),
    (
        SettingsTab::WidgetFileRelay,
        "拖出时优先移动文件",
        "关闭后拖出文件默认改为复制，保留原位置文件不动",
    ),
    (SettingsTab::WidgetFileRelay, "组件排序", "灵动岛组件显示顺序"),
];

pub(super) fn visible(cfg: &crate::config::AppConfig, tab: SettingsTab, title: &str) -> bool {
    use crate::config::{FullscreenBehavior, GlassMaterial, IdleContent, IslandPosition, LyricSourceMode, ToastSound};
    use crate::weather::WeatherProvider;
    match (tab, title) {
        (SettingsTab::General, "游戏进程名单") => cfg.fullscreen_behavior == FullscreenBehavior::GameMode,
        (SettingsTab::General, "通知提示音" | "流光边框特效") => cfg.toast_enabled,
        (SettingsTab::General, "提示音音量") => {
            cfg.toast_enabled && cfg.toast_sound != ToastSound::Mute
        }
        (SettingsTab::Appearance, "亚克力模糊强度" | "亚克力着墨浓度" | "亚克力边框") => {
            cfg.material == GlassMaterial::Acrylic
        }
        (SettingsTab::Appearance, "外边框") => cfg.material == GlassMaterial::Solid,
        (SettingsTab::Appearance, "背景叠层" | "上下高光" | "内边缘折射" | "放大镜效果") => {
            cfg.material == GlassMaterial::LiquidGlass
        }
        (SettingsTab::Appearance, "背景透明度") => cfg.material == GlassMaterial::Solid,
        (SettingsTab::Appearance, "灵动岛手动缩放") => !cfg.auto_scale,
        (
            SettingsTab::Media,
            "逐字歌词"
                | "双行歌词"
                | "歌词延迟调整"
                | "歌词源选择"
                | "歌词过渡效果"
                | "浏览器歌词自动对齐"
                | "浏览器网址增强（SponsorBlock / 字幕锚定）"
                | "浏览器扩展精准同步"
                | "一键安装浏览器扩展",
        ) => cfg.lyrics_enabled,
        (SettingsTab::Media, "手动歌词源") => {
            cfg.lyrics_enabled && cfg.lyrics_source_mode == LyricSourceMode::Manual
        }
        (SettingsTab::Media, "手动选择媒体会话") => !cfg.smtc_auto_select,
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
        (SettingsTab::WidgetClock, "开启时钟计时") => true,
        (
            SettingsTab::WidgetClock,
            "闹钟铃声" | "自定义本地音频" | "闹钟音量",
        ) => cfg.clock_widget_enabled && cfg.clock_alarm_sound,
        (SettingsTab::WidgetClock, _) => cfg.clock_widget_enabled,
        (SettingsTab::WidgetAiQuota, "开启 Agent 监控") => true,
        (SettingsTab::WidgetAiQuota, _) => cfg.ai_quota_widget_enabled,
        (SettingsTab::WidgetFileRelay, "开启文件中转站") => true,
        (SettingsTab::WidgetFileRelay, _) => cfg.file_relay_widget_enabled,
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
    let tr_title = crate::i18n::tr_uncached(title);
    let tr_desc = crate::i18n::tr_uncached(description);
    let text = format!("{title} {description} {tr_title} {tr_desc}").to_lowercase();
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
                visible(&cfg, SettingsTab::Appearance, "外边框"),
                material == GlassMaterial::Solid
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
        cfg.fullscreen_behavior = crate::config::FullscreenBehavior::Off;
        assert!(visible(&cfg, SettingsTab::General, "全屏时隐藏") && !visible(&cfg, SettingsTab::General, "游戏进程名单"));
        cfg.fullscreen_behavior = crate::config::FullscreenBehavior::GameMode;
        assert!(visible(&cfg, SettingsTab::General, "游戏进程名单"));
    }
}
