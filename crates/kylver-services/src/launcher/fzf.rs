// SPDX-License-Identifier: MIT

use std::cmp::Ordering;

pub const SCORE_MATCH: i32 = 16;
pub const SCORE_GAP_START: i32 = -3;
pub const SCORE_GAP_EXTENSION: i32 = -1;
pub const BONUS_BOUNDARY: i32 = SCORE_MATCH / 2;
pub const BONUS_NON_WORD: i32 = SCORE_MATCH / 2;
pub const BONUS_CAMEL_123: i32 = BONUS_BOUNDARY + SCORE_GAP_EXTENSION;
pub const BONUS_CONSECUTIVE: i32 = -(SCORE_GAP_START + SCORE_GAP_EXTENSION);
pub const BONUS_FIRST_CHAR_MULTIPLIER: i32 = 2;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FzfMatch {
    pub score: i32,
    pub positions: Vec<usize>,
}

impl FzfMatch {
    #[must_use]
    pub fn byte_ranges(&self, text: &str) -> Vec<(usize, usize)> {
        if self.positions.is_empty() {
            return Vec::new();
        }
        let char_offsets: Vec<(usize, usize)> = text
            .char_indices()
            .map(|(start, ch)| (start, start + ch.len_utf8()))
            .collect();
        let mut ranges: Vec<(usize, usize)> = Vec::new();
        for &pos in &self.positions {
            let Some(&(start, end)) = char_offsets.get(pos) else {
                continue;
            };
            if let Some(last) = ranges.last_mut()
                && last.1 == start
            {
                last.1 = end;
                continue;
            }
            ranges.push((start, end));
        }
        ranges
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CharClass {
    White,
    Delimiter,
    NonWord,
    Lower,
    Upper,
    Digit,
}

fn char_class(ch: char) -> CharClass {
    if ch.is_whitespace() {
        CharClass::White
    } else if matches!(ch, '/' | ',' | ':' | ';' | '|' | '-' | '_' | '.') {
        CharClass::Delimiter
    } else if ch.is_lowercase() {
        CharClass::Lower
    } else if ch.is_uppercase() {
        CharClass::Upper
    } else if ch.is_ascii_digit() || ch.is_numeric() {
        CharClass::Digit
    } else {
        CharClass::NonWord
    }
}

fn boundary_bonus(prev: CharClass, curr: CharClass) -> i32 {
    if matches!(curr, CharClass::White) {
        return 0;
    }
    match (prev, curr) {
        (CharClass::White | CharClass::Delimiter, _) => BONUS_BOUNDARY,
        (CharClass::NonWord, _) => BONUS_NON_WORD,
        (CharClass::Lower, CharClass::Upper) => BONUS_CAMEL_123,
        (prev, CharClass::Digit) if !matches!(prev, CharClass::Digit) => BONUS_CAMEL_123,
        _ => 0,
    }
}

fn fold_lower(chars: &[char]) -> Vec<char> {
    let mut out = Vec::with_capacity(chars.len());
    for &ch in chars {
        let mut lower = ch.to_lowercase();
        out.push(lower.next().unwrap_or(ch));
    }
    out
}

fn build_bonuses(text: &[char]) -> Vec<i32> {
    let mut bonuses = Vec::with_capacity(text.len());
    let mut prev = CharClass::White;
    for &ch in text {
        let curr = char_class(ch);
        bonuses.push(boundary_bonus(prev, curr));
        prev = curr;
    }
    bonuses
}

fn find_bounds(text: &[char], pattern: &[char]) -> Option<(usize, usize)> {
    let mut pi = 0usize;
    let mut first = 0usize;
    for (ti, &ch) in text.iter().enumerate() {
        if ch == pattern[pi] {
            if pi == 0 {
                first = ti;
            }
            pi += 1;
            if pi == pattern.len() {
                return Some((first, ti));
            }
        }
    }
    None
}

fn compute_single_bonus(bonuses: &[i32], idx: usize, pi: usize, prev_matched: bool) -> i32 {
    let b = bonuses[idx];
    if pi == 0 {
        b * BONUS_FIRST_CHAR_MULTIPLIER
    } else if prev_matched {
        BONUS_CONSECUTIVE.max(b)
    } else {
        b
    }
}

#[must_use]
pub fn fzf_score_token(pattern: &str, text: &str) -> Option<FzfMatch> {
    let pat_raw: Vec<char> = pattern.chars().collect();
    if pat_raw.is_empty() {
        return None;
    }
    let text_raw: Vec<char> = text.chars().collect();
    if text_raw.is_empty() || pat_raw.len() > text_raw.len() {
        return None;
    }
    let pat = fold_lower(&pat_raw);
    let hay = fold_lower(&text_raw);
    let (first, _last) = find_bounds(&hay, &pat)?;
    let bonuses = build_bonuses(&text_raw);

    if pat.len() == 1 {
        return Some(best_single_char(&hay, pat[0], &bonuses, first));
    }
    Some(dp_match(&hay, &pat, &bonuses, first))
}

fn best_single_char(hay: &[char], target: char, bonuses: &[i32], first: usize) -> FzfMatch {
    let mut best_idx = first;
    let mut best_score = i32::MIN;
    for (i, &ch) in hay.iter().enumerate().skip(first) {
        if ch != target {
            continue;
        }
        let s = SCORE_MATCH + bonuses[i] * BONUS_FIRST_CHAR_MULTIPLIER;
        if s > best_score {
            best_score = s;
            best_idx = i;
        }
    }
    FzfMatch {
        score: best_score,
        positions: vec![best_idx],
    }
}

struct DpGrid {
    width: usize,
    m: usize,
    h: Vec<i32>,
    c: Vec<i32>,
    consec_from_c: Vec<bool>,
}

struct DpInput<'a> {
    hay: &'a [char],
    pat: &'a [char],
    bonuses: &'a [i32],
    start: usize,
}

impl DpGrid {
    fn new(m: usize, width: usize) -> Self {
        let len = m * width;
        Self {
            width,
            m,
            h: vec![i32::MIN / 4; len],
            c: vec![i32::MIN / 4; len],
            consec_from_c: vec![false; len],
        }
    }

    fn idx(&self, row: usize, col: usize) -> usize {
        row * self.width + col
    }

    fn fill_first_row(&mut self, input: &DpInput<'_>) {
        let neg_inf = i32::MIN / 4;
        let pat0 = input.pat[0];
        let mut in_gap = false;
        let mut left = neg_inf;
        for col in 0..self.width {
            let ti = input.start + col;
            let cell = self.idx(0, col);
            let cur_c = if input.hay[ti] == pat0 {
                SCORE_MATCH + input.bonuses[ti] * BONUS_FIRST_CHAR_MULTIPLIER
            } else {
                neg_inf
            };
            self.c[cell] = cur_c;
            let gap = if in_gap {
                SCORE_GAP_EXTENSION
            } else {
                SCORE_GAP_START
            };
            let gap_score = if left > neg_inf { left + gap } else { neg_inf };
            in_gap = cur_c < gap_score;
            left = cur_c.max(gap_score);
            self.h[cell] = left;
        }
    }

    fn match_cell_score(&self, row: usize, col: usize, input: &DpInput<'_>) -> (i32, bool) {
        let ti = input.start + col;
        if input.hay[ti] != input.pat[row] {
            return (i32::MIN / 4, false);
        }
        let prev = self.idx(row - 1, col - 1);
        let from_gap = self.h[prev] + SCORE_MATCH + input.bonuses[ti];
        let from_consec =
            self.c[prev] + SCORE_MATCH + compute_single_bonus(input.bonuses, ti, row, true);
        if from_consec >= from_gap {
            (from_consec, true)
        } else {
            (from_gap, false)
        }
    }

    fn fill_row(&mut self, row: usize, input: &DpInput<'_>) {
        let mut in_gap = false;
        let mut left = i32::MIN / 4;
        for col in row..self.width {
            let cell = self.idx(row, col);
            let (cur_c, took_consec) = self.match_cell_score(row, col, input);
            self.c[cell] = cur_c;
            self.consec_from_c[cell] = took_consec;
            let gap = if in_gap {
                SCORE_GAP_EXTENSION
            } else {
                SCORE_GAP_START
            };
            let gap_score = left + gap;
            in_gap = cur_c < gap_score;
            left = cur_c.max(gap_score);
            self.h[cell] = left;
        }
    }

    fn best_end_col(&self, last_row: usize) -> (i32, usize) {
        let mut best_col = last_row;
        let mut best_score = i32::MIN / 4;
        for col in last_row..self.width {
            let s = self.c[self.idx(last_row, col)];
            if s > best_score {
                best_score = s;
                best_col = col;
            }
        }
        (best_score, best_col)
    }

    fn skip_gap_cols(&self, row: usize, mut col: usize) -> usize {
        while col > row && self.c[self.idx(row, col)] < self.h[self.idx(row, col)] {
            col -= 1;
        }
        col
    }

    fn backtrack(&self, start: usize) -> (i32, Vec<usize>) {
        let last_row = self.m - 1;
        let (best_score, mut col) = self.best_end_col(last_row);
        let mut positions = Vec::with_capacity(self.m);
        let mut row = last_row;
        loop {
            positions.push(start + col);
            if row == 0 {
                break;
            }
            let took_consec = self.consec_from_c[self.idx(row, col)];
            row -= 1;
            col -= 1;
            if !took_consec {
                col = self.skip_gap_cols(row, col);
            }
        }
        positions.reverse();
        (best_score, positions)
    }
}

fn dp_match(hay: &[char], pat: &[char], bonuses: &[i32], first: usize) -> FzfMatch {
    let input = DpInput {
        hay,
        pat,
        bonuses,
        start: first,
    };
    let mut grid = DpGrid::new(pat.len(), hay.len() - first);
    grid.fill_first_row(&input);
    for row in 1..pat.len() {
        grid.fill_row(row, &input);
    }
    let (score, positions) = grid.backtrack(first);
    FzfMatch { score, positions }
}

#[must_use]
pub fn fzf_score(query: &str, text: &str) -> Option<FzfMatch> {
    let terms: Vec<&str> = query.split_whitespace().collect();
    if terms.is_empty() {
        return None;
    }
    if terms.len() == 1 {
        return fzf_score_token(terms[0], text);
    }
    let mut total_score = 0i32;
    let mut positions = Vec::new();
    for term in terms {
        let m = fzf_score_token(term, text)?;
        total_score = total_score.saturating_add(m.score);
        positions.extend(m.positions);
    }
    positions.sort_unstable();
    positions.dedup();
    Some(FzfMatch {
        score: total_score,
        positions,
    })
}

#[must_use]
pub fn compare_match_score(a: Option<&FzfMatch>, b: Option<&FzfMatch>) -> Ordering {
    match (a, b) {
        (Some(ma), Some(mb)) => mb.score.cmp(&ma.score),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ghst_matches_ghostty_with_expected_positions_and_byte_ranges() {
        let m = fzf_score("ghst", "Ghostty").expect("ghst matches Ghostty");
        assert_eq!(m.positions, vec![0, 1, 3, 4]);
        assert_eq!(m.byte_ranges("Ghostty"), vec![(0, 2), (3, 5)]);
    }

    #[test]
    fn exact_and_boundary_matches_outrank_scattered_subsequences() {
        let exact = fzf_score("term", "Term").expect("exact");
        let boundary = fzf_score("term", "Foot Terminal").expect("boundary");
        let midword = fzf_score("term", "Superterminal").expect("midword");
        let scattered = fzf_score("term", "xtxexrxmx").expect("scattered");

        assert!(exact.score >= boundary.score);
        assert!(boundary.score > midword.score);
        assert!(midword.score > scattered.score);
    }

    #[test]
    fn nonmatch_and_empty_query_return_none() {
        assert!(fzf_score("", "Firefox").is_none());
        assert!(fzf_score("   ", "Firefox").is_none());
        assert!(fzf_score("zzz", "Firefox").is_none());
        assert!(fzf_score("firefox", "fx").is_none());
    }

    #[test]
    fn multi_term_requires_every_term_and_merges_positions() {
        let hit = fzf_score("foot term", "Foot Terminal").expect("both terms match");
        assert!(!hit.positions.is_empty());
        assert!(fzf_score("foot browser", "Foot Terminal").is_none());
    }

    #[test]
    fn byte_ranges_handle_multibyte_utf8_cleanly() {
        let text = "Über Terminal";
        let m = fzf_score("üt", text).expect("unicode match");
        let ranges = m.byte_ranges(text);
        for (start, end) in &ranges {
            assert!(text.is_char_boundary(*start));
            assert!(text.is_char_boundary(*end));
        }
        assert!(ranges.iter().any(|&(s, e)| &text[s..e] == "Ü"));
    }

    #[test]
    fn camel_case_and_separator_boundaries_receive_bonus() {
        let camel = fzf_score("fb", "FileBrowser").expect("camel");
        let flat = fzf_score("fb", "flambaster").expect("flat");
        assert!(camel.score > flat.score);
    }

    #[test]
    fn dominated_first_row_match_continues_gap_extension() {
        let hay: Vec<char> = "axazb".chars().collect();
        let pat: Vec<char> = "ab".chars().collect();
        let bonuses = build_bonuses(&hay);
        let input = DpInput {
            hay: &hay,
            pat: &pat,
            bonuses: &bonuses,
            start: 0,
        };
        let mut grid = DpGrid::new(pat.len(), hay.len());
        grid.fill_first_row(&input);
        let start_score = grid.h[grid.idx(0, 0)];
        // col 1 starts gap (-3), col 2 has weaker 'a' still dominated (-1), col 3 extends (-1).
        assert_eq!(grid.h[grid.idx(0, 1)], start_score + SCORE_GAP_START);
        assert_eq!(
            grid.h[grid.idx(0, 2)],
            start_score + SCORE_GAP_START + SCORE_GAP_EXTENSION
        );
        assert_eq!(
            grid.h[grid.idx(0, 3)],
            start_score + SCORE_GAP_START + 2 * SCORE_GAP_EXTENSION
        );
    }
}
