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
        let clean_entry = entry.strip_suffix(".desktop").unwrap_or(entry);
        let clean_pat = pat.strip_suffix(".desktop").unwrap_or(pat);
        if !glob_matches_ci(clean_pat, clean_entry) && !glob_matches_ci(pat, entry) {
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
    let matches_key = |entry: &str| {
        let key = entry.trim().to_ascii_lowercase();
        if key.is_empty() {
            return false;
        }
        let app_lower = app_name.trim().to_ascii_lowercase();
        if !app_lower.is_empty() && (app_lower == key || glob_matches_ci(&key, &app_lower)) {
            return true;
        }
        if let Some(de) = desktop_entry {
            let de_lower = de.trim().to_ascii_lowercase();
            let de_stem = de_lower.strip_suffix(".desktop").unwrap_or(&de_lower);
            if !de_stem.is_empty() && (de_lower == key || de_stem == key) {
                return true;
            }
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
