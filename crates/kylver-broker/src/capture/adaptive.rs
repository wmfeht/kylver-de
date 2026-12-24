// SPDX-License-Identifier: MIT

use std::collections::{HashMap, HashSet};
use std::time::Instant;

use base64::prelude::*;
use kylver_protocol::automation::decisions::{
    Candidate, MAX_CANDIDATES, MAX_PNG_BASE64, Ranking, Request,
};
use kylver_protocol::automation::{Capability, NameStatus};

use crate::decisions_config::Config;
use crate::gemini::Gemini;
use crate::grants::{Access, Caller, Grants, Permit, Target};

use super::ProtectionState;
use super::annotate::{MarkBinding, MarkCandidate, ProjectedCandidate, rank_deterministic_ids};
use super::auth::CapturedFrame;

#[cfg(test)]
mod tests;

pub trait Ranker {
    fn rank(&self, request: &Request) -> Option<Ranking>;
}

impl Ranker for Gemini {
    fn rank(&self, request: &Request) -> Option<Ranking> {
        Gemini::rank(self, request)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FallbackReason {
    Disabled,
    ProviderUnavailable,
    ConsentDenied,
    Protected,
    FrameInvalidated,
    InvalidRequest,
    InvalidRanking,
    PostRankInvalidated,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MetricsMeta {
    pub turns: usize,
    pub latency_ms: u64,
    pub payload_bytes: usize,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct RankingMetrics {
    pub recall_at_budget: f64,
    pub redundant_marks: usize,
    pub bad_labels: usize,
    pub turns: usize,
    pub latency_ms: u64,
    pub payload_bytes: usize,
}

#[derive(Clone, Debug)]
pub struct AdaptiveOutcome {
    pub ordered_ids: Vec<u32>,
    pub used_adaptive: bool,
    pub fallback: Option<FallbackReason>,
    pub disclosed: bool,
    pub metrics: RankingMetrics,
}

pub struct AdaptiveRequest<'a> {
    pub surface: &'a str,
    pub generation: u64,
    pub max_marks: usize,
    pub intent: Option<&'a str>,
    pub send_crop: bool,
    pub capture_permit: &'a Permit,
    pub expected_binding: &'a MarkBinding,
    pub capture: &'a CapturedFrame,
    pub projected: &'a [ProjectedCandidate<'a>],
    pub ground_truth: &'a [u32],
}

pub struct AdaptiveContext<'a> {
    pub config: &'a Config,
    pub ranker: Option<&'a dyn Ranker>,
    pub grants: &'a mut Grants,
    pub caller: &'a Caller,
    pub now: Instant,
}

pub fn adaptive_access(surface: &str, generation: u64) -> Access {
    Access {
        capability: Capability::RemoteDecisionsApi,
        target: Target::Surface(surface.to_owned()),
        generation,
    }
}

fn sanitize_text(value: &str, max_bytes: usize) -> Option<String> {
    let cleaned: String = value
        .chars()
        .filter(|c| {
            !c.is_control() && !matches!(c, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .take(max_bytes)
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut result = trimmed.to_owned();
    while result.len() > max_bytes {
        result.pop();
    }
    (!result.trim().is_empty()).then_some(result)
}

fn sanitize_tokens(values: &[String]) -> Vec<String> {
    values
        .iter()
        .filter_map(|v| sanitize_text(v, 64))
        .take(32)
        .collect()
}

fn is_disclosable_candidate(candidate: &MarkCandidate) -> bool {
    candidate.id != 0 && candidate.visible && candidate.name_status != NameStatus::Redacted
}

fn sanitize_candidate(
    entry: &ProjectedCandidate<'_>,
    included: &HashSet<u32>,
) -> Option<Candidate> {
    let c = entry.candidate;
    if !is_disclosable_candidate(c) {
        return None;
    }
    let role = sanitize_text(&c.role, 64)?;
    let name = (c.name_status == NameStatus::Ok)
        .then_some(c.name.as_deref())
        .flatten()
        .and_then(|n| sanitize_text(n, 512));
    let state_strings: Vec<String> = c
        .states
        .iter()
        .map(|s| format!("{s:?}").to_lowercase())
        .collect();
    Some(Candidate {
        id: c.id,
        role,
        name,
        states: sanitize_tokens(&state_strings),
        bounds_px: entry.bounds_px,
        actions: sanitize_tokens(&c.actions),
        parent: c.parent.filter(|id| included.contains(id)),
    })
}

fn encode_optional_crop(req: &AdaptiveRequest<'_>, config: &Config) -> Option<String> {
    if !(config.send_crop && req.send_crop) {
        return None;
    }
    let encoded = BASE64_STANDARD.encode(&req.capture.png);
    (encoded.len() <= MAX_PNG_BASE64).then_some(encoded)
}

pub fn build_sanitized_request(req: &AdaptiveRequest<'_>, config: &Config) -> Option<Request> {
    let mut included = HashSet::new();
    let mut candidates = Vec::new();
    for entry in req.projected {
        if candidates.len() >= MAX_CANDIDATES {
            break;
        }
        if let Some(candidate) = sanitize_candidate(entry, &included) {
            included.insert(candidate.id);
            candidates.push(candidate);
        }
    }
    if candidates.is_empty() {
        return None;
    }
    let request = Request {
        frame_id: req.expected_binding.frame_seq,
        semantic_revision: req.expected_binding.semantic_revision,
        max_marks: req.max_marks.clamp(1, 128),
        intent: req.intent.and_then(|text| sanitize_text(text, 512)),
        size_px: req.capture.size_px(),
        candidates,
        png_base64: encode_optional_crop(req, config),
    };
    request.is_valid().then_some(request)
}

fn binding_matches_capture(expected: &MarkBinding, capture: &CapturedFrame) -> bool {
    let actual = MarkBinding::from_capture(capture);
    expected.capture_id == actual.capture_id && expected.matches_state(&actual)
}

fn binding_matches_state(expected: &MarkBinding, current: &MarkBinding) -> bool {
    expected.capture_id == current.capture_id && expected.matches_state(current)
}

fn fallback_outcome(
    req: &AdaptiveRequest<'_>,
    reason: FallbackReason,
    disclosed: bool,
    meta: MetricsMeta,
) -> AdaptiveOutcome {
    let ordered_ids: Vec<u32> = rank_deterministic_ids(req.projected)
        .into_iter()
        .take(req.max_marks.clamp(1, 128))
        .collect();
    let candidates: Vec<_> = req.projected.iter().map(|p| p.candidate.clone()).collect();
    let metrics = compute_metrics(&ordered_ids, &candidates, req.ground_truth, meta);
    AdaptiveOutcome {
        ordered_ids,
        used_adaptive: false,
        fallback: Some(reason),
        disclosed,
        metrics,
    }
}

fn capture_is_current(
    ctx: &AdaptiveContext<'_>,
    req: &AdaptiveRequest<'_>,
    current: &MarkBinding,
) -> bool {
    req.capture.surface == req.surface
        && req.capture.identity.generation == req.generation
        && req.expected_binding.surface_generation == req.generation
        && !req.capture_permit.cancellation().cancelled(ctx.now)
        && binding_matches_capture(req.expected_binding, req.capture)
        && binding_matches_state(req.expected_binding, current)
}

fn preflight_adaptive<'a>(
    ctx: &mut AdaptiveContext<'a>,
    req: &AdaptiveRequest<'_>,
    state: &(ProtectionState, MarkBinding),
) -> Result<(&'a dyn Ranker, Access, Permit, Request), FallbackReason> {
    if !ctx.config.enabled {
        return Err(FallbackReason::Disabled);
    }
    let ranker = ctx.ranker.ok_or(FallbackReason::ProviderUnavailable)?;
    if state.0.is_blocked() {
        return Err(FallbackReason::Protected);
    }
    if !capture_is_current(ctx, req, &state.1) {
        return Err(FallbackReason::FrameInvalidated);
    }
    let access = adaptive_access(req.surface, req.generation);
    let permit = ctx
        .grants
        .acquire(ctx.caller, &access, ctx.now)
        .map_err(|_| FallbackReason::ConsentDenied)?;
    let request = build_sanitized_request(req, ctx.config).ok_or(FallbackReason::InvalidRequest)?;
    Ok((ranker, access, permit, request))
}

fn postflight_valid(
    ctx: &mut AdaptiveContext<'_>,
    req: &AdaptiveRequest<'_>,
    (access, permit, post_now): (&Access, Permit, Instant),
    state: &(ProtectionState, MarkBinding),
) -> bool {
    let frame_ok = !state.0.is_blocked() && binding_matches_state(req.expected_binding, &state.1);
    let permits_ok = !req.capture_permit.cancellation().cancelled(post_now)
        && !permit.cancellation().cancelled(post_now)
        && ctx
            .grants
            .finish(ctx.caller, access, permit, post_now)
            .is_ok();
    frame_ok && permits_ok
}

pub fn rank_adaptive(
    ctx: &mut AdaptiveContext<'_>,
    req: &AdaptiveRequest<'_>,
    check_state: impl Fn() -> (ProtectionState, MarkBinding),
) -> AdaptiveOutcome {
    let pre_state = check_state();
    let (ranker, access, decision_permit, decisions_req) =
        match preflight_adaptive(ctx, req, &pre_state) {
            Ok(ready) => ready,
            Err(reason) => {
                let meta = MetricsMeta {
                    turns: 1,
                    latency_ms: 0,
                    payload_bytes: 0,
                };
                return fallback_outcome(req, reason, false, meta);
            }
        };
    let payload_bytes = serde_json::to_vec(&decisions_req)
        .map(|b| b.len())
        .unwrap_or(0);
    let started = Instant::now();
    let returned = ranker.rank(&decisions_req);
    let elapsed = started.elapsed();
    let meta = MetricsMeta {
        turns: 1,
        latency_ms: elapsed.as_millis() as u64,
        payload_bytes,
    };
    let post_state = check_state();
    let Some(post_now) = ctx.now.checked_add(elapsed) else {
        return fallback_outcome(req, FallbackReason::PostRankInvalidated, true, meta);
    };
    if !postflight_valid(ctx, req, (&access, decision_permit, post_now), &post_state) {
        return fallback_outcome(req, FallbackReason::PostRankInvalidated, true, meta);
    }
    let Some(ranking) = returned else {
        return fallback_outcome(req, FallbackReason::ProviderUnavailable, true, meta);
    };
    if !validate_ranking(&decisions_req, &ranking) {
        return fallback_outcome(req, FallbackReason::InvalidRanking, true, meta);
    }
    let ordered_ids: Vec<u32> = ranking.choices.into_iter().map(|c| c.id).collect();
    let candidates: Vec<_> = req.projected.iter().map(|p| p.candidate.clone()).collect();
    let metrics = compute_metrics(&ordered_ids, &candidates, req.ground_truth, meta);
    AdaptiveOutcome {
        ordered_ids,
        used_adaptive: true,
        fallback: None,
        disclosed: true,
        metrics,
    }
}

pub fn validate_ranking(request: &Request, ranking: &Ranking) -> bool {
    request.accepts(ranking)
}

fn has_bad_label(candidate: &MarkCandidate) -> bool {
    matches!(
        candidate.name_status,
        NameStatus::Missing | NameStatus::IconOnly | NameStatus::Redacted
    ) || candidate
        .name
        .as_deref()
        .is_none_or(|name| name.trim().is_empty())
}

pub fn compute_metrics(
    selected_ids: &[u32],
    candidates: &[MarkCandidate],
    ground_truth: &[u32],
    meta: MetricsMeta,
) -> RankingMetrics {
    let by_id: HashMap<u32, &MarkCandidate> = candidates.iter().map(|c| (c.id, c)).collect();
    let mut seen_ids = HashSet::new();
    let mut seen_signatures = HashSet::new();
    let mut redundant_marks = 0usize;
    let mut bad_labels = 0usize;

    for &id in selected_ids {
        if !seen_ids.insert(id) {
            redundant_marks += 1;
            continue;
        }
        let Some(&candidate) = by_id.get(&id) else {
            bad_labels += 1;
            continue;
        };
        if has_bad_label(candidate) {
            bad_labels += 1;
        }
        let signature = (
            candidate.role.as_str(),
            candidate.name.as_deref().unwrap_or(""),
        );
        if !seen_signatures.insert(signature) {
            redundant_marks += 1;
        }
    }

    let recall_at_budget = if ground_truth.is_empty() {
        1.0
    } else {
        let hits = ground_truth
            .iter()
            .filter(|id| seen_ids.contains(id))
            .count();
        hits as f64 / ground_truth.len() as f64
    };

    RankingMetrics {
        recall_at_budget,
        redundant_marks,
        bad_labels,
        turns: meta.turns,
        latency_ms: meta.latency_ms,
        payload_bytes: meta.payload_bytes,
    }
}
