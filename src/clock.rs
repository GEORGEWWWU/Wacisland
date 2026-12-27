use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::SYSTEMTIME;
use windows::Win32::System::SystemInformation::{GetLocalTime, GetSystemTime};
use windows::Win32::System::Time::{GetTimeZoneInformation, TIME_ZONE_INFORMATION};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ClockWidgetStyle {
    #[default]
    Smart,
    Compact,
    WorldDual,
}

impl ClockWidgetStyle {
    pub const ALL: [Self; 3] = [Self::Smart, Self::Compact, Self::WorldDual];

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Smart => "智能动态",
            Self::Compact => "极简时间",
            Self::WorldDual => "双时区",
        }
    }

    pub fn from_index(idx: usize) -> Self {
        Self::ALL.get(idx).copied().unwrap_or(Self::Smart)
    }

    pub fn to_index(self) -> usize {
        match self {
            Self::Smart => 0,
            Self::Compact => 1,
            Self::WorldDual => 2,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum AlarmRingtone {
    #[default] Morning, Radar, Chimes, Classic, Harp, Digital, Gentle, Custom,
}

impl AlarmRingtone {
    pub const ALL: [Self; 8] = [
        Self::Morning, Self::Radar, Self::Chimes, Self::Classic,
        Self::Harp, Self::Digital, Self::Gentle, Self::Custom,
    ];
    pub const LABELS_ZH: [&'static str; 8] = [
        "晨光", "雷达", "晶铃", "经典闹钟", "竖琴", "电子脉冲", "柔和", "自定义音频",
    ];
    pub fn label_zh(self) -> &'static str { Self::LABELS_ZH[self.to_index()] }
    pub fn from_index(idx: usize) -> Self { Self::ALL.get(idx).copied().unwrap_or(Self::Morning) }
    pub fn to_index(self) -> usize { Self::ALL.iter().position(|&r| r == self).unwrap_or(0) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ClockTab {
    #[default]
    WorldClock,
    Alarm,
    Stopwatch,
    Timer,
}

impl ClockTab {
    pub const ALL: [Self; 4] = [Self::WorldClock, Self::Alarm, Self::Stopwatch, Self::Timer];

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::WorldClock => "世界时钟",
            Self::Alarm => "闹钟",
            Self::Stopwatch => "秒表",
            Self::Timer => "计时器",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TimerMode {
    #[default]
    Countdown,
    Pomodoro,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PomodoroPhase {
    #[default]
    Focus,
    ShortBreak,
    LongBreak,
}

impl PomodoroPhase {
    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Focus => "专注",
            Self::ShortBreak => "短休",
            Self::LongBreak => "长休",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WorldRegion { #[default] All, Asia, Europe, Americas, Oceania, Africa }

impl WorldRegion {
    pub const ALL: [Self; 6] = [Self::All, Self::Asia, Self::Europe, Self::Americas, Self::Oceania, Self::Africa];
    pub fn label_zh(self) -> &'static str {
        match self { Self::All => "全部", Self::Asia => "亚洲", Self::Europe => "欧洲", Self::Americas => "美洲", Self::Oceania => "大洋洲", Self::Africa => "非洲" }
    }
    pub fn matches(self, r: Self) -> bool { self == Self::All || self == r }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DstRule { None, Us, Eu, Au, Nz, Egypt, Israel, Chile, Lebanon, Cuba }

#[derive(Debug, Clone, Copy)]
pub struct WorldCityDef {
    pub id: &'static str,
    pub name_zh: &'static str,
    pub name_en: &'static str,
    pub country_zh: &'static str,
    pub country_en: &'static str,
    pub region: WorldRegion,
    pub std_offset_min: i32,
    pub dst: DstRule,
    pub aliases: &'static str,
}

impl WorldCityDef {
    #[inline] pub fn display_name(&self) -> &'static str { crate::i18n::pick(self.name_zh, self.name_en) }
    #[inline] pub fn display_country(&self) -> &'static str { crate::i18n::pick(self.country_zh, self.country_en) }
    pub fn current_offset_min(&self, utc_st: SYSTEMTIME) -> i32 {
        self.std_offset_min + if is_dst_active_utc(self.dst, self.std_offset_min, utc_st) { 60 } else { 0 }
    }
}

macro_rules! city {
    ($id:expr, $zh:expr, $en:expr, $czh:expr, $cen:expr, $reg:ident, $off:expr, $dst:ident, $ali:expr) => {
        WorldCityDef { id: $id, name_zh: $zh, name_en: $en, country_zh: $czh, country_en: $cen, region: WorldRegion::$reg, std_offset_min: $off, dst: DstRule::$dst, aliases: $ali }
    };
}

/// 全球主流城市静态数据库（编译期只读段，零堆分配，保留原有全部 22 个 ID 兼容旧配置）。
pub const WORLD_CITY_CATALOG: &[WorldCityDef] = &[
    // ── 高频热门城市置前（兼顾“全部”视图首屏体验） ──
    city!("beijing", "北京", "Beijing", "中国", "China", Asia, 480, None, "bj peking cn"),
    city!("shanghai", "上海", "Shanghai", "中国", "China", Asia, 480, None, "sh cn"),
    city!("hong_kong", "香港", "Hong Kong", "中国香港", "Hong Kong", Asia, 480, None, "hk xianggang"),
    city!("taipei", "台北", "Taipei", "中国台湾", "Taiwan", Asia, 480, None, "tp tpe tw 臺北 台灣"),
    city!("tokyo", "东京", "Tokyo", "日本", "Japan", Asia, 540, None, "tyo jp riben"),
    city!("seoul", "首尔", "Seoul", "韩国", "South Korea", Asia, 540, None, "sel kr hanguo 汉城"),
    city!("singapore", "新加坡", "Singapore", "新加坡", "Singapore", Asia, 480, None, "sg sin"),
    city!("bangkok", "曼谷", "Bangkok", "泰国", "Thailand", Asia, 420, None, "bkk th"),
    city!("dubai", "迪拜", "Dubai", "阿联酋", "UAE", Asia, 240, None, "dxb uae 杜拜"),
    city!("mumbai", "孟买", "Mumbai", "印度", "India", Asia, 330, None, "bom in bombay"),
    city!("london", "伦敦", "London", "英国", "UK", Europe, 0, Eu, "lon uk gmt"),
    city!("paris", "巴黎", "Paris", "法国", "France", Europe, 60, Eu, "par fr"),
    city!("berlin", "柏林", "Berlin", "德国", "Germany", Europe, 60, Eu, "ber de"),
    city!("zurich", "苏黎世", "Zurich", "瑞士", "Switzerland", Europe, 60, Eu, "zrh ch"),
    city!("moscow", "莫斯科", "Moscow", "俄罗斯", "Russia", Europe, 180, None, "mow ru"),
    city!("new_york", "纽约", "New York", "美国", "USA", Americas, -300, Us, "nyc ny us est edt"),
    city!("los_angeles", "洛杉矶", "Los Angeles", "美国", "USA", Americas, -480, Us, "la lax us pst pdt"),
    city!("san_francisco", "旧金山", "San Francisco", "美国", "USA", Americas, -480, Us, "sf sfo 三藩市 舊金山"),
    city!("chicago", "芝加哥", "Chicago", "美国", "USA", Americas, -360, Us, "chi ord cst"),
    city!("toronto", "多伦多", "Toronto", "加拿大", "Canada", Americas, -300, Us, "yyz ca"),
    city!("vancouver", "温哥华", "Vancouver", "加拿大", "Canada", Americas, -480, Us, "yvr ca"),
    city!("sydney", "悉尼", "Sydney", "澳大利亚", "Australia", Oceania, 600, Au, "syd au 雪梨"),
    city!("melbourne", "墨尔本", "Melbourne", "澳大利亚", "Australia", Oceania, 600, Au, "mel au"),
    city!("auckland", "奥克兰", "Auckland", "新西兰", "New Zealand", Oceania, 720, Nz, "akl nz 紐西蘭"),
    city!("sao_paulo", "圣保罗", "Sao Paulo", "巴西", "Brazil", Americas, -180, None, "gru br"),
    city!("cairo", "开罗", "Cairo", "埃及", "Egypt", Africa, 120, Egypt, "cai eg"),
    city!("honolulu", "檀香山", "Honolulu", "美国夏威夷", "USA (Hawaii)", Oceania, -600, None, "hnl hawaii 夏威夷"),

    // ── 亚洲：大中华与东亚 ──
    city!("shenzhen", "深圳", "Shenzhen", "中国", "China", Asia, 480, None, "sz szx"),
    city!("guangzhou", "广州", "Guangzhou", "中国", "China", Asia, 480, None, "gz can canton"),
    city!("hangzhou", "杭州", "Hangzhou", "中国", "China", Asia, 480, None, "hz hgh"),
    city!("chengdu", "成都", "Chengdu", "中国", "China", Asia, 480, None, "cd ctu"),
    city!("chongqing", "重庆", "Chongqing", "中国", "China", Asia, 480, None, "cq ckg"),
    city!("nanjing", "南京", "Nanjing", "中国", "China", Asia, 480, None, "nj nkg"),
    city!("wuhan", "武汉", "Wuhan", "中国", "China", Asia, 480, None, "wh wuh"),
    city!("xian", "西安", "Xi'an", "中国", "China", Asia, 480, None, "xa xiy"),
    city!("tianjin", "天津", "Tianjin", "中国", "China", Asia, 480, None, "tj tsn"),
    city!("suzhou", "苏州", "Suzhou", "中国", "China", Asia, 480, None, "sz"),
    city!("harbin", "哈尔滨", "Harbin", "中国", "China", Asia, 480, None, "hrb"),
    city!("urumqi", "乌鲁木齐", "Urumqi", "中国", "China", Asia, 480, None, "urc xinjiang"),
    city!("macau", "澳门", "Macau", "中国澳门", "Macau", Asia, 480, None, "mo mfm macao"),
    city!("kaohsiung", "高雄", "Kaohsiung", "中国台湾", "Taiwan", Asia, 480, None, "khh tw"),
    city!("taichung", "台中", "Taichung", "中国台湾", "Taiwan", Asia, 480, None, "rmq tw"),
    city!("osaka", "大阪", "Osaka", "日本", "Japan", Asia, 540, None, "osa kix jp"),
    city!("kyoto", "京都", "Kyoto", "日本", "Japan", Asia, 540, None, "jp"),
    city!("sapporo", "札幌", "Sapporo", "日本", "Japan", Asia, 540, None, "cts hokkaido jp"),
    city!("fukuoka", "福冈", "Fukuoka", "日本", "Japan", Asia, 540, None, "fuk jp"),
    city!("naha", "那霸", "Naha", "日本冲绳", "Japan (Okinawa)", Asia, 540, None, "oka okinawa 冲绳"),
    city!("busan", "釜山", "Busan", "韩国", "South Korea", Asia, 540, None, "pus kr"),
    city!("pyongyang", "平壤", "Pyongyang", "朝鲜", "North Korea", Asia, 540, None, "fnj kp"),
    city!("ulaanbaatar", "乌兰巴托", "Ulaanbaatar", "蒙古", "Mongolia", Asia, 480, None, "uln mn"),

    // ── 亚洲：东南亚与南亚 ──
    city!("kuala_lumpur", "吉隆坡", "Kuala Lumpur", "马来西亚", "Malaysia", Asia, 480, None, "kl kul my"),
    city!("jakarta", "雅加达", "Jakarta", "印度尼西亚", "Indonesia", Asia, 420, None, "jkt cgk id 印尼"),
    city!("bali", "巴厘岛", "Bali", "印度尼西亚", "Indonesia", Asia, 480, None, "dps denpasar 峇里島"),
    city!("manila", "马尼拉", "Manila", "菲律宾", "Philippines", Asia, 480, None, "mnl ph"),
    city!("hanoi", "河内", "Hanoi", "越南", "Vietnam", Asia, 420, None, "han vn"),
    city!("ho_chi_minh", "胡志明市", "Ho Chi Minh", "越南", "Vietnam", Asia, 420, None, "sgn saigon vn 西贡"),
    city!("phnom_penh", "金边", "Phnom Penh", "柬埔寨", "Cambodia", Asia, 420, None, "pnh kh"),
    city!("vientiane", "万象", "Vientiane", "老挝", "Laos", Asia, 420, None, "vte la 永珍"),
    city!("yangon", "仰光", "Yangon", "缅甸", "Myanmar", Asia, 390, None, "rgn mm rangoon"),
    city!("bandar_seri_begawan", "斯里巴加湾", "Bandar Seri Begawan", "文莱", "Brunei", Asia, 480, None, "bwn bn 汶莱"),
    city!("new_delhi", "新德里", "New Delhi", "印度", "India", Asia, 330, None, "del in delhi"),
    city!("bengaluru", "班加罗尔", "Bengaluru", "印度", "India", Asia, 330, None, "blr bangalore in"),
    city!("kolkata", "加尔各答", "Kolkata", "印度", "India", Asia, 330, None, "ccu calcutta in"),
    city!("chennai", "金奈", "Chennai", "印度", "India", Asia, 330, None, "maa in"),
    city!("karachi", "卡拉奇", "Karachi", "巴基斯坦", "Pakistan", Asia, 300, None, "khi pk"),
    city!("islamabad", "伊斯兰堡", "Islamabad", "巴基斯坦", "Pakistan", Asia, 300, None, "isb pk 伊斯蘭瑪巴德"),
    city!("dhaka", "达卡", "Dhaka", "孟加拉国", "Bangladesh", Asia, 360, None, "dac bd"),
    city!("kathmandu", "加德满都", "Kathmandu", "尼泊尔", "Nepal", Asia, 345, None, "ktm np"),
    city!("colombo", "科伦坡", "Colombo", "斯里兰卡", "Sri Lanka", Asia, 330, None, "cmb lk 可倫坡"),

    // ── 亚洲：中东与中亚 ──
    city!("abu_dhabi", "阿布扎比", "Abu Dhabi", "阿联酋", "UAE", Asia, 240, None, "auh uae 阿布達比"),
    city!("riyadh", "利雅得", "Riyadh", "沙特阿拉伯", "Saudi Arabia", Asia, 180, None, "ruh sa 利雅德"),
    city!("jeddah", "吉达", "Jeddah", "沙特阿拉伯", "Saudi Arabia", Asia, 180, None, "jed sa"),
    city!("doha", "多哈", "Doha", "卡塔尔", "Qatar", Asia, 180, None, "doh qa 杜哈"),
    city!("kuwait_city", "科威特城", "Kuwait City", "科威特", "Kuwait", Asia, 180, None, "kwi kw"),
    city!("muscat", "马斯喀特", "Muscat", "阿曼", "Oman", Asia, 240, None, "mct om"),
    city!("tehran", "德黑兰", "Tehran", "伊朗", "Iran", Asia, 210, None, "thr ir"),
    city!("baghdad", "巴格达", "Baghdad", "伊拉克", "Iraq", Asia, 180, None, "bgw iq"),
    city!("amman", "安曼", "Amman", "约旦", "Jordan", Asia, 180, None, "amm jo"),
    city!("beirut", "贝鲁特", "Beirut", "黎巴嫩", "Lebanon", Asia, 120, Lebanon, "bey lb"),
    city!("jerusalem", "耶路撒冷", "Jerusalem", "以色列", "Israel", Asia, 120, Israel, "jrs il"),
    city!("tel_aviv", "特拉维夫", "Tel Aviv", "以色列", "Israel", Asia, 120, Israel, "tlv il"),
    city!("istanbul", "伊斯坦布尔", "Istanbul", "土耳其", "Turkey", Asia, 180, None, "ist tr 伊斯坦堡"),
    city!("ankara", "安卡拉", "Ankara", "土耳其", "Turkey", Asia, 180, None, "esb tr"),
    city!("almaty", "阿拉木图", "Almaty", "哈萨克斯坦", "Kazakhstan", Asia, 300, None, "ala kz"),
    city!("astana", "阿斯塔纳", "Astana", "哈萨克斯坦", "Kazakhstan", Asia, 300, None, "nqz kz"),
    city!("tashkent", "塔什干", "Tashkent", "乌兹别克斯坦", "Uzbekistan", Asia, 300, None, "tas uz"),
    city!("bishkek", "比什凯克", "Bishkek", "吉尔吉斯斯坦", "Kyrgyzstan", Asia, 360, None, "fru kg"),
    city!("kabul", "喀布尔", "Kabul", "阿富汗", "Afghanistan", Asia, 270, None, "kbl af"),
    city!("baku", "巴库", "Baku", "阿塞拜疆", "Azerbaijan", Asia, 240, None, "gyd az"),
    city!("tbilisi", "第比利斯", "Tbilisi", "格鲁吉亚", "Georgia", Asia, 240, None, "tbs ge 提比里斯"),
    city!("yerevan", "埃里温", "Yerevan", "亚美尼亚", "Armenia", Asia, 240, None, "evn am 葉里溫"),

    // ── 欧洲 ──
    city!("manchester", "曼彻斯特", "Manchester", "英国", "UK", Europe, 0, Eu, "man uk"),
    city!("edinburgh", "爱丁堡", "Edinburgh", "英国", "UK", Europe, 0, Eu, "edi uk"),
    city!("dublin", "都柏林", "Dublin", "爱尔兰", "Ireland", Europe, 0, Eu, "dub ie"),
    city!("lisbon", "里斯本", "Lisbon", "葡萄牙", "Portugal", Europe, 0, Eu, "lis pt"),
    city!("reykjavik", "雷克雅未克", "Reykjavik", "冰岛", "Iceland", Europe, 0, None, "rek kef is 雷克雅維克"),
    city!("madrid", "马德里", "Madrid", "西班牙", "Spain", Europe, 60, Eu, "mad es"),
    city!("barcelona", "巴塞罗那", "Barcelona", "西班牙", "Spain", Europe, 60, Eu, "bcn es 巴塞隆納"),
    city!("lyon", "里昂", "Lyon", "法国", "France", Europe, 60, Eu, "lys fr"),
    city!("marseille", "马赛", "Marseille", "法国", "France", Europe, 60, Eu, "mrs fr"),
    city!("amsterdam", "阿姆斯特丹", "Amsterdam", "荷兰", "Netherlands", Europe, 60, Eu, "ams nl 荷蘭"),
    city!("brussels", "布鲁塞尔", "Brussels", "比利时", "Belgium", Europe, 60, Eu, "bru be"),
    city!("luxembourg", "卢森堡", "Luxembourg", "卢森堡", "Luxembourg", Europe, 60, Eu, "lux lu"),
    city!("frankfurt", "法兰克福", "Frankfurt", "德国", "Germany", Europe, 60, Eu, "fra de"),
    city!("munich", "慕尼黑", "Munich", "德国", "Germany", Europe, 60, Eu, "muc de"),
    city!("hamburg", "汉堡", "Hamburg", "德国", "Germany", Europe, 60, Eu, "ham de"),
    city!("geneva", "日内瓦", "Geneva", "瑞士", "Switzerland", Europe, 60, Eu, "gva ch"),
    city!("vienna", "维也纳", "Vienna", "奥地利", "Austria", Europe, 60, Eu, "vie at 維也納"),
    city!("rome", "罗马", "Rome", "意大利", "Italy", Europe, 60, Eu, "rom fco it 義大利"),
    city!("milan", "米兰", "Milan", "意大利", "Italy", Europe, 60, Eu, "mil mxp it"),
    city!("venice", "威尼斯", "Venice", "意大利", "Italy", Europe, 60, Eu, "vce it"),
    city!("prague", "布拉格", "Prague", "捷克", "Czechia", Europe, 60, Eu, "prg cz"),
    city!("warsaw", "华沙", "Warsaw", "波兰", "Poland", Europe, 60, Eu, "waw pl"),
    city!("budapest", "布达佩斯", "Budapest", "匈牙利", "Hungary", Europe, 60, Eu, "bud hu"),
    city!("belgrade", "贝尔格莱德", "Belgrade", "塞尔维亚", "Serbia", Europe, 60, Eu, "beg rs"),
    city!("zagreb", "萨格勒布", "Zagreb", "克罗地亚", "Croatia", Europe, 60, Eu, "zag hr"),
    city!("stockholm", "斯德哥尔摩", "Stockholm", "瑞典", "Sweden", Europe, 60, Eu, "sto arn se"),
    city!("oslo", "奥斯陆", "Oslo", "挪威", "Norway", Europe, 60, Eu, "osl no"),
    city!("copenhagen", "哥本哈根", "Copenhagen", "丹麦", "Denmark", Europe, 60, Eu, "cph dk"),
    city!("helsinki", "赫尔辛基", "Helsinki", "芬兰", "Finland", Europe, 120, Eu, "hel fi"),
    city!("tallinn", "塔林", "Tallinn", "爱沙尼亚", "Estonia", Europe, 120, Eu, "tll ee"),
    city!("riga", "里加", "Riga", "拉脱维亚", "Latvia", Europe, 120, Eu, "rix lv"),
    city!("athens", "雅典", "Athens", "希腊", "Greece", Europe, 120, Eu, "ath gr"),
    city!("bucharest", "布加勒斯特", "Bucharest", "罗马尼亚", "Romania", Europe, 120, Eu, "otp ro"),
    city!("sofia", "索非亚", "Sofia", "保加利亚", "Bulgaria", Europe, 120, Eu, "sof bg 索菲亞"),
    city!("kyiv", "基辅", "Kyiv", "乌克兰", "Ukraine", Europe, 120, Eu, "iev kiev ua"),
    city!("minsk", "明斯克", "Minsk", "白俄罗斯", "Belarus", Europe, 180, None, "msq by"),
    city!("saint_petersburg", "圣彼得堡", "Saint Petersburg", "俄罗斯", "Russia", Europe, 180, None, "led spb ru"),
    // ── 俄罗斯亚洲区（按地理分入亚洲） ──
    city!("yekaterinburg", "叶卡捷琳堡", "Yekaterinburg", "俄罗斯", "Russia", Asia, 300, None, "svx ru"),
    city!("novosibirsk", "新西伯利亚", "Novosibirsk", "俄罗斯", "Russia", Asia, 420, None, "ovb ru"),
    city!("vladivostok", "海参崴", "Vladivostok", "俄罗斯", "Russia", Asia, 600, None, "vvo ru 符拉迪沃斯托克"),

    // ── 美洲：北美与拉丁美洲 ──
    city!("washington_dc", "华盛顿", "Washington, D.C.", "美国", "USA", Americas, -300, Us, "dc iad us"),
    city!("boston", "波士顿", "Boston", "美国", "USA", Americas, -300, Us, "bos us"),
    city!("miami", "迈阿密", "Miami", "美国", "USA", Americas, -300, Us, "mia us"),
    city!("atlanta", "亚特兰大", "Atlanta", "美国", "USA", Americas, -300, Us, "atl us"),
    city!("detroit", "底特律", "Detroit", "美国", "USA", Americas, -300, Us, "dtw us"),
    city!("houston", "休斯敦", "Houston", "美国", "USA", Americas, -360, Us, "iah us 休士頓"),
    city!("dallas", "达拉斯", "Dallas", "美国", "USA", Americas, -360, Us, "dfw us"),
    city!("austin", "奥斯汀", "Austin", "美国", "USA", Americas, -360, Us, "aus us"),
    city!("minneapolis", "明尼阿波利斯", "Minneapolis", "美国", "USA", Americas, -360, Us, "msp us"),
    city!("denver", "丹佛", "Denver", "美国", "USA", Americas, -420, Us, "den us mst"),
    city!("salt_lake_city", "盐湖城", "Salt Lake City", "美国", "USA", Americas, -420, Us, "slc us"),
    city!("phoenix", "凤凰城", "Phoenix", "美国", "USA", Americas, -420, None, "phx arizona us"),
    city!("seattle", "西雅图", "Seattle", "美国", "USA", Americas, -480, Us, "sea us"),
    city!("san_jose", "圣何塞", "San Jose", "美国", "USA", Americas, -480, Us, "sjc silicon valley us 聖荷西"),
    city!("las_vegas", "拉斯维加斯", "Las Vegas", "美国", "USA", Americas, -480, Us, "las vegas us"),
    city!("san_diego", "圣迭戈", "San Diego", "美国", "USA", Americas, -480, Us, "san us 聖地牙哥"),
    city!("anchorage", "安克雷奇", "Anchorage", "美国阿拉斯加", "USA (Alaska)", Americas, -540, Us, "anc alaska us 安克拉治"),
    city!("montreal", "蒙特利尔", "Montreal", "加拿大", "Canada", Americas, -300, Us, "yul ca 蒙特婁"),
    city!("ottawa", "渥太华", "Ottawa", "加拿大", "Canada", Americas, -300, Us, "yow ca"),
    city!("winnipeg", "温尼伯", "Winnipeg", "加拿大", "Canada", Americas, -360, Us, "ywg ca"),
    city!("calgary", "卡尔加里", "Calgary", "加拿大", "Canada", Americas, -420, Us, "yyc ca 卡加利"),
    city!("edmonton", "埃德蒙顿", "Edmonton", "加拿大", "Canada", Americas, -420, Us, "yeg ca 艾德蒙頓"),
    city!("halifax", "哈利法克斯", "Halifax", "加拿大", "Canada", Americas, -240, Us, "yhz ca"),
    city!("st_johns", "圣约翰斯", "St. John's", "加拿大", "Canada", Americas, -210, Us, "yyt newfoundland ca"),
    city!("mexico_city", "墨西哥城", "Mexico City", "墨西哥", "Mexico", Americas, -360, None, "mex cdmx mx"),
    city!("cancun", "坎昆", "Cancun", "墨西哥", "Mexico", Americas, -300, None, "cun mx"),
    city!("guadalajara", "瓜达拉哈拉", "Guadalajara", "墨西哥", "Mexico", Americas, -360, None, "gdl mx"),
    city!("havana", "哈瓦那", "Havana", "古巴", "Cuba", Americas, -300, Cuba, "hav cu"),
    city!("panama_city", "巴拿马城", "Panama City", "巴拿马", "Panama", Americas, -300, None, "pty pa"),
    city!("san_juan", "圣胡安", "San Juan", "波多黎各", "Puerto Rico", Americas, -240, None, "sju pr"),
    city!("bogota", "波哥大", "Bogota", "哥伦比亚", "Colombia", Americas, -300, None, "bog co"),
    city!("lima", "利马", "Lima", "秘鲁", "Peru", Americas, -300, None, "lim pe"),
    city!("quito", "基多", "Quito", "厄瓜多尔", "Ecuador", Americas, -300, None, "uio ec"),
    city!("caracas", "加拉加斯", "Caracas", "委内瑞拉", "Venezuela", Americas, -240, None, "ccs ve 卡拉卡斯"),
    city!("santiago", "圣地亚哥", "Santiago", "智利", "Chile", Americas, -240, Chile, "scl cl 聖地牙哥"),
    city!("buenos_aires", "布宜诺斯艾利斯", "Buenos Aires", "阿根廷", "Argentina", Americas, -180, None, "eze bue ar"),
    city!("montevideo", "蒙得维的亚", "Montevideo", "乌拉圭", "Uruguay", Americas, -180, None, "mvd uy 蒙特維多"),
    city!("rio_de_janeiro", "里约热内卢", "Rio de Janeiro", "巴西", "Brazil", Americas, -180, None, "gig rio br"),

    // ── 大洋洲与太平洋 ──
    city!("brisbane", "布里斯班", "Brisbane", "澳大利亚", "Australia", Oceania, 600, None, "bne au 布里斯本"),
    city!("perth", "珀斯", "Perth", "澳大利亚", "Australia", Oceania, 480, None, "per au 伯斯"),
    city!("adelaide", "阿德莱德", "Adelaide", "澳大利亚", "Australia", Oceania, 570, Au, "adl au 阿德雷德"),
    city!("canberra", "堪培拉", "Canberra", "澳大利亚", "Australia", Oceania, 600, Au, "cbr au 坎培拉"),
    city!("darwin", "达尔文", "Darwin", "澳大利亚", "Australia", Oceania, 570, None, "drw au"),
    city!("hobart", "霍巴特", "Hobart", "澳大利亚", "Australia", Oceania, 600, Au, "hba au 荷巴特"),
    city!("wellington", "惠灵顿", "Wellington", "新西兰", "New Zealand", Oceania, 720, Nz, "wlg nz 威靈頓"),
    city!("christchurch", "基督城", "Christchurch", "新西兰", "New Zealand", Oceania, 720, Nz, "chc nz"),
    city!("suva", "苏瓦", "Suva", "斐济", "Fiji", Oceania, 720, None, "suv fj"),
    city!("guam", "关岛", "Guam", "关岛", "Guam", Oceania, 600, None, "gum gu"),

    // ── 非洲 ──
    city!("johannesburg", "约翰内斯堡", "Johannesburg", "南非", "South Africa", Africa, 120, None, "jnb za 約翰尼斯堡"),
    city!("cape_town", "开普敦", "Cape Town", "南非", "South Africa", Africa, 120, None, "cpt za"),
    city!("lagos", "拉各斯", "Lagos", "尼日利亚", "Nigeria", Africa, 60, None, "los ng 拉哥斯"),
    city!("accra", "阿克拉", "Accra", "加纳", "Ghana", Africa, 0, None, "acc gh"),
    city!("nairobi", "内罗毕", "Nairobi", "肯尼亚", "Kenya", Africa, 180, None, "nbo ke 奈洛比"),
    city!("addis_ababa", "亚的斯亚贝巴", "Addis Ababa", "埃塞俄比亚", "Ethiopia", Africa, 180, None, "add et 阿迪斯阿貝巴"),
    // 注：静态规则不含摩洛哥每年斋月临时回拨至 UTC+0
    city!("casablanca", "卡萨布兰卡", "Casablanca", "摩洛哥", "Morocco", Africa, 60, None, "cmn ma"),
    city!("algiers", "阿尔及尔", "Algiers", "阿尔及利亚", "Algeria", Africa, 60, None, "alg dz"),
    city!("tunis", "突尼斯", "Tunis", "突尼斯", "Tunisia", Africa, 60, None, "tun tn"),
    city!("dakar", "达喀尔", "Dakar", "塞内加尔", "Senegal", Africa, 0, None, "dkr sn"),
    city!("kinshasa", "金沙萨", "Kinshasa", "刚果（金）", "DR Congo", Africa, 60, None, "fih cd 金夏沙"),
    city!("port_louis", "路易港", "Port Louis", "毛里求斯", "Mauritius", Africa, 240, None, "mru mu 模里西斯"),
];

pub fn find_world_city(id: &str) -> Option<&'static WorldCityDef> {
    WORLD_CITY_CATALOG.iter().find(|c| c.id == id)
}

pub fn format_utc_offset(offset_min: i32) -> String {
    let (sign, abs) = (if offset_min < 0 { '-' } else { '+' }, offset_min.abs());
    if abs % 60 == 0 { format!("UTC{sign}{}", abs / 60) } else { format!("UTC{sign}{}:{:02}", abs / 60, abs % 60) }
}

pub fn current_city_utc_offset_label(def: &WorldCityDef) -> String {
    format_utc_offset(def.current_offset_min(read_system_and_local_time().0))
}

fn normalize_utc_query(s: &str) -> String {
    let Some(sign) = s.chars().next().filter(|&c| c == '+' || c == '-') else { return s.to_string() };
    let rest = &s[1..];
    if let Some((hs, ms)) = rest.split_once(':') {
        if let (Ok(h), Ok(m)) = (hs.parse::<u32>(), ms.parse::<u32>()) {
            if h <= 14 && m < 60 {
                let sgn = if h == 0 && m == 0 { '+' } else { sign };
                return if m == 0 { format!("{sgn}{h}") } else { format!("{sgn}{h}:{m:02}") };
            }
        }
    } else if !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()) {
        if let Ok(h) = rest.parse::<u32>() {
            if h <= 14 { return format!("{}{h}", if h == 0 { '+' } else { sign }); }
        }
    }
    s.to_string()
}

/// 按地区与关键字检索城市，支持简/繁体中文、英文、国家、多词/繁体别名与当前/标准 UTC 偏移（如 `+08`、`-4:00`）。
pub fn search_world_cities(query: &str, region: WorldRegion, limit: usize) -> Vec<&'static WorldCityDef> {
    search_world_cities_at(query, region, limit, read_system_and_local_time().0)
}

fn search_world_cities_at(query: &str, region: WorldRegion, limit: usize, utc_st: SYSTEMTIME) -> Vec<&'static WorldCityDef> {
    let q = query.trim();
    if q.is_empty() {
        return WORLD_CITY_CATALOG.iter().filter(|c| region.matches(c.region)).take(limit).collect();
    }
    let ql = q.to_ascii_lowercase();
    let q_utc = normalize_utc_query(ql.strip_prefix("utc").or_else(|| ql.strip_prefix("gmt")).unwrap_or(&ql).trim());
    let mut scored: Vec<(u8, usize, &'static WorldCityDef)> = WORLD_CITY_CATALOG
        .iter()
        .enumerate()
        .filter(|(_, c)| region.matches(c.region))
        .filter_map(|(i, c)| {
            let r = match_city_rank(c, q, &ql, &q_utc, utc_st);
            (r > 0).then_some((r, i, c))
        })
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    scored.into_iter().take(limit).map(|(_, _, c)| c).collect()
}

fn match_city_rank(c: &WorldCityDef, q: &str, ql: &str, q_utc: &str, utc_st: SYSTEMTIME) -> u8 {
    let (en, trad) = (c.name_en.to_ascii_lowercase(), crate::i18n::to_zh_tw(c.name_zh));
    if c.name_zh == q || trad.as_ref() == q || en == ql || c.id == ql { return 100; }
    if c.name_zh.starts_with(q) || trad.starts_with(q) || en.starts_with(ql) { return 85; }
    if c.name_zh.contains(q) || trad.contains(q) || en.contains(ql) { return 70; }
    for tok in c.aliases.split_ascii_whitespace() {
        let tt = crate::i18n::to_zh_tw(tok);
        if tok.eq_ignore_ascii_case(q) || tok == q || tt.as_ref() == q { return 80; }
        if tok.to_ascii_lowercase().starts_with(ql) || tok.contains(q) || tt.contains(q) { return 62; }
    }
    if c.aliases.to_ascii_lowercase().contains(ql) || crate::i18n::to_zh_tw(c.aliases).contains(q) { return 66; }
    if c.country_zh.contains(q) || crate::i18n::to_zh_tw(c.country_zh).contains(q) || c.country_en.to_ascii_lowercase().contains(ql) {
        return 50;
    }
    if q_utc.starts_with(['+', '-']) {
        let cur = format_utc_offset(c.current_offset_min(utc_st));
        let std_o = format_utc_offset(c.std_offset_min);
        let (ct, st) = (cur.strip_prefix("UTC").unwrap_or(&cur), std_o.strip_prefix("UTC").unwrap_or(&std_o));
        if ct == q_utc { return 48; }
        if st == q_utc { return 45; }
        if ct.starts_with(q_utc) || st.starts_with(q_utc) { return 35; }
    }
    0
}

pub fn local_city_name_from_offset(offset_min: i32) -> &'static str {
    match offset_min {
        480 => "北京",
        540 => "东京",
        420 => "曼谷",
        330 => "孟买",
        240 => "迪拜",
        180 => "莫斯科",
        120 => "开罗",
        60 => "巴黎",
        0 => "伦敦",
        -180 => "圣保罗",
        -240 | -300 => "纽约",
        -360 => "芝加哥",
        -420 | -480 => "洛杉矶",
        -600 => "檀香山",
        600 | 660 => "悉尼",
        720 | 780 => "奥克兰",
        _ => "本地",
    }
}

pub fn default_world_cities() -> Vec<String> {
    vec![
        "tokyo".to_string(),
        "london".to_string(),
        "new_york".to_string(),
    ]
}

pub const ALARM_LABEL_PRESETS: &[&str] = &["闹钟", "起床", "会议", "喝水", "下班", "休息"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlarmItem {
    pub id: u64,
    pub hour: u8,
    pub minute: u8,
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Bitmask: bit0=Mon, bit1=Tue, ..., bit6=Sun; 0 = 仅一次
    #[serde(default)]
    pub repeat_mask: u8,
    #[serde(default)]
    pub label: String,
    /// 可选单闹钟铃声覆盖；None 表示跟随全局闹钟铃声设置
    #[serde(default)]
    pub ringtone: Option<AlarmRingtone>,
}

fn default_true() -> bool {
    true
}

impl AlarmItem {
    pub fn time_text(&self) -> String {
        format!("{:02}:{:02}", self.hour.min(23), self.minute.min(59))
    }

    pub fn repeat_summary(&self) -> String {
        let mask = self.repeat_mask & 0x7F;
        if crate::i18n::is_english() {
            return match mask {
                0 => "Once".to_string(),
                0x7F => "Daily".to_string(),
                0x1F => "Weekdays".to_string(),
                0x60 => "Weekends".to_string(),
                _ => {
                    const NAMES: [&str; 7] = ["Mo", "Tu", "We", "Th", "Fr", "Sa", "Su"];
                    NAMES
                        .iter()
                        .enumerate()
                        .filter(|(i, _)| (mask & (1 << i)) != 0)
                        .map(|(_, &n)| n)
                        .collect::<Vec<_>>()
                        .join(" ")
                }
            };
        }
        match mask {
            0 => "仅一次".to_string(),
            0x7F => "每天".to_string(),
            0x1F => "工作日".to_string(),
            0x60 => "周末".to_string(),
            _ => {
                const NAMES: [&str; 7] = ["一", "二", "三", "四", "五", "六", "日"];
                let mut out = String::from("周");
                for (i, n) in NAMES.iter().enumerate() {
                    if (mask & (1 << i)) != 0 {
                        out.push_str(n);
                    }
                }
                out
            }
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct WorldClockEntry {
    pub id: &'static str,
    pub name_zh: &'static str,
    pub name_en: &'static str,
    pub hour: u8,
    pub minute: u8,
    pub is_daytime: bool,
    pub relative_text: String,
}

impl WorldClockEntry {
    #[inline] pub fn display_name(&self) -> &'static str { crate::i18n::pick(self.name_zh, self.name_en) }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct StopwatchLap {
    pub index: u32,
    pub split_ms: u64,
    pub total_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RingingKind {
    Alarm,
    Timer,
    PomodoroFocusDone,
    PomodoroBreakDone,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClockSoundCommand {
    Start {
        ringtone_override: Option<AlarmRingtone>,
    },
    Stop,
}

#[derive(Debug, Clone)]
pub struct ClockRingingAlert {
    pub kind: RingingKind,
    pub alarm_id: Option<u64>,
    pub ringtone_override: Option<AlarmRingtone>,
    pub title: String,
    pub detail: String,
    pub started_at: Instant,
    pub sound_playing: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ClockCompactAccent {
    #[default]
    Neutral,
    Focus,
    Break,
    Countdown,
    Stopwatch,
    Ringing,
}

#[derive(Debug, Clone, Default)]
pub struct ClockSnapshot {
    pub local_hour: u8,
    pub local_minute: u8,
    pub local_second: u8,
    pub world_clocks: Vec<WorldClockEntry>,
    pub next_alarm_hint: String,
    pub stopwatch_running: bool,
    pub stopwatch_elapsed_ms: u64,
    pub stopwatch_laps: Vec<StopwatchLap>,
    pub stopwatch_fastest_idx: Option<u32>,
    pub stopwatch_slowest_idx: Option<u32>,
    pub timer_mode: TimerMode,
    pub timer_running: bool,
    pub timer_remaining_ms: u64,
    pub timer_total_ms: u64,
    pub pomo_phase: PomodoroPhase,
    pub pomo_cycle_pos: u8,
    pub pomo_completed_today: u32,
    pub ringing_title: Option<String>,
    pub ringing_detail: Option<String>,
    pub ringing_can_snooze: bool,
    pub ringing_pulse: f32,
    pub compact_text: String,
    pub compact_secondary: String,
    pub compact_dual_sw: String,
    pub compact_progress: Option<f32>,
    pub compact_accent: ClockCompactAccent,
}

#[derive(Debug, Clone)]
struct SnoozedAlarm {
    alarm_id: u64,
    label: String,
    ringtone_override: Option<AlarmRingtone>,
    fire_at: Instant,
}

pub struct ClockService {
    // Stopwatch
    sw_accum_ms: u64,
    sw_started_at: Option<Instant>,
    sw_laps: Vec<StopwatchLap>,
    // Timer & Pomodoro
    timer_mode: TimerMode,
    countdown_total_ms: u64,
    countdown_rem_ms: u64,
    pomo_phase: PomodoroPhase,
    pomo_total_ms: u64,
    pomo_rem_ms: u64,
    pomo_cycle_pos: u8,
    pomo_completed_today: u32,
    pomo_day_key: u32,
    timer_started_at: Option<Instant>,
    // Alarm firing & snooze
    last_alarm_fired: Vec<(u64, u32, u16)>,
    snoozed: Vec<SnoozedAlarm>,
    ringing: Option<ClockRingingAlert>,
    // Pending side-effects for IslandWindow/main
    pending_sound_cmd: Option<ClockSoundCommand>,
    pending_toast: Option<(String, String)>,
    pending_disable_alarm_ids: Vec<u64>,
    // Sync throttle
    last_sec_stamp: u32,
    last_cfg_hash: u64,
    snapshot: ClockSnapshot,
}

impl Default for ClockService {
    fn default() -> Self {
        Self::new()
    }
}

impl ClockService {
    pub fn new() -> Self {
        let mut svc = Self {
            sw_accum_ms: 0,
            sw_started_at: None,
            sw_laps: Vec::new(),
            timer_mode: TimerMode::Countdown,
            countdown_total_ms: 5 * 60 * 1000,
            countdown_rem_ms: 5 * 60 * 1000,
            pomo_phase: PomodoroPhase::Focus,
            pomo_total_ms: 25 * 60 * 1000,
            pomo_rem_ms: 25 * 60 * 1000,
            pomo_cycle_pos: 0,
            pomo_completed_today: 0,
            pomo_day_key: 0,
            timer_started_at: None,
            last_alarm_fired: Vec::new(),
            snoozed: Vec::new(),
            ringing: None,
            pending_sound_cmd: None,
            pending_toast: None,
            pending_disable_alarm_ids: Vec::new(),
            last_sec_stamp: u32::MAX,
            last_cfg_hash: 0,
            snapshot: ClockSnapshot::default(),
        };
        svc.rebuild_snapshot_now(&default_world_cities(), "", &[], ClockWidgetStyle::Smart, 25, 5, 15);
        svc
    }

    pub fn snapshot(&self) -> &ClockSnapshot {
        &self.snapshot
    }

    pub fn is_realtime_active(&self, expanded_on_clock: bool, active_tab: ClockTab) -> bool {
        if self.ringing.is_some() {
            return true;
        }
        if self.sw_started_at.is_some() {
            return expanded_on_clock && active_tab == ClockTab::Stopwatch || !expanded_on_clock;
        }
        if self.timer_started_at.is_some() && expanded_on_clock && active_tab == ClockTab::Timer {
            return true;
        }
        false
    }

    pub fn take_pending_sound_cmd(&mut self) -> Option<ClockSoundCommand> {
        self.pending_sound_cmd.take()
    }

    pub fn take_pending_toast(&mut self) -> Option<(String, String)> {
        self.pending_toast.take()
    }

    pub fn take_pending_disable_alarm_ids(&mut self) -> Vec<u64> {
        std::mem::take(&mut self.pending_disable_alarm_ids)
    }

    // --- Stopwatch controls ---

    pub fn stopwatch_toggle(&mut self) {
        let now = Instant::now();
        if let Some(started) = self.sw_started_at.take() {
            self.sw_accum_ms = self.sw_accum_ms.saturating_add(now.saturating_duration_since(started).as_millis() as u64);
        } else {
            self.sw_started_at = Some(now);
        }
        self.last_sec_stamp = u32::MAX;
    }

    pub fn stopwatch_lap_or_reset(&mut self) {
        if let Some(started) = self.sw_started_at {
            let total = self.sw_accum_ms.saturating_add(Instant::now().saturating_duration_since(started).as_millis() as u64);
            let prev_total = self.sw_laps.first().map_or(0, |l| l.total_ms);
            let split = total.saturating_sub(prev_total);
            let next_idx = self.sw_laps.len() as u32 + 1;
            self.sw_laps.insert(0, StopwatchLap { index: next_idx, split_ms: split, total_ms: total });
            if self.sw_laps.len() > 99 {
                self.sw_laps.truncate(99);
            }
        } else {
            self.sw_accum_ms = 0;
            self.sw_laps.clear();
        }
        self.last_sec_stamp = u32::MAX;
    }

    pub fn stopwatch_elapsed_ms_now(&self, now: Instant) -> u64 {
        match self.sw_started_at {
            Some(started) => self.sw_accum_ms.saturating_add(now.saturating_duration_since(started).as_millis() as u64),
            None => self.sw_accum_ms,
        }
    }

    // --- Timer & Pomodoro controls ---

    pub fn set_timer_mode(&mut self, mode: TimerMode, focus_min: u32, short_min: u32, long_min: u32) {
        if self.timer_mode == mode {
            return;
        }
        self.pause_timer_internal();
        self.timer_mode = mode;
        if mode == TimerMode::Pomodoro {
            let dur = self.pomo_phase_duration_ms(self.pomo_phase, focus_min, short_min, long_min);
            if self.pomo_total_ms != dur && self.pomo_rem_ms == self.pomo_total_ms {
                self.pomo_total_ms = dur;
                self.pomo_rem_ms = dur;
            }
        }
        self.last_sec_stamp = u32::MAX;
    }

    pub fn set_countdown_seconds(&mut self, secs: u64) {
        let clamped = secs.clamp(10, 23 * 3600 + 59 * 60 + 59);
        self.timer_started_at = None;
        self.timer_mode = TimerMode::Countdown;
        self.countdown_total_ms = clamped * 1000;
        self.countdown_rem_ms = clamped * 1000;
        self.last_sec_stamp = u32::MAX;
    }

    pub fn adjust_countdown_seconds(&mut self, delta_secs: i64) {
        self.timer_mode = TimerMode::Countdown;
        if self.timer_started_at.is_some() {
            let cur = self.current_timer_remaining_ms(Instant::now()) as i64;
            let next = (cur + delta_secs * 1000).clamp(1000, (23 * 3600 + 59 * 60 + 59) * 1000) as u64;
            self.countdown_rem_ms = next;
            if next > self.countdown_total_ms {
                self.countdown_total_ms = next;
            }
            self.timer_started_at = Some(Instant::now());
        } else {
            let cur_s = (self.countdown_rem_ms / 1000) as i64;
            let next_s = (cur_s + delta_secs).clamp(10, 23 * 3600 + 59 * 60 + 59) as u64;
            self.countdown_total_ms = next_s * 1000;
            self.countdown_rem_ms = next_s * 1000;
        }
        self.last_sec_stamp = u32::MAX;
    }

    pub fn timer_toggle(&mut self, focus_min: u32, short_min: u32, long_min: u32) {
        let now = Instant::now();
        if self.timer_started_at.is_some() {
            self.pause_timer_internal();
        } else {
            match self.timer_mode {
                TimerMode::Countdown => {
                    if self.countdown_rem_ms == 0 {
                        self.countdown_rem_ms = self.countdown_total_ms.max(60_000);
                    }
                }
                TimerMode::Pomodoro => {
                    let dur = self.pomo_phase_duration_ms(self.pomo_phase, focus_min, short_min, long_min);
                    if self.pomo_rem_ms == 0 {
                        self.pomo_total_ms = dur;
                        self.pomo_rem_ms = dur;
                    }
                }
            }
            self.timer_started_at = Some(now);
        }
        self.last_sec_stamp = u32::MAX;
    }

    pub fn timer_reset(&mut self, focus_min: u32, short_min: u32, long_min: u32) {
        self.timer_started_at = None;
        match self.timer_mode {
            TimerMode::Countdown => {
                self.countdown_rem_ms = self.countdown_total_ms;
            }
            TimerMode::Pomodoro => {
                let dur = self.pomo_phase_duration_ms(self.pomo_phase, focus_min, short_min, long_min);
                self.pomo_total_ms = dur;
                self.pomo_rem_ms = dur;
            }
        }
        self.last_sec_stamp = u32::MAX;
    }

    pub fn set_pomo_phase(&mut self, phase: PomodoroPhase, focus_min: u32, short_min: u32, long_min: u32) {
        self.timer_mode = TimerMode::Pomodoro;
        self.timer_started_at = None;
        self.pomo_phase = phase;
        let dur = self.pomo_phase_duration_ms(phase, focus_min, short_min, long_min);
        self.pomo_total_ms = dur;
        self.pomo_rem_ms = dur;
        self.last_sec_stamp = u32::MAX;
    }

    pub fn skip_pomo_phase(&mut self, focus_min: u32, short_min: u32, long_min: u32) {
        self.timer_mode = TimerMode::Pomodoro;
        self.timer_started_at = None;
        let next = match self.pomo_phase {
            PomodoroPhase::Focus => {
                self.pomo_cycle_pos = (self.pomo_cycle_pos + 1) % 4;
                if self.pomo_cycle_pos == 0 {
                    PomodoroPhase::LongBreak
                } else {
                    PomodoroPhase::ShortBreak
                }
            }
            PomodoroPhase::ShortBreak | PomodoroPhase::LongBreak => PomodoroPhase::Focus,
        };
        self.pomo_phase = next;
        let dur = self.pomo_phase_duration_ms(next, focus_min, short_min, long_min);
        self.pomo_total_ms = dur;
        self.pomo_rem_ms = dur;
        self.last_sec_stamp = u32::MAX;
    }

    pub fn stop_ringing(&mut self) {
        if let Some(alert) = self.ringing.take() {
            self.pending_sound_cmd = Some(ClockSoundCommand::Stop);
            if alert.kind == RingingKind::Timer && self.countdown_rem_ms == 0 {
                self.countdown_rem_ms = self.countdown_total_ms;
            }
        }
        self.last_sec_stamp = u32::MAX;
    }

    pub fn snooze_ringing(&mut self) {
        if let Some(alert) = self.ringing.take() {
            self.pending_sound_cmd = Some(ClockSoundCommand::Stop);
            if let Some(aid) = alert.alarm_id {
                self.snoozed.push(SnoozedAlarm {
                    alarm_id: aid,
                    label: alert.title,
                    ringtone_override: alert.ringtone_override,
                    fire_at: Instant::now() + Duration::from_secs(5 * 60),
                });
            }
        }
        self.last_sec_stamp = u32::MAX;
    }

    fn pause_timer_internal(&mut self) {
        if let Some(started) = self.timer_started_at.take() {
            let elapsed = Instant::now().saturating_duration_since(started).as_millis() as u64;
            match self.timer_mode {
                TimerMode::Countdown => {
                    self.countdown_rem_ms = self.countdown_rem_ms.saturating_sub(elapsed);
                }
                TimerMode::Pomodoro => {
                    self.pomo_rem_ms = self.pomo_rem_ms.saturating_sub(elapsed);
                }
            }
        }
    }

    fn pomo_phase_duration_ms(&self, phase: PomodoroPhase, focus_min: u32, short_min: u32, long_min: u32) -> u64 {
        let mins = match phase {
            PomodoroPhase::Focus => focus_min.clamp(1, 180),
            PomodoroPhase::ShortBreak => short_min.clamp(1, 60),
            PomodoroPhase::LongBreak => long_min.clamp(1, 90),
        };
        u64::from(mins) * 60 * 1000
    }

    fn current_timer_remaining_ms(&self, now: Instant) -> u64 {
        let base = match self.timer_mode {
            TimerMode::Countdown => self.countdown_rem_ms,
            TimerMode::Pomodoro => self.pomo_rem_ms,
        };
        match self.timer_started_at {
            Some(started) => base.saturating_sub(now.saturating_duration_since(started).as_millis() as u64),
            None => base,
        }
    }

    /// Polls clock state, alarms, timer/pomodoro completion, and stopwatch.
    /// Returns `true` when `snapshot` changed and the UI should repaint.
    #[allow(clippy::too_many_arguments)]
    pub fn poll(
        &mut self,
        world_cities: &[String],
        default_city_id: &str,
        alarms: &[AlarmItem],
        style: ClockWidgetStyle,
        pomo_focus_min: u32,
        pomo_short_min: u32,
        pomo_long_min: u32,
        pomo_auto_next: bool,
        alarm_sound: bool,
        expanded_on_clock: bool,
        active_tab: ClockTab,
    ) -> bool {
        let now = Instant::now();
        let (utc_st, local_st) = read_system_and_local_time();
        let day_key = u32::from(local_st.wYear) * 10000 + u32::from(local_st.wMonth) * 100 + u32::from(local_st.wDay);
        if self.pomo_day_key != day_key {
            self.pomo_day_key = day_key;
            self.pomo_completed_today = 0;
        }

        // Sync idle Pomodoro duration if user edited settings
        if self.timer_started_at.is_none() {
            let expected = self.pomo_phase_duration_ms(self.pomo_phase, pomo_focus_min, pomo_short_min, pomo_long_min);
            if self.pomo_total_ms != expected && self.pomo_rem_ms == self.pomo_total_ms {
                self.pomo_total_ms = expected;
                self.pomo_rem_ms = expected;
            }
        }

        let mut changed = false;

        // 1. Check timer / pomodoro completion
        if self.timer_started_at.is_some() && self.current_timer_remaining_ms(now) == 0 {
            self.timer_started_at = None;
            changed = true;
            match self.timer_mode {
                TimerMode::Countdown => {
                    self.countdown_rem_ms = 0;
                    self.trigger_ringing(
                        RingingKind::Timer,
                        None,
                        None,
                        "计时结束".to_string(),
                        if crate::i18n::is_english() {
                            format!("{} timer done", format_duration_brief(self.countdown_total_ms))
                        } else {
                            format!("{} 倒计时已完成", format_duration_brief(self.countdown_total_ms))
                        },
                        alarm_sound,
                    );
                }
                TimerMode::Pomodoro => {
                    self.pomo_rem_ms = 0;
                    match self.pomo_phase {
                        PomodoroPhase::Focus => {
                            self.pomo_completed_today = self.pomo_completed_today.saturating_add(1);
                            self.pomo_cycle_pos = (self.pomo_cycle_pos + 1) % 4;
                            let next_phase = if self.pomo_cycle_pos == 0 {
                                PomodoroPhase::LongBreak
                            } else {
                                PomodoroPhase::ShortBreak
                            };
                            self.pomo_phase = next_phase;
                            let dur = self.pomo_phase_duration_ms(next_phase, pomo_focus_min, pomo_short_min, pomo_long_min);
                            self.pomo_total_ms = dur;
                            self.pomo_rem_ms = dur;
                            if pomo_auto_next {
                                self.timer_started_at = Some(now);
                            }
                            self.trigger_ringing(
                                RingingKind::PomodoroFocusDone,
                                None,
                                None,
                                "专注完成".to_string(),
                                if crate::i18n::is_english() {
                                    format!("Focus #{} done · {}", self.pomo_completed_today, crate::i18n::tr(next_phase.label_zh()))
                                } else {
                                    format!("今日第 {} 个番茄，进入{}", self.pomo_completed_today, next_phase.label_zh())
                                },
                                alarm_sound,
                            );
                        }
                        PomodoroPhase::ShortBreak | PomodoroPhase::LongBreak => {
                            self.pomo_phase = PomodoroPhase::Focus;
                            let dur = self.pomo_phase_duration_ms(PomodoroPhase::Focus, pomo_focus_min, pomo_short_min, pomo_long_min);
                            self.pomo_total_ms = dur;
                            self.pomo_rem_ms = dur;
                            if pomo_auto_next {
                                self.timer_started_at = Some(now);
                            }
                            self.trigger_ringing(
                                RingingKind::PomodoroBreakDone,
                                None,
                                None,
                                "休息结束".to_string(),
                                "准备开始下一轮专注".to_string(),
                                alarm_sound,
                            );
                        }
                    }
                }
            }
        }

        // 2. Check snoozed alarms
        let mut due_snooze: Option<SnoozedAlarm> = None;
        if let Some(pos) = self.snoozed.iter().position(|s| now >= s.fire_at) {
            due_snooze = Some(self.snoozed.remove(pos));
        }
        if let Some(sn) = due_snooze {
            changed = true;
            self.trigger_ringing(
                RingingKind::Alarm,
                Some(sn.alarm_id),
                sn.ringtone_override,
                sn.label,
                if crate::i18n::is_english() {
                    format!("{:02}:{:02} Snoozed", local_st.wHour, local_st.wMinute)
                } else {
                    format!("{:02}:{:02} 稍后提醒", local_st.wHour, local_st.wMinute)
                },
                alarm_sound,
            );
        }

        // 3. Check scheduled alarms
        let hm = local_st.wHour * 60 + local_st.wMinute;
        let wd_bit = weekday_bit_from_systemtime(local_st.wDayOfWeek);
        for alarm in alarms {
            if !alarm.enabled {
                continue;
            }
            if alarm.hour as u16 != local_st.wHour || alarm.minute as u16 != local_st.wMinute {
                continue;
            }
            let mask = alarm.repeat_mask & 0x7F;
            if mask != 0 && (mask & wd_bit) == 0 {
                continue;
            }
            let key = (alarm.id, day_key, hm);
            if self.last_alarm_fired.contains(&key) {
                continue;
            }
            self.last_alarm_fired.push(key);
            if self.last_alarm_fired.len() > 32 {
                self.last_alarm_fired.drain(..16);
            }
            if mask == 0 {
                self.pending_disable_alarm_ids.push(alarm.id);
            }
            let title = if alarm.label.trim().is_empty() {
                "闹钟".to_string()
            } else {
                alarm.label.clone()
            };
            changed = true;
            self.trigger_ringing(
                RingingKind::Alarm,
                Some(alarm.id),
                alarm.ringtone,
                title,
                if crate::i18n::is_english() {
                    format!("{} Ringing", alarm.time_text())
                } else {
                    format!("{} 响铃中", alarm.time_text())
                },
                alarm_sound,
            );
            break;
        }

        // 4. Auto-silence after 60s or when user mutes alarm sound mid-ringing
        if let Some(alert) = &mut self.ringing {
            if now.saturating_duration_since(alert.started_at) >= Duration::from_secs(60) {
                self.ringing = None;
                self.pending_sound_cmd = Some(ClockSoundCommand::Stop);
                changed = true;
            } else if !alarm_sound && alert.sound_playing {
                alert.sound_playing = false;
                self.pending_sound_cmd = Some(ClockSoundCommand::Stop);
            }
        }

        // 5. Decide if snapshot needs rebuild
        let sec_stamp = u32::from(local_st.wHour) * 3600 + u32::from(local_st.wMinute) * 60 + u32::from(local_st.wSecond);
        let cfg_hash = hash_clock_cfg(world_cities, default_city_id, alarms, style, pomo_focus_min, pomo_short_min, pomo_long_min);
        let realtime = self.is_realtime_active(expanded_on_clock, active_tab);
        if !changed && !realtime && sec_stamp == self.last_sec_stamp && cfg_hash == self.last_cfg_hash {
            return false;
        }

        self.last_sec_stamp = sec_stamp;
        self.last_cfg_hash = cfg_hash;
        self.rebuild_snapshot(utc_st, local_st, now, world_cities, default_city_id, alarms, style);
        true
    }

    fn trigger_ringing(
        &mut self,
        kind: RingingKind,
        alarm_id: Option<u64>,
        ringtone_override: Option<AlarmRingtone>,
        title: String,
        detail: String,
        alarm_sound: bool,
    ) {
        let now = Instant::now();
        if alarm_sound {
            self.pending_sound_cmd = Some(ClockSoundCommand::Start { ringtone_override });
        }
        self.pending_toast = Some((title.clone(), detail.clone()));
        self.ringing = Some(ClockRingingAlert {
            kind,
            alarm_id,
            ringtone_override,
            title,
            detail,
            started_at: now,
            sound_playing: alarm_sound,
        });
    }

    fn rebuild_snapshot_now(
        &mut self,
        world_cities: &[String],
        default_city_id: &str,
        alarms: &[AlarmItem],
        style: ClockWidgetStyle,
        _focus_min: u32,
        _short_min: u32,
        _long_min: u32,
    ) {
        let (utc_st, local_st) = read_system_and_local_time();
        self.rebuild_snapshot(utc_st, local_st, Instant::now(), world_cities, default_city_id, alarms, style);
    }

    #[allow(clippy::too_many_arguments)]
    fn rebuild_snapshot(
        &mut self,
        utc_st: SYSTEMTIME,
        local_st: SYSTEMTIME,
        now: Instant,
        world_cities: &[String],
        default_city_id: &str,
        alarms: &[AlarmItem],
        style: ClockWidgetStyle,
    ) {
        let local_offset_min = local_utc_offset_minutes();
        let mut world_entries = Vec::with_capacity(world_cities.len());
        for cid in world_cities {
            if let Some(def) = find_world_city(cid) {
                world_entries.push(compute_world_clock(def, utc_st, local_st, local_offset_min));
            }
        }

        let sw_elapsed = self.stopwatch_elapsed_ms_now(now);
        let (fastest_idx, slowest_idx) = if self.sw_laps.len() >= 2 {
            let mut min_l = (self.sw_laps[0].split_ms, self.sw_laps[0].index);
            let mut max_l = (self.sw_laps[0].split_ms, self.sw_laps[0].index);
            for lap in &self.sw_laps[1..] {
                if lap.split_ms < min_l.0 {
                    min_l = (lap.split_ms, lap.index);
                }
                if lap.split_ms > max_l.0 {
                    max_l = (lap.split_ms, lap.index);
                }
            }
            (Some(min_l.1), Some(max_l.1))
        } else {
            (None, None)
        };

        let timer_rem = self.current_timer_remaining_ms(now);
        let timer_tot = match self.timer_mode {
            TimerMode::Countdown => self.countdown_total_ms.max(1000),
            TimerMode::Pomodoro => self.pomo_total_ms.max(1000),
        };

        let next_alarm_hint = compute_next_alarm_hint(alarms, local_st);

        let (ringing_title, ringing_detail, ringing_can_snooze, ringing_pulse) = if let Some(alert) = &self.ringing {
            let secs = now.saturating_duration_since(alert.started_at).as_secs_f32();
            let pulse = 0.5 + 0.5 * (secs * 5.2).sin();
            (
                Some(alert.title.clone()),
                Some(alert.detail.clone()),
                alert.kind == RingingKind::Alarm,
                pulse,
            )
        } else {
            (None, None, false, 0.0)
        };

        // Compact pill smart priority:
        // Ringing > Both Timer & Stopwatch > Timer > Stopwatch > Default City (or Local City) Time
        let (compact_text, compact_secondary, compact_dual_sw, compact_progress, compact_accent) =
            if let Some(alert) = &self.ringing {
                (
                    alert.title.clone(),
                    String::new(),
                    String::new(),
                    None,
                    ClockCompactAccent::Ringing,
                )
            } else if self.timer_started_at.is_some() {
                let prog = (timer_rem as f32 / timer_tot as f32).clamp(0.0, 1.0);
                let accent = match self.timer_mode {
                    TimerMode::Countdown => ClockCompactAccent::Countdown,
                    TimerMode::Pomodoro => match self.pomo_phase {
                        PomodoroPhase::Focus => ClockCompactAccent::Focus,
                        PomodoroPhase::ShortBreak | PomodoroPhase::LongBreak => ClockCompactAccent::Break,
                    },
                };
                let dual_sw = if self.sw_started_at.is_some() {
                    format_stopwatch_compact(sw_elapsed)
                } else {
                    String::new()
                };
                (
                    format_timer_mmss(timer_rem),
                    String::new(),
                    dual_sw,
                    Some(prog),
                    accent,
                )
            } else if self.sw_started_at.is_some() {
                (
                    format_stopwatch_compact(sw_elapsed),
                    String::new(),
                    String::new(),
                    None,
                    ClockCompactAccent::Stopwatch,
                )
            } else {
                let default_entry = if !default_city_id.is_empty() {
                    world_entries.iter().find(|e| e.id == default_city_id)
                } else {
                    None
                };
                let primary_label = if let Some(entry) = default_entry {
                    format!("{} {:02}:{:02}", crate::i18n::tr(entry.display_name()), entry.hour, entry.minute)
                } else {
                    let local_city = crate::i18n::tr(local_city_name_from_offset(local_offset_min));
                    format!("{} {:02}:{:02}", local_city, local_st.wHour, local_st.wMinute)
                };
                match style {
                    ClockWidgetStyle::WorldDual => {
                        let second_entry = world_entries
                            .iter()
                            .find(|e| default_entry.is_none_or(|d| d.id != e.id));
                        if let Some(sec_e) = second_entry {
                            (
                                primary_label,
                                format!("{} {:02}:{:02}", crate::i18n::tr(sec_e.display_name()), sec_e.hour, sec_e.minute),
                                String::new(),
                                None,
                                ClockCompactAccent::Neutral,
                            )
                        } else {
                            (primary_label, String::new(), String::new(), None, ClockCompactAccent::Neutral)
                        }
                    }
                    ClockWidgetStyle::Smart | ClockWidgetStyle::Compact => {
                        (primary_label, String::new(), String::new(), None, ClockCompactAccent::Neutral)
                    }
                }
            };

        self.snapshot = ClockSnapshot {
            local_hour: local_st.wHour as u8,
            local_minute: local_st.wMinute as u8,
            local_second: local_st.wSecond as u8,
            world_clocks: world_entries,
            next_alarm_hint,
            stopwatch_running: self.sw_started_at.is_some(),
            stopwatch_elapsed_ms: sw_elapsed,
            stopwatch_laps: self.sw_laps.clone(),
            stopwatch_fastest_idx: fastest_idx,
            stopwatch_slowest_idx: slowest_idx,
            timer_mode: self.timer_mode,
            timer_running: self.timer_started_at.is_some(),
            timer_remaining_ms: timer_rem,
            timer_total_ms: timer_tot,
            pomo_phase: self.pomo_phase,
            pomo_cycle_pos: self.pomo_cycle_pos,
            pomo_completed_today: self.pomo_completed_today,
            ringing_title,
            ringing_detail,
            ringing_can_snooze,
            ringing_pulse,
            compact_text,
            compact_secondary,
            compact_dual_sw,
            compact_progress,
            compact_accent,
        };
    }
}

// --- Formatting helpers ---

pub fn format_stopwatch_hero(ms: u64) -> String {
    let total_cs = ms / 10;
    let cs = total_cs % 100;
    let total_s = total_cs / 100;
    let s = total_s % 60;
    let total_m = total_s / 60;
    let m = total_m % 60;
    let h = total_m / 60;
    if h > 0 {
        format!("{:02}:{:02}:{:02}.{:02}", h, m, s, cs)
    } else {
        format!("{:02}:{:02}.{:02}", m, s, cs)
    }
}

pub fn format_stopwatch_compact(ms: u64) -> String {
    let total_ds = ms / 100;
    let ds = total_ds % 10;
    let total_s = total_ds / 10;
    let s = total_s % 60;
    let total_m = total_s / 60;
    let m = total_m % 60;
    let h = total_m / 60;
    if h > 0 {
        format!("{:02}:{:02}:{:02}", h, m, s)
    } else {
        format!("{:02}:{:02}.{}", m, s, ds)
    }
}

pub fn format_timer_mmss(ms: u64) -> String {
    let total_s = ms.div_ceil(1000);
    let s = total_s % 60;
    let total_m = total_s / 60;
    let m = total_m % 60;
    let h = total_m / 60;
    if h > 0 {
        format!("{:02}:{:02}:{:02}", h, m, s)
    } else {
        format!("{:02}:{:02}", m, s)
    }
}

fn format_duration_brief(ms: u64) -> String {
    let secs = ms / 1000;
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    if crate::i18n::is_english() {
        return if h > 0 && m > 0 {
            format!("{h}h {m}m")
        } else if h > 0 {
            format!("{h}h")
        } else if m > 0 && s > 0 {
            format!("{m}m {s}s")
        } else if m > 0 {
            format!("{m}m")
        } else {
            format!("{s}s")
        };
    }
    if h > 0 && m > 0 {
        format!("{}小时{}分", h, m)
    } else if h > 0 {
        format!("{}小时", h)
    } else if m > 0 && s > 0 {
        format!("{}分{}秒", m, s)
    } else if m > 0 {
        format!("{}分钟", m)
    } else {
        format!("{}秒", s)
    }
}

// --- Real UTC / Timezone / DST calculation ---

fn read_system_and_local_time() -> (SYSTEMTIME, SYSTEMTIME) {
    unsafe { (GetSystemTime(), GetLocalTime()) }
}

fn local_utc_offset_minutes() -> i32 {
    let mut tzi = TIME_ZONE_INFORMATION::default();
    let mode = unsafe { GetTimeZoneInformation(&mut tzi) };
    let bias = match mode {
        2 => tzi.Bias + tzi.DaylightBias,
        1 => tzi.Bias + tzi.StandardBias,
        _ => tzi.Bias,
    };
    -bias
}

fn weekday_bit_from_systemtime(dow: u16) -> u8 {
    // SYSTEMTIME: 0=Sun, 1=Mon, ..., 6=Sat -> bit0=Mon .. bit6=Sun
    let idx = if dow == 0 { 6 } else { (dow - 1).min(6) };
    1u8 << idx
}

fn days_from_civil(y: i32, m: u32, d: u32) -> i64 {
    let y = i64::from(y) - if m <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = i64::from(m);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn weekday_of_civil(y: i32, m: u32, d: u32) -> u32 {
    // 0 = Sun, 1 = Mon, ..., 6 = Sat (1970-01-01 was Thursday = 4)
    (days_from_civil(y, m, d) + 4).rem_euclid(7) as u32
}

fn nth_weekday_of_month(y: i32, m: u32, target_wd: u32, nth: u32) -> u32 {
    let first_wd = weekday_of_civil(y, m, 1);
    1 + (target_wd + 7 - first_wd) % 7 + (nth - 1) * 7
}

fn nth_sunday_of_month(y: i32, m: u32, nth: u32) -> u32 {
    nth_weekday_of_month(y, m, 0, nth)
}

fn days_in_month(y: i32, m: u32) -> u32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (y % 4 == 0 && y % 100 != 0) || (y % 400 == 0) {
                29
            } else {
                28
            }
        }
        _ => 30,
    }
}

fn last_weekday_of_month(y: i32, m: u32, target_wd: u32) -> u32 {
    let dim = days_in_month(y, m);
    let last_wd = weekday_of_civil(y, m, dim);
    dim - (last_wd + 7 - target_wd) % 7
}

fn last_sunday_of_month(y: i32, m: u32) -> u32 {
    last_weekday_of_month(y, m, 0)
}

fn is_dst_active_utc(rule: DstRule, std_offset_min: i32, utc_st: SYSTEMTIME) -> bool {
    if rule == DstRule::None {
        return false;
    }
    let y = i32::from(utc_st.wYear);
    let utc_min_of_year = (days_from_civil(y, u32::from(utc_st.wMonth), u32::from(utc_st.wDay))
        - days_from_civil(y, 1, 1))
        * 1440
        + i64::from(utc_st.wHour) * 60
        + i64::from(utc_st.wMinute);
    let to_year_min = |m: u32, d: u32, h: i64| -> i64 {
        (days_from_civil(y, m, d) - days_from_civil(y, 1, 1)) * 1440 + h * 60
    };
    match rule {
        DstRule::None => false,
        DstRule::Us => {
            // 2nd Sun Mar 02:00 local std -> 1st Sun Nov 02:00 local dst
            let start = to_year_min(3, nth_sunday_of_month(y, 3, 2), 2) - i64::from(std_offset_min);
            let end = to_year_min(11, nth_sunday_of_month(y, 11, 1), 2) - i64::from(std_offset_min + 60);
            utc_min_of_year >= start && utc_min_of_year < end
        }
        DstRule::Eu => {
            // Last Sun Mar 01:00 UTC -> Last Sun Oct 01:00 UTC
            let start = to_year_min(3, last_sunday_of_month(y, 3), 1);
            let end = to_year_min(10, last_sunday_of_month(y, 10), 1);
            utc_min_of_year >= start && utc_min_of_year < end
        }
        DstRule::Au => {
            // Southern hemisphere: 1st Sun Oct 02:00 std -> 1st Sun Apr 03:00 dst
            let end = to_year_min(4, nth_sunday_of_month(y, 4, 1), 3) - i64::from(std_offset_min + 60);
            let start = to_year_min(10, nth_sunday_of_month(y, 10, 1), 2) - i64::from(std_offset_min);
            utc_min_of_year < end || utc_min_of_year >= start
        }
        DstRule::Nz => {
            // Southern hemisphere: last Sun Sep 02:00 std -> 1st Sun Apr 03:00 dst
            let end = to_year_min(4, nth_sunday_of_month(y, 4, 1), 3) - i64::from(std_offset_min + 60);
            let start = to_year_min(9, last_sunday_of_month(y, 9), 2) - i64::from(std_offset_min);
            utc_min_of_year < end || utc_min_of_year >= start
        }
        DstRule::Egypt => {
            // 4月最后一个周五 00:00 本地标准时 -> 10月最后一个周四 24:00 本地夏令时
            let start = to_year_min(4, last_weekday_of_month(y, 4, 5), 0) - i64::from(std_offset_min);
            let end = to_year_min(10, last_weekday_of_month(y, 10, 4), 24) - i64::from(std_offset_min + 60);
            utc_min_of_year >= start && utc_min_of_year < end
        }
        DstRule::Israel => {
            // 3月最后一个周日前的周五 02:00 本地标准时 -> 10月最后一个周日 02:00 本地夏令时
            let fri_before_last_sun = last_sunday_of_month(y, 3).saturating_sub(2);
            let start = to_year_min(3, fri_before_last_sun, 2) - i64::from(std_offset_min);
            let end = to_year_min(10, last_sunday_of_month(y, 10), 2) - i64::from(std_offset_min + 60);
            utc_min_of_year >= start && utc_min_of_year < end
        }
        DstRule::Chile => {
            // 南半球：9月首个周六 24:00 本地标准时 -> 4月首个周六 24:00 本地夏令时
            let end = to_year_min(4, nth_weekday_of_month(y, 4, 6, 1), 24) - i64::from(std_offset_min + 60);
            let start = to_year_min(9, nth_weekday_of_month(y, 9, 6, 1), 24) - i64::from(std_offset_min);
            utc_min_of_year < end || utc_min_of_year >= start
        }
        DstRule::Lebanon => {
            // 3月最后一个周日 00:00 本地标准时 -> 10月最后一个周日 00:00 本地夏令时
            let start = to_year_min(3, last_sunday_of_month(y, 3), 0) - i64::from(std_offset_min);
            let end = to_year_min(10, last_sunday_of_month(y, 10), 0) - i64::from(std_offset_min + 60);
            utc_min_of_year >= start && utc_min_of_year < end
        }
        DstRule::Cuba => {
            // 3月第二个周日 00:00 本地标准时 -> 11月第一个周日 01:00 本地夏令时
            let start = to_year_min(3, nth_sunday_of_month(y, 3, 2), 0) - i64::from(std_offset_min);
            let end = to_year_min(11, nth_sunday_of_month(y, 11, 1), 1) - i64::from(std_offset_min + 60);
            utc_min_of_year >= start && utc_min_of_year < end
        }
    }
}

fn compute_world_clock(
    def: &'static WorldCityDef,
    utc_st: SYSTEMTIME,
    local_st: SYSTEMTIME,
    local_offset_min: i32,
) -> WorldClockEntry {
    let city_offset_min = def.current_offset_min(utc_st);
    let utc_total_min = days_from_civil(i32::from(utc_st.wYear), u32::from(utc_st.wMonth), u32::from(utc_st.wDay)) * 1440
        + i64::from(utc_st.wHour) * 60
        + i64::from(utc_st.wMinute);
    let city_total_min = utc_total_min + i64::from(city_offset_min);
    let city_day = city_total_min.div_euclid(1440);
    let min_of_day = city_total_min.rem_euclid(1440) as u32;
    let hour = (min_of_day / 60) as u8;
    let minute = (min_of_day % 60) as u8;

    let local_day = days_from_civil(i32::from(local_st.wYear), u32::from(local_st.wMonth), u32::from(local_st.wDay));
    let day_diff = city_day - local_day;
    let day_word = match day_diff {
        d if d < 0 => "昨天",
        d if d > 0 => "明天",
        _ => "今天",
    };

    let diff_min = city_offset_min - local_offset_min;
    let relative_text = format_relative_offset(day_word, diff_min);

    WorldClockEntry {
        id: def.id,
        name_zh: def.name_zh,
        name_en: def.name_en,
        hour,
        minute,
        is_daytime: (6..18).contains(&hour),
        relative_text,
    }
}

fn format_relative_offset(day_word: &str, diff_min: i32) -> String {
    let (en, sign, abs) = (crate::i18n::is_english(), if diff_min > 0 { '+' } else { '-' }, diff_min.abs());
    let (h, m) = (abs / 60, abs % 60);
    if en {
        let d = crate::i18n::tr(day_word);
        return match (diff_min, m) {
            (0, _) => format!("{d}, same TZ"),
            (_, 0) => format!("{d} {sign}{h}h"),
            (_, 30) => format!("{d} {sign}{h}.5h"),
            _ if h > 0 => format!("{d} {sign}{h}h{m}m"),
            _ => format!("{d} {sign}{m}m"),
        };
    }
    match (diff_min, m) {
        (0, _) => format!("{day_word} 同区"),
        (_, 0) => format!("{day_word} {sign}{h}小时"),
        (_, 30) => format!("{day_word} {sign}{h}.5小时"),
        _ if h > 0 => format!("{day_word} {sign}{h}小时{m}分"),
        _ => format!("{day_word} {sign}{m}分"),
    }
}

fn compute_next_alarm_hint(alarms: &[AlarmItem], local_st: SYSTEMTIME) -> String {
    let now_min = i32::from(local_st.wHour) * 60 + i32::from(local_st.wMinute);
    let today_wd = if local_st.wDayOfWeek == 0 { 6 } else { (local_st.wDayOfWeek - 1) as i32 };
    let mut best_delta: Option<i32> = None;

    for a in alarms {
        if !a.enabled {
            continue;
        }
        let target_min = i32::from(a.hour.min(23)) * 60 + i32::from(a.minute.min(59));
        let mask = a.repeat_mask & 0x7F;
        let delta = if mask == 0 {
            let d = target_min - now_min;
            if d > 0 { d } else { d + 1440 }
        } else {
            let mut found = None;
            for day_off in 0..8 {
                let wd = (today_wd + day_off) % 7;
                if (mask & (1u8 << wd)) != 0 {
                    let d = day_off * 1440 + (target_min - now_min);
                    if d > 0 {
                        found = Some(d);
                        break;
                    }
                }
            }
            match found {
                Some(v) => v,
                None => continue,
            }
        };
        best_delta = Some(match best_delta {
            Some(prev) => prev.min(delta),
            None => delta,
        });
    }

    match best_delta {
        None => String::new(),
        Some(mins) => {
            let d = mins / 1440;
            let h = (mins % 1440) / 60;
            let m = mins % 60;
            if crate::i18n::is_english() {
                if d > 0 {
                    format!("In {d}d {h}h")
                } else if h > 0 && m > 0 {
                    format!("In {h}h {m}m")
                } else if h > 0 {
                    format!("In {h}h")
                } else {
                    format!("In {}m", m.max(1))
                }
            } else if d > 0 {
                format!("{}天{}小时后响铃", d, h)
            } else if h > 0 && m > 0 {
                format!("{}小时{}分后响铃", h, m)
            } else if h > 0 {
                format!("{}小时后响铃", h)
            } else {
                format!("{}分钟后响铃", m.max(1))
            }
        }
    }
}

fn hash_clock_cfg(
    world_cities: &[String],
    default_city_id: &str,
    alarms: &[AlarmItem],
    style: ClockWidgetStyle,
    focus_min: u32,
    short_min: u32,
    long_min: u32,
) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    let mix = |h: &mut u64, v: u64| {
        *h ^= v;
        *h = h.wrapping_mul(0x100000001b3);
    };
    mix(&mut h, style.to_index() as u64);
    mix(&mut h, u64::from(focus_min));
    mix(&mut h, u64::from(short_min));
    mix(&mut h, u64::from(long_min));
    for &b in default_city_id.as_bytes() {
        mix(&mut h, u64::from(b));
    }
    mix(&mut h, 0xFE);
    for c in world_cities {
        for &b in c.as_bytes() {
            mix(&mut h, u64::from(b));
        }
        mix(&mut h, 0xFF);
    }
    for a in alarms {
        mix(&mut h, a.id);
        let rt_tag = a.ringtone.map_or(0u64, |r| (r.to_index() as u64) + 1);
        mix(
            &mut h,
            (rt_tag << 25)
                | (u64::from(a.hour) << 16)
                | (u64::from(a.minute) << 8)
                | u64::from(a.repeat_mask)
                | if a.enabled { 1 << 24 } else { 0 },
        );
        for &b in a.label.as_bytes() {
            mix(&mut h, u64::from(b));
        }
    }
    h
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn world_city_catalog_search_and_ringing_commands() {
        assert!(WORLD_CITY_CATALOG.len() >= 140);
        let mut seen = HashSet::new();
        for c in WORLD_CITY_CATALOG {
            assert!(seen.insert(c.id) && !c.name_zh.is_empty() && !c.name_en.is_empty());
            assert!((-720..=840).contains(&c.std_offset_min) && c.region != WorldRegion::All);
        }
        for legacy in ["beijing", "tokyo", "seoul", "singapore", "bangkok", "dubai", "mumbai", "sydney", "auckland", "london", "paris", "berlin", "zurich", "moscow", "new_york", "los_angeles", "chicago", "toronto", "vancouver", "sao_paulo", "cairo", "honolulu"] {
            assert!(find_world_city(legacy).is_some(), "missing legacy {legacy}");
        }
        for reg in [WorldRegion::Asia, WorldRegion::Europe, WorldRegion::Americas, WorldRegion::Oceania, WorldRegion::Africa] {
            assert!(WORLD_CITY_CATALOG.iter().filter(|c| c.region == reg).count() >= 10);
        }
        for (q, reg, expect) in [("旧金山", WorldRegion::All, "san_francisco"), ("雪梨", WorldRegion::All, "sydney"), ("東京", WorldRegion::All, "tokyo"), ("nyc", WorldRegion::Americas, "new_york"), ("+5:45", WorldRegion::Asia, "kathmandu")] {
            assert_eq!(search_world_cities(q, reg, 5).first().map(|c| c.id), Some(expect));
        }
        let mut svc = ClockService::new();
        svc.trigger_ringing(RingingKind::Alarm, Some(42), Some(AlarmRingtone::Classic), "起床".into(), "07:00 响铃中".into(), true);
        assert_eq!(svc.take_pending_sound_cmd(), Some(ClockSoundCommand::Start { ringtone_override: Some(AlarmRingtone::Classic) }));
        svc.stop_ringing();
        assert_eq!(svc.take_pending_sound_cmd(), Some(ClockSoundCommand::Stop));
    }

    #[test]
    fn world_clock_dst_and_relative_offset_are_accurate() {
        let utc_summer = SYSTEMTIME {
            wYear: 2026,
            wMonth: 7,
            wDay: 15,
            wHour: 12,
            wMinute: 0,
            wSecond: 0,
            ..Default::default()
        };
        let local_bj = SYSTEMTIME {
            wYear: 2026,
            wMonth: 7,
            wDay: 15,
            wHour: 20,
            wMinute: 0,
            wSecond: 0,
            ..Default::default()
        };
        let ny = find_world_city("new_york").unwrap();
        let entry = compute_world_clock(ny, utc_summer, local_bj, 480);
        // July: NY is EDT (UTC-4), so 12:00 UTC = 08:00 NY, diff = -12h from Beijing
        assert_eq!((entry.hour, entry.minute), (8, 0));
        assert!(entry.is_daytime);
        assert_eq!(entry.relative_text, "今天 -12小时");

        let tokyo = find_world_city("tokyo").unwrap();
        let tk = compute_world_clock(tokyo, utc_summer, local_bj, 480);
        assert_eq!((tk.hour, tk.minute), (21, 0));
        assert!(!tk.is_daytime);
        assert_eq!(tk.relative_text, "今天 +1小时");

        // 开罗（7 月夏令时 UTC+3）与加德满都（+5:45 相对北京 -2h15m）
        let cairo = find_world_city("cairo").unwrap();
        let cai = compute_world_clock(cairo, utc_summer, local_bj, 480);
        assert_eq!((cai.hour, cai.minute), (15, 0));

        let ktm = find_world_city("kathmandu").unwrap();
        let ktm_e = compute_world_clock(ktm, utc_summer, local_bj, 480);
        assert_eq!((ktm_e.hour, ktm_e.minute), (17, 45));
        assert_eq!(ktm_e.relative_text, "今天 -2小时15分");

        // 智利南半球夏令时（含 9/1、4/1 恰为周日的 2024/2029 边界：首个周六 24:00）
        let scl = find_world_city("santiago").unwrap();
        let st = |y, m, d, h| SYSTEMTIME { wYear: y, wMonth: m, wDay: d, wHour: h, ..Default::default() };
        assert_eq!(scl.current_offset_min(st(2026, 1, 15, 12)), -180);
        assert_eq!(scl.current_offset_min(utc_summer), -240);
        assert_eq!(scl.current_offset_min(st(2024, 9, 1, 12)), -240);
        assert_eq!(scl.current_offset_min(st(2024, 9, 8, 5)), -180);
        assert_eq!(scl.current_offset_min(st(2029, 4, 1, 12)), -180);
        assert_eq!(scl.current_offset_min(st(2029, 4, 8, 4)), -240);

        // 黎巴嫩与古巴专属切换时刻 + 多词/繁体别名/补零与夏令时 UTC 搜索
        let bey = find_world_city("beirut").unwrap();
        assert_eq!(bey.current_offset_min(st(2026, 3, 28, 22)), 180);
        let hav = find_world_city("havana").unwrap();
        assert_eq!(hav.current_offset_min(st(2026, 3, 8, 5)), -240);
        assert_eq!(search_world_cities_at("silicon valley", WorldRegion::All, 5, utc_summer).first().map(|c| c.id), Some("san_jose"));
        assert_eq!(search_world_cities_at("漢城", WorldRegion::Asia, 5, utc_summer).first().map(|c| c.id), Some("seoul"));
        assert!(search_world_cities_at("+01:00", WorldRegion::Europe, 10, utc_summer).iter().any(|c| c.id == "london"));
        assert!(search_world_cities_at("-04", WorldRegion::Americas, 10, utc_summer).iter().any(|c| c.id == "new_york"));
    }

    #[test]
    fn stopwatch_lap_fastest_slowest_and_reset() {
        let mut svc = ClockService::new();
        svc.sw_accum_ms = 12_340;
        svc.sw_started_at = Some(Instant::now());
        svc.stopwatch_lap_or_reset();
        svc.sw_accum_ms = 20_000;
        svc.stopwatch_lap_or_reset();
        svc.sw_accum_ms = 45_000;
        svc.stopwatch_lap_or_reset();
        svc.stopwatch_toggle(); // pause
        let changed = svc.poll(&[], "", &[], ClockWidgetStyle::Smart, 25, 5, 15, true, false, true, ClockTab::Stopwatch);
        assert!(changed);
        let snap = svc.snapshot();
        assert_eq!(snap.stopwatch_laps.len(), 3);
        assert_eq!(snap.stopwatch_fastest_idx, Some(2)); // ~7.66s
        assert_eq!(snap.stopwatch_slowest_idx, Some(3)); // ~25.0s
        svc.stopwatch_lap_or_reset(); // reset while paused
        assert_eq!(svc.sw_accum_ms, 0);
        assert!(svc.sw_laps.is_empty());
    }

    #[test]
    fn compact_shows_default_city_and_both_timer_and_stopwatch_simultaneously() {
        let mut svc = ClockService::new();
        let cities = vec!["tokyo".to_string(), "new_york".to_string()];
        // 1. Default city = tokyo -> idle shows "东京 HH:MM"
        svc.poll(&cities, "tokyo", &[], ClockWidgetStyle::Smart, 25, 5, 15, true, false, false, ClockTab::WorldClock);
        assert!(svc.snapshot().compact_text.starts_with("东京 "), "got: {}", svc.snapshot().compact_text);
        assert!(svc.snapshot().compact_dual_sw.is_empty());

        // 2. Both Timer AND Stopwatch running -> both displayed simultaneously!
        svc.timer_toggle(25, 5, 15);
        svc.stopwatch_toggle();
        svc.poll(&cities, "tokyo", &[], ClockWidgetStyle::Smart, 25, 5, 15, true, false, false, ClockTab::WorldClock);
        let snap = svc.snapshot();
        assert!(snap.compact_progress.is_some(), "timer ring must be active");
        assert!(!snap.compact_text.is_empty(), "timer text must be present");
        assert!(!snap.compact_dual_sw.is_empty(), "stopwatch text must also be displayed simultaneously");
    }

    #[test]
    fn pomodoro_cycle_advances_to_long_break_on_fourth_focus() {
        let mut svc = ClockService::new();
        svc.set_timer_mode(TimerMode::Pomodoro, 25, 5, 15);
        assert_eq!(svc.pomo_phase, PomodoroPhase::Focus);
        for expected_break in [
            PomodoroPhase::ShortBreak,
            PomodoroPhase::ShortBreak,
            PomodoroPhase::ShortBreak,
            PomodoroPhase::LongBreak,
        ] {
            svc.skip_pomo_phase(25, 5, 15);
            assert_eq!(svc.pomo_phase, expected_break);
            svc.skip_pomo_phase(25, 5, 15);
            assert_eq!(svc.pomo_phase, PomodoroPhase::Focus);
        }
    }

    #[test]
    fn alarm_repeat_summary_and_next_hint() {
        let a = AlarmItem {
            id: 1,
            hour: 7,
            minute: 30,
            enabled: true,
            repeat_mask: 0x1F,
            label: "起床".to_string(),
            ringtone: Some(AlarmRingtone::Radar),
        };
        assert_eq!(a.repeat_summary(), "工作日");
        let local = SYSTEMTIME {
            wYear: 2026,
            wMonth: 12,
            wDay: 15,
            wDayOfWeek: 2, // Tue
            wHour: 6,
            wMinute: 0,
            ..Default::default()
        };
        assert_eq!(compute_next_alarm_hint(&[a], local), "1小时30分后响铃");
    }
}
