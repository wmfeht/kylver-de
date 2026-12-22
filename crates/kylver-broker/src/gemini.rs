// SPDX-License-Identifier: MIT

mod payload;
#[cfg(test)]
mod tests;

use std::time::{Duration, Instant};

use kylver_protocol::automation::decisions::{Ranking, Request};
use serde::Deserialize;
use ureq::http::{HeaderValue, StatusCode};

const BASE: &str = "https://generativelanguage.googleapis.com/v1beta/models";
const MAX_RESPONSE_BYTES: u64 = 128 * 1024;

pub struct Gemini {
    agent: ureq::Agent,
    endpoint: String,
    key: HeaderValue,
    timeout: Duration,
    send_crop: bool,
}

fn agent(timeout: Duration, https_only: bool) -> ureq::Agent {
    ureq::Agent::config_builder()
        .https_only(https_only)
        .proxy(None)
        .max_redirects(0)
        .max_idle_connections(0)
        .timeout_global(Some(timeout))
        .build()
        .into()
}

fn valid_model(model: &str) -> bool {
    (1..=128).contains(&model.len())
        && model.starts_with(|c: char| c.is_ascii_alphanumeric())
        && model
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

impl Gemini {
    #[must_use]
    pub fn new(model: &str, api_key: String, timeout: Duration, send_crop: bool) -> Option<Self> {
        if !valid_model(model)
            || !(Duration::from_millis(100)..=Duration::from_secs(8)).contains(&timeout)
            || !(1..=1024).contains(&api_key.len())
            || !api_key.bytes().all(|b| b.is_ascii_graphic())
        {
            return None;
        }
        let mut key = HeaderValue::try_from(api_key).ok()?;
        key.set_sensitive(true);
        Some(Self {
            agent: agent(timeout, true),
            endpoint: format!("{BASE}/{model}:generateContent"),
            key,
            timeout,
            send_crop,
        })
    }

    #[must_use]
    pub fn rank(&self, request: &Request) -> Option<Ranking> {
        let started = Instant::now();
        let body = payload::build(request, self.send_crop)?;
        let remaining = self.timeout.checked_sub(started.elapsed())?;
        let mut response = self
            .agent
            .post(&self.endpoint)
            .header("x-goog-api-key", self.key.clone())
            .config()
            .timeout_global(Some(remaining))
            .build()
            .send_json(body)
            .ok()?;
        if response.status() != StatusCode::OK {
            return None;
        }
        let bytes = response
            .body_mut()
            .with_config()
            .limit(MAX_RESPONSE_BYTES)
            .read_to_vec()
            .ok()?;
        let ranking = parse(&bytes)?;
        (request.accepts(&ranking) && started.elapsed() < self.timeout).then_some(ranking)
    }
}

#[derive(Deserialize)]
struct Generation {
    candidates: Vec<Completion>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Completion {
    finish_reason: String,
    content: Content,
}

#[derive(Deserialize)]
struct Content {
    parts: Vec<TextPart>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TextPart {
    text: String,
    #[serde(default)]
    thought: bool,
    #[serde(rename = "thoughtSignature")]
    _signature: Option<String>,
}

fn parse(bytes: &[u8]) -> Option<Ranking> {
    let generation: Generation = serde_json::from_slice(bytes).ok()?;
    let [completion] = generation.candidates.as_slice() else {
        return None;
    };
    let (answer, reasoning) = completion.content.parts.split_last()?;
    if completion.finish_reason != "STOP"
        || answer.thought
        || !reasoning.iter().all(|part| part.thought)
    {
        return None;
    }
    serde_json::from_str(&answer.text).ok()
}
