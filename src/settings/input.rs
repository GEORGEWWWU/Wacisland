
const CF_UNICODETEXT: u32 = 13;
const GMEM_MOVEABLE: u32 = 0x0002;
const MAX_CLIPBOARD_READ_UTF16: usize = 4096;

#[link(name = "user32")]
extern "system" {
    fn OpenClipboard(hwnd: *mut std::ffi::c_void) -> i32;
    fn EmptyClipboard() -> i32;
    fn CloseClipboard() -> i32;
    fn GetClipboardData(format: u32) -> *mut std::ffi::c_void;
    fn SetClipboardData(format: u32, hmem: *mut std::ffi::c_void) -> *mut std::ffi::c_void;
}

#[link(name = "kernel32")]
extern "system" {
    fn GlobalAlloc(flags: u32, bytes: usize) -> *mut std::ffi::c_void;
    fn GlobalLock(hmem: *mut std::ffi::c_void) -> *const u16;
    fn GlobalUnlock(hmem: *mut std::ffi::c_void) -> i32;
    fn GlobalSize(hmem: *mut std::ffi::c_void) -> usize;
    fn GlobalFree(hmem: *mut std::ffi::c_void) -> *mut std::ffi::c_void;
}

pub(super) fn read_clipboard_unicode() -> Option<String> {
    unsafe {
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return None;
        }
        let handle = GetClipboardData(CF_UNICODETEXT);
        let text = if !handle.is_null() {
            let max_units = (GlobalSize(handle) / std::mem::size_of::<u16>()).min(MAX_CLIPBOARD_READ_UTF16);
            let ptr = GlobalLock(handle);
            if !ptr.is_null() {
                let out = if max_units > 0 {
                    let mut len = 0usize;
                    while len < max_units && *ptr.add(len) != 0 {
                        len += 1;
                    }
                    let slice = std::slice::from_raw_parts(ptr, len);
                    Some(String::from_utf16_lossy(slice))
                } else {
                    None
                };
                let _ = GlobalUnlock(handle);
                out
            } else {
                None
            }
        } else {
            None
        };
        let _ = CloseClipboard();
        text
    }
}

pub(super) fn write_clipboard_unicode(text: &str) {
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    wide.push(0);
    let bytes = wide.len() * std::mem::size_of::<u16>();
    unsafe {
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return;
        }
        let _ = EmptyClipboard();
        let hmem = GlobalAlloc(GMEM_MOVEABLE, bytes);
        if !hmem.is_null() {
            let dst = GlobalLock(hmem) as *mut u16;
            if !dst.is_null() {
                std::ptr::copy_nonoverlapping(wide.as_ptr(), dst, wide.len());
                let _ = GlobalUnlock(hmem);
                if SetClipboardData(CF_UNICODETEXT, hmem).is_null() {
                    let _ = GlobalFree(hmem);
                }
            } else {
                let _ = GlobalFree(hmem);
            }
        }
        let _ = CloseClipboard();
    }
}

pub(super) fn is_disallowed_single_line_char(ch: char) -> bool {
    ch.is_control()
        || matches!(
            ch,
            '\u{2028}' | '\u{2029}' | '\u{200B}' | '\u{200C}' | '\u{200D}' | '\u{FEFF}'
        )
}

pub(super) fn sanitize_paste_text(raw: &str, trim_and_collapse_url: bool) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|&c| !is_disallowed_single_line_char(c))
        .collect();
    if !trim_and_collapse_url {
        return cleaned;
    }
    let trimmed = cleaned.trim();
    let is_url = ["https://", "http://", "webcal://", "webcals://"]
        .iter()
        .any(|p| trimmed.get(..p.len()).is_some_and(|s| s.eq_ignore_ascii_case(p)));
    if is_url {
        trimmed.chars().filter(|c| !c.is_whitespace()).collect()
    } else {
        trimmed.to_string()
    }
}

pub(super) fn char_to_byte(s: &str, char_idx: usize) -> usize {
    s.char_indices()
        .nth(char_idx)
        .map(|(b, _)| b)
        .unwrap_or(s.len())
}

pub(super) fn mask_secret_display(val: &str) -> String {
    let char_count = val.chars().count();
    if char_count > 6 {
        let head = &val[..char_to_byte(val, 3)];
        let tail = &val[char_to_byte(val, char_count - 3)..];
        format!("{head}••••{tail}")
    } else {
        val.to_string()
    }
}

pub(super) fn text_selection_range(caret: usize, anchor: usize, len: usize) -> (usize, usize) {
    let c = caret.min(len);
    let a = anchor.min(len);
    (c.min(a), c.max(a))
}

pub(super) fn text_selected_slice<'a>(buf: &'a str, caret: usize, anchor: usize) -> &'a str {
    let len = buf.chars().count();
    let (s, e) = text_selection_range(caret, anchor, len);
    if s == e {
        ""
    } else {
        &buf[char_to_byte(buf, s)..char_to_byte(buf, e)]
    }
}

pub(super) fn text_delete_selection(buf: &mut String, caret: &mut usize, anchor: &mut usize) -> bool {
    let len = buf.chars().count();
    let (s, e) = text_selection_range(*caret, *anchor, len);
    if s == e {
        return false;
    }
    let sb = char_to_byte(buf, s);
    let eb = char_to_byte(buf, e);
    buf.replace_range(sb..eb, "");
    *caret = s;
    *anchor = s;
    true
}

pub(super) fn text_insert_str(
    buf: &mut String,
    caret: &mut usize,
    anchor: &mut usize,
    insert: &str,
    max_chars: usize,
    allow: impl Fn(char) -> bool,
) -> bool {
    let len = buf.chars().count();
    let (s, e) = text_selection_range(*caret, *anchor, len);
    let sel_len = e - s;
    let remaining = max_chars.saturating_sub(len.saturating_sub(sel_len));
    let filtered: String = insert.chars().filter(|&c| allow(c)).take(remaining).collect();
    if filtered.is_empty() && sel_len == 0 {
        return false;
    }
    let sb = char_to_byte(buf, s);
    let eb = char_to_byte(buf, e);
    buf.replace_range(sb..eb, &filtered);
    let next = s + filtered.chars().count();
    *caret = next;
    *anchor = next;
    true
}

pub(super) fn text_backspace(buf: &mut String, caret: &mut usize, anchor: &mut usize) -> bool {
    if text_delete_selection(buf, caret, anchor) {
        return true;
    }
    let len = buf.chars().count();
    let c = (*caret).min(len);
    if c == 0 {
        *caret = 0;
        *anchor = 0;
        return false;
    }
    let sb = char_to_byte(buf, c - 1);
    let eb = char_to_byte(buf, c);
    buf.replace_range(sb..eb, "");
    *caret = c - 1;
    *anchor = c - 1;
    true
}

pub(super) fn text_delete_forward(buf: &mut String, caret: &mut usize, anchor: &mut usize) -> bool {
    if text_delete_selection(buf, caret, anchor) {
        return true;
    }
    let len = buf.chars().count();
    let c = (*caret).min(len);
    if c >= len {
        *caret = len;
        *anchor = len;
        return false;
    }
    let sb = char_to_byte(buf, c);
    let eb = char_to_byte(buf, c + 1);
    buf.replace_range(sb..eb, "");
    *caret = c;
    *anchor = c;
    true
}

pub(super) fn text_move_caret(
    len: usize,
    caret: &mut usize,
    anchor: &mut usize,
    target: usize,
    extend_sel: bool,
) {
    let t = target.min(len);
    *caret = t;
    if !extend_sel {
        *anchor = t;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editable_input_supports_mid_string_caret_selection_and_cjk() {
        let mut buf = "2026-12-11 取快递".to_string();
        let mut caret = 11usize;
        let mut anchor = 11usize;

        assert!(text_insert_str(&mut buf, &mut caret, &mut anchor, "去驿站", 40, |_| true));
        assert_eq!(buf, "2026-12-11 去驿站取快递");
        assert_eq!((caret, anchor), (14, 14));

        assert!(text_delete_forward(&mut buf, &mut caret, &mut anchor));
        assert_eq!(buf, "2026-12-11 去驿站快递");
        assert_eq!((caret, anchor), (14, 14));

        assert!(text_backspace(&mut buf, &mut caret, &mut anchor));
        assert_eq!(buf, "2026-12-11 去驿快递");
        assert_eq!((caret, anchor), (13, 13));

        text_move_caret(buf.chars().count(), &mut caret, &mut anchor, 11, true);
        assert_eq!(text_selected_slice(&buf, caret, anchor), "去驿");
        assert!(text_insert_str(&mut buf, &mut caret, &mut anchor, "拿", 40, |_| true));
        assert_eq!(buf, "2026-12-11 拿快递");
        assert_eq!((caret, anchor), (12, 12));

        let mut time_buf = "14:30".to_string();
        let (mut tc, mut ta) = (3usize, 5usize);
        assert!(text_insert_str(&mut time_buf, &mut tc, &mut ta, "45abc", 5, |c| {
            c.is_ascii_digit() || c == ':'
        }));
        assert_eq!(time_buf, "14:45");
        assert_eq!((tc, ta), (5, 5));
    }

    #[test]
    fn sanitize_and_insert_long_ics_url_without_truncation_or_line_break() {
        let outlook_wrapped = "  https://outlook.live.com/owa/calendar/00000000-0000-0000-0000-000000000000/\r\n\
             12345678-90ab-cdef-1234-8daa6786012\u{2028} /cid-5AB0B55341A808E0/\u{2029}calendar.ics\u{FEFF} \n";
        let clean = sanitize_paste_text(outlook_wrapped, true);
        assert_eq!(
            clean,
            "https://outlook.live.com/owa/calendar/00000000-0000-0000-0000-000000000000/12345678-90ab-cdef-1234-8daa6786012/cid-5AB0B55341A808E0/calendar.ics"
        );
        assert!(clean.len() > 128);

        let long_url = format!("https://example.com/cal/{}/basic.ics?token={}", "a".repeat(300), "b".repeat(400));
        let mut buf = String::new();
        let (mut caret, mut anchor) = (0usize, 0usize);
        assert!(text_insert_str(&mut buf, &mut caret, &mut anchor, &long_url, 2048, |c| {
            !is_disallowed_single_line_char(c)
        }));
        assert_eq!(buf, long_url);
        assert_eq!((caret, anchor), (long_url.len(), long_url.len()));

        let local_path = "  C:\\Users\\My Name\\日程.ics\r\n";
        assert_eq!(sanitize_paste_text(local_path, true), "C:\\Users\\My Name\\日程.ics");
    }

    #[test]
    fn mask_secret_display_handles_ascii_and_cjk_without_utf8_panic() {
        assert_eq!(mask_secret_display("123456"), "123456");
        assert_eq!(mask_secret_display("abcdef123"), "abc••••123");
        assert_eq!(mask_secret_display("中文密钥测试"), "中文密钥测试");
        assert_eq!(mask_secret_display("这是中文密钥测试值"), "这是中••••测试值");
        assert_eq!(mask_secret_display("a中b文c密d钥"), "a中b••••密d钥");
    }
}
