// SPDX-License-Identifier: MIT

use kylver_core::hdr::match_pattern;
use kylver_tokens::hdr::MatchPattern;
use serde::{Deserialize, Serialize};

const DEFAULT_TERMINAL_APP_IDS: &[&str] = &[
    "foot",
    "footclient",
    "foot-server",
    "org.codeberg.dnkl.foot",
    "ghostty",
    "com.mitchellh.ghostty",
    "kitty",
    "alacritty",
    "wezterm",
    "org.wezfurlong.wezterm",
    "konsole",
    "org.kde.konsole",
    "gnome-terminal",
    "gnome-terminal-server",
    "org.gnome.Terminal",
    "kgx",
    "org.gnome.Console",
    "ptyxis",
    "org.gnome.Ptyxis",
    "xfce4-terminal",
    "st",
    "st-256color",
    "xterm",
    "uxterm",
    "urxvt",
    "rxvt-unicode",
    "rio",
    "warp",
    "dev.warp.Warp",
    "contour",
    "org.contourterminal.Contour",
    "tilix",
    "com.gexperts.Tilix",
    "terminator",
    "blackbox",
    "com.raggesilver.BlackBox",
    "cool-retro-term",
    "sakura",
    "havoc",
    "yakuake",
    "guake",
    "tilda",
];

// Exclude nested `kylver` only (not `kylver-*`) so `kylver-settings` still translates.
const DEFAULT_EXCLUSION_PATTERNS: &[BuiltinPattern] = &[
    BuiltinPattern::exact("qemu"),
    BuiltinPattern::glob("qemu-*"),
    BuiltinPattern::exact("virt-manager"),
    BuiltinPattern::exact("remote-viewer"),
    BuiltinPattern::exact("virt-viewer"),
    BuiltinPattern::exact("spicy"),
    BuiltinPattern::exact("looking-glass-client"),
    BuiltinPattern::exact("wayvnc"),
    BuiltinPattern::exact("vncviewer"),
    BuiltinPattern::exact("tigervnc"),
    BuiltinPattern::exact("org.tigervnc.vncviewer"),
    BuiltinPattern::glob("xfreerdp*"),
    BuiltinPattern::glob("wlfreerdp*"),
    BuiltinPattern::exact("remmina"),
    BuiltinPattern::exact("org.remmina.Remmina"),
    BuiltinPattern::exact("moonlight"),
    BuiltinPattern::exact("com.moonlight_stream.Moonlight"),
    BuiltinPattern::exact("gamescope"),
    BuiltinPattern::exact("kylver"),
];

#[derive(Debug, Clone, Copy)]
struct BuiltinPattern {
    value: &'static str,
    glob: bool,
}

impl BuiltinPattern {
    const fn exact(value: &'static str) -> Self {
        Self { value, glob: false }
    }

    const fn glob(value: &'static str) -> Self {
        Self { value, glob: true }
    }

    fn matches(self, candidate: &str) -> bool {
        if self.glob {
            match_pattern(&MatchPattern::Glob(self.value.to_owned()), candidate)
        } else if self.value.is_ascii() && candidate.is_ascii() {
            self.value.eq_ignore_ascii_case(candidate)
        } else {
            self.value.to_lowercase() == candidate.to_lowercase()
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UniversalCopyPasteAction {
    Copy,
    Paste,
    Cut,
}

impl UniversalCopyPasteAction {
    #[must_use]
    pub fn from_key_name(key: &str) -> Option<Self> {
        if key.eq_ignore_ascii_case("c") {
            Some(Self::Copy)
        } else if key.eq_ignore_ascii_case("v") {
            Some(Self::Paste)
        } else if key.eq_ignore_ascii_case("x") {
            Some(Self::Cut)
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UniversalCopyPasteDecision {
    Passthrough,
    Swallow,
    Translate { shift: bool },
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UniversalCopyPastePolicy {
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub terminals: Vec<MatchPattern>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclusions: Vec<MatchPattern>,
}

struct PatternSet<'a> {
    exact_defaults: &'a [&'static str],
    builtin_defaults: &'a [BuiltinPattern],
    custom: &'a [MatchPattern],
}

impl PatternSet<'_> {
    fn matches(&self, candidate: &str) -> bool {
        if candidate.is_empty() {
            return false;
        }
        self.exact_defaults
            .iter()
            .any(|&value| BuiltinPattern::exact(value).matches(candidate))
            || self
                .builtin_defaults
                .iter()
                .any(|pattern| pattern.matches(candidate))
            || self
                .custom
                .iter()
                .any(|pattern| match_pattern(pattern, candidate))
    }
}

impl UniversalCopyPastePolicy {
    #[must_use]
    pub fn is_default(&self) -> bool {
        !self.enabled && self.terminals.is_empty() && self.exclusions.is_empty()
    }

    #[must_use]
    pub fn normalized(mut self) -> Self {
        self.terminals = normalize_patterns(self.terminals);
        self.exclusions = normalize_patterns(self.exclusions);
        self
    }

    #[must_use]
    pub fn is_excluded(&self, app_id: &str) -> bool {
        PatternSet {
            exact_defaults: &[],
            builtin_defaults: DEFAULT_EXCLUSION_PATTERNS,
            custom: &self.exclusions,
        }
        .matches(app_id)
    }

    #[must_use]
    pub fn is_terminal(&self, app_id: &str) -> bool {
        PatternSet {
            exact_defaults: DEFAULT_TERMINAL_APP_IDS,
            builtin_defaults: &[],
            custom: &self.terminals,
        }
        .matches(app_id)
    }

    #[must_use]
    pub fn classify(
        &self,
        app_id: &str,
        action: UniversalCopyPasteAction,
    ) -> UniversalCopyPasteDecision {
        if !self.enabled || self.is_excluded(app_id) {
            return UniversalCopyPasteDecision::Passthrough;
        }
        if self.is_terminal(app_id) {
            return match action {
                UniversalCopyPasteAction::Copy | UniversalCopyPasteAction::Paste => {
                    UniversalCopyPasteDecision::Translate { shift: true }
                }
                UniversalCopyPasteAction::Cut => UniversalCopyPasteDecision::Swallow,
            };
        }
        UniversalCopyPasteDecision::Translate { shift: false }
    }
}

fn normalize_patterns(patterns: Vec<MatchPattern>) -> Vec<MatchPattern> {
    patterns
        .into_iter()
        .filter_map(|pattern| {
            let trimmed = pattern.as_str().trim();
            if trimmed.is_empty() {
                return None;
            }
            Some(match pattern {
                MatchPattern::Exact(_) => MatchPattern::Exact(trimmed.to_owned()),
                MatchPattern::Glob(_) => MatchPattern::Glob(trimmed.to_owned()),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_policy_passes_everything_through() {
        let policy = UniversalCopyPastePolicy::default();
        assert!(policy.is_default());
        for app in ["foot", "firefox", "qemu-system-x86_64", ""] {
            for action in [
                UniversalCopyPasteAction::Copy,
                UniversalCopyPasteAction::Paste,
                UniversalCopyPasteAction::Cut,
            ] {
                assert_eq!(
                    policy.classify(app, action),
                    UniversalCopyPasteDecision::Passthrough
                );
            }
        }
    }

    #[test]
    fn terminal_classification_uses_shift_and_swallows_cut() {
        let policy = UniversalCopyPastePolicy {
            enabled: true,
            terminals: vec![MatchPattern::Glob("my-term-*".to_owned())],
            exclusions: Vec::new(),
        };
        for term in [
            "foot",
            "FOOT",
            "com.mitchellh.ghostty",
            "kitty",
            "Alacritty",
            "org.wezfurlong.wezterm",
            "org.kde.konsole",
            "my-term-dev",
        ] {
            assert_eq!(
                policy.classify(term, UniversalCopyPasteAction::Copy),
                UniversalCopyPasteDecision::Translate { shift: true },
                "{term} copy"
            );
            assert_eq!(
                policy.classify(term, UniversalCopyPasteAction::Paste),
                UniversalCopyPasteDecision::Translate { shift: true },
                "{term} paste"
            );
            assert_eq!(
                policy.classify(term, UniversalCopyPasteAction::Cut),
                UniversalCopyPasteDecision::Swallow,
                "{term} cut"
            );
        }
    }

    #[test]
    fn gui_apps_and_kylver_settings_translate_without_shift() {
        let policy = UniversalCopyPastePolicy {
            enabled: true,
            ..UniversalCopyPastePolicy::default()
        };
        for app in ["firefox", "code", "kylver-settings", ""] {
            for action in [
                UniversalCopyPasteAction::Copy,
                UniversalCopyPasteAction::Paste,
                UniversalCopyPasteAction::Cut,
            ] {
                assert_eq!(
                    policy.classify(app, action),
                    UniversalCopyPasteDecision::Translate { shift: false },
                    "{app} {action:?}"
                );
            }
        }
    }

    #[test]
    fn exclusions_override_default_and_terminal_matching() {
        let policy = UniversalCopyPastePolicy {
            enabled: true,
            terminals: vec![MatchPattern::Exact("foot".to_owned())],
            exclusions: vec![
                MatchPattern::Exact("foot".to_owned()),
                MatchPattern::Glob("org.custom.vm.*".to_owned()),
            ],
        };
        for excluded in [
            "qemu",
            "qemu-system-x86_64",
            "virt-manager",
            "remote-viewer",
            "wayvnc",
            "xfreerdp",
            "xfreerdp3",
            "wlfreerdp",
            "gamescope",
            "kylver",
            "foot",
            "org.custom.vm.win11",
        ] {
            assert_eq!(
                policy.classify(excluded, UniversalCopyPasteAction::Copy),
                UniversalCopyPasteDecision::Passthrough,
                "{excluded}"
            );
            assert_eq!(
                policy.classify(excluded, UniversalCopyPasteAction::Paste),
                UniversalCopyPasteDecision::Passthrough,
                "{excluded}"
            );
            assert_eq!(
                policy.classify(excluded, UniversalCopyPasteAction::Cut),
                UniversalCopyPasteDecision::Passthrough,
                "{excluded}"
            );
        }
    }

    #[test]
    fn key_name_mapping_is_case_insensitive_ascii() {
        assert_eq!(
            UniversalCopyPasteAction::from_key_name("c"),
            Some(UniversalCopyPasteAction::Copy)
        );
        assert_eq!(
            UniversalCopyPasteAction::from_key_name("C"),
            Some(UniversalCopyPasteAction::Copy)
        );
        assert_eq!(
            UniversalCopyPasteAction::from_key_name("v"),
            Some(UniversalCopyPasteAction::Paste)
        );
        assert_eq!(
            UniversalCopyPasteAction::from_key_name("x"),
            Some(UniversalCopyPasteAction::Cut)
        );
        assert_eq!(UniversalCopyPasteAction::from_key_name("a"), None);
    }

    #[test]
    fn normalization_trims_and_drops_empty_patterns() {
        let policy = UniversalCopyPastePolicy {
            enabled: true,
            terminals: vec![
                MatchPattern::Exact("  custom-term ".to_owned()),
                MatchPattern::Glob("   ".to_owned()),
            ],
            exclusions: vec![
                MatchPattern::Glob(" remote-* ".to_owned()),
                MatchPattern::Exact(String::new()),
            ],
        }
        .normalized();
        assert_eq!(
            policy.terminals,
            vec![MatchPattern::Exact("custom-term".to_owned())]
        );
        assert_eq!(
            policy.exclusions,
            vec![MatchPattern::Glob("remote-*".to_owned())]
        );
    }
}
