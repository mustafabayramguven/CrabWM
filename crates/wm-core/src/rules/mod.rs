//! Window Rules Engine (`app_id` and `title` glob/regex matching).
//!
//! Ownership: Worker H2 (`crates/wm-core/src/rules/**`).

use globset::{Glob, GlobMatcher};
use regex::Regex;
use tracing::warn;
use wm_ipc::{MatchMode, WindowRule};

/// Merged property overrides produced by evaluating all matching [`WindowRule`]s in order.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MatchedRule {
    pub floating: Option<bool>,
    pub workspace: Option<u32>,
    pub opacity: Option<f32>,
    pub initial_size: Option<(u32, u32)>,
    pub scratchpad: Option<bool>,
}

impl MatchedRule {
    pub fn is_empty(&self) -> bool {
        self.floating.is_none()
            && self.workspace.is_none()
            && self.opacity.is_none()
            && self.initial_size.is_none()
            && self.scratchpad.is_none()
    }
}

enum CompiledPattern {
    Glob(GlobMatcher),
    Regex(Regex),
}

impl CompiledPattern {
    fn compile(mode: MatchMode, pattern: &str, rule_id: &str, field: &str) -> Option<Self> {
        match mode {
            MatchMode::Glob => match Glob::new(pattern) {
                Ok(glob) => Some(Self::Glob(glob.compile_matcher())),
                Err(err) => {
                    warn!(
                        rule_id,
                        field,
                        pattern,
                        error = %err,
                        "invalid glob pattern in window rule; skipping rule"
                    );
                    None
                }
            },
            MatchMode::Regex => match Regex::new(pattern) {
                Ok(re) => Some(Self::Regex(re)),
                Err(err) => {
                    warn!(
                        rule_id,
                        field,
                        pattern,
                        error = %err,
                        "invalid regex pattern in window rule; skipping rule"
                    );
                    None
                }
            },
        }
    }

    fn is_match(&self, text: &str) -> bool {
        match self {
            Self::Glob(matcher) => matcher.is_match(text),
            Self::Regex(re) => re.is_match(text),
        }
    }
}

struct CompiledRule {
    app_id: Option<CompiledPattern>,
    title: Option<CompiledPattern>,
    floating: Option<bool>,
    workspace: Option<u32>,
    opacity: Option<f32>,
    initial_size: Option<(u32, u32)>,
    scratchpad: Option<bool>,
}

/// Evaluates declarative window rules against `(app_id, title)`.
pub struct RulesEngine {
    rules: Vec<CompiledRule>,
}

impl RulesEngine {
    pub fn new(rules: &[WindowRule]) -> Self {
        Self {
            rules: Self::compile_rules(rules),
        }
    }

    pub fn reload(&mut self, rules: &[WindowRule]) {
        self.rules = Self::compile_rules(rules);
    }

    /// Evaluates all enabled, valid rules in declaration order and merges matching fields
    /// (later matching rules override earlier `Some(...)` fields).
    pub fn evaluate(&self, app_id: &str, title: &str) -> MatchedRule {
        let mut merged = MatchedRule::default();

        for rule in &self.rules {
            if let Some(ref pat) = rule.app_id {
                if !pat.is_match(app_id) {
                    continue;
                }
            }
            if let Some(ref pat) = rule.title {
                if !pat.is_match(title) {
                    continue;
                }
            }

            if rule.floating.is_some() {
                merged.floating = rule.floating;
            }
            if rule.workspace.is_some() {
                merged.workspace = rule.workspace;
            }
            if rule.opacity.is_some() {
                merged.opacity = rule.opacity;
            }
            if rule.initial_size.is_some() {
                merged.initial_size = rule.initial_size;
            }
            if rule.scratchpad.is_some() {
                merged.scratchpad = rule.scratchpad;
            }
        }

        merged
    }

    fn compile_rules(rules: &[WindowRule]) -> Vec<CompiledRule> {
        let mut compiled = Vec::with_capacity(rules.len());
        for rule in rules {
            if !rule.enabled {
                continue;
            }
            // A rule with neither app_id_pattern nor title_pattern never matches.
            if rule.app_id_pattern.is_none() && rule.title_pattern.is_none() {
                continue;
            }

            let app_id = match rule.app_id_pattern.as_deref() {
                Some(pat) => match CompiledPattern::compile(
                    rule.match_mode,
                    pat,
                    &rule.id,
                    "app_id_pattern",
                ) {
                    Some(c) => Some(c),
                    None => continue,
                },
                None => None,
            };

            let title = match rule.title_pattern.as_deref() {
                Some(pat) => match CompiledPattern::compile(
                    rule.match_mode,
                    pat,
                    &rule.id,
                    "title_pattern",
                ) {
                    Some(c) => Some(c),
                    None => continue,
                },
                None => None,
            };

            compiled.push(CompiledRule {
                app_id,
                title,
                floating: rule.floating,
                workspace: rule.workspace,
                opacity: rule.opacity,
                initial_size: rule.initial_size,
                scratchpad: rule.scratchpad,
            });
        }
        compiled
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(id: &str) -> WindowRule {
        WindowRule {
            id: id.to_string(),
            ..WindowRule::default()
        }
    }

    #[test]
    fn glob_matching_app_id_and_title() {
        let mut r = rule("float-tui");
        r.match_mode = MatchMode::Glob;
        r.app_id_pattern = Some("*wm-tui*".into());
        r.floating = Some(true);
        r.opacity = Some(0.95);
        r.initial_size = Some((960, 640));

        let engine = RulesEngine::new(&[r]);
        let hit = engine.evaluate("org.crabwm.wm-tui", "Settings");
        assert_eq!(hit.floating, Some(true));
        assert_eq!(hit.opacity, Some(0.95));
        assert_eq!(hit.initial_size, Some((960, 640)));
        assert_eq!(hit.workspace, None);

        let miss = engine.evaluate("foot", "Terminal");
        assert!(miss.is_empty());
    }

    #[test]
    fn regex_matching() {
        let mut r = rule("regex-browser");
        r.match_mode = MatchMode::Regex;
        r.app_id_pattern = Some(r"^(firefox|chromium)(-nightly)?$".into());
        r.workspace = Some(2);

        let engine = RulesEngine::new(&[r]);
        assert_eq!(engine.evaluate("firefox", "Home").workspace, Some(2));
        assert_eq!(
            engine.evaluate("chromium-nightly", "Docs").workspace,
            Some(2)
        );
        assert_eq!(engine.evaluate("my-firefox", "Home").workspace, None);
    }

    #[test]
    fn combined_app_id_and_title_requires_both() {
        let mut r = rule("pip-video");
        r.match_mode = MatchMode::Glob;
        r.app_id_pattern = Some("firefox*".into());
        r.title_pattern = Some("*Picture-in-Picture*".into());
        r.floating = Some(true);
        r.scratchpad = Some(true);

        let engine = RulesEngine::new(&[r]);

        // Only app_id matches -> no match.
        assert!(engine.evaluate("firefox", "Mozilla Firefox").is_empty());
        // Only title matches -> no match.
        assert!(engine
            .evaluate("chromium", "Picture-in-Picture")
            .is_empty());
        // Both match -> rule applies.
        let hit = engine.evaluate("firefox-esr", "Picture-in-Picture");
        assert_eq!(hit.floating, Some(true));
        assert_eq!(hit.scratchpad, Some(true));
    }

    #[test]
    fn disabled_and_empty_pattern_rules_never_match() {
        let mut disabled = rule("disabled");
        disabled.enabled = false;
        disabled.app_id_pattern = Some("*".into());
        disabled.floating = Some(true);

        let mut no_patterns = rule("empty-patterns");
        no_patterns.enabled = true;
        no_patterns.app_id_pattern = None;
        no_patterns.title_pattern = None;
        no_patterns.workspace = Some(5);

        let engine = RulesEngine::new(&[disabled, no_patterns]);
        assert!(engine.evaluate("foot", "shell").is_empty());
    }

    #[test]
    fn merge_precedence_later_rules_override_earlier_some_fields() {
        let mut base = rule("base");
        base.match_mode = MatchMode::Glob;
        base.app_id_pattern = Some("foot*".into());
        base.floating = Some(true);
        base.workspace = Some(1);
        base.opacity = Some(0.9);
        base.initial_size = Some((800, 600));

        let mut override_rule = rule("override");
        override_rule.match_mode = MatchMode::Regex;
        override_rule.title_pattern = Some(r"^scratch".into());
        override_rule.workspace = Some(3);
        override_rule.opacity = None; // must preserve earlier 0.9
        override_rule.scratchpad = Some(true);

        let engine = RulesEngine::new(&[base, override_rule]);
        let hit = engine.evaluate("foot", "scratchpad-shell");
        assert_eq!(hit.floating, Some(true));
        assert_eq!(hit.workspace, Some(3));
        assert_eq!(hit.opacity, Some(0.9));
        assert_eq!(hit.initial_size, Some((800, 600)));
        assert_eq!(hit.scratchpad, Some(true));
    }

    #[test]
    fn malformed_patterns_do_not_panic_and_valid_rules_still_apply() {
        let mut bad_glob = rule("bad-glob");
        bad_glob.match_mode = MatchMode::Glob;
        bad_glob.app_id_pattern = Some("[unclosed".into());
        bad_glob.title_pattern = Some("*".into());
        bad_glob.floating = Some(true);

        let mut bad_regex = rule("bad-regex");
        bad_regex.match_mode = MatchMode::Regex;
        bad_regex.title_pattern = Some("(unclosed".into());
        bad_regex.workspace = Some(9);

        let mut good = rule("good");
        good.match_mode = MatchMode::Glob;
        good.app_id_pattern = Some("alacritty".into());
        good.opacity = Some(0.85);

        let mut engine = RulesEngine::new(&[bad_glob, bad_regex, good]);
        let hit = engine.evaluate("alacritty", "bash");
        assert_eq!(hit.floating, None);
        assert_eq!(hit.workspace, None);
        assert_eq!(hit.opacity, Some(0.85));

        // Reload with empty rules clears compiled matchers.
        engine.reload(&[]);
        assert!(engine.evaluate("alacritty", "bash").is_empty());
    }
}

