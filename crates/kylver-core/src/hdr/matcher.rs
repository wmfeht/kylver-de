// SPDX-License-Identifier: MIT

//! Unicode-aware, non-recursive O(N×M) window rule matcher and 6-tier specificity ranking.

use kylver_tokens::hdr::{MatchPattern, WindowHdrMatcher, WindowHdrRule};

/// Target window and output identity evaluated against a [`WindowHdrRule`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WindowMatchInput<'a> {
    /// Wayland `app_id` or X11 class.
    pub app_id: &'a str,
    /// Window title.
    pub title: &'a str,
    /// Wayland connector name of the rendering output (e.g. `"DP-1"`).
    pub output_name: &'a str,
    /// EDID monitor serial string of the rendering output (empty when unknown).
    pub output_serial: &'a str,
}

/// Specificity ranking tuple for a matching Tier 2 rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct RuleMatchRank {
    /// Tier 1..=6 matching specificity (6 = `Exact(app_id) + Exact(title)`).
    pub tier: u8,
    /// Whether the rule matched via explicit `output_serial` or `output_name` scope.
    pub output_scoped: bool,
    /// Rule index in `hdr.toml` order (later index breaks ties).
    pub index: usize,
}

/// Evaluates whether an enabled [`WindowHdrRule`] matches `input`, returning its specificity rank
/// (with `index = 0` when invoked standalone).
#[must_use]
pub fn match_rule(rule: &WindowHdrRule, input: WindowMatchInput<'_>) -> Option<RuleMatchRank> {
    if !rule.enabled {
        return None;
    }
    match_matcher(&rule.matcher, input)
}

/// Evaluates a [`WindowHdrMatcher`] against `input` regardless of a rule's `enabled` flag.
#[must_use]
pub fn match_matcher(
    matcher: &WindowHdrMatcher,
    input: WindowMatchInput<'_>,
) -> Option<RuleMatchRank> {
    let output_scoped = match_output_scope(matcher, input.output_name, input.output_serial)?;
    if !match_pattern(&matcher.app_id, input.app_id) {
        return None;
    }
    if let Some(ref title_pattern) = matcher.title
        && !match_pattern(title_pattern, input.title)
    {
        return None;
    }
    Some(RuleMatchRank {
        tier: matcher.specificity_tier(),
        output_scoped,
        index: 0,
    })
}

/// Selects the single highest-specificity enabled rule matching `input`.
#[must_use]
pub fn find_winning_rule<'a>(
    rules: &'a [WindowHdrRule],
    input: WindowMatchInput<'_>,
) -> Option<(usize, &'a WindowHdrRule, RuleMatchRank)> {
    let mut best: Option<(usize, &'a WindowHdrRule, RuleMatchRank)> = None;
    for (index, rule) in rules.iter().enumerate() {
        let Some(mut rank) = match_rule(rule, input) else {
            continue;
        };
        rank.index = index;
        if best.is_none_or(|(_, _, prev_rank)| rank > prev_rank) {
            best = Some((index, rule, rank));
        }
    }
    best
}

/// Serial-first output matching helper shared by rules and output stores.
///
/// When `output_serial` is present and non-empty, matches strictly by trimmed serial (rejecting
/// empty or conflicting display serials). Falls back to `output_name` only when `output_serial`
/// is `None` or empty/whitespace.
#[must_use]
pub fn output_scope_matches(
    rule_serial: Option<&str>,
    rule_name: Option<&str>,
    display_name: &str,
    display_serial: &str,
) -> Option<bool> {
    let serial = rule_serial.map(str::trim).filter(|s| !s.is_empty());
    let name = rule_name.map(str::trim).filter(|s| !s.is_empty());
    if serial.is_none() && name.is_none() {
        return Some(false);
    }
    let identity = kylver_tokens::MonitorIdentity {
        serial: display_serial.trim().to_owned(),
        connector_name: display_name.trim().to_owned(),
        edid_valid: !display_serial.trim().is_empty(),
        ..kylver_tokens::MonitorIdentity::default()
    };
    let selector = kylver_tokens::MonitorSelector {
        serial: serial.map(str::to_owned),
        connector_name: if serial.is_none() {
            name.map(str::to_owned)
        } else {
            None
        },
        ..kylver_tokens::MonitorSelector::default()
    };
    crate::monitor_identity::monitor_selector_matches(&selector, &identity, None).then_some(true)
}

fn match_output_scope(
    matcher: &WindowHdrMatcher,
    display_name: &str,
    display_serial: &str,
) -> Option<bool> {
    output_scope_matches(
        matcher.output_serial.as_deref(),
        matcher.output_name.as_deref(),
        display_name,
        display_serial,
    )
}

/// Matches a [`MatchPattern`] case-insensitively (Unicode `to_lowercase()`) against `candidate`.
#[must_use]
pub fn match_pattern(pattern: &MatchPattern, candidate: &str) -> bool {
    let lowered_pattern = pattern.as_str().to_lowercase();
    let lowered_text = candidate.to_lowercase();
    match pattern {
        MatchPattern::Exact(_) => lowered_pattern == lowered_text,
        MatchPattern::Glob(_) => glob_match_unicode(&lowered_pattern, &lowered_text),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GlobToken {
    AnySeq,
    AnyChar,
    Literal(char),
}

fn parse_glob_tokens(pattern: &str) -> Vec<GlobToken> {
    let mut tokens = Vec::with_capacity(pattern.len());
    let mut chars = pattern.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '*' => {
                // Collapse consecutive wildcards without changing match semantics.
                if !matches!(tokens.last(), Some(GlobToken::AnySeq)) {
                    tokens.push(GlobToken::AnySeq);
                }
            }
            '?' => tokens.push(GlobToken::AnyChar),
            '\\' => {
                let escaped = chars.next().unwrap_or('\\');
                tokens.push(GlobToken::Literal(escaped));
            }
            other => tokens.push(GlobToken::Literal(other)),
        }
    }
    tokens
}

/// Anchored, non-recursive O(N×M) DP glob matcher over Unicode scalar values supporting `*`, `?`,
/// and backslash escapes (`\*`, `\?`, `\\`).
#[must_use]
pub fn glob_match_unicode(pattern: &str, text: &str) -> bool {
    let tokens = parse_glob_tokens(pattern);
    let chars: Vec<char> = text.chars().collect();
    let t_len = chars.len();
    let mut prev = vec![false; t_len + 1];
    let mut curr = vec![false; t_len + 1];
    prev[0] = true;

    for token in tokens {
        curr.fill(false);
        match token {
            GlobToken::AnySeq => {
                let mut seen = false;
                for i in 0..=t_len {
                    seen |= prev[i];
                    curr[i] = seen;
                }
            }
            GlobToken::AnyChar => {
                curr[1..].copy_from_slice(&prev[..t_len]);
            }
            GlobToken::Literal(expected) => {
                for i in 1..=t_len {
                    curr[i] = prev[i - 1] && chars[i - 1] == expected;
                }
            }
        }
        std::mem::swap(&mut prev, &mut curr);
    }

    prev[t_len]
}
