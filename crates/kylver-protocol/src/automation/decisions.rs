// SPDX-License-Identifier: MIT

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

pub const MAX_FRAME_BYTES: usize = 1_048_576;
pub const MAX_CANDIDATES: usize = 256;
pub const MAX_PNG_BASE64: usize = 700_000;
pub const MAX_INTENT_BYTES: usize = 512;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub frame_id: u64,
    pub semantic_revision: u64,
    pub max_marks: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub intent: Option<String>,
    pub size_px: [u32; 2],
    pub candidates: Vec<Candidate>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub png_base64: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Candidate {
    pub id: u32,
    pub role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub states: Vec<String>,
    pub bounds_px: [u32; 4],
    pub actions: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<u32>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Response {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ranking: Option<Ranking>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Ranking {
    pub choices: Vec<Choice>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Choice {
    pub id: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suggested_label: Option<String>,
}

fn text(value: &str, limit: usize) -> bool {
    value.len() <= limit
        && !value.trim().is_empty()
        && !value.chars().any(|c| {
            c.is_control() || matches!(c, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
}

fn tokens(values: &[String]) -> bool {
    values.len() <= 32 && values.iter().all(|v| text(v, 64))
}

impl Candidate {
    fn fits(&self, [width, height]: [u32; 2]) -> bool {
        let [x, y, w, h] = self.bounds_px;
        w > 0
            && h > 0
            && x.checked_add(w).is_some_and(|r| r <= width)
            && y.checked_add(h).is_some_and(|b| b <= height)
    }

    fn is_valid(&self, size: [u32; 2]) -> bool {
        self.id != 0
            && self.fits(size)
            && text(&self.role, 64)
            && self.name.as_deref().is_none_or(|s| text(s, 512))
            && tokens(&self.states)
            && tokens(&self.actions)
    }

    fn rooted(&self, parents: &BTreeMap<u32, Option<u32>>) -> bool {
        let mut current = self.id;
        for _ in 0..parents.len() {
            match parents.get(&current) {
                Some(Some(next)) => current = *next,
                Some(None) => return true,
                None => return false,
            }
        }
        false
    }
}

impl Request {
    #[must_use]
    pub fn is_valid(&self) -> bool {
        (1..=128).contains(&self.max_marks)
            && self
                .intent
                .as_deref()
                .is_none_or(|s| text(s, MAX_INTENT_BYTES))
            && self
                .png_base64
                .as_ref()
                .is_none_or(|s| (1..=MAX_PNG_BASE64).contains(&s.len()))
            && self.valid_candidates()
    }

    fn valid_candidates(&self) -> bool {
        if !(1..=MAX_CANDIDATES).contains(&self.candidates.len()) {
            return false;
        }
        let mut parents = BTreeMap::new();
        for entry in &self.candidates {
            if !entry.is_valid(self.size_px) || parents.insert(entry.id, entry.parent).is_some() {
                return false;
            }
        }
        self.candidates.iter().all(|entry| entry.rooted(&parents))
    }

    #[must_use]
    pub fn accepts(&self, ranking: &Ranking) -> bool {
        if !self.is_valid() || !(1..=self.max_marks).contains(&ranking.choices.len()) {
            return false;
        }
        let mut available: BTreeSet<_> = self.candidates.iter().map(|entry| entry.id).collect();
        ranking.choices.iter().all(|choice| {
            available.remove(&choice.id)
                && choice
                    .suggested_label
                    .as_deref()
                    .is_none_or(|s| text(s, 128))
        })
    }
}

#[cfg(test)]
mod tests;
