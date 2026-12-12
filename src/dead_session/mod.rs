//! Bilibili stale ("dead") session judgement.
//!
//! The judgement itself comes from a versioned, remotely updatable rule document
//! (same service family as the NPS plugin). `rules` owns fetching/validating/caching
//! the document, `engine` evaluates it against `Facts`, and `facts` collects the
//! Win32 window evidence on demand.
//!
//! The module is intentionally self-contained: the only integration points are
//! `crate::lyrics::http` (HTTPS client), `crate::config` (portable directory) and
//! `crate::logger`.

#![allow(dead_code)]
#![allow(unused_imports)]

mod engine;
mod facts;
mod rules;

pub use engine::Engine;
pub use facts::{client_windows, has_player_window};
pub use rules::{cache_path, load_initial, update_rules};

/// One top-level window owned by a tracked client process.
#[derive(Debug, Clone, Default)]
pub struct WindowFact {
    pub visible: bool,
    pub iconic: bool,
    pub foreground: bool,
    pub title: String,
    pub class: String,
    pub width: i32,
    pub height: i32,
}

/// Facts handed to the rule engine for one SMTC app id.
#[derive(Debug, Clone, Default)]
pub struct Facts {
    pub app_id: String,
    pub smtc_present: bool,
    pub smtc_playing: bool,
    pub view_known: bool,
    pub view_visible: bool,
    pub ext_active: bool,
    pub ext_playing: bool,
    pub windows: Vec<WindowFact>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RulesSource {
    #[default]
    Builtin,
    Cache,
    Network,
}

impl RulesSource {
    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Builtin => "内置",
            Self::Cache => "缓存",
            Self::Network => "在线",
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct RulesInfo {
    pub version: String,
    pub source: RulesSource,
    pub app_count: usize,
    pub updated_at: String,
}

#[derive(Debug, Clone, Default)]
pub struct Rules {
    pub info: RulesInfo,
    pub document: serde_json::Value,
}
