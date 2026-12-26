// SPDX-License-Identifier: MIT

use super::{AppCatalogEntry, EXACT_MATCH_SCORE};

/// Replaces common `app_id` and title delimiters (`.`, `-`, `_`, `/`) with ASCII spaces so
/// queries like `"code oss"` or `"firefox"` match `"code-oss"` and `"org.mozilla.firefox"`.
fn normalize_delimiters(text: &str) -> String {
    text.chars()
        .map(|ch| match ch {
            '.' | '-' | '_' | '/' => ' ',
            other => other,
        })
        .collect()
}

fn app_id_leaf(app_id: &str) -> &str {
    app_id.rsplit(['.', '/']).next().unwrap_or(app_id)
}

fn gap_stats(positions: &[usize]) -> (usize, usize, usize) {
    let mut gaps: usize = 0;
    let mut max_gap: usize = 0;
    let mut consecutive: usize = 0;

    for pair in positions.windows(2) {
        let gap = pair[1].saturating_sub(pair[0] + 1);
        gaps = gaps.saturating_add(gap);
        max_gap = max_gap.max(gap);
        if gap == 0 {
            consecutive += 1;
        }
    }
    (gaps, max_gap, consecutive)
}

fn uninterrupted_span(span: &[char]) -> bool {
    let crossed_punctuation = span
        .iter()
        .any(|c| !c.is_alphanumeric() && !c.is_whitespace());
    let crossed_multi_space = span
        .windows(2)
        .any(|w| w[0].is_whitespace() && w[1].is_whitespace());
    !crossed_punctuation && !crossed_multi_space
}

fn score_subsequence_positions(needle: &[char], hay: &[char], positions: &[usize]) -> i32 {
    let n = needle.len();
    let first_pos = positions[0];
    let last_pos = positions[n - 1];

    let (gaps, max_gap, consecutive) = gap_stats(positions);
    let boundary_hits = positions
        .iter()
        .filter(|&&pos| is_boundary(hay, pos))
        .count();
    let uninterrupted = uninterrupted_span(&hay[first_pos..=last_pos]);

    let mut score: i32 = 310;
    score += (i32::try_from(consecutive).unwrap_or(10) * 35).min(140);
    score += (i32::try_from(boundary_hits).unwrap_or(10) * 35).min(105);
    if first_pos == 0 {
        score += 25;
    }
    // Tight word-initial acronym bonus (e.g. "vsc" -> "Visual Studio Code") when every matched
    // character lands cleanly on a word boundary without spanning across title separators.
    let tight_initials = boundary_hits == n && gaps <= 12 && max_gap <= 6;
    if tight_initials && uninterrupted {
        score += 45;
    }
    score -= (i32::try_from(first_pos).unwrap_or(32) * 4).min(60);
    score -= (i32::try_from(gaps).unwrap_or(64) * 7).min(180);
    score -= (i32::try_from(max_gap).unwrap_or(64) * 5).min(80);
    score -= i32::try_from(hay.len().saturating_sub(n))
        .unwrap_or(64)
        .min(40);

    score.clamp(100, 450)
}

fn is_boundary(hay: &[char], pos: usize) -> bool {
    pos == 0 || hay.get(pos - 1).is_some_and(|c| !c.is_alphanumeric())
}

fn preferred_position(hay: &[char], cursor: usize, target: char) -> Option<usize> {
    let mut first = None;
    for (pos, &ch) in hay.iter().enumerate().skip(cursor) {
        if ch != target {
            continue;
        }
        first.get_or_insert(pos);
        if is_boundary(hay, pos) {
            return Some(pos);
        }
    }
    first
}

fn boundary_score(needle: &[char], hay: &[char]) -> Option<i32> {
    let mut positions = Vec::with_capacity(needle.len());
    let mut cursor = 0;
    for &target in needle {
        let pos = preferred_position(hay, cursor, target)?;
        positions.push(pos);
        cursor = pos + 1;
    }
    Some(score_subsequence_positions(needle, hay, &positions))
}

/// Computes a higher-is-better fuzzy subsequence score in `100..=450` when every non-whitespace
/// character of `query` appears in order inside `candidate` (case-insensitive).
///
/// Requires at least `2` non-whitespace characters in `query` to avoid 1-letter fuzzy noise.
/// Rewards consecutive runs, word-boundary hits, and early starts while penalizing wide gaps.
#[must_use]
pub fn fuzzy_subsequence_score(query: &str, candidate: &str) -> Option<i32> {
    let needle: Vec<char> = query
        .to_lowercase()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    if needle.len() < 2 {
        return None;
    }
    let hay: Vec<char> = candidate.to_lowercase().chars().collect();
    if hay.len() < needle.len() {
        return None;
    }

    // Strategy 1: greedy left-to-right subsequence match (favors tight consecutive runs).
    let mut greedy_pos = Vec::with_capacity(needle.len());
    let mut ni = 0usize;
    for (hi, &ch) in hay.iter().enumerate() {
        if ni < needle.len() && ch == needle[ni] {
            greedy_pos.push(hi);
            ni += 1;
        }
    }
    if greedy_pos.len() != needle.len() {
        return None;
    }
    let mut best = score_subsequence_positions(&needle, &hay, &greedy_pos);

    // Strategy 2: word-boundary-preferred subsequence match (recognizes acronyms such as
    // "vsc" -> "Visual Studio Code" even when an interior character appears earlier).
    if let Some(score) = boundary_score(&needle, &hay) {
        best = best.max(score);
    }
    Some(best)
}

struct NormalizedField {
    raw: String,
    delim: String,
    delim_collapsed: String,
    char_len: usize,
    is_primary: bool,
    is_lead_primary: bool,
}

impl NormalizedField {
    fn from_raw(text: &str, is_primary: bool, is_lead_primary: bool) -> Option<Self> {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return None;
        }
        let raw = trimmed.to_lowercase();
        let delim = normalize_delimiters(&raw);
        let delim_collapsed = delim.split_whitespace().collect::<Vec<_>>().join(" ");
        let char_len = raw.chars().count().max(1);
        Some(Self {
            raw,
            delim,
            delim_collapsed,
            char_len,
            is_primary,
            is_lead_primary,
        })
    }
}

struct Query<'a> {
    lower: &'a str,
    tokens: Vec<&'a str>,
    collapsed: String,
    char_len: usize,
}

impl NormalizedField {
    fn exact(&self, query: &Query<'_>) -> bool {
        self.raw == query.lower
            || self.raw == query.collapsed
            || (!self.delim_collapsed.is_empty() && self.delim_collapsed == query.collapsed)
    }

    fn prefix_score(&self, query: &Query<'_>) -> Option<i32> {
        let is_secondary_exact = !self.is_primary && self.exact(query);
        let matches_prefix = is_secondary_exact
            || self.raw.starts_with(query.lower)
            || self.raw.starts_with(&query.collapsed)
            || self.delim_collapsed.starts_with(&query.collapsed);
        if !matches_prefix {
            return None;
        }
        let ratio = (query.char_len as f32 / self.char_len as f32).clamp(0.0, 1.0);
        let score = if self.is_primary {
            let lead_bonus = if !self.is_lead_primary { 10 } else { 0 };
            (880 + (ratio * 60.0).round() as i32 + lead_bonus).clamp(850, 950)
        } else if is_secondary_exact {
            900
        } else {
            (850 + (ratio * 40.0).round() as i32).clamp(850, 895)
        };
        Some(score)
    }

    fn fuzzy_score(&self, query: &Query<'_>) -> Option<i32> {
        let lower = query.lower;
        let score = fuzzy_subsequence_score(lower, &self.raw)
            .into_iter()
            .chain(fuzzy_subsequence_score(lower, &self.delim))
            .max()?;
        Some(if self.is_primary {
            score
        } else {
            (score - 25).clamp(100, 450)
        })
    }
}

fn word_prefix(tok: &str, f: &NormalizedField) -> bool {
    f.raw.split_whitespace().any(|w| w.starts_with(tok))
        || f.delim.split_whitespace().any(|w| w.starts_with(tok))
}

fn substring_position(tok: &str, f: &NormalizedField) -> Option<usize> {
    let p_raw = f.raw.find(tok);
    let p_delim = f.delim.find(tok);
    match (p_raw, p_delim) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

impl Query<'_> {
    fn word_score(&self, fields: &[NormalizedField]) -> Option<i32> {
        let all_word_prefix = self
            .tokens
            .iter()
            .all(|tok| fields.iter().any(|f| word_prefix(tok, f)));
        if !all_word_prefix {
            return None;
        }
        let all_in_primary = self
            .tokens
            .iter()
            .all(|tok| fields.iter().any(|f| f.is_primary && word_prefix(tok, f)));
        let all_in_lead = self.tokens.iter().all(|tok| {
            fields
                .iter()
                .any(|f| f.is_lead_primary && word_prefix(tok, f))
        });
        let shortest_primary = fields
            .iter()
            .filter(|f| f.is_primary && self.tokens.iter().any(|tok| word_prefix(tok, f)))
            .map(|f| f.char_len)
            .min()
            .unwrap_or(self.char_len);
        let ratio = (self.char_len as f32 / shortest_primary.max(1) as f32).clamp(0.0, 1.0);
        let mut score = 700;
        if all_in_primary {
            score += 75;
        } else {
            score += 20;
        }
        if all_in_lead {
            score += 30;
        }
        score += (ratio * 35.0).round() as i32;
        Some(score.clamp(700, 840))
    }

    fn substring_bonus(&self, fields: &[NormalizedField], all_in_primary: bool) -> i32 {
        let earliest_pos = self
            .tokens
            .iter()
            .filter_map(|tok| {
                fields
                    .iter()
                    .filter(|f| !all_in_primary || f.is_primary)
                    .filter_map(|f| substring_position(tok, f))
                    .min()
            })
            .min()
            .unwrap_or(0);
        (40_i32 - i32::try_from(earliest_pos).unwrap_or(40)).clamp(0, 40)
    }

    fn substring_score(&self, fields: &[NormalizedField]) -> Option<i32> {
        let all_substr = self
            .tokens
            .iter()
            .all(|tok| fields.iter().any(|f| substring_position(tok, f).is_some()));
        if !all_substr {
            return None;
        }
        let in_lead = |tok: &&str| {
            fields
                .iter()
                .any(|f| f.is_lead_primary && substring_position(tok, f).is_some())
        };
        let all_in_lead = self.tokens.iter().all(in_lead);
        let any_in_lead = self.tokens.iter().any(in_lead);
        let all_in_primary = self.tokens.iter().all(|tok| {
            fields
                .iter()
                .any(|f| f.is_primary && substring_position(tok, f).is_some())
        });

        let pos_bonus = self.substring_bonus(fields, all_in_primary);

        let base = if all_in_lead {
            630
        } else if any_in_lead && all_in_primary {
            590
        } else if all_in_primary {
            540
        } else {
            500
        };
        Some((base + pos_bonus).clamp(500, 690))
    }
}

fn normalized_fields(primary_fields: &[&str], secondary_fields: &[&str]) -> Vec<NormalizedField> {
    let mut fields = Vec::with_capacity(primary_fields.len() + secondary_fields.len());
    fields.extend(
        primary_fields
            .iter()
            .enumerate()
            .filter_map(|(idx, f)| NormalizedField::from_raw(f, true, idx == 0)),
    );
    fields.extend(
        secondary_fields
            .iter()
            .filter_map(|f| NormalizedField::from_raw(f, false, false)),
    );
    fields
}

/// Multi-tier fuzzy scorer across a candidate's primary and secondary searchable fields.
///
/// Returns a score in `100..=1000` (higher is better), or `None` when the candidate does not match:
/// - **Exact (`1000`):** Exact match on a primary field (or delimiter-normalized primary field).
/// - **Prefix (`850..=950`):** Field starts with query (bonus for compact length ratio & primary).
/// - **Word-Prefix (`700..=840`):** Every query token is a prefix of a word across fields.
/// - **Substring (`500..=690`):** Every query token appears as a contiguous substring across fields.
/// - **Fuzzy Subsequence (`100..=450`):** Ordered non-whitespace char subsequence (`>= 2` chars).
#[must_use]
pub fn score_fuzzy_candidate(
    query: &str,
    primary_fields: &[&str],
    secondary_fields: &[&str],
) -> Option<i32> {
    let q_lower = query.trim().to_lowercase();
    let tokens: Vec<&str> = q_lower.split_whitespace().collect();
    if tokens.is_empty() {
        return None;
    }
    let collapsed_q = tokens.join(" ");
    let q_char_len = collapsed_q.chars().count().max(1);

    let query = Query {
        lower: &q_lower,
        tokens,
        collapsed: collapsed_q,
        char_len: q_char_len,
    };
    let fields = normalized_fields(primary_fields, secondary_fields);
    if fields.is_empty() {
        return None;
    }
    if fields
        .iter()
        .filter(|f| f.is_primary)
        .any(|f| f.exact(&query))
    {
        return Some(EXACT_MATCH_SCORE);
    }
    fields
        .iter()
        .filter_map(|f| f.prefix_score(&query))
        .max()
        .or_else(|| query.word_score(&fields))
        .or_else(|| query.substring_score(&fields))
        .or_else(|| fields.iter().filter_map(|f| f.fuzzy_score(&query)).max())
}

/// Scores an open window `(title, app_id)` against `query` using the unified multi-tier fuzzy
/// scorer. Returns `None` when `query` is empty/whitespace or does not match.
#[must_use]
pub fn score_overview_window_fuzzy(query: &str, title: &str, app_id: &str) -> Option<i32> {
    let leaf = app_id_leaf(app_id);
    score_fuzzy_candidate(query, &[title, leaf, app_id], &[])
}

/// Scores a desktop [`AppCatalogEntry`] against `query` using the unified multi-tier fuzzy scorer.
#[must_use]
pub fn score_app_catalog_entry(query: &str, entry: &AppCatalogEntry) -> Option<i32> {
    let leaf = app_id_leaf(&entry.app_id);
    let primary = [
        entry.name.as_str(),
        leaf,
        entry.app_id.as_str(),
        entry.exec_basename.as_str(),
    ];
    let mut secondary: Vec<&str> = Vec::with_capacity(1 + entry.keywords.len());
    if !entry.generic_name.is_empty() {
        secondary.push(entry.generic_name.as_str());
    }
    for kw in &entry.keywords {
        if !kw.is_empty() {
            secondary.push(kw.as_str());
        }
    }
    score_fuzzy_candidate(query, &primary, &secondary)
}

/// Returns `true` if a window with `(title, app_id)` matches `query` (an empty or whitespace-only
/// `query` matches every window).
#[must_use]
pub fn match_overview_window(query: &str, title: &str, app_id: &str) -> bool {
    if query.trim().is_empty() {
        return true;
    }
    score_overview_window_fuzzy(query, title, app_id).is_some()
}
