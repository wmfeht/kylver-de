// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;
use std::fmt;
use std::marker::PhantomData;

use kylver_protocol::automation::decisions::{Choice, Ranking, Request};
use serde::de::value::MapAccessDeserializer;
use serde::de::{Error, IgnoredAny, MapAccess, Visitor};
use serde::{Deserialize, Deserializer};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Response {
    #[serde(deserialize_with = "scores")]
    answers: BTreeMap<String, f64>,
    #[serde(rename = "usage", default)]
    _usage: BTreeMap<String, IgnoredAny>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Answer {
    #[serde(rename = "type")]
    kind: String,
    noul: f64,
    confidence: f64,
}

impl Answer {
    fn is_valid(&self) -> bool {
        self.kind == "noul"
            && (0.0..=1.0).contains(&self.noul)
            && (0.0..=1.0).contains(&self.confidence)
    }
}

// Structs normally also accept positional arrays, but the API requires named fields.
struct Object<T>(T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Object<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_map(ObjectVisitor(PhantomData))
    }
}

struct ObjectVisitor<T>(PhantomData<T>);

impl<'de, T: Deserialize<'de>> Visitor<'de> for ObjectVisitor<T> {
    type Value = Object<T>;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("an object")
    }

    fn visit_map<M: MapAccess<'de>>(self, map: M) -> Result<Self::Value, M::Error> {
        T::deserialize(MapAccessDeserializer::new(map)).map(Object)
    }
}

fn scores<'de, D: Deserializer<'de>>(deserializer: D) -> Result<BTreeMap<String, f64>, D::Error> {
    deserializer.deserialize_map(Scores)
}

struct Scores;

impl<'de> Visitor<'de> for Scores {
    type Value = BTreeMap<String, f64>;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("one relevance score per candidate")
    }

    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
        let mut scores = BTreeMap::new();
        while let Some((key, Object(answer))) = map.next_entry::<String, Object<Answer>>()? {
            if !answer.is_valid() {
                return Err(M::Error::custom("invalid answer"));
            }
            if scores.insert(key, answer.noul).is_some() {
                return Err(M::Error::custom("duplicate answer"));
            }
        }
        Ok(scores)
    }
}

pub(super) fn rank(bytes: &[u8], request: &Request) -> Option<Ranking> {
    let Object(response): Object<Response> = serde_json::from_slice(bytes).ok()?;
    if response.answers.len() != request.candidates.len() {
        return None;
    }
    let mut scored = Vec::with_capacity(request.candidates.len());
    for candidate in &request.candidates {
        let score = response.answers.get(&super::question_key(candidate.id))?;
        scored.push((candidate.id, score));
    }
    scored.sort_by(|(_, a), (_, b)| b.partial_cmp(a).unwrap_or(std::cmp::Ordering::Equal));
    let choices = scored
        .into_iter()
        .take(request.max_marks)
        .map(|(id, _)| Choice {
            id,
            suggested_label: None,
        })
        .collect();
    Some(Ranking { choices })
}
