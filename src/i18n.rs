use std::borrow::Cow;
use std::fmt;
use std::ops::Deref;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};

use crate::config::AppLanguage;

#[link(name = "kernel32")]
extern "system" {
    fn GetUserDefaultUILanguage() -> u16;
}

const LANG_ZH_CN: u8 = 0;
const LANG_ZH_TW: u8 = 1;
const LANG_EN_US: u8 = 2;

static ACTIVE_LANG: AtomicU8 = AtomicU8::new(LANG_ZH_CN);

const ZH_TW_CACHE_CAP: usize = 256;
const ZH_TW_CACHE_MAX_KEY_BYTES: usize = 96;
const ZH_TW_CACHE_MAX_TOTAL_BYTES: usize = 16 * 1024;

struct ZhTwCache {
    // (简体键, 繁体值, clock 二次机会引用位)；只缓存确需转换的条目，避免 Borrowed 短串占用槽位
    entries: Vec<(Box<str>, Arc<str>, bool)>,
    hand: usize,
    total_bytes: usize,
}

impl ZhTwCache {
    const fn new() -> Self {
        Self {
            entries: Vec::new(),
            hand: 0,
            total_bytes: 0,
        }
    }

    fn clear(&mut self) {
        self.entries = Vec::new();
        self.hand = 0;
        self.total_bytes = 0;
    }

    fn get(&mut self, key: &str) -> Option<Arc<str>> {
        let entry = self.entries.iter_mut().find(|(k, _, _)| &**k == key)?;
        entry.2 = true;
        Some(Arc::clone(&entry.1))
    }

    fn insert(&mut self, key: &str, val: Arc<str>) {
        let entry_bytes = key.len() + val.len();
        if entry_bytes <= ZH_TW_CACHE_MAX_TOTAL_BYTES
            && self.entries.iter().all(|(k, _, _)| &**k != key)
        {
            self.evict_for(entry_bytes);
            self.total_bytes += entry_bytes;
            self.entries.push((Box::from(key), val, true));
        }
    }

    fn evict_for(&mut self, entry_bytes: usize) {
        while !self.entries.is_empty()
            && (self.entries.len() >= ZH_TW_CACHE_CAP
                || self.total_bytes + entry_bytes > ZH_TW_CACHE_MAX_TOTAL_BYTES)
        {
            let len = self.entries.len();
            if self.hand >= len {
                self.hand = 0;
            }
            let idx = loop {
                let i = self.hand;
                if self.entries[i].2 {
                    self.entries[i].2 = false;
                    self.hand = (i + 1) % len;
                } else {
                    break i;
                }
            };
            let (old_k, old_v, _) = self.entries.swap_remove(idx);
            self.total_bytes = self.total_bytes.saturating_sub(old_k.len() + old_v.len());
            self.hand = if self.entries.is_empty() { 0 } else { idx % self.entries.len() };
        }
    }
}

static ZH_TW_CACHE: Mutex<ZhTwCache> = Mutex::new(ZhTwCache::new());

fn clear_zh_tw_cache() {
    if let Ok(mut cache) = ZH_TW_CACHE.lock() {
        cache.clear();
    }
}

#[derive(Debug, Clone)]
pub enum TrText<'a> {
    Borrowed(&'a str),
    Cached(Arc<str>),
    Owned(String),
}

impl Deref for TrText<'_> {
    type Target = str;

    #[inline]
    fn deref(&self) -> &str {
        match self {
            Self::Borrowed(s) => s,
            Self::Cached(s) => s,
            Self::Owned(s) => s,
        }
    }
}

impl AsRef<str> for TrText<'_> {
    #[inline]
    fn as_ref(&self) -> &str {
        self
    }
}

impl fmt::Display for TrText<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self)
    }
}

impl<'a> From<Cow<'a, str>> for TrText<'a> {
    #[inline]
    fn from(c: Cow<'a, str>) -> Self {
        match c {
            Cow::Borrowed(s) => Self::Borrowed(s),
            Cow::Owned(s) => Self::Owned(s),
        }
    }
}

impl PartialEq<&str> for TrText<'_> {
    #[inline]
    fn eq(&self, other: &&str) -> bool {
        &**self == *other
    }
}

pub fn system_language() -> u8 {
    let lang_id = unsafe { GetUserDefaultUILanguage() };
    let primary = lang_id & 0x3ff;
    if primary != 0x04 {
        return LANG_EN_US;
    }
    let sub = lang_id >> 10;
    // 0x01 = zh-TW, 0x03 = zh-HK, 0x05 = zh-MO, 0x1f = zh-Hant
    if matches!(sub, 0x01 | 0x03 | 0x05 | 0x1f) {
        LANG_ZH_TW
    } else {
        LANG_ZH_CN
    }
}

pub fn set_language(lang: AppLanguage) {
    let code = match lang {
        AppLanguage::Auto => system_language(),
        AppLanguage::ZhCn => LANG_ZH_CN,
        AppLanguage::ZhTw => LANG_ZH_TW,
        AppLanguage::EnUs => LANG_EN_US,
    };
    ACTIVE_LANG.store(code, Ordering::Relaxed);
    if code != LANG_ZH_TW {
        clear_zh_tw_cache();
    }
}

#[inline]
pub fn lang_code() -> u8 {
    ACTIVE_LANG.load(Ordering::Relaxed)
}

#[inline]
pub fn is_english() -> bool {
    lang_code() == LANG_EN_US
}

#[inline]
pub fn pick<'a>(zh: &'a str, en: &'a str) -> &'a str {
    if is_english() { en } else { zh }
}

#[cfg(test)]
pub(crate) fn lookup_en(text: &str) -> Option<&'static str> {
    DICT.binary_search_by_key(&text, |(k, _)| *k).ok().map(|i| DICT[i].1)
}

#[inline]
fn tr_fast_borrowed(text: &str) -> Option<&str> {
    let code = lang_code();
    if code == LANG_ZH_CN || text.is_ascii() {
        return Some(text);
    }
    if code == LANG_EN_US {
        return Some(
            DICT.binary_search_by_key(&text, |(k, _)| *k)
                .map(|i| DICT[i].1)
                .unwrap_or(text),
        );
    }
    if text == "简体中文" || text == "繁體中文" {
        return Some(text);
    }
    None
}

#[inline]
pub fn tr(text: &str) -> TrText<'_> {
    if let Some(s) = tr_fast_borrowed(text) {
        return TrText::Borrowed(s);
    }
    tr_zh_tw_cached(text)
}

#[inline]
pub fn tr_uncached(text: &str) -> TrText<'_> {
    if let Some(s) = tr_fast_borrowed(text) {
        return TrText::Borrowed(s);
    }
    to_zh_tw(text).into()
}

fn tr_zh_tw_cached(text: &str) -> TrText<'_> {
    if text.len() > ZH_TW_CACHE_MAX_KEY_BYTES {
        return to_zh_tw(text).into();
    }
    if let Ok(mut cache) = ZH_TW_CACHE.lock() {
        if let Some(arc) = cache.get(text) {
            return TrText::Cached(arc);
        }
    }

    let arc: Arc<str> = match to_zh_tw(text) {
        // 无需转换的短串不进缓存，避免占用热路径槽位与额外 Box 分配
        Cow::Borrowed(s) => return TrText::Borrowed(s),
        Cow::Owned(s) => Arc::from(s),
    };
    let ret = TrText::Cached(Arc::clone(&arc));

    if text.len() + arc.len() <= ZH_TW_CACHE_MAX_TOTAL_BYTES {
        if let Ok(mut cache) = ZH_TW_CACHE.lock() {
            // 将语言检查放进互斥锁内，防止与 set_language/clear_zh_tw_cache 产生 TOCTOU 竞态
            if lang_code() == LANG_ZH_TW {
                cache.insert(text, arc);
            }
        }
    }
    ret
}

// 长词与一对多字消歧义优先，按首字 O(1) 分派，非首字中文字直接跳过（台湾在地化用语）
macro_rules! phrase_dispatch {
    ($first:expr; single: [$(($ch:literal, $a:literal, $b:literal)),* $(,)?]; multi: [$($mch:literal => $mslice:expr),* $(,)?]) => {
        match $first { $($ch => &[($a, $b)],)* $($mch => $mslice,)* _ => &[] }
    };
}

#[inline]
fn zh_tw_phrase_candidates(first: char) -> &'static [(&'static str, &'static str)] {
    phrase_dispatch!(first;
        single: [
            ('交', "交互", "互動"), ('保', "保存", "儲存"), ('信', "信息", "資訊"), ('全', "全屏", "全螢幕"),
            ('公', "公里", "公里"), ('内', "内存", "記憶體"), ('剪', "剪贴板", "剪貼簿"), ('后', "后台", "背景"),
            ('回', "回车", "Enter"), ('图', "图标", "圖示"), ('实', "实时", "即時"), ('屏', "屏幕", "螢幕"),
            ('当', "当前", "目前"), ('录', "录屏", "錄影"), ('恢', "恢复", "恢復"), ('打', "打开", "開啟"),
            ('搜', "搜索", "搜尋"), ('支', "支持", "支援"), ('数', "数据", "資料"), ('显', "显卡", "顯示卡"),
            ('月', "月历", "月曆"), ('松', "松开", "放開"), ('每', "每周", "每週"), ('消', "消息", "訊息"),
            ('游', "游戏", "遊戲"), ('源', "源码", "原始碼"), ('界', "界面", "介面"), ('登', "登录", "登入"),
            ('硬', "硬件", "硬體"), ('程', "程序", "程式"), ('窗', "窗口", "視窗"), ('粘', "粘贴", "貼上"),
            ('组', "组件", "元件"), ('缓', "缓存", "快取"), ('网', "网络", "網路"), ('脉', "脉冲", "脈衝"),
            ('自', "自定义", "自訂"), ('菜', "菜单", "選單"), ('视', "视频", "影片"), ('识', "识别", "辨識"),
            ('软', "软件", "軟體"), ('重', "重复", "重複"), ('鉴', "鉴权", "驗證"), ('链', "链接", "連結"),
            ('音', "音频", "音訊"), ('驱', "驱动器", "磁碟機"), ('默', "默认", "預設"), ('鼠', "鼠标", "滑鼠"),
        ];
        multi: [
            '刷' => &[("刷新率", "更新率"), ("刷新", "更新")],
            '周' => &[("周一", "週一"), ("周二", "週二"), ("周三", "週三"), ("周四", "週四"), ("周五", "週五"), ("周六", "週六"), ("周日", "週日"), ("周X", "週X")],
            '复' => &[("复制", "複製"), ("复位", "重設"), ("复杂", "複雜")],
            '文' => &[("文件夹", "資料夾"), ("文件", "檔案")],
            '日' => &[("日历", "日曆"), ("日程", "行程")],
            '设' => &[("设置", "設定"), ("设备", "裝置")],
        ]
    )
}

pub(crate) fn to_zh_tw(s: &str) -> Cow<'_, str> {
    let (mut out, mut i): (Option<String>, usize) = (None, 0);
    let mut ch_buf = [0u8; 4];
    while i < s.len() {
        let rest = &s[i..];
        let ch = rest.chars().next().unwrap();
        let (step, repl) = if ch.is_ascii() {
            (1, None)
        } else if let Some(&(src, dst)) = zh_tw_phrase_candidates(ch)
            .iter()
            .find(|&&(k, _)| rest.starts_with(k))
        {
            (src.len(), (src != dst).then_some(dst))
        } else {
            let mapped = simp_to_trad_char(ch);
            let repl = (mapped != ch).then(|| &*mapped.encode_utf8(&mut ch_buf));
            (ch.len_utf8(), repl)
        };
        if let Some(dst) = repl {
            let buf = out.get_or_insert_with(|| { let mut b = String::with_capacity(s.len()); b.push_str(&s[..i]); b });
            buf.push_str(dst);
        } else if let Some(ref mut buf) = out {
            buf.push_str(&s[i..i + step]);
        }
        i += step;
    }
    out.map(Cow::Owned).unwrap_or(Cow::Borrowed(s))
}

// 按 Unicode 码位严格升序排列的 810 字简繁映射表（由单测验证有序且无重复）
const SIMP_TRAD: &[(u16, u16)] = &[
    ('万' as u16, '萬' as u16), ('与' as u16, '與' as u16), ('专' as u16, '專' as u16), ('业' as u16, '業' as u16), ('东' as u16, '東' as u16), ('丝' as u16, '絲' as u16), ('两' as u16, '兩' as u16), ('严' as u16, '嚴' as u16),
    ('个' as u16, '個' as u16), ('临' as u16, '臨' as u16), ('为' as u16, '為' as u16), ('举' as u16, '舉' as u16), ('么' as u16, '麼' as u16), ('义' as u16, '義' as u16), ('乐' as u16, '樂' as u16), ('乔' as u16, '喬' as u16),
    ('习' as u16, '習' as u16), ('书' as u16, '書' as u16), ('买' as u16, '買' as u16), ('乱' as u16, '亂' as u16), ('争' as u16, '爭' as u16), ('于' as u16, '於' as u16), ('亏' as u16, '虧' as u16), ('云' as u16, '雲' as u16),
    ('亚' as u16, '亞' as u16), ('产' as u16, '產' as u16), ('亲' as u16, '親' as u16), ('仅' as u16, '僅' as u16), ('从' as u16, '從' as u16), ('仓' as u16, '倉' as u16), ('仪' as u16, '儀' as u16), ('们' as u16, '們' as u16),
    ('价' as u16, '價' as u16), ('优' as u16, '優' as u16), ('会' as u16, '會' as u16), ('伞' as u16, '傘' as u16), ('伟' as u16, '偉' as u16), ('传' as u16, '傳' as u16), ('伤' as u16, '傷' as u16), ('伦' as u16, '倫' as u16),
    ('伪' as u16, '偽' as u16), ('体' as u16, '體' as u16), ('余' as u16, '餘' as u16), ('侦' as u16, '偵' as u16), ('侧' as u16, '側' as u16), ('倾' as u16, '傾' as u16), ('储' as u16, '儲' as u16), ('儿' as u16, '兒' as u16),
    ('兑' as u16, '兌' as u16), ('党' as u16, '黨' as u16), ('兰' as u16, '蘭' as u16), ('关' as u16, '關' as u16), ('兴' as u16, '興' as u16), ('兹' as u16, '茲' as u16), ('养' as u16, '養' as u16), ('内' as u16, '內' as u16),
    ('写' as u16, '寫' as u16), ('军' as u16, '軍' as u16), ('农' as u16, '農' as u16), ('冲' as u16, '衝' as u16), ('决' as u16, '決' as u16), ('况' as u16, '況' as u16), ('冻' as u16, '凍' as u16), ('净' as u16, '淨' as u16),
    ('准' as u16, '準' as u16), ('凉' as u16, '涼' as u16), ('减' as u16, '減' as u16), ('几' as u16, '幾' as u16), ('凤' as u16, '鳳' as u16), ('凭' as u16, '憑' as u16), ('凯' as u16, '凱' as u16), ('击' as u16, '擊' as u16),
    ('划' as u16, '劃' as u16), ('刘' as u16, '劉' as u16), ('则' as u16, '則' as u16), ('刚' as u16, '剛' as u16), ('创' as u16, '創' as u16), ('删' as u16, '刪' as u16), ('别' as u16, '別' as u16), ('剂' as u16, '劑' as u16),
    ('剑' as u16, '劍' as u16), ('剧' as u16, '劇' as u16), ('劝' as u16, '勸' as u16), ('办' as u16, '辦' as u16), ('务' as u16, '務' as u16), ('动' as u16, '動' as u16), ('励' as u16, '勵' as u16), ('劲' as u16, '勁' as u16),
    ('劳' as u16, '勞' as u16), ('势' as u16, '勢' as u16), ('勋' as u16, '勳' as u16), ('匀' as u16, '勻' as u16), ('区' as u16, '區' as u16), ('医' as u16, '醫' as u16), ('华' as u16, '華' as u16), ('协' as u16, '協' as u16),
    ('单' as u16, '單' as u16), ('卖' as u16, '賣' as u16), ('卢' as u16, '盧' as u16), ('卫' as u16, '衛' as u16), ('却' as u16, '卻' as u16), ('厂' as u16, '廠' as u16), ('厅' as u16, '廳' as u16), ('历' as u16, '歷' as u16),
    ('厉' as u16, '厲' as u16), ('压' as u16, '壓' as u16), ('厌' as u16, '厭' as u16), ('参' as u16, '參' as u16), ('双' as u16, '雙' as u16), ('发' as u16, '發' as u16), ('变' as u16, '變' as u16), ('叙' as u16, '敘' as u16),
    ('叠' as u16, '疊' as u16), ('叶' as u16, '葉' as u16), ('号' as u16, '號' as u16), ('叹' as u16, '嘆' as u16), ('后' as u16, '後' as u16), ('吓' as u16, '嚇' as u16), ('吗' as u16, '嗎' as u16), ('听' as u16, '聽' as u16),
    ('启' as u16, '啟' as u16), ('吴' as u16, '吳' as u16), ('呐' as u16, '吶' as u16), ('呗' as u16, '唄' as u16), ('员' as u16, '員' as u16), ('呜' as u16, '嗚' as u16), ('响' as u16, '響' as u16), ('哑' as u16, '啞' as u16),
    ('哔' as u16, '嗶' as u16), ('唢' as u16, '嗩' as u16), ('唤' as u16, '喚' as u16), ('啧' as u16, '嘖' as u16), ('啸' as u16, '嘯' as u16), ('喷' as u16, '噴' as u16), ('喽' as u16, '嘍' as u16), ('嘘' as u16, '噓' as u16),
    ('嘱' as u16, '囑' as u16), ('团' as u16, '團' as u16), ('园' as u16, '園' as u16), ('围' as u16, '圍' as u16), ('国' as u16, '國' as u16), ('图' as u16, '圖' as u16), ('圆' as u16, '圓' as u16), ('圣' as u16, '聖' as u16),
    ('场' as u16, '場' as u16), ('坏' as u16, '壞' as u16), ('块' as u16, '塊' as u16), ('坚' as u16, '堅' as u16), ('坛' as u16, '壇' as u16), ('坝' as u16, '壩' as u16), ('坞' as u16, '塢' as u16), ('坠' as u16, '墜' as u16),
    ('垒' as u16, '壘' as u16), ('垦' as u16, '墾' as u16), ('垫' as u16, '墊' as u16), ('声' as u16, '聲' as u16), ('处' as u16, '處' as u16), ('备' as u16, '備' as u16), ('复' as u16, '復' as u16), ('头' as u16, '頭' as u16),
    ('夹' as u16, '夾' as u16), ('奥' as u16, '奧' as u16), ('娱' as u16, '娛' as u16), ('学' as u16, '學' as u16), ('宝' as u16, '寶' as u16), ('实' as u16, '實' as u16), ('审' as u16, '審' as u16), ('宫' as u16, '宮' as u16),
    ('宽' as u16, '寬' as u16), ('宾' as u16, '賓' as u16), ('对' as u16, '對' as u16), ('寻' as u16, '尋' as u16), ('导' as u16, '導' as u16), ('将' as u16, '將' as u16), ('尔' as u16, '爾' as u16), ('尘' as u16, '塵' as u16),
    ('尽' as u16, '盡' as u16), ('层' as u16, '層' as u16), ('属' as u16, '屬' as u16), ('岁' as u16, '歲' as u16), ('岛' as u16, '島' as u16), ('带' as u16, '帶' as u16), ('帧' as u16, '幀' as u16), ('帮' as u16, '幫' as u16),
    ('并' as u16, '並' as u16), ('广' as u16, '廣' as u16), ('庆' as u16, '慶' as u16), ('库' as u16, '庫' as u16), ('应' as u16, '應' as u16), ('开' as u16, '開' as u16), ('异' as u16, '異' as u16), ('张' as u16, '張' as u16),
    ('弹' as u16, '彈' as u16), ('强' as u16, '強' as u16), ('归' as u16, '歸' as u16), ('当' as u16, '當' as u16), ('录' as u16, '錄' as u16), ('彻' as u16, '徹' as u16), ('径' as u16, '徑' as u16), ('忆' as u16, '憶' as u16),
    ('怀' as u16, '懷' as u16), ('态' as u16, '態' as u16), ('总' as u16, '總' as u16), ('悬' as u16, '懸' as u16), ('惊' as u16, '驚' as u16), ('惯' as u16, '慣' as u16), ('懒' as u16, '懶' as u16), ('戏' as u16, '戲' as u16),
    ('战' as u16, '戰' as u16), ('执' as u16, '執' as u16), ('扩' as u16, '擴' as u16), ('扫' as u16, '掃' as u16), ('扬' as u16, '揚' as u16), ('扰' as u16, '擾' as u16), ('抚' as u16, '撫' as u16), ('抛' as u16, '拋' as u16),
    ('护' as u16, '護' as u16), ('报' as u16, '報' as u16), ('拟' as u16, '擬' as u16), ('拥' as u16, '擁' as u16), ('拦' as u16, '攔' as u16), ('拧' as u16, '擰' as u16), ('拨' as u16, '撥' as u16), ('择' as u16, '擇' as u16),
    ('挚' as u16, '摯' as u16), ('挤' as u16, '擠' as u16), ('挥' as u16, '揮' as u16), ('捞' as u16, '撈' as u16), ('损' as u16, '損' as u16), ('换' as u16, '換' as u16), ('据' as u16, '據' as u16), ('摄' as u16, '攝' as u16),
    ('摆' as u16, '擺' as u16), ('摇' as u16, '搖' as u16), ('摊' as u16, '攤' as u16), ('撑' as u16, '撐' as u16), ('撵' as u16, '攆' as u16), ('撷' as u16, '擷' as u16), ('攒' as u16, '攢' as u16), ('敌' as u16, '敵' as u16),
    ('敛' as u16, '斂' as u16), ('数' as u16, '數' as u16), ('斋' as u16, '齋' as u16), ('断' as u16, '斷' as u16), ('无' as u16, '無' as u16), ('旧' as u16, '舊' as u16), ('时' as u16, '時' as u16), ('旷' as u16, '曠' as u16),
    ('昼' as u16, '晝' as u16), ('显' as u16, '顯' as u16), ('晋' as u16, '晉' as u16), ('晒' as u16, '曬' as u16), ('晓' as u16, '曉' as u16), ('晕' as u16, '暈' as u16), ('暂' as u16, '暫' as u16), ('术' as u16, '術' as u16),
    ('机' as u16, '機' as u16), ('杀' as u16, '殺' as u16), ('杂' as u16, '雜' as u16), ('权' as u16, '權' as u16), ('条' as u16, '條' as u16), ('来' as u16, '來' as u16), ('杨' as u16, '楊' as u16), ('松' as u16, '鬆' as u16),
    ('极' as u16, '極' as u16), ('构' as u16, '構' as u16), ('标' as u16, '標' as u16), ('栈' as u16, '棧' as u16), ('栏' as u16, '欄' as u16), ('树' as u16, '樹' as u16), ('样' as u16, '樣' as u16), ('档' as u16, '檔' as u16),
    ('桥' as u16, '橋' as u16), ('桦' as u16, '樺' as u16), ('梦' as u16, '夢' as u16), ('检' as u16, '檢' as u16), ('棂' as u16, '欞' as u16), ('横' as u16, '橫' as u16), ('欢' as u16, '歡' as u16), ('欧' as u16, '歐' as u16),
    ('残' as u16, '殘' as u16), ('毕' as u16, '畢' as u16), ('气' as u16, '氣' as u16), ('氢' as u16, '氫' as u16), ('汇' as u16, '匯' as u16), ('汉' as u16, '漢' as u16), ('汤' as u16, '湯' as u16), ('汹' as u16, '洶' as u16),
    ('沟' as u16, '溝' as u16), ('没' as u16, '沒' as u16), ('沧' as u16, '滄' as u16), ('沪' as u16, '滬' as u16), ('泪' as u16, '淚' as u16), ('洁' as u16, '潔' as u16), ('浅' as u16, '淺' as u16), ('测' as u16, '測' as u16),
    ('济' as u16, '濟' as u16), ('浏' as u16, '瀏' as u16), ('浑' as u16, '渾' as u16), ('浓' as u16, '濃' as u16), ('涂' as u16, '塗' as u16), ('涌' as u16, '湧' as u16), ('涛' as u16, '濤' as u16), ('涝' as u16, '澇' as u16),
    ('润' as u16, '潤' as u16), ('涨' as u16, '漲' as u16), ('涩' as u16, '澀' as u16), ('渐' as u16, '漸' as u16), ('渔' as u16, '漁' as u16), ('渗' as u16, '滲' as u16), ('温' as u16, '溫' as u16), ('游' as u16, '遊' as u16),
    ('湾' as u16, '灣' as u16), ('湿' as u16, '濕' as u16), ('溃' as u16, '潰' as u16), ('滚' as u16, '滾' as u16), ('满' as u16, '滿' as u16), ('滤' as u16, '濾' as u16), ('滥' as u16, '濫' as u16), ('滨' as u16, '濱' as u16),
    ('滩' as u16, '灘' as u16), ('灭' as u16, '滅' as u16), ('灯' as u16, '燈' as u16), ('灵' as u16, '靈' as u16), ('灾' as u16, '災' as u16), ('灿' as u16, '燦' as u16), ('炉' as u16, '爐' as u16), ('点' as u16, '點' as u16),
    ('炼' as u16, '煉' as u16), ('烁' as u16, '爍' as u16), ('烂' as u16, '爛' as u16), ('烧' as u16, '燒' as u16), ('烫' as u16, '燙' as u16), ('热' as u16, '熱' as u16), ('焕' as u16, '煥' as u16), ('爱' as u16, '愛' as u16),
    ('爷' as u16, '爺' as u16), ('牵' as u16, '牽' as u16), ('状' as u16, '狀' as u16), ('犹' as u16, '猶' as u16), ('独' as u16, '獨' as u16), ('狭' as u16, '狹' as u16), ('狮' as u16, '獅' as u16), ('狱' as u16, '獄' as u16),
    ('猎' as u16, '獵' as u16), ('猪' as u16, '豬' as u16), ('猫' as u16, '貓' as u16), ('献' as u16, '獻' as u16), ('环' as u16, '環' as u16), ('现' as u16, '現' as u16), ('珐' as u16, '琺' as u16), ('琐' as u16, '瑣' as u16),
    ('瑶' as u16, '瑤' as u16), ('电' as u16, '電' as u16), ('画' as u16, '畫' as u16), ('畅' as u16, '暢' as u16), ('畴' as u16, '疇' as u16), ('疗' as u16, '療' as u16), ('疯' as u16, '瘋' as u16), ('瘫' as u16, '癱' as u16),
    ('皑' as u16, '皚' as u16), ('皱' as u16, '皺' as u16), ('盐' as u16, '鹽' as u16), ('监' as u16, '監' as u16), ('盖' as u16, '蓋' as u16), ('盗' as u16, '盜' as u16), ('盘' as u16, '盤' as u16), ('眯' as u16, '瞇' as u16),
    ('着' as u16, '著' as u16), ('睁' as u16, '睜' as u16), ('瞒' as u16, '瞞' as u16), ('瞩' as u16, '矚' as u16), ('矫' as u16, '矯' as u16), ('矶' as u16, '磯' as u16), ('矿' as u16, '礦' as u16), ('码' as u16, '碼' as u16),
    ('砖' as u16, '磚' as u16), ('砚' as u16, '硯' as u16), ('硕' as u16, '碩' as u16), ('确' as u16, '確' as u16), ('碍' as u16, '礙' as u16), ('礼' as u16, '禮' as u16), ('祯' as u16, '禎' as u16), ('祸' as u16, '禍' as u16),
    ('离' as u16, '離' as u16), ('种' as u16, '種' as u16), ('积' as u16, '積' as u16), ('称' as u16, '稱' as u16), ('稳' as u16, '穩' as u16), ('穷' as u16, '窮' as u16), ('窃' as u16, '竊' as u16), ('窍' as u16, '竅' as u16),
    ('窑' as u16, '窯' as u16), ('窜' as u16, '竄' as u16), ('窝' as u16, '窩' as u16), ('竞' as u16, '競' as u16), ('笋' as u16, '筍' as u16), ('笔' as u16, '筆' as u16), ('筑' as u16, '築' as u16), ('筛' as u16, '篩' as u16),
    ('筝' as u16, '箏' as u16), ('筹' as u16, '籌' as u16), ('签' as u16, '簽' as u16), ('简' as u16, '簡' as u16), ('篮' as u16, '籃' as u16), ('篱' as u16, '籬' as u16), ('类' as u16, '類' as u16), ('粤' as u16, '粵' as u16),
    ('粪' as u16, '糞' as u16), ('粮' as u16, '糧' as u16), ('紧' as u16, '緊' as u16), ('纠' as u16, '糾' as u16), ('红' as u16, '紅' as u16), ('纤' as u16, '纖' as u16), ('约' as u16, '約' as u16), ('级' as u16, '級' as u16),
    ('纪' as u16, '紀' as u16), ('纬' as u16, '緯' as u16), ('纯' as u16, '純' as u16), ('纲' as u16, '綱' as u16), ('纳' as u16, '納' as u16), ('纵' as u16, '縱' as u16), ('纷' as u16, '紛' as u16), ('纸' as u16, '紙' as u16),
    ('纹' as u16, '紋' as u16), ('纺' as u16, '紡' as u16), ('纽' as u16, '紐' as u16), ('线' as u16, '線' as u16), ('练' as u16, '練' as u16), ('组' as u16, '組' as u16), ('细' as u16, '細' as u16), ('织' as u16, '織' as u16),
    ('终' as u16, '終' as u16), ('经' as u16, '經' as u16), ('绑' as u16, '綁' as u16), ('结' as u16, '結' as u16), ('绕' as u16, '繞' as u16), ('绘' as u16, '繪' as u16), ('给' as u16, '給' as u16), ('绚' as u16, '絢' as u16),
    ('络' as u16, '絡' as u16), ('绝' as u16, '絕' as u16), ('统' as u16, '統' as u16), ('继' as u16, '繼' as u16), ('绩' as u16, '績' as u16), ('绪' as u16, '緒' as u16), ('续' as u16, '續' as u16), ('绮' as u16, '綺' as u16),
    ('维' as u16, '維' as u16), ('绵' as u16, '綿' as u16), ('综' as u16, '綜' as u16), ('绿' as u16, '綠' as u16), ('缓' as u16, '緩' as u16), ('编' as u16, '編' as u16), ('缘' as u16, '緣' as u16), ('缝' as u16, '縫' as u16),
    ('缩' as u16, '縮' as u16), ('缴' as u16, '繳' as u16), ('网' as u16, '網' as u16), ('罗' as u16, '羅' as u16), ('罚' as u16, '罰' as u16), ('罢' as u16, '罷' as u16), ('翘' as u16, '翹' as u16), ('聂' as u16, '聶' as u16),
    ('职' as u16, '職' as u16), ('联' as u16, '聯' as u16), ('聪' as u16, '聰' as u16), ('肃' as u16, '肅' as u16), ('肠' as u16, '腸' as u16), ('肤' as u16, '膚' as u16), ('肾' as u16, '腎' as u16), ('胀' as u16, '脹' as u16),
    ('胁' as u16, '脅' as u16), ('胆' as u16, '膽' as u16), ('胜' as u16, '勝' as u16), ('胶' as u16, '膠' as u16), ('脉' as u16, '脈' as u16), ('脏' as u16, '臟' as u16), ('脑' as u16, '腦' as u16), ('脚' as u16, '腳' as u16),
    ('脱' as u16, '脫' as u16), ('脸' as u16, '臉' as u16), ('腊' as u16, '臘' as u16), ('腻' as u16, '膩' as u16), ('腾' as u16, '騰' as u16), ('舆' as u16, '輿' as u16), ('舍' as u16, '捨' as u16), ('舰' as u16, '艦' as u16),
    ('舱' as u16, '艙' as u16), ('艺' as u16, '藝' as u16), ('节' as u16, '節' as u16), ('苏' as u16, '蘇' as u16), ('范' as u16, '範' as u16), ('荐' as u16, '薦' as u16), ('荡' as u16, '蕩' as u16), ('荣' as u16, '榮' as u16),
    ('荧' as u16, '螢' as u16), ('药' as u16, '藥' as u16), ('莱' as u16, '萊' as u16), ('获' as u16, '獲' as u16), ('莹' as u16, '瑩' as u16), ('营' as u16, '營' as u16), ('萧' as u16, '蕭' as u16), ('萨' as u16, '薩' as u16),
    ('蓝' as u16, '藍' as u16), ('蕴' as u16, '蘊' as u16), ('虚' as u16, '虛' as u16), ('虫' as u16, '蟲' as u16), ('虽' as u16, '雖' as u16), ('虾' as u16, '蝦' as u16), ('蚀' as u16, '蝕' as u16), ('蚁' as u16, '蟻' as u16),
    ('蚂' as u16, '螞' as u16), ('蚕' as u16, '蠶' as u16), ('蛮' as u16, '蠻' as u16), ('蜡' as u16, '蠟' as u16), ('补' as u16, '補' as u16), ('衬' as u16, '襯' as u16), ('装' as u16, '裝' as u16), ('裤' as u16, '褲' as u16),
    ('见' as u16, '見' as u16), ('观' as u16, '觀' as u16), ('规' as u16, '規' as u16), ('觅' as u16, '覓' as u16), ('视' as u16, '視' as u16), ('览' as u16, '覽' as u16), ('觉' as u16, '覺' as u16), ('触' as u16, '觸' as u16),
    ('誉' as u16, '譽' as u16), ('计' as u16, '計' as u16), ('订' as u16, '訂' as u16), ('认' as u16, '認' as u16), ('讨' as u16, '討' as u16), ('让' as u16, '讓' as u16), ('训' as u16, '訓' as u16), ('议' as u16, '議' as u16),
    ('讯' as u16, '訊' as u16), ('记' as u16, '記' as u16), ('讲' as u16, '講' as u16), ('讳' as u16, '諱' as u16), ('讶' as u16, '訝' as u16), ('许' as u16, '許' as u16), ('论' as u16, '論' as u16), ('设' as u16, '設' as u16),
    ('访' as u16, '訪' as u16), ('证' as u16, '證' as u16), ('评' as u16, '評' as u16), ('识' as u16, '識' as u16), ('诉' as u16, '訴' as u16), ('词' as u16, '詞' as u16), ('译' as u16, '譯' as u16), ('试' as u16, '試' as u16),
    ('诗' as u16, '詩' as u16), ('诚' as u16, '誠' as u16), ('话' as u16, '話' as u16), ('诞' as u16, '誕' as u16), ('询' as u16, '詢' as u16), ('该' as u16, '該' as u16), ('详' as u16, '詳' as u16), ('语' as u16, '語' as u16),
    ('误' as u16, '誤' as u16), ('说' as u16, '說' as u16), ('请' as u16, '請' as u16), ('诸' as u16, '諸' as u16), ('诺' as u16, '諾' as u16), ('读' as u16, '讀' as u16), ('课' as u16, '課' as u16), ('谁' as u16, '誰' as u16),
    ('调' as u16, '調' as u16), ('谅' as u16, '諒' as u16), ('谈' as u16, '談' as u16), ('谊' as u16, '誼' as u16), ('谋' as u16, '謀' as u16), ('谐' as u16, '諧' as u16), ('谓' as u16, '謂' as u16), ('谜' as u16, '謎' as u16),
    ('谢' as u16, '謝' as u16), ('谦' as u16, '謙' as u16), ('谨' as u16, '謹' as u16), ('谱' as u16, '譜' as u16), ('贝' as u16, '貝' as u16), ('贞' as u16, '貞' as u16), ('负' as u16, '負' as u16), ('贡' as u16, '貢' as u16),
    ('财' as u16, '財' as u16), ('责' as u16, '責' as u16), ('贤' as u16, '賢' as u16), ('败' as u16, '敗' as u16), ('账' as u16, '帳' as u16), ('货' as u16, '貨' as u16), ('质' as u16, '質' as u16), ('贩' as u16, '販' as u16),
    ('贪' as u16, '貪' as u16), ('贫' as u16, '貧' as u16), ('购' as u16, '購' as u16), ('贯' as u16, '貫' as u16), ('贱' as u16, '賤' as u16), ('贴' as u16, '貼' as u16), ('贵' as u16, '貴' as u16), ('贷' as u16, '貸' as u16),
    ('贸' as u16, '貿' as u16), ('费' as u16, '費' as u16), ('贺' as u16, '賀' as u16), ('贼' as u16, '賊' as u16), ('资' as u16, '資' as u16), ('赋' as u16, '賦' as u16), ('赌' as u16, '賭' as u16), ('赏' as u16, '賞' as u16),
    ('赐' as u16, '賜' as u16), ('赔' as u16, '賠' as u16), ('赖' as u16, '賴' as u16), ('赚' as u16, '賺' as u16), ('赛' as u16, '賽' as u16), ('赞' as u16, '讚' as u16), ('赠' as u16, '贈' as u16), ('赢' as u16, '贏' as u16),
    ('赵' as u16, '趙' as u16), ('赶' as u16, '趕' as u16), ('趋' as u16, '趨' as u16), ('跃' as u16, '躍' as u16), ('践' as u16, '踐' as u16), ('踊' as u16, '踴' as u16), ('踪' as u16, '蹤' as u16), ('躯' as u16, '軀' as u16),
    ('车' as u16, '車' as u16), ('轧' as u16, '軋' as u16), ('轨' as u16, '軌' as u16), ('轩' as u16, '軒' as u16), ('转' as u16, '轉' as u16), ('轮' as u16, '輪' as u16), ('软' as u16, '軟' as u16), ('轰' as u16, '轟' as u16),
    ('轻' as u16, '輕' as u16), ('载' as u16, '載' as u16), ('较' as u16, '較' as u16), ('辅' as u16, '輔' as u16), ('辆' as u16, '輛' as u16), ('辈' as u16, '輩' as u16), ('辉' as u16, '輝' as u16), ('辑' as u16, '輯' as u16),
    ('输' as u16, '輸' as u16), ('辖' as u16, '轄' as u16), ('辞' as u16, '辭' as u16), ('辩' as u16, '辯' as u16), ('边' as u16, '邊' as u16), ('辽' as u16, '遼' as u16), ('达' as u16, '達' as u16), ('迁' as u16, '遷' as u16),
    ('过' as u16, '過' as u16), ('迈' as u16, '邁' as u16), ('运' as u16, '運' as u16), ('还' as u16, '還' as u16), ('这' as u16, '這' as u16), ('进' as u16, '進' as u16), ('远' as u16, '遠' as u16), ('违' as u16, '違' as u16),
    ('连' as u16, '連' as u16), ('迟' as u16, '遲' as u16), ('迹' as u16, '跡' as u16), ('适' as u16, '適' as u16), ('选' as u16, '選' as u16), ('逊' as u16, '遜' as u16), ('递' as u16, '遞' as u16), ('逻' as u16, '邏' as u16),
    ('遗' as u16, '遺' as u16), ('遥' as u16, '遙' as u16), ('邓' as u16, '鄧' as u16), ('邮' as u16, '郵' as u16), ('邻' as u16, '鄰' as u16), ('郑' as u16, '鄭' as u16), ('酿' as u16, '釀' as u16), ('释' as u16, '釋' as u16),
    ('里' as u16, '裡' as u16), ('鉴' as u16, '鑑' as u16), ('针' as u16, '針' as u16), ('钉' as u16, '釘' as u16), ('钙' as u16, '鈣' as u16), ('钟' as u16, '鐘' as u16), ('钠' as u16, '鈉' as u16), ('钢' as u16, '鋼' as u16),
    ('钥' as u16, '鑰' as u16), ('钦' as u16, '欽' as u16), ('钧' as u16, '鈞' as u16), ('钩' as u16, '鉤' as u16), ('钮' as u16, '鈕' as u16), ('钱' as u16, '錢' as u16), ('钻' as u16, '鑽' as u16), ('铁' as u16, '鐵' as u16),
    ('铂' as u16, '鉑' as u16), ('铃' as u16, '鈴' as u16), ('铅' as u16, '鉛' as u16), ('银' as u16, '銀' as u16), ('链' as u16, '鏈' as u16), ('销' as u16, '銷' as u16), ('锁' as u16, '鎖' as u16), ('锅' as u16, '鍋' as u16),
    ('锈' as u16, '鏽' as u16), ('锋' as u16, '鋒' as u16), ('错' as u16, '錯' as u16), ('锚' as u16, '錨' as u16), ('锡' as u16, '錫' as u16), ('锦' as u16, '錦' as u16), ('键' as u16, '鍵' as u16), ('锵' as u16, '鏘' as u16), ('镇' as u16, '鎮' as u16),
    ('镜' as u16, '鏡' as u16), ('长' as u16, '長' as u16), ('门' as u16, '門' as u16), ('闪' as u16, '閃' as u16), ('闭' as u16, '閉' as u16), ('问' as u16, '問' as u16), ('闯' as u16, '闖' as u16), ('闰' as u16, '閏' as u16),
    ('闲' as u16, '閒' as u16), ('间' as u16, '間' as u16), ('闷' as u16, '悶' as u16), ('闸' as u16, '閘' as u16), ('闹' as u16, '鬧' as u16), ('闻' as u16, '聞' as u16), ('阀' as u16, '閥' as u16), ('阁' as u16, '閣' as u16),
    ('阅' as u16, '閱' as u16), ('队' as u16, '隊' as u16), ('阳' as u16, '陽' as u16), ('阴' as u16, '陰' as u16), ('阵' as u16, '陣' as u16), ('阶' as u16, '階' as u16), ('际' as u16, '際' as u16), ('陆' as u16, '陸' as u16),
    ('陈' as u16, '陳' as u16), ('陕' as u16, '陝' as u16), ('险' as u16, '險' as u16), ('随' as u16, '隨' as u16), ('隐' as u16, '隱' as u16), ('隶' as u16, '隸' as u16), ('难' as u16, '難' as u16), ('雾' as u16, '霧' as u16),
    ('靓' as u16, '靚' as u16), ('静' as u16, '靜' as u16), ('韩' as u16, '韓' as u16), ('韵' as u16, '韻' as u16), ('页' as u16, '頁' as u16), ('顶' as u16, '頂' as u16), ('项' as u16, '項' as u16), ('顺' as u16, '順' as u16),
    ('须' as u16, '須' as u16), ('顽' as u16, '頑' as u16), ('顾' as u16, '顧' as u16), ('顿' as u16, '頓' as u16), ('颁' as u16, '頒' as u16), ('颂' as u16, '頌' as u16), ('预' as u16, '預' as u16), ('领' as u16, '領' as u16),
    ('颇' as u16, '頗' as u16), ('频' as u16, '頻' as u16), ('颖' as u16, '穎' as u16), ('颗' as u16, '顆' as u16), ('题' as u16, '題' as u16), ('颜' as u16, '顏' as u16), ('额' as u16, '額' as u16), ('颠' as u16, '顛' as u16),
    ('颤' as u16, '顫' as u16), ('风' as u16, '風' as u16), ('飓' as u16, '颶' as u16), ('飘' as u16, '飄' as u16), ('飞' as u16, '飛' as u16), ('饥' as u16, '飢' as u16), ('饭' as u16, '飯' as u16), ('饮' as u16, '飲' as u16),
    ('饰' as u16, '飾' as u16), ('饱' as u16, '飽' as u16), ('饲' as u16, '飼' as u16), ('饶' as u16, '饒' as u16), ('饼' as u16, '餅' as u16), ('饿' as u16, '餓' as u16), ('馆' as u16, '館' as u16), ('马' as u16, '馬' as u16),
    ('驭' as u16, '馭' as u16), ('驯' as u16, '馴' as u16), ('驰' as u16, '馳' as u16), ('驱' as u16, '驅' as u16), ('驳' as u16, '駁' as u16), ('驶' as u16, '駛' as u16), ('驻' as u16, '駐' as u16), ('驼' as u16, '駝' as u16),
    ('驾' as u16, '駕' as u16), ('驿' as u16, '驛' as u16), ('骂' as u16, '罵' as u16), ('骄' as u16, '驕' as u16), ('验' as u16, '驗' as u16), ('骤' as u16, '驟' as u16), ('鱼' as u16, '魚' as u16), ('鲁' as u16, '魯' as u16),
    ('鲜' as u16, '鮮' as u16), ('鸟' as u16, '鳥' as u16), ('鸡' as u16, '雞' as u16), ('鸣' as u16, '鳴' as u16), ('鸦' as u16, '鴉' as u16), ('鸭' as u16, '鴨' as u16), ('鸿' as u16, '鴻' as u16), ('鹅' as u16, '鵝' as u16),
    ('鹤' as u16, '鶴' as u16), ('鹰' as u16, '鷹' as u16), ('麦' as u16, '麥' as u16), ('黄' as u16, '黃' as u16), ('齐' as u16, '齊' as u16), ('齿' as u16, '齒' as u16), ('龄' as u16, '齡' as u16), ('龙' as u16, '龍' as u16),
    ('龟' as u16, '龜' as u16),
];

#[inline]
fn simp_to_trad_char(c: char) -> char {
    let code = c as u32;
    // 简体字表覆盖范围由表头与表尾推导，全角标点与符号直接 O(1) 返回
    if (SIMP_TRAD[0].0 as u32..=SIMP_TRAD[SIMP_TRAD.len() - 1].0 as u32).contains(&code) {
        let key = code as u16;
        if let Ok(idx) = SIMP_TRAD.binary_search_by_key(&key, |&(k, _)| k) {
            return char::from_u32(SIMP_TRAD[idx].1 as u32).unwrap_or(c);
        }
    }
    c
}

// Sorted by UTF-8 byte order (verified by unit test `dict_is_sorted_and_unique`).
const DICT: &[(&str, &str)] = &[
    (" · Windows 灵动岛", " · Windows Dynamic Island"),
    ("% 充电中", "% Charging"),
    ("+ 城市", "+ City"),
    ("+ 新建", "+ New"),
    ("+ 新建日程", "+ New Event"),
    ("+ 新建闹钟", "+ New Alarm"),
    ("+ 添加", "+ Add"),
    ("+1分", "+1m"),
    ("+30秒", "+30s"),
    ("-1分", "-1m"),
    ("0 FPS 休眠", "0 FPS Idle"),
    ("1 小时", "1 hour"),
    ("10 分钟", "10 min"),
    ("10 条", "10 items"),
    ("100%    ·    正在验证并准备更新", "100%    ·    Verifying update"),
    ("10分", "10m"),
    ("12 小时制", "12-hour"),
    ("15 分钟", "15 min"),
    ("15分", "15m"),
    ("1分", "1m"),
    ("2 小时", "2 hours"),
    ("20 分钟", "20 min"),
    ("20 条", "20 items"),
    ("24 小时制", "24-hour"),
    ("25 分钟", "25 min"),
    ("3 分钟", "3 min"),
    ("30 分钟", "30 min"),
    ("30 条", "30 items"),
    ("30分", "30m"),
    ("45 分钟", "45 min"),
    ("5 分钟", "5 min"),
    ("50 条", "50 items"),
    ("5h 窗口", "5h Window"),
    ("5分", "5m"),
    ("60 分钟", "60 min"),
    ("Agent 总览", "Agents Overview"),
    ("Agent 监控", "AI Agents"),
    ("CPU 脉冲", "CPU Pulse"),
    ("MCHOSE 鼠标", "MCHOSE Mouse"),
    ("Open-Meteo JSON 解析失败", "Open-Meteo JSON parse error"),
    ("Open-Meteo 免费", "Open-Meteo"),
    ("Open-Meteo 缺少 current 字段", "Open-Meteo missing current field"),
    ("Open-Meteo 请求超时", "Open-Meteo request timed out"),
    ("OpenWeatherMap JSON 解析失败", "OpenWeatherMap JSON parse error"),
    ("OpenWeatherMap 城市检索超时", "OpenWeatherMap city search timed out"),
    ("OpenWeatherMap 缺少 main 字段", "OpenWeatherMap missing main field"),
    ("OpenWeatherMap 请求超时", "OpenWeatherMap request timed out"),
    ("QQ 音乐", "QQ Music"),
    ("ROG Omni 键盘", "ROG Omni Keyboard"),
    ("ROG Omni 鼠标", "ROG Omni Mouse"),
    ("Wacisland 初始化失败：", "Wacisland failed to initialize:"),
    ("Wacisland 更新", "Wacisland Update"),
    ("Wacisland 设置", "Wacisland Settings"),
    ("XX月XX日 XX:XX", "Mon DD HH:MM"),
    ("XX月XX日 XX:XX:XX", "Mon DD HH:MM:SS"),
    ("XX月XX日 周X XX:XX", "Mon DD, Day HH:MM"),
    ("↑ 上传", "↑ Upload"),
    ("↑ 上行", "↑ Up"),
    ("↓ 下行", "↓ Down"),
    ("↓ 下载", "↓ Download"),
    ("★ 默认", "★ Pin"),
    ("☆ 默认", "☆ Pin"),
    ("一", "Mo"),
    ("一键安装", "Install Now"),
    ("一键安装浏览器扩展", "One-Click Install Extension"),
    ("一键更新", "Update Now"),
    ("三", "We"),
    ("三列卡片", "3-Col Cards"),
    ("三环仪表", "Triple Rings"),
    ("三联卡片", "Triple Cards"),
    ("上下双行展示标签与数值", "Stacked label & value"),
    ("上下高光", "Top & Bottom Specular"),
    ("上滑位移 + 逐字 + 模糊", "Slide + Word + Blur"),
    ("上滑位移 + 逐字放大", "Slide + Word Pop"),
    ("上滑位移 + 逐字滑入滑出", "Slide + Word"),
    ("下班", "Off Work"),
    ("不交互", "Non-interactive"),
    ("不支持的音频格式（支持 WAV/MP3/M4A/AAC/FLAC/WMA/OGG）", "Unsupported audio format (WAV/MP3/M4A/AAC/FLAC/WMA/OGG)"),
    ("不隐藏", "Off"),
    ("不隐藏、游戏模式自动忽略鼠标或全屏全部隐藏", "Off, Game Mode click-through, or Hide All"),
    ("专注", "Focus"),
    ("专注中", "Focusing"),
    ("专注完成", "Focus Complete"),
    ("世界时钟", "World Clock"),
    ("世界时钟城市", "World Clock Cities"),
    ("东京", "Tokyo"),
    ("东北风", "NE"),
    ("东南风", "SE"),
    ("东风", "E"),
    ("个人主页", "GitHub Profile"),
    ("个人博客", "Blog"),
    ("中转", "Relay"),
    ("中转站", "Relay"),
    ("中雨", "Moderate Rain"),
    ("中雪", "Moderate Snow"),
    ("为灵动岛换上冬日限定装扮，积雪与飘雪随形态自适应", "Winter snowbanks & snowfall inside the island"),
    ("主从聚焦卡", "Focus Card"),
    ("主题外观", "Theme"),
    ("二", "Tu"),
    ("五", "Fr"),
    ("亚克力模糊强度", "Acrylic Blur"),
    ("亚克力着墨浓度", "Acrylic Tint"),
    ("亚克力磨砂", "Acrylic"),
    ("亚克力边框", "Acrylic Border"),
    ("亚洲", "Asia"),
    ("仅一次", "Once"),
    ("仅从下方指定的音乐平台获取歌词", "Use selected lyrics source only"),
    ("仅当前 1 台设备在线", "Only 1 device online"),
    ("仅时间 XX:XX", "Time Only HH:MM"),
    ("仅时间 XX:XX:XX", "Time Only HH:MM:SS"),
    ("仅正式版", "Stable Only"),
    ("仅翻页", "Scroll Only"),
    ("仅记录源路径 · 拖出时移动至新位置", "Path only · Move file on drag-out"),
    ("今天", "Today"),
    ("今天暂无日程", "No events today"),
    ("今日全天", "Today All Day"),
    ("今日日程", "Today's Events"),
    ("今日暂无日程，点击右上角「+ 新建日程」添加", "No events today. Click + New Event."),
    ("休息", "Break"),
    ("休息结束", "Break Finished"),
    ("会议", "Meeting"),
    ("伦敦", "London"),
    ("低电量设备会优先提醒，可选择收起时的展示样式", "Prioritizes low battery alerts"),
    ("体感", "Feels"),
    ("体感温度", "Feels Like"),
    ("余量偏紧", "Low Quota"),
    ("保存", "Save"),
    ("保存修改", "Save Changes"),
    ("倒计时", "Countdown"),
    ("偏低", "Low"),
    ("停止闹钟", "Stop Alarm"),
    ("全天", "All Day"),
    ("全局快捷键一键呼出展开卡片或收起胶囊", "Global shortcut to expand or collapse the island"),
    ("全局快捷键一键隐藏或恢复显示灵动岛", "Global shortcut to hide or show the island"),
    ("全屏时隐藏", "Hide in Fullscreen"),
    ("全屏游戏默认自动生效；仅在窗口化或识别失效时再勾选添加", "Auto for fullscreen; only add if windowed or undetected"),
    ("全景波形", "Panoramic Graph"),
    ("全部", "All"),
    ("全部隐藏", "Hide All"),
    ("六", "Sa"),
    ("关闭", "Close"),
    ("关闭后悬停或点击只展开媒体或待机卡片", "Off = expand media/idle only"),
    ("关闭后拖出文件默认改为复制，保留原位置文件不动", "Off = copy instead of move"),
    ("其他设置", "Other Settings"),
    ("内存", "RAM"),
    ("内置 7 款高响度铃声，也可选用本地自定义音频", "7 loud built-in tones or pick a local audio file"),
    ("内边缘折射", "Inner Edge Refraction"),
    ("冻雨", "Freezing Rain"),
    ("准备就绪", "Ready"),
    ("准备开始下一轮专注", "Ready for next focus session"),
    ("出口 IP 定位失败，请检查网络或手动指定城市", "IP locate failed; pick a city"),
    ("切换浅色、深色或跟随系统主题", "Light, dark, or system theme"),
    ("切换至待机", "Switch to Idle"),
    ("切歌时单次读取浏览器网址，用于跳过非音乐片段与字幕锚定", "Read browser URL once on track change for SponsorBlock & captions"),
    ("删除", "Delete"),
    ("刷新", "Refresh"),
    ("刷新时间待同步", "Reset time pending"),
    ("剪贴", "Clip"),
    ("剪贴板", "Clipboard"),
    ("剪贴板点击自动粘贴", "Auto-Paste"),
    ("功能区", "Widgets"),
    ("功能组件展开", "Expand Widgets"),
    ("北京", "Beijing"),
    ("北风", "N"),
    ("单点提醒", "Reminder"),
    ("单行并排", "Single Row"),
    ("单行精简显示活跃主速率", "Compact speed"),
    ("南风", "S"),
    ("占用率搭配实时跳动曲线", "Usage + live curve"),
    ("即将刷新", "Refreshing Soon"),
    ("历史保留条数", "History Limit"),
    ("原屏已断开，已切回主屏", "Display disconnected, using primary"),
    ("原显卡不可用", "GPU Unavailable"),
    ("原生刷新率", "Native Refresh"),
    ("原选屏幕已断开，已暂切回主屏，重连后自动恢复", "Display unplugged; using primary"),
    ("原选显卡不可用，已自动切回主力显卡", "Selected GPU unavailable; reverted to primary GPU"),
    ("去", "Go"),
    ("去设置", "Settings"),
    ("双", "Dual"),
    ("双卡波形", "Dual Graph Cards"),
    ("双时区", "Dual Timezone"),
    ("双环与余量", "Dual Rings"),
    ("双窗详情", "Dual View"),
    ("双行叠排", "Stacked Dual Row"),
    ("双行歌词", "Dual-Line Lyrics"),
    ("双行歌词模式下固定使用逐句切换", "Uses carousel in dual-line mode"),
    ("双设备电量环", "Dual Rings"),
    ("取消", "Cancel"),
    ("取消更新", "Cancel Update"),
    ("变形回弹幅度", "Spring Bounce"),
    ("只显示条数，最省宽度", "Count only"),
    ("只跟随", "Follow Only"),
    ("只跟随勾选的播放器，有多个时优先正在播放的", "Only follow checked players"),
    ("可展开", "Expandable"),
    ("可用", "Available"),
    ("同区", "Same TZ"),
    ("同时展示两台主力或低电设备", "Two top devices"),
    ("同时显示译文或下一句歌词", "Show translation or next line"),
    ("同步中…", "Syncing…"),
    ("同步失败", "Sync Failed"),
    ("后天", "In 2 Days"),
    ("向上位移滑入滑出", "Slide Up"),
    ("向上滑入滑出 + 模糊", "Slide + Blur"),
    ("听歌时在灵动岛上实时滚动显示歌词", "Show live lyrics on the island"),
    ("启动 Antigravity 后自动同步额度", "Open Antigravity to sync"),
    ("启动 Codex 后自动同步额度", "Open Codex to sync"),
    ("启动时自动检查更新", "Auto-Check Updates"),
    ("周", "Wk"),
    ("周一", "Mon"),
    ("周三", "Wed"),
    ("周二", "Tue"),
    ("周五", "Fri"),
    ("周六", "Sat"),
    ("周四", "Thu"),
    ("周日", "Sun"),
    ("周末", "Weekends"),
    ("周额度", "Weekly Quota"),
    ("呼吸", "Breathe"),
    ("和风", "QWeather"),
    ("和风 API Host", "QWeather API Host"),
    ("和风 API Key", "QWeather API Key"),
    ("和风城市数据解析失败", "Failed to parse QWeather city data"),
    ("和风城市检索超时", "QWeather city search timed out"),
    ("和风天气", "QWeather"),
    ("和风天气 JSON 解析失败", "QWeather JSON error"),
    ("和风天气缺少 now 字段", "QWeather missing now field"),
    ("和风天气请求超时，请检查 API Host 与网络", "QWeather timed out"),
    ("喝水", "Drink Water"),
    ("四", "Th"),
    ("四联电量环", "Quad Rings"),
    ("回弹", "Bounce"),
    ("固定", "Pinned"),
    ("图形渲染", "Renderer"),
    ("图标 + 城市 + 温度", "Icon + City + Temp"),
    ("图标 + 天气 + 温度", "Icon + Weather + Temp"),
    ("图标 + 温度", "Icon + Temp"),
    ("图标 + 短摘要", "Icon + Preview"),
    ("图标 + 计数", "Icon + Count"),
    ("图标与数量", "Icon & Count"),
    ("图标搭配历史记录条数", "Icon + item count"),
    ("图标搭配最新一条简短预览", "Icon + preview"),
    ("图片", "Images"),
    ("圆环仪表", "Ring Gauge"),
    ("圆环进度搭配占用百分比", "Ring + usage %"),
    ("圣保罗", "São Paulo"),
    ("在下方输入城市名搜索并点选", "Search and pick a city below"),
    ("在主天气旁额外显示湿度、风速或体感温度", "Add humidity, wind, or feels-like"),
    ("在灵动岛上以卡片形式弹出系统通知", "Show system toasts on the island"),
    ("在灵动岛上实时查看处理器、显卡和内存占用", "Live CPU, GPU & RAM monitor"),
    ("在灵动岛上实时查看当前网速", "Live upload & download speeds"),
    ("在灵动岛上提醒即将到来的日程，展开可查看月历", "Event alerts & monthly calendar"),
    ("在线", "Online"),
    ("在设置 → 日历日程中添加或订阅 ICS", "Add events in Settings → Calendar"),
    ("城市 + 天气", "City + Weather"),
    ("城市 + 天气 + 温度", "City + Weather + Temp"),
    ("城市 + 温度", "City + Temp"),
    ("城市数据解析失败", "Failed to parse city data"),
    ("城市检索请求超时或网络不可达", "City search timed out or offline"),
    ("填写个人密钥后按回车保存", "Enter API key, press Enter"),
    ("填写和风天气控制台提供的专属域名", "Your QWeather API Host"),
    ("填写结束时间前请先填写开始时间", "Enter start time before setting end time"),
    ("声音", "Sound"),
    ("处理器", "CPU"),
    ("复位", "Reset"),
    ("外观与材质", "Appearance"),
    ("外设", "Peripherals"),
    ("外边框", "Outer Border"),
    ("多云", "Cloudy"),
    ("多伦多", "Toronto"),
    ("多平台总览", "Overview"),
    ("多日趋势卡", "Multi-Day"),
    ("大", "L"),
    ("大洋洲", "Oceania"),
    ("大雨", "Heavy Rain"),
    ("大雪", "Heavy Snow"),
    ("天气", "Weather"),
    ("天气 + 温度", "Weather + Temp"),
    ("天气数据来源", "Weather Provider"),
    ("天气源需要 API Key", "API Key Required"),
    ("天气监控", "Weather"),
    ("奥克兰", "Auckland"),
    ("如 GenshinImpact.exe, hd-player.exe", "e.g. GenshinImpact.exe, hd-player.exe"),
    ("媒体与待机", "Media & Idle"),
    ("媒体播放时隐藏小组件", "Hide Widgets on Media"),
    ("孟买", "Mumbai"),
    ("季节性点缀", "Seasonal Decor"),
    ("定位城市", "Location City"),
    ("定位运行日志", "Open Log Folder"),
    ("实体纯色", "Solid"),
    ("实况宫格卡", "Live Grid"),
    ("实时", "Live"),
    ("实时刷新率", "Refresh Rate"),
    ("实时同步歌词", "Synced Lyrics"),
    ("实时天气", "Weather"),
    ("实时显示处理器总使用率", "Show live total CPU utilization"),
    ("实时显示当前网络的上传速度", "Show live network upload speed"),
    ("实时显示当前网络的下载速度", "Show live network download speed"),
    ("实时显示显卡使用率", "Show live GPU utilization"),
    ("实时显示系统内存使用率", "Show live system RAM utilization"),
    ("实时查看电脑电池及蓝牙、无线外设的剩余电量", "Track laptop & wireless batteries"),
    ("实时硬件负载曲线", "Live load curve"),
    ("实时音频频谱", "Audio Visualizer"),
    ("密码", "Passcodes"),
    ("导入配置", "Import"),
    ("导出或导入 wacisland.json，便于备份与分享配置", "Export or import wacisland.json to back up or share"),
    ("导出配置", "Export"),
    ("封面流光取色", "Cover Glow"),
    ("将文件拖入灵动岛即可暂存", "Drop files onto the island to stage"),
    ("小雨", "Light Rain"),
    ("小雨助手", "Xiaoyu Assistant"),
    ("小雪", "Light Snow"),
    ("屏幕右边", "Right Edge"),
    ("屏幕左边", "Left Edge"),
    ("屏幕底部距离", "Bottom Offset"),
    ("屏幕顶部距离", "Top Offset"),
    ("展开 / 收起灵动岛", "Expand / Collapse Island"),
    ("展开与切歌模糊过渡", "Morph Blur"),
    ("展开卡片样式", "Expanded Card Style"),
    ("展开延迟", "Expand Delay"),
    ("展开态卡片布局", "Expanded Card Layout"),
    ("展开态天气卡片布局", "Expanded Weather Layout"),
    ("展开收起或切歌时加入柔和的模糊过渡动画", "Soft blur on morph & track change"),
    ("展开方式", "Expand Trigger"),
    ("展开面板宽度", "Expanded Width"),
    ("山", "Mt"),
    ("工作日", "Weekdays"),
    ("已", "Done"),
    ("已在运行，完成一次对话或登录 Codex CLI 后自动同步额度", "Running; chat or sign in to sync"),
    ("已复制", "Copied"),
    ("已复制路径并打开扩展页：开启开发者模式 → 加载已解压的扩展程序 → 粘贴路径", "Path copied & extensions page opened: enable Developer mode → Load unpacked → Paste path"),
    ("已复制路径，请手动打开浏览器扩展页：开启开发者模式 → 加载已解压的扩展程序 → 粘贴路径", "Path copied; open extensions page: enable Developer mode → Load unpacked → Paste path"),
    ("已导入配置", "Configuration imported"),
    ("已导出配置", "Configuration exported"),
    ("已手动指定监控显卡，点击右侧重置可恢复自动", "Manual GPU · Reset for auto"),
    ("已打开扩展页（路径未复制）：开启开发者模式 → 加载已解压的扩展程序 → 选择扩展目录", "Extensions page opened (path not copied): Developer mode → Load unpacked → Select folder"),
    ("已断开电源", "Unplugged"),
    ("已是最新版本", "Up to Date"),
    ("已暂停", "Paused"),
    ("已更新", "Updated"),
    ("已有新版本", "Update Available"),
    ("已检测到本地安装 · 暂未开放额度接口", "Installed · No quota API"),
    ("已检测到本地环境", "Local environment detected"),
    ("已添加", "Added"),
    ("已生成扩展，请手动打开浏览器扩展页：开启开发者模式 → 加载已解压的扩展程序 → 选择扩展目录", "Extension ready; open extensions page: Developer mode → Load unpacked → Select folder"),
    ("已用尽", "Exhausted"),
    ("已结束", "Ended"),
    ("已自动识别本机环境", "Local environment detected"),
    ("已被占用", "In Use"),
    ("已触发限流保护，5 分钟后自动重试", "Rate limited · Retry in 5m"),
    ("已识别登录态，等待网络或新对话同步额度", "Signed in · Syncing soon"),
    ("已重置", "Reset"),
    ("巴黎", "Paris"),
    ("布局与交互", "Layout"),
    ("常用", "Common"),
    ("年", "Y"),
    ("底部", "Bottom"),
    ("开发者 · 独立设计与开发", "Creator · Design & Code"),
    ("开启 Agent 监控", "Enable AI Agents"),
    ("开启剪贴板", "Enable Clipboard"),
    ("开启后自动加入灵动岛，支持手动调整左右顺序", "Added to island; reorder below"),
    ("开启天气显示", "Enable Weather"),
    ("开启文件中转站", "Enable File Relay"),
    ("开启日历日程", "Enable Calendar"),
    ("开启时钟计时", "Enable Clock & Timer"),
    ("开启网络监控", "Enable Network"),
    ("开启设备电量", "Enable Battery"),
    ("开启资源监控", "Enable Resources"),
    ("开始", "Start"),
    ("开始专注", "Start Focus"),
    ("开始时间格式应为 HH:MM，留空表示全天", "Use HH:MM (blank = all-day)"),
    ("开机登录系统后自动运行", "Start when Windows signs in"),
    ("开机自启", "Launch at Startup"),
    ("开罗", "Cairo"),
    ("弹簧动画劲度", "Spring Stiffness"),
    ("当前仅开启了这 1 项，开启更多功能后可调整顺序", "Enable more widgets to reorder"),
    ("当前位置", "Current Location"),
    ("当前内存占用", "Memory Usage"),
    ("当天暂无日程", "No events on this day"),
    ("彩色电量环配百分比，最省宽度", "Color ring + %"),
    ("待机", "Idle"),
    ("待机显示内容", "Idle Content"),
    ("待登录", "Sign In Required"),
    ("微条律动", "Pulse Bars"),
    ("微条胶囊", "Mini Bar Pill"),
    ("忘记", "Forget"),
    ("快速新增、重复与管理本地日程", "Add & manage local events"),
    ("忽略此版本", "Skip Version"),
    ("性能", "Stats"),
    ("性能与关于", "Perf & About"),
    ("性能模式", "Power Saver"),
    ("性能模式下固定使用简洁上滑动画", "Simple slide in Power Saver"),
    ("性能模式下已自动关闭，关闭性能模式后可用", "Disabled in Power Saver"),
    ("性能模式（节能降帧）", "Power Saver Mode"),
    ("恢复默认设置", "Reset All Settings"),
    ("悉尼", "Sydney"),
    ("悬停展开", "Hover"),
    ("悬停展开等待时间", "Hover expand delay"),
    ("感温", "Feels"),
    ("截图或录屏时自动隐藏，不影响桌面上正常点击", "Hide from screenshots & capture"),
    ("截图时隐藏", "Hide from Capture"),
    ("截图隐藏需要 Windows 10 2004 或更高版本。", "Capture hiding requires Windows 10 2004 or later."),
    ("所选音频文件不存在", "Selected audio file does not exist"),
    ("手动指定城市", "Manual City"),
    ("手动歌词源", "Manual Lyrics Source"),
    ("手动调整灵动岛的整体显示大小", "Manual island scale"),
    ("手动选择", "Manual"),
    ("手动选择媒体会话", "Manual Media Source"),
    ("手柄", "Controller"),
    ("打开作者主页", "Open Author GitHub"),
    ("打开作者博客", "Open Author Blog"),
    ("打开设置", "Open Settings"),
    ("打开软件时自动检查新版本并提醒", "Check for updates on launch"),
    ("打开运行日志", "Open Log File"),
    ("打开配置目录", "Open Config Folder"),
    ("扩展安装失败：", "Extension install failed: "),
    ("扫描", "Scan"),
    ("扫描中…", "Scanning…"),
    ("把文件拖入灵动岛即可暂存路径并保持展开，拖出时直接搬运到新位置", "Drop files here to stage & drag out"),
    ("拉取失败", "Fetch Failed"),
    ("拖入暂存", "Drop to Stage"),
    ("拖出时优先移动文件", "Move on Drag-Out"),
    ("持续", "Continuous"),
    ("指定获取歌词的音乐平台", "Pick a lyrics provider"),
    ("按演唱进度逐字高亮歌词", "Highlight lyrics word by word"),
    ("按网络自动定位", "Auto (IP)"),
    ("接下来", "Up Next"),
    ("接口限流，5 分钟后自动重试", "Rate limited · Retry in 5m"),
    ("控制灵动岛外边缘细线的显示与明暗", "Border visibility & opacity"),
    ("提示音音量", "Sound Volume"),
    ("搜索城市、国家、拼音缩写或 UTC 偏移（如 旧金山 / NYC / +9）…", "Search city, country, code or UTC offset (e.g. Tokyo, NYC, +9)…"),
    ("搜索并管理 150+ 全球主流城市与默认显示", "Search & manage 150+ global cities and default pin"),
    ("搜索设置", "Search Settings"),
    ("播放中", "Playing"),
    ("播放媒体时自动收起灵动岛小组件，可勾选保留项", "Auto-hide island widgets while playing, with kept picks"),
    ("支持 WAV / MP3 / M4A / AAC / FLAC / WMA / OGG", "Supports WAV / MP3 / M4A / AAC / FLAC / WMA / OGG"),
    ("支持世界时钟、闹钟、秒表与番茄钟倒计时", "World clock, alarms & Pomodoro"),
    ("支持自动识别 Antigravity、Codex、Claude、WorkBuddy、Cursor，无需手动绑定", "Auto-detects local AI agents"),
    ("收到新通知时播放的声音样式", "Sound for new notifications"),
    ("收到通知时在灵动岛边缘亮起一圈流光", "Comet border glow on new toasts"),
    ("收缩延迟", "Collapse Delay"),
    ("收缩方式", "Collapse Trigger"),
    ("收起", "Collapse"),
    ("收起时显示歌名，关闭后只保留封面与律动条", "Show title in pill; off = art only"),
    ("放大镜效果", "Edge Magnify"),
    ("数值越大，到位后的弹性回弹越明显", "Higher = bouncier spring"),
    ("数值越大，展开与收起的速度越快", "Higher = snappier animation"),
    ("文件", "Files"),
    ("文件中转站", "File Relay"),
    ("新加坡", "Singapore"),
    ("新增", "Add"),
    ("无", "None"),
    ("无媒体时隐藏", "Hide When No Media"),
    ("无日程", "No Events"),
    ("无法下载更新", "Download Failed"),
    ("无法忽略此版本", "Could Not Skip Version"),
    ("无法恢复开机自启设置，请检查 Windows 启动项权限。", "Couldn't reset startup. Check permissions."),
    ("无法恢复截图隐藏，Windows 未能更改此窗口的捕获设置。", "Couldn't reset capture hiding."),
    ("无法更新开机自启，请检查启动项权限和程序路径长度。", "Couldn't update startup. Check permissions."),
    ("无法更新截图隐藏，Windows 未能更改此窗口的捕获设置。", "Couldn't update capture hiding."),
    ("无法检查更新", "Update Check Failed"),
    ("无附加数据", "None"),
    ("日", "Su"),
    ("日历日程", "Calendar"),
    ("日历订阅", "Calendar Subscriptions"),
    ("日期与时间", "Date & Time"),
    ("日期与时间、纯空白胶囊或小雨助手", "Clock, blank pill, or Xiaoyu"),
    ("日期格式应为 YYYY-MM-DD", "Date must be in YYYY-MM-DD format"),
    ("时钟计时", "Clock"),
    ("时间", "Time"),
    ("时间与日期", "Time & Date"),
    ("明天", "Tomorrow"),
    ("昨天", "Yesterday"),
    ("显卡", "GPU"),
    ("显示 / 隐藏灵动岛", "Show / Hide Island"),
    ("显示 CPU 占用", "Show CPU Usage"),
    ("显示 GPU 占用", "Show GPU Usage"),
    ("显示上传速度", "Show Upload Speed"),
    ("显示下载速度", "Show Download Speed"),
    ("显示内存占用", "Show RAM Usage"),
    ("晨光", "Morning"),
    ("晴", "Clear"),
    ("晶铃", "Chimes"),
    ("智能动态", "Smart Dynamic"),
    ("暂停", "Pause"),
    ("暂停媒体后隐藏", "Hide When Paused"),
    ("暂停或停止播放时自动隐藏，继续播放后恢复", "Hide when paused or stopped"),
    ("暂无世界时钟，点击右上角 + 城市 添加", "No clocks. Click + City above."),
    ("暂无分段记录", "No laps recorded"),
    ("暂无可用窗口", "No available windows"),
    ("暂无固定条目", "No pinned items"),
    ("暂无图片记录", "No image items"),
    ("暂无密码 / 验证码记录", "No codes or passwords"),
    ("暂无本地日程，点击右上角「+ 新建日程」添加", "No local events. Click + New Event."),
    ("暂无活跃会话", "No active sessions"),
    ("暂无链接记录", "No link items"),
    ("暂无闹钟", "No alarms"),
    ("暂时隐藏灵动岛", "Hide Island"),
    ("暂未开启闹钟", "No alarms enabled"),
    ("更新任务已中断，请重试。", "Update interrupted, please try again."),
    ("更新未完成", "Update Incomplete"),
    ("更新通道", "Update Channel"),
    ("曼谷", "Bangkok"),
    ("有线网络", "Ethernet"),
    ("未找到匹配城市", "No matching cities"),
    ("未来 7 天暂无日程，点击右上角「+ 新建日程」添加", "No events in 7 days. Click + New Event."),
    ("未检测到本机、蓝牙或 2.4G HID 电量设备", "No battery devices detected"),
    ("未检测到设备", "No devices detected"),
    ("未检测到运行中或已安装的 Agent 平台", "No AI agents detected"),
    ("未设置", "Not Set"),
    ("未运行", "Not Running"),
    ("本地", "Local"),
    ("本地 00:00", "Local 00:00"),
    ("本地已检测", "Detected Locally"),
    ("本地日程管理", "Local Events"),
    ("本地缓存", "Cached"),
    ("本地进程运行中 · 暂未开放额度接口", "Running · No quota API"),
    ("本机", "This PC"),
    ("本机电池", "System Battery"),
    ("本机登录", "Local Sign-In"),
    ("材质", "Material"),
    ("材质：亚克力磨砂", "Material: Acrylic"),
    ("材质：实体纯色", "Material: Solid"),
    ("材质：液态玻璃", "Material: Liquid Glass"),
    ("松开", "Release"),
    ("松开即可放入中转站", "Release to stage in File Relay"),
    ("松开放入", "Drop Here"),
    ("极简主速", "Minimal Speed"),
    ("极简列表", "Minimal List"),
    ("极简双行", "Minimal Dual"),
    ("极简图标", "Minimal Icon"),
    ("极简时间", "Minimal Clock"),
    ("极简百分比", "Minimal %"),
    ("极简计数", "Minimal Count"),
    ("极简速率 + 进度条", "Speed + Bar"),
    ("柏林", "Berlin"),
    ("柔和", "Soft"),
    ("查看程序日志", "View Log File"),
    ("查看配置文件", "View Config File"),
    ("核心点阵", "Core Matrix"),
    ("核心矩阵 + 实时曲线", "Cores + Graph"),
    ("检查更新", "Check Updates"),
    ("检索", "Search"),
    ("检索中", "Searching"),
    ("模糊过渡", "Blur Fade"),
    ("横向单行清晰大字排布", "Crisp single row"),
    ("横向电池图标搭配充电闪电", "Battery icon + bolt"),
    ("横向进度条搭配清晰数值", "Progress bar + %"),
    ("檀香山", "Honolulu"),
    ("欧洲", "Europe"),
    ("歌词", "Lyrics"),
    ("歌词延迟调整", "Lyrics Offset"),
    ("歌词快了就减，慢了就加，每次微调 0.1 秒", "Adjust sync in 0.1s steps"),
    ("歌词源选择", "Lyrics Source"),
    ("歌词过渡效果", "Lyrics Transition"),
    ("正在充电", "Charging"),
    ("正在准备扩展…", "Preparing extension…"),
    ("正在取消…", "Canceling…"),
    ("正在检查更新", "Checking for Updates"),
    ("正在检索匹配城市…", "Searching cities…"),
    ("正在自动扫描本机 Agent 平台…", "Scanning local AI agents…"),
    ("正在获取实时气象…", "Fetching live weather…"),
    ("正式版与 Beta 版", "Stable & Beta"),
    ("每 1 分钟", "Every 1 min"),
    ("每 2 分钟", "Every 2 min"),
    ("每 30 分钟自动更新一次实时天气与预报", "Auto-refreshes every 30 min"),
    ("每 30 秒", "Every 30s"),
    ("每 5 分钟", "Every 5 min"),
    ("每个处理器核心显示一列柱状灯", "Per-core load bars"),
    ("每周", "Weekly"),
    ("每天", "Daily"),
    ("每月", "Monthly"),
    ("毛毛雨", "Drizzle"),
    ("气压", "Pressure"),
    ("没有媒体时侧边灵动岛展示的内容", "Side island content when idle"),
    ("没有媒体时灵动岛展示的内容", "Content shown when idle"),
    ("没有找到匹配的设置项", "No matching settings found"),
    ("没有播放器运行时隐藏，暂停时继续保留", "Hide when closed; keep on pause"),
    ("没有播放媒体时显示待机内容", "Show idle pill when nothing plays"),
    ("洛杉矶", "Los Angeles"),
    ("流光边框特效", "Comet Border"),
    ("浅色", "Light"),
    ("浏览器扩展精准同步", "Browser Extension Sync"),
    ("浏览器歌词自动对齐", "Auto-Align Browser Lyrics"),
    ("浏览器网址增强（SponsorBlock / 字幕锚定）", "Browser URL Enhancement (SponsorBlock / Captions)"),
    ("液态玻璃", "Liquid Glass"),
    ("深色", "Dark"),
    ("清空", "Clear"),
    ("清脆", "Crisp"),
    ("清除", "Clear"),
    ("温哥华", "Vancouver"),
    ("游戏模式", "Game Mode"),
    ("游戏进程名单", "Game Processes"),
    ("湿度", "Humidity"),
    ("湿度 + 风速", "Humidity + Wind"),
    ("源码仓库", "Source Repo"),
    ("灵动岛主显示组合", "Primary Display Combo"),
    ("灵动岛位置", "Island Position"),
    ("灵动岛手动缩放", "Manual Scale"),
    ("灵动岛显示排序", "Widget Order"),
    ("灵动岛显示样式", "Compact Style"),
    ("灵动岛组件显示顺序", "Widget Display Order"),
    ("灵动岛自动缩放", "Auto Scale"),
    ("点击剪贴板记录后自动粘贴到当前输入框", "Auto-paste clipboard item on click"),
    ("点击展开", "Click"),
    ("点击岛外收缩", "Click Outside"),
    ("点击输入框粘贴密钥后按回车保存", "Paste API key, press Enter"),
    ("物理内存", "Physical RAM"),
    ("状态：已连接 · 正在同步浏览器精准进度", "Connected · Syncing exact browser playback"),
    ("状态：未连接 · 关闭时零后台开销", "Disconnected · Zero overhead when off"),
    ("状态：未连接 · 请安装扩展并在浏览器播放媒体", "Disconnected · Install extension & play in browser"),
    ("独立占用", "Private"),
    ("独立调整闹钟与倒计时铃声响度，松手自动试听", "Adjust alarm & timer volume; previews on release"),
    ("电子脉冲", "Digital"),
    ("电池胶囊 + 数值", "Pill + %"),
    ("电量", "Battery"),
    ("电量不足", "Low battery"),
    ("电量环 + 数值", "Ring + %"),
    ("界面字体", "Interface Font"),
    ("界面语言", "Language"),
    ("番茄钟", "Pomodoro"),
    ("番茄钟专注时长", "Focus Duration"),
    ("番茄钟每阶段结束后自动开始下一阶段", "Auto-start next phase"),
    ("番茄钟短休息时长", "Short Break"),
    ("番茄钟长休息时长", "Long Break"),
    ("登录 Claude Code 后自动同步额度", "Sign in to Claude Code to sync"),
    ("登录凭据已过期，请在 Codex 重新登录", "Expired; sign in to Codex again"),
    ("监控", "Monitor"),
    ("监控显卡", "Monitored GPU"),
    ("目标会话未运行", "Target Session Inactive"),
    ("目标显示器", "Target Display"),
    ("相对湿度", "Humidity"),
    ("真实数据零造假 · 检测到可用额度接口后自动展示余量与刷新时间", "Real data only · Shows quota when ready"),
    ("知道了", "Got It"),
    ("短休", "Short"),
    ("短休息", "Short Break"),
    ("确定恢复默认设置吗？", "Reset all settings to defaults?"),
    ("确认删除", "Confirm Delete"),
    ("离开后收缩", "On Leave"),
    ("离开后收缩等待时间", "Collapse delay after leave"),
    ("离线", "Offline"),
    ("秒表", "Stopwatch"),
    ("稍后提醒 5分", "Snooze 5m"),
    ("空", "Empty"),
    ("空白", "Blank"),
    ("窄徽标配单行数字，最省宽度", "Slim badge"),
    ("立即检查新版本", "Check for a new release now"),
    ("竖琴", "Harp"),
    ("等待媒体播放", "Waiting for media"),
    ("等待本地服务返回额度", "Waiting for quota…"),
    ("等待获取天气…", "Waiting for weather…"),
    ("简体中文", "简体中文"),
    ("简称与倒计时", "Tag + ETA"),
    ("简称双环与余量", "Tag + Rings"),
    ("粘贴 iCloud、Outlook、飞书或钉钉的订阅链接，也支持本地文件", "Paste ICS URL or local file path"),
    ("系统", "System"),
    ("系统剪贴板为空（按 Win+V 可开启历史）", "Clipboard empty (Win+V for history)"),
    ("系统剪贴板暂无记录", "No clipboard history yet"),
    ("系统通知", "Notifications"),
    ("系统默认", "System Default"),
    ("纯净数值", "Plain Numbers"),
    ("纯空白胶囊", "Blank Pill"),
    ("纯色 亚克力 液态玻璃", "Solid Acrylic Liquid Glass"),
    ("纽约", "New York"),
    ("组件排序", "Widget Order"),
    ("经典上下双行实时速率", "Stacked up & down"),
    ("经典闹钟", "Classic Bell"),
    ("结束", "End"),
    ("结束时间必须晚于开始时间", "End time must be after start time"),
    ("结束时间格式应为 HH:MM", "End time must be in HH:MM format"),
    ("继续", "Resume"),
    ("缓存", "Cached"),
    ("编辑", "Edit"),
    ("编辑中", "Editing"),
    ("缩放", "Scale"),
    ("网易云音乐", "NetEase Cloud Music"),
    ("网络", "Network"),
    ("网络监控", "Network"),
    ("网页歌词", "Page Lyrics"),
    ("美洲", "Americas"),
    ("耳机", "Headphones"),
    ("背景叠层", "Background Tint"),
    ("背景透明度", "Background Opacity"),
    ("胶囊态显示歌曲标题", "Track Title in Pill"),
    ("能见度", "Visibility"),
    ("自动", "Auto"),
    ("自动从多个音乐平台匹配最佳歌词", "Pick best lyrics automatically"),
    ("自动刷新频率", "Refresh Interval"),
    ("自动提取专辑封面主色作为灵动岛背景光晕", "Match glow to album cover"),
    ("自动生成扩展并复制目录路径，打开浏览器扩展页", "Generate extension, copy path & open browser extensions page"),
    ("自动记录复制过的文字和图片，点击即可快速使用", "Save copied text & images"),
    ("自动识别本机 Antigravity、Codex、Claude、WorkBuddy 额度与刷新时间", "Auto-track local AI agent quotas"),
    ("自动跟随当前正在播放的音乐或视频", "Auto-follow active media player"),
    ("自动跟随系统", "Follow System"),
    ("自动进入下一阶段", "Auto-Start Next Phase"),
    ("自动适配屏幕缩放比例，关闭后可手动调整大小", "Match screen DPI, or scale manually"),
    ("自动选择", "Auto"),
    ("自动选择媒体会话", "Auto Media Source"),
    ("自动隐藏操作", "When Idle"),
    ("自动（最高性能显卡）", "Auto (Main GPU)"),
    ("自定义时长", "Custom Duration"),
    ("自定义本地音频", "Custom Local Audio"),
    ("自定义灵动岛上显示的图标、城市、天气和温度", "Choose what weather info appears"),
    ("自定义灵动岛与设置窗口的显示字体", "Choose UI font and size"),
    ("自定义灵动岛与设置窗口的显示语言", "Choose display language"),
    ("自定义音频", "Custom Audio"),
    ("芝加哥", "Chicago"),
    ("苏黎世", "Zurich"),
    ("莫斯科", "Moscow"),
    ("蓝牙", "Bluetooth"),
    ("蓝牙设备", "Bluetooth Device"),
    ("西北风", "NW"),
    ("西南风", "SW"),
    ("西风", "W"),
    ("覆盖", "Overlay"),
    ("计时中", "Running"),
    ("计时器", "Timer"),
    ("计时结束", "Time's Up"),
    ("计次", "Lap"),
    ("订阅", "Subscribed"),
    ("记住", "Remember"),
    ("设备", "Devices"),
    ("设备电量", "Battery"),
    ("设备详情列表", "Device List"),
    ("设置专注结束后的短休息分钟数", "Short break length (min)"),
    ("设置切换歌词时的动画样式", "Lyric transition animation"),
    ("设置后台自动扫描与拉取各平台额度的间隔时间", "How often to refresh AI quotas"),
    ("设置待机时钟的制式与日期显示格式", "Idle clock 12/24h & date format"),
    ("设置悬停还是点击展开，并可调整等待时间", "Choose expand trigger & delay"),
    ("设置每四轮专注后的长休息分钟数", "Long break length (min)"),
    ("设置每轮专注倒计时的分钟数", "Focus session length (min)"),
    ("设置移开还是点击空白处收起，并可调整等待时间", "Choose collapse trigger & delay"),
    ("试听", "Test"),
    ("该设置在启用对应功能或选择相应模式后显示", "Shown when feature is enabled"),
    ("请先填写 OpenWeatherMap API Key", "Enter OpenWeatherMap API Key"),
    ("请先填写和风天气 API Key", "Please enter your QWeather API Key first"),
    ("请先选择本地音频文件", "Please choose a local audio file first"),
    ("请在系统弹窗中选择音频文件…", "Choose an audio file in the dialog…"),
    ("请填写日程标题", "Please enter an event title"),
    ("请按下快捷键…", "Press shortcut…"),
    ("请输入城市名称", "Please enter a city name"),
    ("请选择会话", "Select session"),
    ("读取自最近一次本地快照", "From latest local snapshot"),
    ("读取自本地 Codex 会话快照", "From local Codex snapshot"),
    ("调整屏幕底部偏移", "Adjust bottom screen offset"),
    ("调整屏幕顶部偏移", "Adjust top screen offset"),
    ("调整展开卡片的显示宽度", "Expanded card width"),
    ("调整新通知提示音的音量大小", "Notification sound volume"),
    ("调整灵动岛距离屏幕底部的高度", "Distance from bottom edge"),
    ("调整灵动岛距离屏幕顶部的高度", "Distance from top edge"),
    ("调整玻璃底色的深浅透明度", "Glass tint opacity"),
    ("调整玻璃边缘折射背景画面的强度", "Edge refraction strength"),
    ("调整玻璃边缘放大背景画面的程度", "Edge magnification"),
    ("调整玻璃顶部与底部的反光亮度", "Top & bottom specular glow"),
    ("调整磨砂背景的模糊程度", "Acrylic blur radius"),
    ("调整纯色背景的透明程度", "Solid background opacity"),
    ("调整背景遮罩深浅，让文字更清晰", "Tint opacity for readability"),
    ("调整顶部和底部模式下的展开卡片宽度", "Expanded card width"),
    ("资源监控", "Resources"),
    ("起伏", "Wave"),
    ("起床", "Wake Up"),
    ("超", "Over"),
    ("超出条数后自动清理最早的未固定记录", "Auto-prune oldest unpinned items"),
    ("跟随主显示器", "Follow Primary Display"),
    ("跟随系统", "Follow System"),
    ("跟随音乐节奏实时跳动的音律频谱条", "Live audio spectrum bars"),
    ("跳过", "Skip"),
    ("软件", "Software"),
    ("软件兼容", "Software Fallback"),
    ("轻量流畅的 Windows 灵动岛开源项目", "Lightweight Dynamic Island for Windows"),
    ("输入", "Input"),
    ("输入 API Host…", "Enter API Host…"),
    ("输入 OpenWeatherMap API Key…", "Enter OpenWeatherMap API Key…"),
    ("输入和风 API Key…", "Enter QWeather API Key…"),
    ("输入城市名，例如上海或北京…", "Search city (e.g. Tokyo)…"),
    ("输入日程标题，按回车直接保存", "Event title, press Enter"),
    ("运行中", "Running"),
    ("运行中点击计次记录分段", "Tap Lap while running"),
    ("返回", "Back"),
    ("进行中", "In Progress"),
    ("连接本地浏览器扩展，获取精准播放进度与网页歌词", "Connect browser extension for exact playback & page lyrics"),
    ("迪拜", "Dubai"),
    ("退出 Wacisland", "Quit Wacisland"),
    ("选择中", "Picking"),
    ("选择仅接收正式版，或同时接收 Beta 测试版", "Stable releases only or include Beta"),
    ("选择城市  滚轮查看更多", "Select city · Scroll for more"),
    ("选择展开后历史记录列表的排版样式", "Expanded clipboard layout"),
    ("选择展开后天气详情卡片的排版样式", "Expanded weather layout"),
    ("选择展开后流量详情面板的排版样式", "Expanded network layout"),
    ("选择展开后设备电量面板的排版样式", "Expanded battery layout"),
    ("选择展开后详细硬件面板的排版样式", "Expanded hardware layout"),
    ("选择展开后默认查看单平台双窗详情或多平台总览", "Single-agent detail or overview"),
    ("选择收起时剪贴板的展示样式", "Compact clipboard style"),
    ("选择收起时在灵动岛上展示的中转站形态", "Compact file relay style"),
    ("选择收起时在灵动岛上展示的时钟样式", "Compact clock style"),
    ("选择收起时在灵动岛上展示的额度形态", "Compact AI quota style"),
    ("选择收起时在灵动岛上的展示样式", "Compact island style"),
    ("选择收起时网速的展示样式", "Compact network style"),
    ("选择文件", "Choose File"),
    ("选择灵动岛停靠在屏幕顶部、底部或左右两侧", "Dock at top, bottom, left, or right"),
    ("选择灵动岛所在屏幕", "Choose display for the island"),
    ("选择灵动岛显示在哪一块屏幕上", "Pick which screen shows the island"),
    ("选择窗口", "Pick App"),
    ("逐句轮播", "Line Carousel"),
    ("逐字歌词", "Word-by-Word"),
    ("逐时天气卡", "Hourly"),
    ("通用设置", "General"),
    ("通知提示音", "Toast Sound"),
    ("速率搭配动态流量微条", "Speed + mini-bar"),
    ("配置导出与导入", "Export & Import Config"),
    ("酷我音乐", "KuWo Music"),
    ("酷狗音乐", "KuGou Music"),
    ("重启", "Restart"),
    ("针对浏览器视频自动智能匹配与声学对齐歌词", "Smart match & acoustic auto-align for browser videos"),
    ("链接", "Links"),
    ("键盘", "Keyboard"),
    ("长休", "Long"),
    ("长休息", "Long Break"),
    ("闹钟", "Alarm"),
    ("闹钟与计时提示音", "Alarm & Timer Sound"),
    ("闹钟或倒计时结束时播放提示音", "Play chime when done"),
    ("闹钟铃声", "Alarm Ringtone"),
    ("闹钟音量", "Alarm Volume"),
    ("阴", "Overcast"),
    ("附加体感温度", "Feels Like"),
    ("附加气象数据", "Extra Weather Metric"),
    ("附加湿度", "Humidity"),
    ("附加风速", "Wind Speed"),
    ("降低刷新率并关闭复杂特效，更省电省资源", "Lower FPS & effects to save power"),
    ("限制", "Limit"),
    ("雷达", "Radar"),
    ("雷阵雨", "Thunderstorm"),
    ("雷阵雨夹冰雹", "Thunderstorm & Hail"),
    ("雾", "Fog"),
    ("需填Key", "Need Key"),
    ("需要 Windows 10 2004 或更高版本", "Requires Windows 10 2004 or later"),
    ("静音", "Mute"),
    ("非洲", "Africa"),
    ("顶部", "Top"),
    ("额度偏低", "Low Quota"),
    ("额度充裕", "Healthy Quota"),
    ("风力", "Wind"),
    ("风速风向", "Wind"),
    ("首尔", "Seoul"),
    ("默认", "Default"),
    ("默认使用免费的 Open-Meteo，也可切换其他天气服务", "Uses Open-Meteo by default"),
    ("默认按当前网络自动定位，也可手动搜索切换城市", "Auto-locate by IP or pick a city"),
    ("默认自动监控主力显卡，也可手动切换", "Auto-picks main GPU, or choose one"),
    ("鼠标", "Mouse"),
    ("鼠标移到灵动岛上时自动淡出并点穿下方窗口", "Fade & click through on hover"),
    ("鼠标穿透", "Click-Through"),
    ("鼠标穿透模式", "Click-Through Mode"),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dict_is_sorted_and_unique() {
        for pair in DICT.windows(2) {
            assert!(
                pair[0].0 < pair[1].0,
                "DICT out of order: {:?} should come after {:?}",
                pair[0].0,
                pair[1].0
            );
        }
    }

    // 串行化修改全局 ACTIVE_LANG 的单测并在退出/panic 时恢复原值，避免并发互踩污染其他模块单测
    static LANG_TEST_LOCK: Mutex<()> = Mutex::new(());

    struct LangTestGuard {
        _lock: std::sync::MutexGuard<'static, ()>,
        prev: u8,
    }

    impl LangTestGuard {
        fn acquire() -> Self {
            let lock = LANG_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let prev = lang_code();
            Self { _lock: lock, prev }
        }
    }

    impl Drop for LangTestGuard {
        fn drop(&mut self) {
            ACTIVE_LANG.store(self.prev, Ordering::Relaxed);
            clear_zh_tw_cache();
        }
    }

    #[test]
    fn language_switch_translates_ui_strings() {
        let _guard = LangTestGuard::acquire();
        set_language(AppLanguage::ZhCn);
        assert!(!is_english());
        assert_eq!(tr("通用设置"), "通用设置");

        set_language(AppLanguage::EnUs);
        assert!(is_english());
        assert_eq!(tr("通用设置"), "General");
        assert_eq!(tr("界面语言"), "Language");
        assert_eq!(tr("界面字体"), "Interface Font");
        assert_eq!(tr("退出 Wacisland"), "Quit Wacisland");
        assert_eq!(tr("等待媒体播放"), "Waiting for media");
        assert_eq!(tr("正在充电"), "Charging");
        assert_eq!(tr("已断开电源"), "Unplugged");
        assert_eq!(tr("电量不足"), "Low battery");
        assert_eq!(tr("Wacisland 初始化失败："), "Wacisland failed to initialize:");
        assert_eq!(tr("不隐藏"), "Off");
        assert_eq!(tr("ASCII unchanged"), "ASCII unchanged");
        assert_eq!(
            tr("已复制路径，请手动打开浏览器扩展页：开启开发者模式 → 加载已解压的扩展程序 → 粘贴路径"),
            "Path copied; open extensions page: enable Developer mode → Load unpacked → Paste path"
        );
        assert_eq!(
            tr("已打开扩展页（路径未复制）：开启开发者模式 → 加载已解压的扩展程序 → 选择扩展目录"),
            "Extensions page opened (path not copied): Developer mode → Load unpacked → Select folder"
        );
        assert_eq!(
            tr("已生成扩展，请手动打开浏览器扩展页：开启开发者模式 → 加载已解压的扩展程序 → 选择扩展目录"),
            "Extension ready; open extensions page: Developer mode → Load unpacked → Select folder"
        );

        set_language(AppLanguage::ZhTw);
        clear_zh_tw_cache();
        assert!(!is_english());
        // 无需转换的短串与 tr_uncached 不应写入缓存
        assert!(matches!(tr("23° · 100%"), TrText::Borrowed("23° · 100%")));
        assert!(matches!(tr_uncached("通用设置"), TrText::Owned(ref s) if s == "通用設定"));
        assert!(ZH_TW_CACHE.lock().unwrap().entries.is_empty());

        assert_eq!(tr("通用设置"), "通用設定");
        assert!(matches!(tr("通用设置"), TrText::Cached(_)));
        assert_eq!(tr("界面语言"), "介面語言");
        assert_eq!(tr("等待媒体播放"), "等待媒體播放");
        assert_eq!(tr("正在充电"), "正在充電");
        assert_eq!(tr("已断开电源"), "已斷開電源");
        assert_eq!(tr("电量不足"), "電量不足");
        assert_eq!(tr("简体中文"), "简体中文");
        assert_eq!(tr("繁體中文"), "繁體中文");

        set_language(AppLanguage::ZhCn);
        {
            let cache = ZH_TW_CACHE.lock().unwrap();
            assert!(cache.entries.is_empty());
            assert_eq!(cache.total_bytes, 0);
        }

        drop(_guard);

        assert_eq!(to_zh_tw("在灵动岛上实时查看处理器、显卡和内存占用"), "在靈動島上即時查看處理器、顯示卡和記憶體占用");
        assert_eq!(to_zh_tw("关闭后拖出文件默认改为复制，展开可查看月历"), "關閉後拖出檔案預設改為複製，展開可查看月曆");
        assert_eq!(to_zh_tw("剪贴板点击自动粘贴 · 3 公里 · 周一"), "剪貼簿點擊自動貼上 · 3 公里 · 週一");
        assert_eq!(to_zh_tw("全屏游戏默认自动生效；仅在窗口化或识别失效时再勾选添加"), "全螢幕遊戲預設自動生效；僅在視窗化或辨識失效時再勾選添加");
        assert_eq!(to_zh_tw("浏览器网址增强（SponsorBlock / 字幕锚定）"), "瀏覽器網址增強（SponsorBlock / 字幕錨定）");
        assert_eq!(
            to_zh_tw("已复制路径并打开扩展页：开启开发者模式 → 加载已解压的扩展程序 → 粘贴路径"),
            "已複製路徑並開啟擴展頁：開啟開發者模式 → 加載已解壓的擴展程式 → 貼上路徑"
        );
        assert_eq!(
            to_zh_tw("已复制路径，请手动打开浏览器扩展页：开启开发者模式 → 加载已解压的扩展程序 → 粘贴路径"),
            "已複製路徑，請手動開啟瀏覽器擴展頁：開啟開發者模式 → 加載已解壓的擴展程式 → 貼上路徑"
        );
        assert_eq!(
            to_zh_tw("已打开扩展页（路径未复制）：开启开发者模式 → 加载已解压的扩展程序 → 选择扩展目录"),
            "已開啟擴展頁（路徑未複製）：開啟開發者模式 → 加載已解壓的擴展程式 → 選擇擴展目錄"
        );
        assert_eq!(
            to_zh_tw("已生成扩展，请手动打开浏览器扩展页：开启开发者模式 → 加载已解压的扩展程序 → 选择扩展目录"),
            "已生成擴展，請手動開啟瀏覽器擴展頁：開啟開發者模式 → 加載已解壓的擴展程式 → 選擇擴展目錄"
        );
        assert!(matches!(to_zh_tw("23° · 100%"), Cow::Borrowed(_)));
    }

    #[test]
    fn simp_trad_table_is_sorted_unique_and_matches_dict_reference() {
        assert_eq!(SIMP_TRAD.len(), 810);
        for pair in SIMP_TRAD.windows(2) {
            assert!(
                pair[0].0 < pair[1].0,
                "SIMP_TRAD out of order or duplicate: 0x{:04X} >= 0x{:04X}",
                pair[0].0,
                pair[1].0
            );
        }
        for &(k, v) in SIMP_TRAD {
            let kc = char::from_u32(k as u32).expect("valid BMP key");
            let vc = char::from_u32(v as u32).expect("valid BMP val");
            assert_ne!(kc, vc);
            assert_eq!(simp_to_trad_char(kc), vc);
        }

        // 用完整 67 词组线性扫描基线逐条核对 DICT 全部词条转繁 100% 等价
        const REF_PHRASES: &[(&str, &str)] = &[
            ("公里", "公里"), ("日历", "日曆"), ("月历", "月曆"), ("日程", "行程"), ("松开", "放開"), ("脉冲", "脈衝"),
            ("复制", "複製"), ("恢复", "恢復"), ("复位", "重設"), ("复杂", "複雜"), ("重复", "重複"), ("鉴权", "驗證"),
            ("周一", "週一"), ("周二", "週二"), ("周三", "週三"), ("周四", "週四"), ("周五", "週五"), ("周六", "週六"),
            ("周日", "週日"), ("每周", "每週"), ("周X", "週X"), ("文件夹", "資料夾"), ("剪贴板", "剪貼簿"), ("刷新率", "更新率"),
            ("自定义", "自訂"), ("驱动器", "磁碟機"), ("设置", "設定"), ("默认", "預設"), ("屏幕", "螢幕"), ("全屏", "全螢幕"),
            ("录屏", "錄影"), ("内存", "記憶體"), ("显卡", "顯示卡"), ("视频", "影片"), ("音频", "音訊"), ("粘贴", "貼上"),
            ("鼠标", "滑鼠"), ("文件", "檔案"), ("软件", "軟體"), ("硬件", "硬體"), ("网络", "網路"), ("图标", "圖示"),
            ("窗口", "視窗"), ("界面", "介面"), ("登录", "登入"), ("信息", "資訊"), ("消息", "訊息"), ("数据", "資料"),
            ("刷新", "更新"), ("链接", "連結"), ("游戏", "遊戲"), ("缓存", "快取"), ("支持", "支援"), ("交互", "互動"),
            ("程序", "程式"), ("源码", "原始碼"), ("实时", "即時"), ("当前", "目前"), ("后台", "背景"), ("搜索", "搜尋"),
            ("设备", "裝置"), ("组件", "元件"), ("菜单", "選單"), ("回车", "Enter"), ("保存", "儲存"), ("打开", "開啟"),
            ("识别", "辨識"),
        ];
        let ref_to_zh_tw = |s: &str| -> String {
            let mut out = String::with_capacity(s.len());
            let mut i = 0;
            while i < s.len() {
                let rest = &s[i..];
                let ch = rest.chars().next().unwrap();
                if ch.is_ascii() {
                    out.push(ch);
                    i += 1;
                } else if let Some(&(src, dst)) = REF_PHRASES.iter().find(|&&(k, _)| rest.starts_with(k)) {
                    out.push_str(dst);
                    i += src.len();
                } else {
                    out.push(simp_to_trad_char(ch));
                    i += ch.len_utf8();
                }
            }
            out
        };

        for &(src, dst) in REF_PHRASES {
            assert_eq!(to_zh_tw(src).as_ref(), dst, "mismatch for REF_PHRASES entry {src:?}");
        }
        for &(zh, _) in DICT {
            assert_eq!(to_zh_tw(zh).as_ref(), ref_to_zh_tw(zh), "mismatch for DICT entry {zh:?}");
        }
        assert_eq!(to_zh_tw("文件夹与文件、刷新率与刷新"), "資料夾與檔案、更新率與更新");
    }

    #[test]
    fn zh_tw_cache_is_bounded_and_clears_on_language_switch() {
        // 使用独立本地缓存实例验证容量上限与 clock 淘汰，避免长时间切换全局 ACTIVE_LANG 干扰并发单测
        let mut cache = ZhTwCache::new();
        for &(zh, _) in DICT {
            if zh == "简体中文" || zh == "繁體中文" || zh.len() > ZH_TW_CACHE_MAX_KEY_BYTES {
                continue;
            }
            if let Cow::Owned(tw) = to_zh_tw(zh) {
                cache.insert(zh, Arc::from(tw));
            }
        }
        assert!(!cache.entries.is_empty() && cache.entries.len() <= ZH_TW_CACHE_CAP);
        assert!(cache.total_bytes <= ZH_TW_CACHE_MAX_TOTAL_BYTES);

        cache.clear();
        assert!(cache.entries.is_empty());
        assert_eq!(cache.total_bytes, 0);
    }
}
