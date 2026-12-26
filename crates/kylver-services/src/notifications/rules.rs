// SPDX-License-Identifier: MIT

//! Notification delivery policy evaluation: Do Not Disturb, fullscreen quiet, critical bypass,
//! per-app mute lists, and ordered [`NotificationRule`] matching.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use super::{NotificationRule, NotificationUrgency, NotificationsConfig};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SuppressionReason {
    DoNotDisturb,
    FullscreenQuiet,
    AppMuted,
    RuleMuted,
    RuleIgnored,
}

/// Metadata extracted from an incoming notification for rule evaluation.
#[derive(Clone, Copy, Debug)]
pub struct RuleMatchContext<'a> {
    /// Sender application name.
    pub app_name: &'a str,
    /// Optional `desktop-entry` hint.
    pub desktop_entry: Option<&'a str>,
    /// Optional Freedesktop `category` hint.
    pub category: Option<&'a str>,
    /// Incoming notification urgency.
    pub urgency: NotificationUrgency,
    /// Notification summary headline.
    pub summary: &'a str,
}

impl RuleMatchContext<'_> {
    pub(super) fn first_match<'a>(
        &self,
        config: &'a NotificationsConfig,
    ) -> Option<&'a NotificationRule> {
        config.rules.iter().find(|rule| rule_matches(rule, self))
    }
}

/// Outcome of evaluating delivery rules, DND, fullscreen quiet, and per-app mute lists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RuleDecision {
    /// Drop the notification completely (neither show toast nor append to history).
    pub ignore: bool,
    pub show_toast: bool,
    pub silenced: bool,
    pub suppression: Option<SuppressionReason>,
    pub effective_urgency: NotificationUrgency,
    /// Optional explicit timeout override from a matching rule (`Some(0)` = never expire).
    pub timeout_override_ms: Option<u32>,
    /// True when alert chime playback should be suppressed.
    pub suppress_sound: bool,
}

/// Case-insensitive wildcard matcher supporting `*` (zero or more chars) and `?` (single char)
/// in linear worst-case time without recursion or regex backtracking.
#[must_use]
pub fn glob_matches_ci(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.trim().to_ascii_lowercase().chars().collect();
    let t: Vec<char> = text.trim().to_ascii_lowercase().chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut star_ti: usize = 0;

    while ti < t.len() {
        if p.get(pi).is_some_and(|&ch| ch == '?' || ch == t[ti]) {
            pi += 1;
            ti += 1;
        } else if p.get(pi) == Some(&'*') {
            star_pi = Some(pi);
            pi += 1;
            star_ti = ti;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }

    p[pi..].iter().all(|&ch| ch == '*')
}

/// Trims surrounding whitespace and strips a single trailing `.desktop` suffix
/// (ASCII case-insensitively), trimming any residual whitespace on the stem.
#[must_use]
pub(super) fn strip_desktop_suffix(raw: &str) -> &str {
    let trimmed = raw.trim();
    const SUFFIX: &str = ".desktop";
    if trimmed.len() >= SUFFIX.len() {
        let split_at = trimmed.len() - SUFFIX.len();
        if trimmed.is_char_boundary(split_at) && trimmed[split_at..].eq_ignore_ascii_case(SUFFIX) {
            return trimmed[..split_at].trim();
        }
    }
    trimmed
}

struct Identifier<'a> {
    raw: &'a str,
    stem: &'a str,
}

impl<'a> Identifier<'a> {
    fn new(value: &'a str) -> Self {
        let raw = value.trim();
        Self {
            raw,
            stem: strip_desktop_suffix(raw),
        }
    }

    fn matches(&self, target: &Self) -> bool {
        if self.stem.is_empty() || target.stem.is_empty() {
            return false;
        }
        target.stem.eq_ignore_ascii_case(self.stem)
            || target.raw.eq_ignore_ascii_case(self.raw)
            || self.matches_glob(target)
    }

    fn matches_glob(&self, target: &Self) -> bool {
        if !self.raw.contains(['*', '?']) {
            return false;
        }
        glob_matches_ci(self.stem, target.stem)
            || ((self.raw != self.stem || target.raw != target.stem)
                && glob_matches_ci(self.raw, target.raw))
    }
}

fn pattern(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|s| !s.is_empty())
}

/// Returns `true` if every non-`None` condition on `rule` matches `ctx`.
#[must_use]
pub fn rule_matches(rule: &NotificationRule, ctx: &RuleMatchContext<'_>) -> bool {
    pattern(rule.app_name.as_deref()).is_none_or(|pat| glob_matches_ci(pat, ctx.app_name))
        && pattern(rule.desktop_entry.as_deref()).is_none_or(|pat| {
            ctx.desktop_entry
                .is_some_and(|entry| Identifier::new(pat).matches(&Identifier::new(entry)))
        })
        && pattern(rule.category.as_deref())
            .is_none_or(|pat| ctx.category.is_some_and(|cat| glob_matches_ci(pat, cat)))
        && rule.urgency.is_none_or(|urgency| ctx.urgency == urgency)
        && pattern(rule.summary_contains.as_deref()).is_none_or(|needle| {
            ctx.summary
                .to_ascii_lowercase()
                .contains(&needle.to_ascii_lowercase())
        })
}

/// Configured mute patterns support globs. Runtime names come from senders
/// and match literally after the same case and `.desktop` normalization.
#[must_use]
pub fn is_app_muted(
    config: &NotificationsConfig,
    runtime_muted: &BTreeSet<String>,
    app_name: &str,
    desktop_entry: Option<&str>,
) -> bool {
    let app = Identifier::new(app_name);
    let desktop = desktop_entry.map(Identifier::new);

    let configured = config.muted_apps.iter().any(|entry| {
        let key = Identifier::new(entry);
        key.matches(&app) || desktop.as_ref().is_some_and(|de| key.matches(de))
    });
    configured
        || runtime_muted.iter().any(|entry| {
            let stem = strip_desktop_suffix(entry);
            !stem.is_empty()
                && (stem.eq_ignore_ascii_case(app.stem)
                    || desktop
                        .as_ref()
                        .is_some_and(|de| stem.eq_ignore_ascii_case(de.stem)))
        })
}

fn bypasses_quiet(
    config: &NotificationsConfig,
    matched: Option<&NotificationRule>,
    urgency: NotificationUrgency,
) -> bool {
    matched.is_some_and(|r| r.bypass_dnd)
        || (urgency == NotificationUrgency::Critical && config.critical_bypasses_dnd)
}

fn ignored(
    effective_urgency: NotificationUrgency,
    timeout_override_ms: Option<u32>,
    suppression: SuppressionReason,
) -> RuleDecision {
    RuleDecision {
        ignore: true,
        show_toast: false,
        silenced: true,
        suppression: Some(suppression),
        effective_urgency,
        timeout_override_ms,
        suppress_sound: true,
    }
}

fn quiet_suppression(silenced: bool, dnd: bool) -> Option<SuppressionReason> {
    if !silenced {
        None
    } else if dnd {
        Some(SuppressionReason::DoNotDisturb)
    } else {
        Some(SuppressionReason::FullscreenQuiet)
    }
}

#[must_use]
pub fn evaluate_rules(
    config: &NotificationsConfig,
    dnd: bool,
    fullscreen_active: bool,
    runtime_muted: &BTreeSet<String>,
    ctx: &RuleMatchContext<'_>,
) -> RuleDecision {
    let matched = ctx.first_match(config);
    let effective_urgency = matched
        .and_then(|r| r.urgency_override)
        .unwrap_or(ctx.urgency);
    let timeout_override_ms = matched.and_then(|r| r.timeout_ms);
    if matched.is_some_and(|r| r.ignore) {
        return ignored(
            effective_urgency,
            timeout_override_ms,
            SuppressionReason::RuleIgnored,
        );
    }

    if matched.is_some_and(|r| r.mute) {
        return ignored(
            effective_urgency,
            timeout_override_ms,
            SuppressionReason::RuleMuted,
        );
    }
    if is_app_muted(config, runtime_muted, ctx.app_name, ctx.desktop_entry) {
        return ignored(
            effective_urgency,
            timeout_override_ms,
            SuppressionReason::AppMuted,
        );
    }

    let quiet_active = dnd || (config.quiet_on_fullscreen && fullscreen_active);
    let silenced = quiet_active && !bypasses_quiet(config, matched, effective_urgency);
    RuleDecision {
        ignore: false,
        show_toast: !silenced,
        silenced,
        suppression: quiet_suppression(silenced, dnd),
        effective_urgency,
        timeout_override_ms,
        suppress_sound: silenced,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;
    use crate::notifications::{IncomingNotification, NotificationService};

    #[test]
    fn strip_desktop_suffix_handles_case_whitespace_and_utf8() {
        for (input, expected) in [
            ("foo.desktop", "foo"),
            ("FOO.DESKTOP", "FOO"),
            ("  Firefox.DeSkToP  ", "Firefox"),
            ("org.mozilla.firefox", "org.mozilla.firefox"),
            (".desktop", ""),
            ("  .DESKTOP  ", ""),
            ("", ""),
            ("   ", ""),
            // `len - 8` is not a char boundary.
            ("🦀🦀a", "🦀🦀a"),
            ("é.desktop", "é"),
        ] {
            assert_eq!(strip_desktop_suffix(input), expected, "{input:?}");
        }
    }

    #[test]
    fn is_app_muted_strips_desktop_suffix_from_mute_key() {
        let cfg = NotificationsConfig {
            muted_apps: vec![
                "foo.desktop".to_owned(),
                "org.mozilla.firefox.desktop".to_owned(),
                "Firefox.desktop".to_owned(),
            ],
            ..NotificationsConfig::default()
        };
        let rt = BTreeSet::new();

        // Mute key "foo.desktop" matches bare desktop_entry, suffixed, uppercase, and app_name.
        for entry in ["foo", "foo.desktop", "FOO.DESKTOP", "  foo.desktop  "] {
            assert!(is_app_muted(&cfg, &rt, "Other", Some(entry)), "{entry:?}");
        }
        for app in ["foo", "FOO", "foo.desktop"] {
            assert!(is_app_muted(&cfg, &rt, app, None), "{app}");
        }

        // Reverse-DNS and mixed-case keys.
        for entry in ["org.mozilla.firefox", "ORG.MOZILLA.FIREFOX.DESKTOP"] {
            assert!(is_app_muted(&cfg, &rt, "Browser", Some(entry)), "{entry}");
        }
        assert!(is_app_muted(&cfg, &rt, "firefox", None));

        // Non-matching apps stay unmuted.
        assert!(!is_app_muted(&cfg, &rt, "bar", Some("bar.desktop")));
        assert!(!is_app_muted(
            &cfg,
            &rt,
            "Chromium",
            Some("org.chromium.Chromium")
        ));
    }

    #[test]
    fn is_app_muted_bare_key_matches_suffixed_desktop_entry_and_app_name() {
        let cfg = NotificationsConfig {
            muted_apps: vec!["foo".to_owned()],
            ..NotificationsConfig::default()
        };
        let rt = BTreeSet::new();

        for entry in ["foo.desktop", "FOO.DESKTOP", "foo"] {
            assert!(is_app_muted(&cfg, &rt, "Other", Some(entry)), "{entry}");
        }
        assert!(is_app_muted(&cfg, &rt, "foo", None));
        assert!(is_app_muted(&cfg, &rt, "foo.desktop", None));
        assert!(!is_app_muted(&cfg, &rt, "foobar", Some("foobar.desktop")));

        // Runtime mute set also strips `.desktop` symmetrically.
        let empty_cfg = NotificationsConfig::default();
        let rt_suffixed = BTreeSet::from(["org.mozilla.firefox.desktop".to_owned()]);
        assert!(is_app_muted(
            &empty_cfg,
            &rt_suffixed,
            "Browser",
            Some("org.mozilla.firefox")
        ));
        assert!(is_app_muted(
            &empty_cfg,
            &rt_suffixed,
            "org.mozilla.firefox",
            None
        ));
    }

    #[test]
    fn is_app_muted_supports_globs_with_desktop_suffix() {
        let cfg = NotificationsConfig {
            muted_apps: vec!["org.mozilla.*.desktop".to_owned(), "chat.*".to_owned()],
            ..NotificationsConfig::default()
        };
        let rt = BTreeSet::new();

        for entry in ["org.mozilla.firefox", "org.mozilla.thunderbird.DESKTOP"] {
            assert!(is_app_muted(&cfg, &rt, "Browser", Some(entry)), "{entry}");
        }
        assert!(is_app_muted(&cfg, &rt, "Other", Some("chat.desktop")));
        assert!(!is_app_muted(&cfg, &rt, "Other", Some("org.gnome.Files")));
    }

    #[test]
    fn is_app_muted_empty_or_bare_desktop_suffix_never_mutes() {
        let cfg = NotificationsConfig {
            muted_apps: vec![
                "".to_owned(),
                "   ".to_owned(),
                ".desktop".to_owned(),
                "  .DESKTOP  ".to_owned(),
            ],
            ..NotificationsConfig::default()
        };
        let rt = BTreeSet::from([".desktop".to_owned(), "   ".to_owned()]);

        for (app, entry) in [
            ("", None),
            ("   ", Some("")),
            (".desktop", Some(".desktop")),
            ("Firefox", Some("org.mozilla.firefox")),
        ] {
            assert!(!is_app_muted(&cfg, &rt, app, entry), "{app:?} {entry:?}");
        }

        // Even a wildcard mute key must not match empty / bare `.desktop` targets.
        let wild_cfg = NotificationsConfig {
            muted_apps: vec!["*".to_owned()],
            ..NotificationsConfig::default()
        };
        assert!(!is_app_muted(&wild_cfg, &BTreeSet::new(), "", None));
        assert!(!is_app_muted(
            &wild_cfg,
            &BTreeSet::new(),
            ".desktop",
            Some(".desktop")
        ));
    }

    #[test]
    fn rule_matches_normalizes_desktop_entry_symmetrically() {
        let ctx_bare = RuleMatchContext {
            app_name: "Firefox",
            desktop_entry: Some("org.mozilla.firefox"),
            category: None,
            urgency: NotificationUrgency::Normal,
            summary: "Hello",
        };
        let ctx_upper = RuleMatchContext {
            desktop_entry: Some("ORG.MOZILLA.FIREFOX.DESKTOP "),
            ..ctx_bare
        };
        let ctx_empty_stem = RuleMatchContext {
            desktop_entry: Some(".desktop"),
            ..ctx_bare
        };

        let rule_suffixed = NotificationRule {
            desktop_entry: Some("org.mozilla.firefox.DESKTOP".to_owned()),
            ..NotificationRule::default()
        };
        assert!(rule_matches(&rule_suffixed, &ctx_bare));
        assert!(rule_matches(&rule_suffixed, &ctx_upper));
        assert!(!rule_matches(&rule_suffixed, &ctx_empty_stem));

        let rule_bare = NotificationRule {
            desktop_entry: Some("org.mozilla.firefox".to_owned()),
            ..NotificationRule::default()
        };
        assert!(rule_matches(&rule_bare, &ctx_bare));
        assert!(rule_matches(&rule_bare, &ctx_upper));

        // Bare `.desktop` rule filter must not match empty or `.desktop` entries.
        let rule_only_suffix = NotificationRule {
            desktop_entry: Some(".desktop".to_owned()),
            ..NotificationRule::default()
        };
        assert!(!rule_matches(&rule_only_suffix, &ctx_bare));
        assert!(!rule_matches(&rule_only_suffix, &ctx_empty_stem));
        assert!(!rule_matches(
            &rule_only_suffix,
            &RuleMatchContext {
                desktop_entry: Some(""),
                ..ctx_bare
            }
        ));

        // Wildcard rule filter must not match empty stem.
        let rule_wildcard = NotificationRule {
            desktop_entry: Some("*".to_owned()),
            ..NotificationRule::default()
        };
        assert!(rule_matches(&rule_wildcard, &ctx_bare));
        assert!(!rule_matches(&rule_wildcard, &ctx_empty_stem));
    }

    fn unmute_firefox(svc: &NotificationService) {
        // Bare `.desktop` cannot be added as a runtime mute key.
        assert!(!svc.set_app_muted(".desktop", true));
        // Unmuting via bare stem removes the `.desktop`-suffixed config entry cleanly.
        assert!(svc.set_app_muted("org.mozilla.firefox", false));
        assert!(svc.snapshot().muted_apps.is_empty());
    }

    #[test]
    fn service_mutes_and_unmutes_across_desktop_suffix_variants() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cfg = NotificationsConfig {
            muted_apps: vec!["org.mozilla.firefox.desktop".to_owned()],
            ..NotificationsConfig::default()
        };

        let svc = NotificationService::offline(cfg, dir.path());

        // Notification with bare desktop_entry is muted by `.desktop`-suffixed config entry.
        let muted = svc.ingest(IncomingNotification {
            app_name: "Browser".to_owned(),
            desktop_entry: Some("org.mozilla.firefox".to_owned()),
            summary: "Tab ready".to_owned(),
            ..IncomingNotification::default()
        });
        assert!(muted.ignored);

        unmute_firefox(&svc);

        let allowed = svc.ingest(IncomingNotification {
            app_name: "Browser".to_owned(),
            desktop_entry: Some("org.mozilla.firefox".to_owned()),
            summary: "Tab ready again".to_owned(),
            ..IncomingNotification::default()
        });
        assert!(!allowed.ignored);
        assert!(allowed.shown_toast);
        assert_eq!(allowed.suppression, None);
    }

    #[test]
    fn send_test_with_outcome_reports_each_suppression_policy() {
        let dir = tempfile::tempdir().expect("tempdir");

        let normal = NotificationService::offline(NotificationsConfig::default(), dir.path());
        let ok = normal.send_test_with_outcome();
        assert!(!ok.ignored);
        assert!(ok.shown_toast);
        assert_eq!(ok.suppression, None);

        normal.set_dnd(true);
        let dnd = normal.send_test_with_outcome();
        assert!(!dnd.ignored);
        assert!(!dnd.shown_toast);
        assert_eq!(dnd.suppression, Some(SuppressionReason::DoNotDisturb));

        normal.set_dnd(false);
        normal.set_fullscreen_active(true);
        let fs = normal.send_test_with_outcome();
        assert!(!fs.ignored);
        assert!(!fs.shown_toast);
        assert_eq!(fs.suppression, Some(SuppressionReason::FullscreenQuiet));

        let app_muted_cfg = NotificationsConfig {
            muted_apps: vec!["Kylver".to_owned()],
            ..NotificationsConfig::default()
        };
        let app_muted = NotificationService::offline(app_muted_cfg, dir.path());
        let muted = app_muted.send_test_with_outcome();
        assert!(muted.ignored);
        assert!(!muted.shown_toast);
        assert_eq!(muted.suppression, Some(SuppressionReason::AppMuted));

        let rule_muted_cfg = NotificationsConfig {
            rules: vec![NotificationRule {
                desktop_entry: Some("kylver".to_owned()),
                mute: true,
                ..NotificationRule::default()
            }],
            ..NotificationsConfig::default()
        };
        let rule_muted = NotificationService::offline(rule_muted_cfg, dir.path());
        let rm = rule_muted.send_test_with_outcome();
        assert!(rm.ignored);
        assert!(!rm.shown_toast);
        assert_eq!(rm.suppression, Some(SuppressionReason::RuleMuted));

        let rule_ignored_cfg = NotificationsConfig {
            rules: vec![NotificationRule {
                desktop_entry: Some("kylver".to_owned()),
                ignore: true,
                ..NotificationRule::default()
            }],
            ..NotificationsConfig::default()
        };
        let rule_ignored = NotificationService::offline(rule_ignored_cfg, dir.path());
        let ri = rule_ignored.send_test_with_outcome();
        assert!(ri.ignored);
        assert!(!ri.shown_toast);
        assert_eq!(ri.suppression, Some(SuppressionReason::RuleIgnored));
    }
}
