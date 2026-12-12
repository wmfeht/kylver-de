//! Notification delivery policy evaluation: Do Not Disturb, fullscreen quiet, critical bypass,
//! per-app mute lists, and ordered [`NotificationRule`] matching.

use std::collections::BTreeSet;

use super::{NotificationRule, NotificationUrgency, NotificationsConfig};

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

/// Outcome of evaluating delivery rules, DND, fullscreen quiet, and per-app mute lists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RuleDecision {
    /// Drop the notification completely (neither show toast nor append to history).
    pub ignore: bool,
    /// Display a toast card on the overlay surface.
    pub show_toast: bool,
    /// True when delivery was suppressed by DND, fullscreen quiet, or a mute rule.
    pub silenced: bool,
    /// Effective urgency after applying any matching rule's `urgency_override`.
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
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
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

    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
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

fn matches_identifier(key_raw: &str, key_stem: &str, target_raw: &str, target_stem: &str) -> bool {
    if target_stem.is_empty() {
        return false;
    }
    if target_stem.eq_ignore_ascii_case(key_stem) || target_raw.eq_ignore_ascii_case(key_raw) {
        return true;
    }
    if !key_raw.contains(['*', '?']) {
        return false;
    }
    if glob_matches_ci(key_stem, target_stem) {
        return true;
    }
    (key_raw != key_stem || target_raw != target_stem) && glob_matches_ci(key_raw, target_raw)
}

/// Returns `true` if every non-`None` condition on `rule` matches `ctx`.
#[must_use]
pub fn rule_matches(rule: &NotificationRule, ctx: &RuleMatchContext<'_>) -> bool {
    if let Some(ref pat) = rule.app_name
        && !pat.trim().is_empty()
        && !glob_matches_ci(pat, ctx.app_name)
    {
        return false;
    }
    if let Some(ref pat) = rule.desktop_entry
        && !pat.trim().is_empty()
    {
        let Some(entry) = ctx.desktop_entry else {
            return false;
        };
        let pat_raw = pat.trim();
        let pat_stem = strip_desktop_suffix(pat_raw);
        let entry_raw = entry.trim();
        let entry_stem = strip_desktop_suffix(entry_raw);
        if pat_stem.is_empty() || !matches_identifier(pat_raw, pat_stem, entry_raw, entry_stem) {
            return false;
        }
    }
    if let Some(ref pat) = rule.category
        && !pat.trim().is_empty()
    {
        let Some(cat) = ctx.category else {
            return false;
        };
        if !glob_matches_ci(pat, cat) {
            return false;
        }
    }
    if let Some(want_urgency) = rule.urgency
        && ctx.urgency != want_urgency
    {
        return false;
    }
    if let Some(ref needle) = rule.summary_contains
        && !needle.trim().is_empty()
        && !ctx
            .summary
            .to_ascii_lowercase()
            .contains(&needle.trim().to_ascii_lowercase())
    {
        return false;
    }
    true
}

/// Returns `true` when `app_name` or `desktop_entry` matches an entry in `muted_apps` (config or
/// runtime).
#[must_use]
pub fn is_app_muted(
    config: &NotificationsConfig,
    runtime_muted: &BTreeSet<String>,
    app_name: &str,
    desktop_entry: Option<&str>,
) -> bool {
    let app_raw = app_name.trim();
    let app_stem = strip_desktop_suffix(app_raw);
    let de_raw = desktop_entry.map(str::trim);
    let de_stem = de_raw.map(strip_desktop_suffix);

    let matches_key = |entry: &str| {
        let key_raw = entry.trim();
        let key_stem = strip_desktop_suffix(key_raw);
        if key_stem.is_empty() {
            return false;
        }
        if matches_identifier(key_raw, key_stem, app_raw, app_stem) {
            return true;
        }
        if let (Some(de_raw), Some(de_stem)) = (de_raw, de_stem)
            && matches_identifier(key_raw, key_stem, de_raw, de_stem)
        {
            return true;
        }
        false
    };

    config.muted_apps.iter().any(|m| matches_key(m)) || runtime_muted.iter().any(|m| matches_key(m))
}

/// Evaluates ordered [`NotificationRule`]s, per-app mute lists, Do Not Disturb, and fullscreen
/// quiet rules to determine whether an incoming notification should show as a toast, chime, or be
/// silenced/ignored.
#[must_use]
pub fn evaluate_rules(
    config: &NotificationsConfig,
    dnd: bool,
    fullscreen_active: bool,
    runtime_muted: &BTreeSet<String>,
    ctx: &RuleMatchContext<'_>,
) -> RuleDecision {
    let mut effective_urgency = ctx.urgency;
    let mut rule_mute = false;
    let mut rule_bypass_dnd = false;
    let mut timeout_override_ms = None;

    if let Some(matched) = config.rules.iter().find(|r| rule_matches(r, ctx)) {
        if let Some(u) = matched.urgency_override {
            effective_urgency = u;
        }
        if matched.ignore {
            return RuleDecision {
                ignore: true,
                show_toast: false,
                silenced: true,
                effective_urgency,
                timeout_override_ms: matched.timeout_ms,
                suppress_sound: true,
            };
        }
        rule_mute = matched.mute;
        rule_bypass_dnd = matched.bypass_dnd;
        timeout_override_ms = matched.timeout_ms;
    }

    let app_muted = is_app_muted(config, runtime_muted, ctx.app_name, ctx.desktop_entry);
    if rule_mute || app_muted {
        return RuleDecision {
            ignore: true,
            show_toast: false,
            silenced: true,
            effective_urgency,
            timeout_override_ms,
            suppress_sound: true,
        };
    }

    let quiet_active = dnd || (config.quiet_on_fullscreen && fullscreen_active);
    let bypasses_quiet = rule_bypass_dnd
        || (effective_urgency == NotificationUrgency::Critical && config.critical_bypasses_dnd);

    if quiet_active && !bypasses_quiet {
        return RuleDecision {
            ignore: false,
            show_toast: false,
            silenced: true,
            effective_urgency,
            timeout_override_ms,
            suppress_sound: true,
        };
    }

    RuleDecision {
        ignore: false,
        show_toast: true,
        silenced: false,
        effective_urgency,
        timeout_override_ms,
        suppress_sound: false,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;
    use crate::notifications::{IncomingNotification, NotificationService};

    #[test]
    fn strip_desktop_suffix_handles_case_whitespace_and_utf8() {
        assert_eq!(strip_desktop_suffix("foo.desktop"), "foo");
        assert_eq!(strip_desktop_suffix("FOO.DESKTOP"), "FOO");
        assert_eq!(strip_desktop_suffix("  Firefox.DeSkToP  "), "Firefox");
        assert_eq!(
            strip_desktop_suffix("org.mozilla.firefox"),
            "org.mozilla.firefox"
        );
        assert_eq!(strip_desktop_suffix(".desktop"), "");
        assert_eq!(strip_desktop_suffix("  .DESKTOP  "), "");
        assert_eq!(strip_desktop_suffix(""), "");
        assert_eq!(strip_desktop_suffix("   "), "");
        // Multi-byte UTF-8 boundary check where `len - 8` is not a char boundary.
        assert_eq!(strip_desktop_suffix("🦀🦀a"), "🦀🦀a");
        assert_eq!(strip_desktop_suffix("é.desktop"), "é");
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
        assert!(is_app_muted(&cfg, &rt, "Other", Some("foo")));
        assert!(is_app_muted(&cfg, &rt, "Other", Some("foo.desktop")));
        assert!(is_app_muted(&cfg, &rt, "Other", Some("FOO.DESKTOP")));
        assert!(is_app_muted(&cfg, &rt, "Other", Some("  foo.desktop  ")));
        assert!(is_app_muted(&cfg, &rt, "foo", None));
        assert!(is_app_muted(&cfg, &rt, "FOO", None));
        assert!(is_app_muted(&cfg, &rt, "foo.desktop", None));

        // Reverse-DNS and mixed-case keys.
        assert!(is_app_muted(
            &cfg,
            &rt,
            "Browser",
            Some("org.mozilla.firefox")
        ));
        assert!(is_app_muted(
            &cfg,
            &rt,
            "Browser",
            Some("ORG.MOZILLA.FIREFOX.DESKTOP")
        ));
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

        assert!(is_app_muted(&cfg, &rt, "Other", Some("foo.desktop")));
        assert!(is_app_muted(&cfg, &rt, "Other", Some("FOO.DESKTOP")));
        assert!(is_app_muted(&cfg, &rt, "Other", Some("foo")));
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

        assert!(is_app_muted(
            &cfg,
            &rt,
            "Browser",
            Some("org.mozilla.firefox")
        ));
        assert!(is_app_muted(
            &cfg,
            &rt,
            "Browser",
            Some("org.mozilla.thunderbird.DESKTOP")
        ));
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

        assert!(!is_app_muted(&cfg, &rt, "", None));
        assert!(!is_app_muted(&cfg, &rt, "   ", Some("")));
        assert!(!is_app_muted(&cfg, &rt, ".desktop", Some(".desktop")));
        assert!(!is_app_muted(
            &cfg,
            &rt,
            "Firefox",
            Some("org.mozilla.firefox")
        ));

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

        // Bare `.desktop` cannot be added as a runtime mute key.
        assert!(!svc.set_app_muted(".desktop", true));

        // Unmuting via bare stem removes the `.desktop`-suffixed config entry cleanly.
        assert!(svc.set_app_muted("org.mozilla.firefox", false));
        assert!(svc.snapshot().muted_apps.is_empty());

        let allowed = svc.ingest(IncomingNotification {
            app_name: "Browser".to_owned(),
            desktop_entry: Some("org.mozilla.firefox".to_owned()),
            summary: "Tab ready again".to_owned(),
            ..IncomingNotification::default()
        });
        assert!(!allowed.ignored);
        assert!(allowed.shown_toast);
    }
}
