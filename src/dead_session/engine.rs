//! Rule evaluation: app section matching, first-rule-wins conditions, hysteresis.
//!
//! The evaluator mirrors the NPS desktop client so the same online rule document
//! behaves identically in both applications.

use std::collections::BTreeMap;

use serde_json::{Map, Value};

use super::{Facts, Rules, WindowFact};

const DEFAULT_CONFIRM_TICKS: u32 = 2;
const DEFAULT_FALLBACK: &str = "legacy";
const INITIAL_COMMITTED: &str = "pending";

/// Per-app hysteresis bookkeeping: raw verdict, consecutive-hit streak and the
/// committed (debounced) verdict the caller observes.
#[derive(Debug, Clone, Default)]
struct RuleState {
    raw: String,
    streak: u32,
    committed: String,
}

/// Hysteresis engine: `confirmTicks` / per-app state, first matching rule wins.
#[derive(Debug, Clone, Default)]
pub struct Engine {
    states: BTreeMap<String, RuleState>,
}

impl Engine {
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns `Some("alive" | "stale" | "pending" | "unknown")`.
    /// `None` means "no online verdict": the caller falls back to the built-in
    /// heuristic (rule set uses `defaults.fallback == "legacy"`).
    pub fn evaluate(&mut self, rules: &Rules, facts: &Facts) -> Option<String> {
        let document = &rules.document;
        let app = match_app(document, &facts.app_id)?;

        let defaults = document.get("defaults");
        let default_confirm = defaults
            .and_then(|value| value.get("confirmTicks"))
            .and_then(Value::as_u64)
            .map(|ticks| ticks.min(u32::MAX as u64) as u32)
            .unwrap_or(DEFAULT_CONFIRM_TICKS);
        let fallback = defaults
            .and_then(|value| value.get("fallback"))
            .and_then(Value::as_str)
            .unwrap_or(DEFAULT_FALLBACK);

        let mut matched: Option<(String, u32)> = None;
        if let Some(rule_list) = app.get("rules").and_then(Value::as_array) {
            for rule in rule_list {
                let Some(condition) = rule.get("when") else {
                    continue;
                };
                if !eval_condition(condition, facts) {
                    continue;
                }
                let verdict = rule
                    .get("verdict")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
                    .to_string();
                let confirm = rule
                    .get("confirmTicks")
                    .and_then(Value::as_u64)
                    .map(|ticks| ticks.min(u32::MAX as u64) as u32)
                    .unwrap_or(default_confirm);
                matched = Some((verdict, confirm));
                break;
            }
        }

        let (raw, confirm) = match matched {
            Some(pair) => pair,
            None => {
                if fallback == DEFAULT_FALLBACK {
                    return None;
                }
                (fallback.to_string(), default_confirm)
            }
        };

        let state = self
            .states
            .entry(facts.app_id.clone())
            .or_insert_with(|| RuleState {
                raw: String::new(),
                streak: 0,
                committed: INITIAL_COMMITTED.to_string(),
            });
        if state.raw == raw {
            state.streak = state.streak.saturating_add(1);
        } else {
            state.raw = raw.clone();
            state.streak = 1;
        }
        if confirm == 0 || state.streak >= confirm {
            state.committed = raw;
        }
        Some(state.committed.clone())
    }

    pub fn reset(&mut self) {
        self.states.clear();
    }
}

/// Pick the app section for `app_id`:
/// 1. any `match.appIdEquals` exact (case-insensitive) hit wins immediately;
/// 2. otherwise the `match.appIdContains` hit with the longest keyword wins.
fn match_app<'a>(document: &'a Value, app_id: &str) -> Option<&'a Value> {
    let apps = document.get("apps")?.as_array()?;
    let app_id_lower = app_id.to_lowercase();

    for app in apps {
        let Some(matcher) = app.get("match") else {
            continue;
        };
        if let Some(equals) = matcher.get("appIdEquals").and_then(Value::as_array) {
            let hit = equals
                .iter()
                .filter_map(Value::as_str)
                .filter(|candidate| !candidate.trim().is_empty())
                .any(|candidate| candidate.to_lowercase() == app_id_lower);
            if hit {
                return Some(app);
            }
        }
    }

    let mut best: Option<&Value> = None;
    let mut best_len = 0usize;
    for app in apps {
        let Some(matcher) = app.get("match") else {
            continue;
        };
        if let Some(contains) = matcher.get("appIdContains").and_then(Value::as_array) {
            for keyword in contains.iter().filter_map(Value::as_str) {
                let keyword = keyword.trim();
                if keyword.is_empty() {
                    continue;
                }
                let keyword_lower = keyword.to_lowercase();
                if app_id_lower.contains(&keyword_lower) {
                    let len = keyword.chars().count();
                    if best.is_none() || len > best_len {
                        best = Some(app);
                        best_len = len;
                    }
                }
            }
        }
    }
    best
}

fn eval_condition(condition: &Value, facts: &Facts) -> bool {
    let Some(object) = condition.as_object() else {
        return false;
    };
    if let Some(all) = object.get("all") {
        return all
            .as_array()
            .map(|items| items.iter().all(|item| eval_condition(item, facts)))
            .unwrap_or(false);
    }
    if let Some(any) = object.get("any") {
        return any
            .as_array()
            .map(|items| items.iter().any(|item| eval_condition(item, facts)))
            .unwrap_or(false);
    }
    if let Some(not) = object.get("not") {
        return !eval_condition(not, facts);
    }
    if let Some(fact) = object.get("fact").and_then(Value::as_str) {
        return eval_fact(fact, object, facts);
    }
    false
}

fn eval_fact(fact: &str, condition: &Map<String, Value>, facts: &Facts) -> bool {
    let op = condition
        .get("op")
        .and_then(Value::as_str)
        .unwrap_or("eq")
        .to_ascii_lowercase();
    let value = condition.get("value");

    match fact {
        "smtc.present" => compare_bool(facts.smtc_present, &op, value),
        "smtc.playing" => compare_bool(facts.smtc_playing, &op, value),
        "view.player.known" => compare_bool(facts.view_known, &op, value),
        "view.player.visible" => compare_bool(facts.view_visible, &op, value),
        "ext.active" => compare_bool(facts.ext_active, &op, value),
        "ext.playing" => compare_bool(facts.ext_playing, &op, value),
        "win.any" => {
            let count = count_matching(facts, condition.get("where"));
            let lhs = count > 0;
            let rhs = value.and_then(Value::as_bool).unwrap_or(true);
            match op.as_str() {
                "ne" => lhs != rhs,
                _ => lhs == rhs,
            }
        }
        "win.count" => {
            let count = count_matching(facts, condition.get("where")) as i64;
            let rhs = value
                .and_then(Value::as_i64)
                .or_else(|| value.and_then(Value::as_f64).map(|number| number as i64))
                .unwrap_or(0);
            compare_int(count, &op, rhs)
        }
        _ => false,
    }
}

fn compare_bool(lhs: bool, op: &str, value: Option<&Value>) -> bool {
    let rhs = value.and_then(Value::as_bool).unwrap_or(true);
    match op {
        "ne" => lhs != rhs,
        _ => lhs == rhs,
    }
}

fn compare_int(lhs: i64, op: &str, rhs: i64) -> bool {
    match op {
        "ne" => lhs != rhs,
        "gt" => lhs > rhs,
        "gte" => lhs >= rhs,
        "lt" => lhs < rhs,
        "lte" => lhs <= rhs,
        _ => lhs == rhs,
    }
}

fn count_matching(facts: &Facts, where_value: Option<&Value>) -> usize {
    match where_value {
        None => facts.windows.len(),
        Some(value) if value.is_null() => facts.windows.len(),
        Some(value) => match value.as_object() {
            Some(where_map) => facts
                .windows
                .iter()
                .filter(|window| window_matches(where_map, window))
                .count(),
            None => 0,
        },
    }
}

fn window_matches(where_map: &Map<String, Value>, window: &WindowFact) -> bool {
    // A `role` filter cannot be honoured without accessibility data; fail closed.
    if where_map.contains_key("role") {
        return false;
    }
    let blank_title = window.title.trim().is_empty();
    for (key, expected) in where_map {
        let matched = match key.as_str() {
            "visible" => expected
                .as_bool()
                .map(|value| value == window.visible)
                .unwrap_or(false),
            "iconic" => expected
                .as_bool()
                .map(|value| value == window.iconic)
                .unwrap_or(false),
            "foreground" => expected
                .as_bool()
                .map(|value| value == window.foreground)
                .unwrap_or(false),
            "titleNonEmpty" => expected
                .as_bool()
                .map(|value| value == !blank_title)
                .unwrap_or(false),
            "blankTitle" => expected
                .as_bool()
                .map(|value| value == blank_title)
                .unwrap_or(false),
            "titleContainsAny" => contains_any_ci(&window.title, expected),
            "titleNotContainsAny" => !contains_any_ci(&window.title, expected),
            "classContainsAny" => contains_any_ci(&window.class, expected),
            "minWidth" => expected
                .as_f64()
                .map(|minimum| window.width as f64 >= minimum)
                .unwrap_or(false),
            "minHeight" => expected
                .as_f64()
                .map(|minimum| window.height as f64 >= minimum)
                .unwrap_or(false),
            // No media-title fact exists in this project, so the window can never
            // be proven to show the currently playing media title.
            "titleMatchesMedia" => !matches!(expected.as_bool(), Some(true)),
            // Unknown predicates are ignored (forward-compatible, like NPS).
            _ => true,
        };
        if !matched {
            return false;
        }
    }
    true
}

fn contains_any_ci(haystack: &str, expected: &Value) -> bool {
    let Some(items) = expected.as_array() else {
        return false;
    };
    let haystack = haystack.to_lowercase();
    items.iter().filter_map(Value::as_str).any(|needle| {
        let needle = needle.trim();
        !needle.is_empty() && haystack.contains(&needle.to_lowercase())
    })
}

/// Strip whitespace/punctuation/symbols and lowercase (reserved for future media
/// title matching; kept so the normalisation rule lives in one place).
#[allow(dead_code)]
pub(crate) fn normalize_text(input: &str) -> String {
    input
        .chars()
        .filter(|character| character.is_alphanumeric())
        .flat_map(|character| character.to_lowercase())
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::dead_session::RulesInfo;

    fn rules_from(document: Value) -> Rules {
        Rules {
            info: RulesInfo::default(),
            document,
        }
    }

    fn facts_for(app_id: &str) -> Facts {
        Facts {
            app_id: app_id.to_string(),
            ..Default::default()
        }
    }

    fn window(title: &str, visible: bool, width: i32, height: i32) -> WindowFact {
        WindowFact {
            visible,
            iconic: false,
            foreground: false,
            title: title.to_string(),
            class: "Chrome_WidgetWin_1".to_string(),
            width,
            height,
        }
    }

    #[test]
    fn first_matching_rule_wins_and_confirm_ticks_debounce() {
        let rules = rules_from(json!({
            "schema": 1,
            "version": "2026.01.01.1",
            "defaults": { "fallback": "legacy", "confirmTicks": 2 },
            "apps": [{
                "id": "bilibili",
                "match": { "appIdContains": ["bilibili"] },
                "rules": [
                    { "when": { "fact": "smtc.present", "op": "eq", "value": true }, "verdict": "stale" },
                    { "when": { "fact": "ext.active", "op": "eq", "value": true }, "verdict": "alive" }
                ]
            }]
        }));
        let mut engine = Engine::new();
        let facts = Facts {
            app_id: "bilibiliPC".to_string(),
            smtc_present: true,
            ..Default::default()
        };
        // First tick: raw verdict changed, but confirmTicks=2 keeps the old verdict.
        assert_eq!(engine.evaluate(&rules, &facts).as_deref(), Some("pending"));
        // Second consecutive tick: committed.
        assert_eq!(engine.evaluate(&rules, &facts).as_deref(), Some("stale"));
        // No matching rule would return None, so this also proves rule order.
        assert_eq!(engine.evaluate(&rules, &facts).as_deref(), Some("stale"));
    }

    #[test]
    fn confirm_ticks_zero_commits_immediately() {
        let rules = rules_from(json!({
            "schema": 1,
            "version": "2026.01.01.1",
            "defaults": { "confirmTicks": 2 },
            "apps": [{
                "id": "bilibili",
                "match": { "appIdContains": ["bilibili"] },
                "rules": [
                    { "when": { "fact": "ext.active" }, "verdict": "alive", "confirmTicks": 0 }
                ]
            }]
        }));
        let mut engine = Engine::new();
        let facts = Facts {
            ext_active: true,
            ..facts_for("bilibiliPC")
        };
        assert_eq!(engine.evaluate(&rules, &facts).as_deref(), Some("alive"));
    }

    #[test]
    fn fallback_legacy_returns_none_and_custom_fallback_commits() {
        let legacy_rules = rules_from(json!({
            "schema": 1,
            "version": "2026.01.01.1",
            "defaults": { "fallback": "legacy", "confirmTicks": 0 },
            "apps": [{
                "id": "bilibili",
                "match": { "appIdEquals": ["bilibilipc"] },
                "rules": [{ "when": { "fact": "smtc.playing" }, "verdict": "alive" }]
            }]
        }));
        let mut engine = Engine::new();
        assert_eq!(engine.evaluate(&legacy_rules, &facts_for("bilibiliPC")), None);

        let stale_rules = rules_from(json!({
            "schema": 1,
            "version": "2026.01.01.1",
            "defaults": { "fallback": "stale", "confirmTicks": 0 },
            "apps": [{
                "id": "bilibili",
                "match": { "appIdEquals": ["bilibilipc"] },
                "rules": [{ "when": { "fact": "smtc.playing" }, "verdict": "alive" }]
            }]
        }));
        assert_eq!(
            engine.evaluate(&stale_rules, &facts_for("bilibiliPC")).as_deref(),
            Some("stale")
        );
    }

    #[test]
    fn app_id_contains_prefers_longest_keyword_case_insensitively() {
        let rules = rules_from(json!({
            "schema": 1,
            "version": "2026.01.01.1",
            "defaults": { "confirmTicks": 0, "fallback": "legacy" },
            "apps": [
                {
                    "id": "short",
                    "match": { "appIdContains": ["bili"] },
                    "rules": [{ "when": { "fact": "smtc.present" }, "verdict": "alive" }]
                },
                {
                    "id": "long",
                    "match": { "appIdContains": ["bilibiliPC"] },
                    "rules": [{ "when": { "fact": "smtc.present" }, "verdict": "stale" }]
                }
            ]
        }));
        let mut engine = Engine::new();
        let facts = Facts {
            app_id: "Microsoft.BILIBILIPC.desktop".to_string(),
            smtc_present: true,
            ..Default::default()
        };
        assert_eq!(engine.evaluate(&rules, &facts).as_deref(), Some("stale"));
    }

    #[test]
    fn app_id_equals_takes_priority_over_contains() {
        let rules = rules_from(json!({
            "schema": 1,
            "version": "2026.01.01.1",
            "defaults": { "confirmTicks": 0, "fallback": "legacy" },
            "apps": [
                {
                    "id": "contains",
                    "match": { "appIdContains": ["bilibili"] },
                    "rules": [{ "when": { "fact": "smtc.present" }, "verdict": "stale" }]
                },
                {
                    "id": "equals",
                    "match": { "appIdEquals": ["BILIBILIPC"] },
                    "rules": [{ "when": { "fact": "smtc.present" }, "verdict": "alive" }]
                }
            ]
        }));
        let mut engine = Engine::new();
        let facts = Facts {
            app_id: "bilibiliPC".to_string(),
            smtc_present: true,
            ..Default::default()
        };
        assert_eq!(engine.evaluate(&rules, &facts).as_deref(), Some("alive"));
    }

    #[test]
    fn window_where_conditions_and_count() {
        let rules = rules_from(json!({
            "schema": 1,
            "version": "2026.01.01.1",
            "defaults": { "confirmTicks": 0, "fallback": "legacy" },
            "apps": [{
                "id": "bilibili",
                "match": { "appIdContains": ["bilibili"] },
                "rules": [
                    {
                        "when": { "fact": "win.any", "where": {
                            "visible": true,
                            "titleNonEmpty": true,
                            "titleContainsAny": ["4K"],
                            "titleNotContainsAny": ["哔哩哔哩"],
                            "minWidth": 1000,
                            "minHeight": 700
                        }},
                        "verdict": "alive"
                    },
                    {
                        "when": { "fact": "win.count", "op": "gte", "value": 2, "where": { "visible": true } },
                        "verdict": "stale"
                    }
                ]
            }]
        }));
        let mut engine = Engine::new();
        let mut facts = facts_for("bilibiliPC");
        facts.windows = vec![
            window("【4K】测试视频", true, 1280, 800),
            window("哔哩哔哩", true, 1280, 800),
            window("哔哩哔哩", false, 400, 300),
        ];
        // First rule matches the 4K content window.
        assert_eq!(engine.evaluate(&rules, &facts).as_deref(), Some("alive"));

        // Now no content window matches; the second rule sees 2 visible windows.
        facts.windows = vec![
            window("哔哩哔哩", true, 1280, 800),
            window("哔哩哔哩", true, 1280, 800),
            window("哔哩哔哩", false, 400, 300),
        ];
        let mut engine = Engine::new();
        assert_eq!(engine.evaluate(&rules, &facts).as_deref(), Some("stale"));
    }

    #[test]
    fn media_title_and_role_predicates_fail_closed() {
        let rules = rules_from(json!({
            "schema": 1,
            "version": "2026.01.01.1",
            "defaults": { "confirmTicks": 0, "fallback": "legacy" },
            "apps": [{
                "id": "bilibili",
                "match": { "appIdContains": ["bilibili"] },
                "rules": [
                    { "when": { "fact": "win.any", "where": { "titleMatchesMedia": true } }, "verdict": "alive" },
                    { "when": { "fact": "win.any", "where": { "role": "player" } }, "verdict": "alive" },
                    { "when": { "fact": "smtc.present" }, "verdict": "stale" }
                ]
            }]
        }));
        let mut engine = Engine::new();
        let mut facts = facts_for("bilibiliPC");
        facts.smtc_present = true;
        facts.windows = vec![window("任意标题", true, 1280, 800)];
        assert_eq!(engine.evaluate(&rules, &facts).as_deref(), Some("stale"));
    }

    #[test]
    fn container_conditions_all_any_not() {
        let rules = rules_from(json!({
            "schema": 1,
            "version": "2026.01.01.1",
            "defaults": { "confirmTicks": 0, "fallback": "legacy" },
            "apps": [{
                "id": "bilibili",
                "match": { "appIdContains": ["bilibili"] },
                "rules": [
                    { "when": { "all": [
                        { "fact": "smtc.present", "value": true },
                        { "not": { "fact": "smtc.playing", "value": true } }
                    ]}, "verdict": "alive" },
                    { "when": { "any": [
                        { "fact": "ext.active", "value": true },
                        { "fact": "ext.playing", "value": true }
                    ]}, "verdict": "stale" }
                ]
            }]
        }));
        let mut engine = Engine::new();
        let facts = Facts {
            smtc_present: true,
            smtc_playing: false,
            ..facts_for("bilibiliPC")
        };
        assert_eq!(engine.evaluate(&rules, &facts).as_deref(), Some("alive"));
    }

    #[test]
    fn reset_clears_hysteresis() {
        let rules = rules_from(json!({
            "schema": 1,
            "version": "2026.01.01.1",
            "defaults": { "confirmTicks": 2, "fallback": "legacy" },
            "apps": [{
                "id": "bilibili",
                "match": { "appIdContains": ["bilibili"] },
                "rules": [{ "when": { "fact": "smtc.present" }, "verdict": "stale" }]
            }]
        }));
        let mut engine = Engine::new();
        let facts = Facts {
            smtc_present: true,
            ..facts_for("bilibiliPC")
        };
        assert_eq!(engine.evaluate(&rules, &facts).as_deref(), Some("pending"));
        engine.reset();
        assert_eq!(engine.evaluate(&rules, &facts).as_deref(), Some("pending"));
    }
}
