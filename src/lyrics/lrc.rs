#[derive(Debug, Clone, PartialEq)]
pub struct LyricLine {
    pub time_secs: f64,
    pub text: String,
    /// True when the LRC explicitly marked an empty instrumental gap (>=4.5s) before the next line.
    pub explicit_interlude_after: bool,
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
            explicit_interlude_after: false,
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
}
