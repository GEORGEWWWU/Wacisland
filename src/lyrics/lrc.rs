use std::borrow::Cow;

#[derive(Debug, Clone, PartialEq)]
pub struct LyricWord {
    pub start_secs: f64,
    pub end_secs: f64,
    pub utf16_start: usize,
    pub utf16_end: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LyricLine {
    pub time_secs: f64,
    pub text: String,
    pub translation: Option<String>,
    pub explicit_interlude_after: bool,
    pub words: Vec<LyricWord>,
}

impl LyricLine {
    pub fn karaoke_scan_at(&self, effective_secs: f64) -> Option<(usize, usize, f32)> {
        if self.words.is_empty() {
            return None;
        }
        let first = &self.words[0];
        if effective_secs <= first.start_secs {
            return Some((0, 0, 0.0));
        }
        let mut prev_end_u16 = 0usize;
        for w in &self.words {
            if effective_secs < w.start_secs {
                return Some((prev_end_u16, prev_end_u16, 1.0));
            }
            if effective_secs < w.end_secs {
                let dur = (w.end_secs - w.start_secs).max(0.015);
                let u = ((effective_secs - w.start_secs) / dur).clamp(0.0, 1.0) as f32;
                let crisp = u.powf(0.88);
                return Some((w.utf16_start, w.utf16_end, crisp));
            }
            prev_end_u16 = w.utf16_end;
        }
        Some((prev_end_u16, prev_end_u16, 1.0))
    }
}

pub fn unescape_lrc_entities(raw: &str) -> Cow<'_, str> {
    if !raw.contains('&') {
        return Cow::Borrowed(raw);
    }
    Cow::Owned(
        raw.replace("&#10;", "\n")
            .replace("&#13;", "\r")
            .replace("&#32;", " ")
            .replace("&#38;", "&")
            .replace("&#39;", "'")
            .replace("&#40;", "(")
            .replace("&#41;", ")")
            .replace("&#45;", "-")
            .replace("&#58;", ":")
            .replace("&apos;", "'")
            .replace("&quot;", "\"")
            .replace("&amp;", "&"),
    )
}

pub fn parse_lrc(raw: &str) -> Vec<LyricLine> {
    if raw.trim().is_empty() {
        return Vec::new();
    }
    let text = unescape_lrc_entities(raw);
    let mut global_offset_secs = 0.0_f64;
    let mut raw_entries: Vec<(f64, String)> = Vec::new();

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || !line.starts_with('[') {
            continue;
        }

        if let Some(rest) = line.strip_prefix("[offset:").and_then(|s| s.strip_suffix(']')) {
            if let Ok(ms) = rest.trim().parse::<i64>() {
                global_offset_secs = -(ms as f64) / 1000.0;
            }
            continue;
        }

        let mut timestamps: Vec<f64> = Vec::new();
        let mut cursor = line;
        while cursor.starts_with('[') {
            let Some(close) = cursor.find(']') else { break };
            let tag = &cursor[1..close];
            if let Some(secs) = parse_timestamp(tag) {
                timestamps.push(secs);
                cursor = &cursor[close + 1..];
            } else {
                break;
            }
        }

        if timestamps.is_empty() {
            continue;
        }

        let body = clean_lyric_body(cursor);
        for ts in timestamps {
            raw_entries.push((ts, body.clone()));
        }
    }

    if global_offset_secs.abs() > 0.0001 {
        let mut latest_clamped: Option<f64> = None;
        for (ts, _) in &mut raw_entries {
            *ts += global_offset_secs;
            if *ts <= 0.0 {
                latest_clamped = Some(latest_clamped.map_or(*ts, |prev| prev.max(*ts)));
            }
        }
        // 正值 [offset] 将多句不同时间戳压到 0 秒前时，丢弃已过时早句防止误合并成假译文
        if let Some(latest) = latest_clamped {
            raw_entries.retain(|(ts, _)| *ts > 0.0 || *ts >= latest - 0.005);
        }
        for (ts, _) in &mut raw_entries {
            *ts = ts.max(0.0);
        }
    }

    finalize_timed_lines(raw_entries)
}

pub(crate) fn has_cjk_ideograph(s: &str) -> bool {
    s.chars().any(crate::lyrics::scoring::is_cjk_ideograph)
}

pub(crate) fn has_kana_or_hangul(s: &str) -> bool {
    s.chars().any(|c| {
        matches!(
            c as u32,
            0x1100..=0x11FF
                | 0x3040..=0x30FF
                | 0x3131..=0x318E
                | 0x31F0..=0x31FF
                | 0xAC00..=0xD7AF
                | 0xFF66..=0xFF9F
        )
    })
}

pub(crate) fn is_pure_zh(s: &str) -> bool {
    has_cjk_ideograph(s) && !has_kana_or_hangul(s)
}

pub(crate) fn is_non_lyric_placeholder(text: &str) -> bool {
    let t = text.trim();
    t.is_empty() || t == "//"
}

pub(crate) fn into_trimmed_string(body: String) -> String {
    let trimmed = body.trim();
    if trimmed.len() == body.len() {
        body
    } else {
        trimmed.to_string()
    }
}

pub(crate) fn finalize_timed_lines(mut raw_entries: Vec<(f64, String)>) -> Vec<LyricLine> {
    raw_entries.sort_by(|a, b| a.0.total_cmp(&b.0));
    finalize_sorted_timed_lines(raw_entries)
}

pub(crate) fn finalize_sorted_timed_lines(raw_entries: Vec<(f64, String)>) -> Vec<LyricLine> {
    let mut lines: Vec<LyricLine> = Vec::with_capacity(raw_entries.len());
    let mut pending_empty_ts: Option<f64> = None;

    for (ts, body) in raw_entries {
        if !ts.is_finite() || ts < 0.0 {
            continue;
        }
        let trimmed = body.trim();
        let same_ts_as_prev = lines
            .last()
            .is_some_and(|p| (ts - p.time_secs).abs() < 0.005);
        if is_non_lyric_placeholder(trimmed) {
            // 同时间戳双语占位 "//" 或空行不计入间奏起算点，避免误触发 KTV 三圆点
            if !same_ts_as_prev && pending_empty_ts.is_none() && !lines.is_empty() {
                pending_empty_ts = Some(ts);
            }
            continue;
        }
        // 同时间戳（<5ms）多行视为双语附加行，折叠为译文以免 line_index_at 跳过原文
        if same_ts_as_prev {
            let prev = lines.last_mut().unwrap();
            pending_empty_ts = None;
            if is_credit_line(trimmed) {
                continue;
            }
            if is_credit_line(&prev.text) {
                prev.text = into_trimmed_string(body);
                prev.translation = None;
                continue;
            }
            if !prev.text.eq_ignore_ascii_case(trimmed) {
                let prefer_new = prev.translation.as_deref().is_some_and(|cur| {
                    let cur_zh = is_pure_zh(cur);
                    let new_zh = is_pure_zh(trimmed);
                    let orig_non_zh = !is_pure_zh(&prev.text);
                    !cur_zh
                        && (new_zh || (!has_cjk_ideograph(cur) && has_cjk_ideograph(trimmed)))
                        && (orig_non_zh || new_zh)
                });
                if prev.translation.is_none() || prefer_new {
                    prev.translation = Some(into_trimmed_string(body));
                }
            }
            continue;
        }
        if let Some(empty_ts) = pending_empty_ts.take() {
            if ts - empty_ts >= 4.5 {
                if let Some(prev) = lines.last_mut() {
                    prev.explicit_interlude_after = true;
                }
            }
        }
        lines.push(LyricLine {
            time_secs: ts,
            text: into_trimmed_string(body),
            translation: None,
            explicit_interlude_after: false,
            words: Vec::new(),
        });
    }

    lines
}

pub fn evaluate_lyric_quality(lines: &[LyricLine]) -> Option<i32> {
    if lines.is_empty() {
        return None;
    }
    let substantive = lines
        .iter()
        .filter(|l| !is_instrumental_notice(&l.text) && !is_credit_line(&l.text))
        .count();

    if substantive == 0 {
        return None;
    }
    if lines.len() == 1 && substantive < 2 {
        return None;
    }

    let mut bonus = 0;
    if substantive >= 12 {
        bonus += 8;
    } else if substantive >= 5 {
        bonus += 5;
    } else if substantive >= 2 {
        bonus += 2;
    }
    if let (Some(first), Some(last)) = (lines.first(), lines.last()) {
        if last.time_secs - first.time_secs >= 30.0 {
            bonus += 2;
        }
    }
    Some(bonus)
}

fn parse_timestamp(tag: &str) -> Option<f64> {
    let tag = tag.trim();
    let colon = tag.find(':')?;
    let mins: f64 = tag[..colon].trim().parse().ok()?;
    if mins < 0.0 || mins > 600.0 {
        return None;
    }
    let rest = &tag[colon + 1..];
    let secs: f64 = if let Some(sep) = rest.find(['.', ':']) {
        let whole: f64 = rest[..sep].parse().ok()?;
        let frac_str = &rest[sep + 1..];
        if frac_str.is_empty() || !frac_str.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let frac_val: f64 = frac_str.parse().ok()?;
        let denom = match frac_str.len() {
            1 => 10.0,
            2 => 100.0,
            3 => 1000.0,
            n => 10_f64.powi(n.min(6) as i32),
        };
        whole + frac_val / denom
    } else {
        rest.parse().ok()?
    };
    if !(0.0..60.0).contains(&secs) && secs != 60.0 {
        return None;
    }
    Some(mins * 60.0 + secs)
}

pub(crate) fn clean_lyric_body(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if !trimmed.contains(['\r', '\n', '\t', '\u{3000}']) && !trimmed.contains("  ") {
        return trimmed.to_string();
    }
    let mut out = String::with_capacity(trimmed.len());
    let mut last_space = false;
    for ch in trimmed.chars() {
        if matches!(ch, '\r' | '\n' | '\t' | '\u{3000}' | ' ') {
            if !last_space {
                out.push(' ');
                last_space = true;
            }
        } else {
            out.push(ch);
            last_space = false;
        }
    }
    out.trim().to_string()
}

fn is_instrumental_notice(text: &str) -> bool {
    let t = text.trim();
    t.contains("纯音乐")
        || t.contains("无歌词")
        || t.contains("暂无歌词")
        || t.eq_ignore_ascii_case("instrumental")
}

fn is_dialogue_or_duet_prefix(prefix: &str) -> bool {
    const DUET_PREFIXES: &[&str] = &[
        "男", "女", "合", "齐", "合唱", "男合", "女合", "男声", "女声", "独白", "旁白", "念白",
    ];
    let p = prefix.trim();
    if p.is_empty() || DUET_PREFIXES.contains(&p) || p.bytes().all(|b| b.is_ascii_digit()) {
        return true;
    }
    p.chars()
        .any(|c| matches!(c, '我' | '你' | '他' | '她' | '它' | '咱' | '说' | '问' | '道' | '喊' | '叫'))
}

pub fn is_credit_line(text: &str) -> bool {
    let t = text.trim();
    if t.contains("未经") || t.contains("著作权") || t.contains("不得翻唱") || t.contains("版权所有") {
        return true;
    }
    if let Some(idx) = t.find([':', '：']) {
        let prefix = &t[..idx];
        let sep_len = t[idx..].chars().next().map_or(1, char::len_utf8);
        let after = &t[idx + sep_len..];
        if prefix.chars().count() <= 8
            && t.chars().count() <= 40
            && !is_dialogue_or_duet_prefix(prefix)
            && !after.contains(['？', '?', '！', '!', '。', '“', '”', '「', '」'])
        {
            return true;
        }
    }
    t.chars().count() <= 32 && t.contains(" - ")
}

fn push_yrc_word(
    text: &mut String,
    words: &mut Vec<LyricWord>,
    utf16_cursor: &mut usize,
    raw_word: &str,
    w_start_ms: u64,
    w_dur_ms: u64,
) {
    let word_clean = unescape_lrc_entities(raw_word);
    if word_clean.is_empty() {
        return;
    }
    let u16_start = *utf16_cursor;
    *utf16_cursor += word_clean.encode_utf16().count();
    text.push_str(&word_clean);
    words.push(LyricWord {
        start_secs: w_start_ms as f64 / 1000.0,
        end_secs: (w_start_ms + w_dur_ms.max(15)) as f64 / 1000.0,
        utf16_start: u16_start,
        utf16_end: *utf16_cursor,
    });
}

fn finalize_yrc_line(line_start_ms: u64, text: String, mut words: Vec<LyricWord>) -> Option<LyricLine> {
    let clean_text = text.trim().to_string();
    if clean_text.is_empty() {
        return None;
    }
    let leading_bytes = text.len() - text.trim_start().len();
    if leading_bytes > 0 {
        let lead_count = text[..leading_bytes].encode_utf16().count();
        for w in &mut words {
            w.utf16_start = w.utf16_start.saturating_sub(lead_count);
            w.utf16_end = w.utf16_end.saturating_sub(lead_count);
        }
    }
    let max_u16 = clean_text.encode_utf16().count();
    words.retain(|w| w.utf16_start < max_u16 && w.utf16_end > w.utf16_start);
    for w in &mut words {
        w.utf16_end = w.utf16_end.min(max_u16);
    }
    let line_start_secs = line_start_ms as f64 / 1000.0;
    let time_secs = match words.first() {
        // 行首空白词元被裁剪后保留行头时间戳，防止抵消 ytlrc 毫秒对齐
        Some(w) if leading_bytes > 0 => line_start_secs.min(w.start_secs),
        Some(w) => w.start_secs,
        None => line_start_secs,
    };
    Some(LyricLine {
        time_secs,
        text: clean_text,
        translation: None,
        explicit_interlude_after: false,
        words,
    })
}

fn sort_and_dedup_yrc_lines(lines: &mut Vec<LyricLine>) {
    lines.sort_by(|a, b| a.time_secs.total_cmp(&b.time_secs));
    lines.dedup_by(|b, a| (a.time_secs - b.time_secs).abs() < 0.005 && a.text == b.text);
}

pub fn parse_qq_yrc(raw: &str) -> Vec<LyricLine> {
    let mut lines: Vec<LyricLine> = Vec::new();
    for raw_line in raw.lines() {
        let Some((line_start_ms, _, body)) = parse_yrc_line_header(raw_line.trim()) else { continue };
        let (mut text, mut words, mut utf16_cursor) = (String::with_capacity(body.len()), Vec::new(), 0usize);
        let bytes = body.as_bytes();
        let (mut seg_start, mut i) = (0usize, 0usize);
        while i < bytes.len() {
            if bytes[i] == b'(' {
                if let Some((w_start_ms, w_dur_ms, close_idx)) = parse_word_tuple(body, i, false) {
                    push_yrc_word(&mut text, &mut words, &mut utf16_cursor, &body[seg_start..i], w_start_ms, w_dur_ms);
                    i = close_idx + 1;
                    seg_start = i;
                    continue;
                }
            }
            i += 1;
        }
        if let Some(line) = finalize_yrc_line(line_start_ms, text, words) {
            lines.push(line);
        }
    }
    sort_and_dedup_yrc_lines(&mut lines);
    lines
}

pub fn parse_netease_yrc(raw: &str) -> Vec<LyricLine> {
    let mut lines: Vec<LyricLine> = Vec::new();
    for raw_line in raw.lines() {
        let trimmed = raw_line.trim();
        if trimmed.starts_with('{') { continue; }
        let Some((line_start_ms, _, body)) = parse_yrc_line_header(trimmed) else { continue };
        let (mut text, mut words, mut utf16_cursor) = (String::with_capacity(body.len()), Vec::new(), 0usize);
        let bytes = body.as_bytes();
        let mut i = 0usize;
        while i < bytes.len() {
            if bytes[i] == b'(' {
                if let Some((w_start_ms, w_dur_ms, close_idx)) = parse_word_tuple(body, i, true) {
                    let text_start = close_idx + 1;
                    let mut next = text_start;
                    while next < bytes.len() {
                        if bytes[next] == b'(' && parse_word_tuple(body, next, true).is_some() { break; }
                        next += 1;
                    }
                    push_yrc_word(&mut text, &mut words, &mut utf16_cursor, &body[text_start..next], w_start_ms, w_dur_ms);
                    i = next;
                    continue;
                }
            }
            i += 1;
        }
        if let Some(line) = finalize_yrc_line(line_start_ms, text, words) {
            lines.push(line);
        }
    }
    sort_and_dedup_yrc_lines(&mut lines);
    lines
}

fn parse_yrc_plain_lines(raw: &str) -> Vec<LyricLine> {
    let mut entries: Vec<(f64, String)> = Vec::new();
    for raw_line in raw.lines() {
        let trimmed = raw_line.trim();
        if trimmed.starts_with('{') {
            continue;
        }
        let Some((start_ms, _, body)) = parse_yrc_line_header(trimmed) else {
            continue;
        };
        let cleaned = clean_lyric_body(&unescape_lrc_entities(body));
        if !cleaned.is_empty() {
            entries.push((start_ms as f64 / 1000.0, cleaned));
        }
    }
    finalize_timed_lines(entries)
}

pub fn attach_translations(lines: &mut [LyricLine], raw_trans_lrc: &str) {
    attach_translations_with_mode(lines, raw_trans_lrc, true);
}

pub(crate) fn attach_translations_with_mode(
    lines: &mut [LyricLine],
    raw_trans_lrc: &str,
    allow_overwrite_inline: bool,
) -> usize {
    if lines.is_empty() || raw_trans_lrc.trim().is_empty() {
        return 0;
    }
    let mut trans_lines = parse_lrc(raw_trans_lrc);
    if !trans_lines.iter().any(|l| !is_credit_line(&l.text)) {
        let yrc_trans = parse_netease_yrc(raw_trans_lrc);
        if yrc_trans.iter().any(|l| !is_credit_line(&l.text)) {
            trans_lines = yrc_trans;
        } else {
            let plain_yrc = parse_yrc_plain_lines(raw_trans_lrc);
            if plain_yrc.iter().any(|l| !is_credit_line(&l.text)) {
                trans_lines = plain_yrc;
            }
        }
    }
    if trans_lines.is_empty() {
        return 0;
    }
    let mut written_diff: Vec<Option<f64>> = vec![None; lines.len()];
    let mut attached_count = 0usize;
    for tl in trans_lines {
        let trimmed = tl.text.trim();
        if is_non_lyric_placeholder(trimmed) || is_credit_line(trimmed) {
            continue;
        }
        let pos = lines.partition_point(|l| l.time_secs < tl.time_secs);
        let mut best_idx: Option<usize> = None;
        let mut best_diff = 0.35_f64;
        for cand in [pos.checked_sub(1), Some(pos)] {
            if let Some(idx) = cand {
                if let Some(line) = lines.get(idx) {
                    let diff = (line.time_secs - tl.time_secs).abs();
                    if diff <= best_diff {
                        best_diff = diff;
                        best_idx = Some(idx);
                    }
                }
            }
        }
        let Some(idx) = best_idx else { continue };
        if lines[idx].text.eq_ignore_ascii_case(trimmed) {
            continue;
        }
        let should_write = match written_diff[idx] {
            // 同译文轨内仅当新条目更贴近时间戳时才覆盖
            Some(prev_diff) => best_diff + 0.001 < prev_diff,
            None => match lines[idx].translation.as_deref() {
                None => true,
                Some(existing) if allow_overwrite_inline => {
                    // 官方独立译文轨优先于主 LRC 同时间戳折叠行，但不以无汉字文本覆盖已有纯中文译文
                    !is_pure_zh(existing) || has_cjk_ideograph(trimmed)
                }
                Some(_) => false,
            },
        };
        if should_write {
            if written_diff[idx].is_none() {
                attached_count += 1;
            }
            written_diff[idx] = Some(best_diff);
            lines[idx].translation = Some(into_trimmed_string(tl.text));
        }
    }
    attached_count
}

pub fn has_word_by_word_data(lines: &[LyricLine]) -> bool {
    lines.iter().filter(|l| l.words.len() >= 2).count() >= 3
}

fn parse_yrc_line_header(line: &str) -> Option<(u64, u64, &str)> {
    if !line.starts_with('[') {
        return None;
    }
    let close = line.find(']')?;
    let inner = &line[1..close];
    let (a, b) = inner.split_once(',')?;
    let start_ms: u64 = a.trim().parse().ok()?;
    let dur_ms: u64 = b.trim().parse().ok()?;
    Some((start_ms, dur_ms, &line[close + 1..]))
}

fn parse_word_tuple(s: &str, open_idx: usize, expect_third: bool) -> Option<(u64, u64, usize)> {
    let rest = &s[open_idx + 1..];
    let rel_close = rest.find(')')?;
    if rel_close == 0 || rel_close > 32 {
        return None;
    }
    let inner = &rest[..rel_close];
    let mut parts = inner.split(',');
    let start_ms: u64 = parts.next()?.parse().ok()?;
    let dur_ms: u64 = parts.next()?.parse().ok()?;
    if expect_third {
        let _third: u64 = parts.next()?.parse().ok()?;
    }
    if parts.next().is_some() {
        return None;
    }
    Some((start_ms, dur_ms, open_idx + 1 + rel_close))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_standard_and_multi_timestamp_lrc() {
        let raw = "[ti:晴天]\n[ar:周杰伦]\n[00:00.00]晴天 - 周杰伦\n[00:28.88][01:45.12]故事的小黄花\n[00:32.5]从出生那年就飘着\n[00:36:25]童年的荡秋千\n[00:40]随记忆一直晃到现在\n";
        let lines = parse_lrc(raw);
        assert_eq!(lines.len(), 6);
        assert!((lines[1].time_secs - 28.88).abs() < 0.001);
        assert_eq!(lines[1].text, "故事的小黄花");
        assert!((lines[2].time_secs - 32.5).abs() < 0.001);
        assert!((lines[3].time_secs - 36.25).abs() < 0.001);
        assert!((lines[4].time_secs - 40.0).abs() < 0.001);
        assert!((lines[5].time_secs - 105.12).abs() < 0.001);
        assert!(evaluate_lyric_quality(&lines).is_some());
    }

    #[test]
    fn honors_lrc_offset_and_html_entities() {
        let raw = "[offset:500]\n[00:10.50]Don&#39;t&#32;stop\n[00:15.50]Believing&#32;&amp;&#32;flying";
        let lines = parse_lrc(raw);
        assert_eq!(lines.len(), 2);
        assert!((lines[0].time_secs - 10.0).abs() < 0.001);
        assert_eq!(lines[0].text, "Don't stop");
        assert_eq!(lines[1].text, "Believing & flying");
    }

    #[test]
    fn rejects_instrumental_placeholder() {
        let lines = parse_lrc("[00:00.00]纯音乐，请欣赏");
        assert!(evaluate_lyric_quality(&lines).is_none());
    }

    #[test]
    fn parses_qq_and_netease_yrc_and_holds_during_vocal_pauses() {
        let qq_raw = "[28000,3000]故(28000,500)事(28500,500)的(29500,500)小(30000,500)黄(30500,250)花(30750,250)\n\
                      [32000,2000]从(32000,500)出(32500,500)生(33000,500)\n\
                      [35000,2000]那(35000,500)年(35500,500)飘(36000,500)";
        let qq_lines = parse_qq_yrc(qq_raw);
        assert!(has_word_by_word_data(&qq_lines));
        assert_eq!(qq_lines[0].text, "故事的小黄花");
        assert_eq!(qq_lines[0].words.len(), 6);
        assert_eq!(qq_lines[0].karaoke_scan_at(29.25), Some((2, 2, 1.0)));
        let (s, e, f) = qq_lines[0].karaoke_scan_at(29.75).unwrap();
        assert_eq!((s, e), (2, 3));
        assert!(f > 0.5 && f < 0.65);

        let ne_raw = "[10000,2000](10000,500,0)十(10500,500,0)年(11000,500,0)之(11500,500,0)前\n\
                      [13000,2000](13000,500,0)我(13500,500,0)不(14000,500,0)认(14500,500,0)识\n\
                      [16000,2000](16000,500,0)你(16500,500,0)不(17000,500,0)属(17500,500,0)于";
        let ne_lines = parse_netease_yrc(ne_raw);
        assert!(has_word_by_word_data(&ne_lines));
        assert_eq!(ne_lines[0].text, "十年之前");
        assert_eq!(ne_lines[0].words.len(), 4);
    }

    #[test]
    fn clean_lyric_body_collapses_repeated_ascii_and_fullwidth_spaces() {
        assert_eq!(clean_lyric_body("hello   world"), "hello world");
        assert_eq!(clean_lyric_body("你好\u{3000}\u{3000}世界"), "你好 世界");
        assert_eq!(clean_lyric_body("a\t\r\n  \u{3000}b"), "a b");
    }

    #[test]
    fn folds_same_timestamp_bilingual_lrc_into_translation_preserving_original() {
        let raw = "\
[00:10.00]There's something 'bout the way
[00:10.00]雨后的街道散发着别样的魅力
[00:15.00]You walk me to the car
[00:15.00]//
[00:20.00]沈むように溶けてゆくように
[00:20.00]shizumu you ni tokete yuku you ni
[00:20.00]像是沉溺溶化一般";
        let lines = parse_lrc(raw);
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0].text, "There's something 'bout the way");
        assert_eq!(lines[0].translation.as_deref(), Some("雨后的街道散发着别样的魅力"));
        assert_eq!(lines[1].text, "You walk me to the car");
        assert_eq!(lines[1].translation, None);
        assert!(!lines[1].explicit_interlude_after);
        assert_eq!(lines[2].text, "沈むように溶けてゆくように");
        assert_eq!(lines[2].translation.as_deref(), Some("像是沉溺溶化一般"));

        let raw_en = "[00:10.00]Hello world\n[00:10.00]he lo wo er de\n[00:10.00]你好世界";
        let lines_en = parse_lrc(raw_en);
        assert_eq!(lines_en.len(), 1);
        assert_eq!(lines_en[0].text, "Hello world");
        assert_eq!(lines_en[0].translation.as_deref(), Some("你好世界"));

        // 含假名引语的中文译文与纯汉字日语原文+罗马音+中文三行均应优先中文译文
        let raw_jp_edge = "\
[00:10.00]「さよなら」だけだった
[00:10.00]sayonara dake datta
[00:10.00]只留下「さよなら」
[00:15.00]約束
[00:15.00]yakusoku
[00:15.00]约定";
        let lines_jp = parse_lrc(raw_jp_edge);
        assert_eq!(lines_jp.len(), 2);
        assert_eq!(lines_jp[0].translation.as_deref(), Some("只留下「さよなら」"));
        assert_eq!(lines_jp[1].translation.as_deref(), Some("约定"));
    }

    #[test]
    fn same_timestamp_credit_replaced_by_lyric_and_dialogue_not_filtered() {
        let raw = "[00:00.00]晴天 - 周杰伦\n[00:00.00]故事的小黄花\n[00:05.00]男：我爱你\n[00:08.00]她说：别离开我";
        let lines = parse_lrc(raw);
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0].text, "故事的小黄花");
        assert_eq!(lines[0].translation, None);
        assert!(!is_credit_line(&lines[1].text));
        assert!(!is_credit_line(&lines[2].text));
        assert!(!is_credit_line("2:30 AM"));
        assert!(is_credit_line("作词：方文山"));
        assert!(is_credit_line("翻译：某某"));

        // 译文轨同时间戳翻译署名在前时，紧随其后的首句译文不应被吞掉
        let mut orig = parse_lrc("[00:00.00]First line\n[00:05.00]Second line");
        attach_translations(&mut orig, "[00:00.00]翻译：测试\n[00:00.00]第一句译文\n[00:05.00]第二句译文");
        assert_eq!(orig[0].translation.as_deref(), Some("第一句译文"));
        assert_eq!(orig[1].translation.as_deref(), Some("第二句译文"));

        // 正值 [offset] 将多句不同时间戳压零时，不应误合并为假译文
        let shifted = parse_lrc("[offset:5000]\n[00:01.00]太早的一句\n[00:03.00]真正首句\n[00:03.00]真正首句译文\n[00:08.00]下一句");
        assert_eq!(shifted.len(), 2);
        assert_eq!(shifted[0].text, "真正首句");
        assert_eq!(shifted[0].translation.as_deref(), Some("真正首句译文"));
        assert_eq!(shifted[1].text, "下一句");
    }

    #[test]
    fn attach_translations_overwrites_inline_romaji_and_handles_mixed_yrc_trans() {
        // 主 LRC 内联罗马音不应锁死官方独立中文译文轨
        let mut lines = parse_lrc(
            "[00:10.00]沈むように\n[00:10.00]shizumu you ni\n[00:15.00]Hello\n[00:15.00]你好",
        );
        assert_eq!(lines[0].translation.as_deref(), Some("shizumu you ni"));
        attach_translations(&mut lines, "[00:10.00]像是沉溺一般\n[00:15.00]he lo");
        assert_eq!(lines[0].translation.as_deref(), Some("像是沉溺一般"));
        assert_eq!(lines[1].translation.as_deref(), Some("你好"));

        // 混合 LRC credit 头 + YRC 体译文与前导空白裁剪后的行头对齐
        let mut yrc_lines = parse_netease_yrc(
            "[20000,3000](20000,500,0) (20500,400,0)Hello (20900,400,0)world\n\
             [25000,2000](25000,500,0)Second (25500,500,0)line\n\
             [28000,2000](28000,500,0)Third (28500,500,0)line",
        );
        let mixed_ytlrc = "[00:00.00]翻译：测试\n\
                           [20000,3000](20000,1000,0)你好世界\n\
                           [25000,2000](25000,1000,0)第二句";
        attach_translations(&mut yrc_lines, mixed_ytlrc);
        assert_eq!(yrc_lines[0].translation.as_deref(), Some("你好世界"));
        assert_eq!(yrc_lines[1].translation.as_deref(), Some("第二句"));

        // 无词元括号的 [ms,dur]纯文本 译文回退
        let mut yrc_plain = parse_netease_yrc("[20000,2000](20000,500,0)Hello (20500,500,0)world");
        attach_translations(&mut yrc_plain, "[00:00.00]翻译：测试\n[20000,2000]你好世界");
        assert_eq!(yrc_plain[0].translation.as_deref(), Some("你好世界"));
    }
}
