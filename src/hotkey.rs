//! Zero-thread global hotkey registration via Win32 `RegisterHotKey` / `WM_HOTKEY`.
//!
//! No background thread, no keyboard hook, no polling — the Windows kernel
//! dispatches `WM_HOTKEY` directly to the main window message loop.

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT,
    MOD_SHIFT, MOD_WIN,
};

use crate::config::AppConfig;
use crate::logger;

pub const HOTKEY_ID_TOGGLE_VISIBLE: i32 = 0x5741;
pub const HOTKEY_ID_TOGGLE_EXPAND: i32 = 0x5742;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HotkeySpec {
    pub modifiers: u32,
    pub vk: u32,
}

impl HotkeySpec {
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        let mut mods = 0u32;
        let mut vk: Option<u32> = None;
        for part in trimmed.split('+') {
            let tok = part.trim();
            if tok.is_empty() {
                return None;
            }
            if tok.eq_ignore_ascii_case("ctrl") || tok.eq_ignore_ascii_case("control") {
                mods |= MOD_CONTROL.0;
            } else if tok.eq_ignore_ascii_case("alt") {
                mods |= MOD_ALT.0;
            } else if tok.eq_ignore_ascii_case("shift") {
                mods |= MOD_SHIFT.0;
            } else if tok.eq_ignore_ascii_case("win") || tok.eq_ignore_ascii_case("super") {
                mods |= MOD_WIN.0;
            } else {
                if vk.is_some() {
                    return None;
                }
                vk = parse_vk_name(tok);
                vk?;
            }
        }
        let vk = vk?;
        if !is_valid_hotkey(mods, vk) {
            return None;
        }
        Some(Self { modifiers: mods, vk })
    }

    pub fn from_input(ctrl: bool, alt: bool, shift: bool, win: bool, vk: u32) -> Option<Self> {
        if is_modifier_vk(vk) {
            return None;
        }
        let mut mods = 0u32;
        if ctrl {
            mods |= MOD_CONTROL.0;
        }
        if alt {
            mods |= MOD_ALT.0;
        }
        if shift {
            mods |= MOD_SHIFT.0;
        }
        if win {
            mods |= MOD_WIN.0;
        }
        if !is_valid_hotkey(mods, vk) {
            return None;
        }
        Some(Self { modifiers: mods, vk })
    }

    pub fn format_canonical(self) -> String {
        let mut out = String::with_capacity(24);
        if (self.modifiers & MOD_CONTROL.0) != 0 {
            out.push_str("Ctrl+");
        }
        if (self.modifiers & MOD_ALT.0) != 0 {
            out.push_str("Alt+");
        }
        if (self.modifiers & MOD_SHIFT.0) != 0 {
            out.push_str("Shift+");
        }
        if (self.modifiers & MOD_WIN.0) != 0 {
            out.push_str("Win+");
        }
        if let Some(name) = format_vk_name(self.vk) {
            out.push_str(name);
        }
        out
    }

    pub fn format_display(self) -> String {
        let mut out = String::with_capacity(28);
        if (self.modifiers & MOD_CONTROL.0) != 0 {
            out.push_str("Ctrl + ");
        }
        if (self.modifiers & MOD_ALT.0) != 0 {
            out.push_str("Alt + ");
        }
        if (self.modifiers & MOD_SHIFT.0) != 0 {
            out.push_str("Shift + ");
        }
        if (self.modifiers & MOD_WIN.0) != 0 {
            out.push_str("Win + ");
        }
        if let Some(name) = format_vk_name(self.vk) {
            out.push_str(name);
        }
        out
    }
}

pub fn normalize_hotkey_string(raw: &str) -> String {
    HotkeySpec::parse(raw)
        .map(HotkeySpec::format_canonical)
        .unwrap_or_default()
}

pub fn display_hotkey_string(raw: &str) -> Option<String> {
    HotkeySpec::parse(raw).map(HotkeySpec::format_display)
}

#[inline]
pub fn is_modifier_vk(vk: u32) -> bool {
    matches!(vk, 0x10..=0x12 | 0x5B | 0x5C | 0xA0..=0xA5)
}

#[inline]
fn is_function_key(vk: u32) -> bool {
    (0x70..=0x87).contains(&vk)
}

fn is_valid_hotkey(mods: u32, vk: u32) -> bool {
    if format_vk_name(vk).is_none() || is_modifier_vk(vk) {
        return false;
    }
    // Require at least one modifier for non-function keys so normal typing is never hijacked.
    mods != 0 || is_function_key(vk)
}

fn parse_vk_name(name: &str) -> Option<u32> {
    if name.len() == 1 {
        let b = name.as_bytes()[0].to_ascii_uppercase();
        if b.is_ascii_uppercase() || b.is_ascii_digit() {
            return Some(u32::from(b));
        }
        return match b {
            b'`' => Some(0xC0),
            b'-' => Some(0xBD),
            b'=' => Some(0xBB),
            b'[' => Some(0xDB),
            b']' => Some(0xDD),
            b'\\' => Some(0xDC),
            b';' => Some(0xBA),
            b'\'' => Some(0xDE),
            b',' => Some(0xBC),
            b'.' => Some(0xBE),
            b'/' => Some(0xBF),
            _ => None,
        };
    }
    if let Some(rest) = name.strip_prefix('F').or_else(|| name.strip_prefix('f')) {
        if let Ok(n) = rest.parse::<u32>() {
            if (1..=24).contains(&n) {
                return Some(0x6F + n);
            }
        }
    }
    match name.to_ascii_lowercase().as_str() {
        "space" => Some(0x20),
        "tab" => Some(0x09),
        "enter" | "return" => Some(0x0D),
        "up" => Some(0x26),
        "down" => Some(0x28),
        "left" => Some(0x25),
        "right" => Some(0x27),
        "home" => Some(0x24),
        "end" => Some(0x23),
        "pageup" | "pgup" => Some(0x21),
        "pagedown" | "pgdn" => Some(0x22),
        "insert" | "ins" => Some(0x2D),
        "delete" | "del" => Some(0x2E),
        _ => None,
    }
}

fn format_vk_name(vk: u32) -> Option<&'static str> {
    match vk {
        0x30 => Some("0"),
        0x31 => Some("1"),
        0x32 => Some("2"),
        0x33 => Some("3"),
        0x34 => Some("4"),
        0x35 => Some("5"),
        0x36 => Some("6"),
        0x37 => Some("7"),
        0x38 => Some("8"),
        0x39 => Some("9"),
        0x41 => Some("A"),
        0x42 => Some("B"),
        0x43 => Some("C"),
        0x44 => Some("D"),
        0x45 => Some("E"),
        0x46 => Some("F"),
        0x47 => Some("G"),
        0x48 => Some("H"),
        0x49 => Some("I"),
        0x4A => Some("J"),
        0x4B => Some("K"),
        0x4C => Some("L"),
        0x4D => Some("M"),
        0x4E => Some("N"),
        0x4F => Some("O"),
        0x50 => Some("P"),
        0x51 => Some("Q"),
        0x52 => Some("R"),
        0x53 => Some("S"),
        0x54 => Some("T"),
        0x55 => Some("U"),
        0x56 => Some("V"),
        0x57 => Some("W"),
        0x58 => Some("X"),
        0x59 => Some("Y"),
        0x5A => Some("Z"),
        0x70 => Some("F1"),
        0x71 => Some("F2"),
        0x72 => Some("F3"),
        0x73 => Some("F4"),
        0x74 => Some("F5"),
        0x75 => Some("F6"),
        0x76 => Some("F7"),
        0x77 => Some("F8"),
        0x78 => Some("F9"),
        0x79 => Some("F10"),
        0x7A => Some("F11"),
        0x7B => Some("F12"),
        0x7C => Some("F13"),
        0x7D => Some("F14"),
        0x7E => Some("F15"),
        0x7F => Some("F16"),
        0x80 => Some("F17"),
        0x81 => Some("F18"),
        0x82 => Some("F19"),
        0x83 => Some("F20"),
        0x84 => Some("F21"),
        0x85 => Some("F22"),
        0x86 => Some("F23"),
        0x87 => Some("F24"),
        0x20 => Some("Space"),
        0x09 => Some("Tab"),
        0x0D => Some("Enter"),
        0x26 => Some("Up"),
        0x28 => Some("Down"),
        0x25 => Some("Left"),
        0x27 => Some("Right"),
        0x24 => Some("Home"),
        0x23 => Some("End"),
        0x21 => Some("PageUp"),
        0x22 => Some("PageDown"),
        0x2D => Some("Insert"),
        0x2E => Some("Delete"),
        0xC0 => Some("`"),
        0xBD => Some("-"),
        0xBB => Some("="),
        0xDB => Some("["),
        0xDD => Some("]"),
        0xDC => Some("\\"),
        0xBA => Some(";"),
        0xDE => Some("'"),
        0xBC => Some(","),
        0xBE => Some("."),
        0xBF => Some("/"),
        _ => None,
    }
}

#[derive(Debug, Default)]
pub struct GlobalHotkeyManager {
    hwnd: HWND,
    reg_visible: Option<HotkeySpec>,
    reg_expand: Option<HotkeySpec>,
    pub conflict_visible: bool,
    pub conflict_expand: bool,
    suspended: bool,
}

impl GlobalHotkeyManager {
    pub fn new(hwnd: HWND) -> Self {
        Self {
            hwnd,
            ..Self::default()
        }
    }

    pub fn sync(&mut self, cfg: &AppConfig) {
        if self.suspended {
            return;
        }
        let want_vis = HotkeySpec::parse(&cfg.hotkey_toggle_visible);
        let want_exp = HotkeySpec::parse(&cfg.hotkey_toggle_expand);

        if want_vis != self.reg_visible || (want_vis.is_some() && self.conflict_visible) {
            let mut old = self.reg_visible.take();
            self.unregister_slot(HOTKEY_ID_TOGGLE_VISIBLE, &mut old);
            self.conflict_visible = false;
            if let Some(spec) = want_vis {
                if self.register_slot(HOTKEY_ID_TOGGLE_VISIBLE, spec, "toggle_visible") {
                    self.reg_visible = Some(spec);
                } else {
                    self.conflict_visible = true;
                }
            }
        }

        if want_exp != self.reg_expand || (want_exp.is_some() && self.conflict_expand) {
            let mut old = self.reg_expand.take();
            self.unregister_slot(HOTKEY_ID_TOGGLE_EXPAND, &mut old);
            self.conflict_expand = false;
            if let Some(spec) = want_exp {
                if self.register_slot(HOTKEY_ID_TOGGLE_EXPAND, spec, "toggle_expand") {
                    self.reg_expand = Some(spec);
                } else {
                    self.conflict_expand = true;
                }
            }
        }
    }

    pub fn set_suspended(&mut self, suspended: bool, cfg: &AppConfig) {
        if self.suspended == suspended {
            return;
        }
        self.suspended = suspended;
        if suspended {
            self.unregister_all();
        } else {
            self.sync(cfg);
        }
    }

    pub fn unregister_all(&mut self) {
        let mut vis = self.reg_visible.take();
        self.unregister_slot(HOTKEY_ID_TOGGLE_VISIBLE, &mut vis);
        let mut exp = self.reg_expand.take();
        self.unregister_slot(HOTKEY_ID_TOGGLE_EXPAND, &mut exp);
        self.conflict_visible = false;
        self.conflict_expand = false;
    }

    fn register_slot(&self, id: i32, spec: HotkeySpec, label: &str) -> bool {
        if self.hwnd.0.is_null() {
            return false;
        }
        let mods = HOT_KEY_MODIFIERS(spec.modifiers | MOD_NOREPEAT.0);
        let res = unsafe { RegisterHotKey(self.hwnd, id, mods, spec.vk) };
        match res {
            Ok(()) => {
                logger::info(
                    "HOTKEY",
                    &format!("Registered {label} -> {}", spec.format_canonical()),
                );
                true
            }
            Err(e) => {
                logger::warn(
                    "HOTKEY",
                    &format!(
                        "Failed to register {label} ({}) — likely already in use: {e}",
                        spec.format_canonical()
                    ),
                );
                false
            }
        }
    }

    fn unregister_slot(&self, id: i32, slot: &mut Option<HotkeySpec>) {
        if slot.take().is_some() && !self.hwnd.0.is_null() {
            unsafe {
                let _ = UnregisterHotKey(self.hwnd, id);
            }
        }
    }
}

impl Drop for GlobalHotkeyManager {
    fn drop(&mut self) {
        self.unregister_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hotkey_spec_parses_formats_and_rejects_unsafe_keys() {
        let s = HotkeySpec::parse("ctrl + alt + space").expect("valid ctrl+alt+space");
        assert_eq!(s.format_canonical(), "Ctrl+Alt+Space");
        assert_eq!(s.format_display(), "Ctrl + Alt + Space");

        let f9 = HotkeySpec::parse("f9").expect("single function key allowed");
        assert_eq!(f9.format_canonical(), "F9");

        // Bare letter without modifier must be rejected to avoid hijacking typing
        assert!(HotkeySpec::parse("a").is_none());
        assert!(HotkeySpec::parse("Space").is_none());
        // Pure modifier must be rejected
        assert!(HotkeySpec::from_input(true, false, false, false, 0x11).is_none());
        // Valid capture with Alt+W
        let alt_w = HotkeySpec::from_input(false, true, false, false, b'W' as u32).unwrap();
        assert_eq!(alt_w.format_canonical(), "Alt+W");
    }

    #[test]
    fn win32_register_and_unregister_real_hotkey_roundtrip() {
        // Real Win32 RegisterHotKey / UnregisterHotKey verification on thread queue (HWND = null)
        let spec = HotkeySpec::parse("Ctrl+Alt+Shift+F19").expect("valid rare hotkey");
        let mods = HOT_KEY_MODIFIERS(spec.modifiers | MOD_NOREPEAT.0);
        unsafe {
            RegisterHotKey(HWND::default(), 0x5799, mods, spec.vk)
                .expect("RegisterHotKey should succeed for unused hotkey");
            UnregisterHotKey(HWND::default(), 0x5799)
                .expect("UnregisterHotKey should release cleanly");
        }
    }
}
