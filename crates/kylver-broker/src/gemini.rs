// SPDX-License-Identifier: MIT

mod answers;
mod payload;
#[cfg(test)]
mod tests;

use std::time::{Duration, Instant};

use kylver_protocol::automation::decisions::{Ranking, Request};
use ureq::http::{HeaderValue, StatusCode};

const ENDPOINT: &str = "https://generativelanguage.googleapis.com/v1beta/decisions";
const MAX_RESPONSE_BYTES: u64 = 128 * 1024;

pub struct Gemini {
    agent: ureq::Agent,
    endpoint: String,
    model: String,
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

fn question_key(id: u32) -> String {
    format!("control_{id}")
}

impl Gemini {
    #[must_use]
    pub fn new(model: &str, api_key: String, timeout: Duration, send_crop: bool) -> Option<Self> {
        if !matches!(model, "gemini-decision-2" | "gemini-decision-1")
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
            endpoint: ENDPOINT.into(),
            model: model.into(),
            key,
            timeout,
            send_crop,
        })
    }

    #[must_use]
    pub fn rank(&self, request: &Request) -> Option<Ranking> {
        let started = Instant::now();
        let body = payload::build(request, &self.model, self.send_crop)?;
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
        let ranking = answers::rank(&bytes, request)?;
        (request.accepts(&ranking) && started.elapsed() < self.timeout).then_some(ranking)
    }
}
