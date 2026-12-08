#[derive(Debug, Clone, PartialEq)]
pub struct LyricWord {
    pub start_secs: f64,
    pub end_secs: f64,
    /// UTF-16 code-unit range `[utf16_start, utf16_end)` inside `LyricLine::text`.
    pub utf16_start: usize,
    pub utf16_end: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LyricLine {
    pub time_secs: f64,
    pub text: String,
    /// Optional translated lyric text aligned to this line's timestamp (from QQ/NetEase `trans`/`tlyric`).
    pub translation: Option<String>,
    /// True when the LRC explicitly marked an empty instrumental gap (>=4.5s) before the next line.
    pub explicit_interlude_after: bool,
    /// Optional word-by-word Karaoke timestamps (empty for standard line-by-line LRC).
    pub words: Vec<LyricWord>,
}

impl LyricLine {
    /// Returns the exact UTF-16 scan position `(utf16_start, utf16_end, frac_in_word)` for
    /// crisp, decisive Karaoke highlighting at `effective_secs`, or `None` if this line has
    /// no word-by-word timestamps.
    ///
    /// - Holds cleanly during inter-word vocal pauses (zero drift/overshoot).
    /// - Uses a decisive front-weighted ease (`u^0.88`) so the scan hits each word on vocal onset.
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
                // Pause/breath buffer between words: hold strictly at the end of the previous word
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

/// Unescapes HTML numeric/named entities commonly returned by QQ Music LRC endpoints.
pub fn unescape_lrc_entities(raw: &str) -> String {
    if !raw.contains('&') {
        return raw.to_string();
    }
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
        .replace("&amp;", "&")
}

/// Parses standard synced LRC text into sorted `(time_secs, text)` lines.
/// Supports `[mm:ss.ff]`, `[mm:ss.fff]`, `[mm:ss.f]`, `[mm:ss:ff]`, `[mm:ss]`,
/// multi-timestamp lines (`[00:10.00][01:20.00]Chorus`), and `[offset:±ms]`.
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

        // Check [offset:±ms] metadata tag
        if let Some(rest) = line.strip_prefix("[offset:").and_then(|s| s.strip_suffix(']')) {
            if let Ok(ms) = rest.trim().parse::<i64>() {
                // Standard LRC offset: positive means lyrics are ahead (subtract from timestamps)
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
        for (ts, _) in &mut raw_entries {
            *ts = (*ts + global_offset_secs).max(0.0);
        }
    }

    raw_entries.sort_by(|a, b| a.0.total_cmp(&b.0));

    let mut lines: Vec<LyricLine> = Vec::with_capacity(raw_entries.len());
    let mut pending_empty_ts: Option<f64> = None;

    for (ts, body) in raw_entries {
        if body.is_empty() {
            if pending_empty_ts.is_none() && !lines.is_empty() {
                pending_empty_ts = Some(ts);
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
            text: body,
            translation: None,
            explicit_interlude_after: false,
            words: Vec::new(),
        });
    }

    // Deduplicate identical consecutive timestamps keeping the first non-empty text
    lines.dedup_by(|b, a| (a.time_secs - b.time_secs).abs() < 0.005 && a.text == b.text);
    lines
}

/// Evaluates whether parsed LRC represents real synced vocal lyrics (rejects pure instrumental
/// notices or single-line placeholders). Returns a quality bonus in `0..=10`, or `None` if unusable.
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
    // Single-line synced lyrics are almost always metadata/placeholder notices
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
    // Bonus if timestamps span a reasonable song duration (>= 30s)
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

fn clean_lyric_body(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    // Collapse embedded newlines/tabs into single spaces so compact pill stays strictly single-line
    if !trimmed.contains(['\r', '\n', '\t']) {
        return trimmed.to_string();
    }
    let mut out = String::with_capacity(trimmed.len());
    let mut last_space = false;
    for ch in trimmed.chars() {
        if matches!(ch, '\r' | '\n' | '\t') {
            if !last_space {
                out.push(' ');
                last_space = true;
            }
        } else {
            out.push(ch);
            last_space = ch == ' ';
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

pub fn is_credit_line(text: &str) -> bool {
    let t = text.trim();
    if t.contains("未经") || t.contains("著作权") || t.contains("不得翻唱") || t.contains("版权所有") {
        return true;
    }
    if let Some(idx) = t.find([':', '：']) {
        if t[..idx].chars().count() <= 8 && t.chars().count() <= 40 {
            return true;
        }
    }
    t.chars().count() <= 32 && t.contains(" - ")
}

/// Parses QQ Music QRC/YRC word-by-word format:
/// `[line_start_ms,line_dur_ms]字(word_start_ms,word_dur_ms)字(word_start_ms,word_dur_ms)...`
pub fn parse_qq_yrc(raw: &str) -> Vec<LyricLine> {
    let mut lines: Vec<LyricLine> = Vec::new();
    for raw_line in raw.lines() {
        let trimmed = raw_line.trim();
        let Some((line_start_ms, _line_dur_ms, body)) = parse_yrc_line_header(trimmed) else {
            continue;
        };
        let mut text = String::with_capacity(body.len());
        let mut words: Vec<LyricWord> = Vec::new();
        let mut utf16_cursor = 0usize;
        let bytes = body.as_bytes();
        let mut seg_start = 0usize;
        let mut i = 0usize;
        while i < bytes.len() {
            if bytes[i] == b'(' {
                if let Some((w_start_ms, w_dur_ms, close_idx)) = parse_word_tuple(body, i, false) {
                    let word_raw = &body[seg_start..i];
                    let word_clean = unescape_lrc_entities(word_raw);
                    if !word_clean.is_empty() {
                        let u16_len = word_clean.encode_utf16().count();
                        let u16_start = utf16_cursor;
                        utf16_cursor += u16_len;
                        text.push_str(&word_clean);
                        let start_secs = w_start_ms as f64 / 1000.0;
                        let end_secs = (w_start_ms + w_dur_ms.max(15)) as f64 / 1000.0;
                        words.push(LyricWord {
                            start_secs,
                            end_secs,
                            utf16_start: u16_start,
                            utf16_end: utf16_cursor,
                        });
                    }
                    i = close_idx + 1;
                    seg_start = i;
                    continue;
                }
            }
            i += 1;
        }
        let clean_text = text.trim().to_string();
        if clean_text.is_empty() {
            continue;
        }
        // Adjust word utf16 offsets if leading whitespace was trimmed
        let leading_u16 = text.len() - text.trim_start().len();
        if leading_u16 > 0 {
            let lead_count = text[..leading_u16].encode_utf16().count();
            for w in &mut words {
                w.utf16_start = w.utf16_start.saturating_sub(lead_count);
                w.utf16_end = w.utf16_end.saturating_sub(lead_count);
            }
        }
        let max_u16 = clean_text.encode_utf16().count();
        words.retain(|w| {
            w.utf16_start < max_u16 && w.utf16_end > w.utf16_start
        });
        for w in &mut words {
            w.utf16_end = w.utf16_end.min(max_u16);
        }
        let time_secs = words
            .first()
            .map(|w| w.start_secs)
            .unwrap_or(line_start_ms as f64 / 1000.0);
        lines.push(LyricLine {
            time_secs,
            text: clean_text,
            translation: None,
            explicit_interlude_after: false,
            words,
        });
    }
    lines.sort_by(|a, b| a.time_secs.total_cmp(&b.time_secs));
    lines.dedup_by(|b, a| (a.time_secs - b.time_secs).abs() < 0.005 && a.text == b.text);
    lines
}

/// Parses NetEase Cloud Music YRC word-by-word format:
/// `[line_start_ms,line_dur_ms](word_start_ms,word_dur_ms,0)字(word_start_ms,word_dur_ms,0)字...`
pub fn parse_netease_yrc(raw: &str) -> Vec<LyricLine> {
    let mut lines: Vec<LyricLine> = Vec::new();
    for raw_line in raw.lines() {
        let trimmed = raw_line.trim();
        if trimmed.starts_with('{') {
            continue; // NetEase YRC metadata JSON lines
        }
        let Some((line_start_ms, _line_dur_ms, body)) = parse_yrc_line_header(trimmed) else {
            continue;
        };
        let mut text = String::with_capacity(body.len());
        let mut words: Vec<LyricWord> = Vec::new();
        let mut utf16_cursor = 0usize;
        let bytes = body.as_bytes();
        let mut i = 0usize;
        while i < bytes.len() {
            if bytes[i] == b'(' {
                if let Some((w_start_ms, w_dur_ms, close_idx)) = parse_word_tuple(body, i, true) {
                    let text_start = close_idx + 1;
                    let mut next = text_start;
                    while next < bytes.len() {
                        if bytes[next] == b'(' && parse_word_tuple(body, next, true).is_some() {
                            break;
                        }
                        next += 1;
                    }
                    let word_clean = unescape_lrc_entities(&body[text_start..next]);
                    if !word_clean.is_empty() {
                        let u16_len = word_clean.encode_utf16().count();
                        let u16_start = utf16_cursor;
                        utf16_cursor += u16_len;
                        text.push_str(&word_clean);
                        let start_secs = w_start_ms as f64 / 1000.0;
                        let end_secs = (w_start_ms + w_dur_ms.max(15)) as f64 / 1000.0;
                        words.push(LyricWord {
                            start_secs,
                            end_secs,
                            utf16_start: u16_start,
                            utf16_end: utf16_cursor,
                        });
                    }
                    i = next;
                    continue;
                }
            }
            i += 1;
        }
        let clean_text = text.trim().to_string();
        if clean_text.is_empty() {
            continue;
        }
        let leading_u16 = text.len() - text.trim_start().len();
        if leading_u16 > 0 {
            let lead_count = text[..leading_u16].encode_utf16().count();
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
        let time_secs = words
            .first()
            .map(|w| w.start_secs)
            .unwrap_or(line_start_ms as f64 / 1000.0);
        lines.push(LyricLine {
            time_secs,
            text: clean_text,
            translation: None,
            explicit_interlude_after: false,
            words,
        });
    }
    lines.sort_by(|a, b| a.time_secs.total_cmp(&b.time_secs));
    lines.dedup_by(|b, a| (a.time_secs - b.time_secs).abs() < 0.005 && a.text == b.text);
    lines
}

/// Aligns a translated LRC payload onto existing parsed lyric lines by timestamp proximity (`<= 0.35s`).
pub fn attach_translations(lines: &mut [LyricLine], raw_trans_lrc: &str) {
    if lines.is_empty() || raw_trans_lrc.trim().is_empty() {
        return;
    }
    let trans_lines = parse_lrc(raw_trans_lrc);
    if trans_lines.is_empty() {
        return;
    }
    for tl in &trans_lines {
        let trimmed = tl.text.trim();
        if trimmed.is_empty() || trimmed == "//" || is_credit_line(trimmed) {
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
        if let Some(idx) = best_idx {
            if lines[idx].translation.is_none()
                && !lines[idx].text.eq_ignore_ascii_case(trimmed)
            {
                lines[idx].translation = Some(trimmed.to_string());
            }
        }
    }
}

/// Returns true if the parsed lyric lines contain genuine word-by-word timestamps.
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

/// Parses `(start_ms,dur_ms)` (QQ) or `(start_ms,dur_ms,0)` (NetEase) starting at `open_idx`.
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
        // Pause between '事'(end 29.0s) and '的'(start 29.5s) holds strictly at utf16 index 2
        assert_eq!(qq_lines[0].karaoke_scan_at(29.25), Some((2, 2, 1.0)));
        // Mid-word on '的' (29.5..30.0)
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
}
