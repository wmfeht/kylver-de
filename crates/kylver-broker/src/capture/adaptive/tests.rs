// SPDX-License-Identifier: MIT

use std::cell::{Cell, RefCell};
use std::num::NonZeroU32;
use std::time::Duration;

use kylver_protocol::automation::decisions::Choice;
use kylver_protocol::automation::{ControlState, Isolation};

use super::*;
use crate::capture::annotate::project_candidates;
use crate::capture::auth::capture_access;
use crate::capture::{FrameIdentity, SurfaceGeometry};

const TTL: Duration = Duration::from_secs(10);

struct StubRanker {
    calls: Cell<usize>,
    last_request: RefCell<Option<Request>>,
    response: Option<Ranking>,
    on_call: Option<Box<dyn Fn()>>,
}

impl StubRanker {
    fn new(response: Option<Ranking>) -> Self {
        Self {
            calls: Cell::new(0),
            last_request: RefCell::new(None),
            response,
            on_call: None,
        }
    }
}

impl Ranker for StubRanker {
    fn rank(&self, request: &Request) -> Option<Ranking> {
        self.calls.set(self.calls.get() + 1);
        *self.last_request.borrow_mut() = Some(request.clone());
        if let Some(cb) = &self.on_call {
            cb();
        }
        self.response.clone()
    }
}

fn caller() -> Caller {
    Caller {
        uid: 1000,
        pid: NonZeroU32::new(10).expect("pid"),
        process_generation: 1,
        session: "ada-s1".into(),
        isolation: Isolation::Sandboxed,
    }
}

fn approve(grants: &mut Grants, access: Access, uses: u16, now: Instant) {
    let consent = grants
        .request(&caller(), access, uses, now + TTL, now)
        .expect("consent");
    grants
        .resolve(&caller(), consent, true, now)
        .expect("approve");
}

fn sample_capture() -> CapturedFrame {
    let frame = super::super::RgbaFrame::from_pixel(400, 300, [0, 0, 0, 255]).expect("frame");
    let png = frame.encode_png().expect("png");
    CapturedFrame {
        capture_id: "c1".into(),
        surface: "surf-1".into(),
        parent: None,
        identity: FrameIdentity {
            wl_surface_id: 3,
            generation: 4,
            frame_seq: 12,
            structural_revision: 5,
            semantic_revision: 8,
        },
        geometry: SurfaceGeometry {
            origin_logical: [0.0, 0.0],
            size_logical: [400, 300],
            scale_120: 120,
            transform: 0,
        },
        surface_origin_px: [0, 0],
        crop_offset_px: [0, 0],
        native_frame: frame,
        png,
    }
}

fn cand(
    id: u32,
    name: Option<&str>,
    status: NameStatus,
    (y, enabled): (f64, bool),
) -> MarkCandidate {
    MarkCandidate {
        id,
        role: if status == NameStatus::Redacted {
            "textbox"
        } else {
            "button"
        }
        .into(),
        name: name.map(str::to_owned),
        name_status: status,
        states: if enabled {
            vec![]
        } else {
            vec![ControlState::Disabled]
        },
        actions: vec!["click".into()],
        bounds_logical: [20.0, y, 80.0, 24.0],
        visible: true,
        enabled,
        interactive: true,
        key: None,
        parent: None,
    }
}

fn enabled_config(send_crop: bool) -> Config {
    Config {
        enabled: true,
        send_crop,
        ..Config::default()
    }
}

fn zero_meta() -> MetricsMeta {
    MetricsMeta {
        turns: 1,
        latency_ms: 0,
        payload_bytes: 0,
    }
}

fn setup_grants(now: Instant, include_adaptive: bool) -> (Grants, Permit) {
    let mut grants = Grants::new(caller(), now + TTL * 2).expect("grants");
    approve(&mut grants, capture_access("surf-1", 4), 2, now);
    if include_adaptive {
        approve(&mut grants, adaptive_access("surf-1", 4), 2, now);
    }
    let cap_permit = grants
        .acquire(&caller(), &capture_access("surf-1", 4), now)
        .expect("cap permit");
    (grants, cap_permit)
}

#[test]
fn adaptive_requires_separate_consent_scrubs_redacted_and_respects_send_crop() {
    let now = Instant::now();
    let capture = sample_capture();
    let binding = MarkBinding::from_capture(&capture);
    let candidates = vec![
        cand(
            1,
            Some("super-secret-password"),
            NameStatus::Redacted,
            (10.0, true),
        ),
        cand(2, Some("Submit"), NameStatus::Ok, (50.0, true)),
        cand(3, Some("Cancel"), NameStatus::Ok, (90.0, true)),
    ];
    let projected = project_candidates(&capture, &candidates);
    let (mut grants, cap_permit) = setup_grants(now, false);
    let ranker = StubRanker::new(Some(Ranking {
        choices: vec![Choice {
            id: 2,
            suggested_label: None,
        }],
    }));
    let config = enabled_config(false);
    let req = AdaptiveRequest {
        surface: "surf-1",
        generation: 4,
        max_marks: 1,
        intent: Some("submit form"),
        send_crop: true,
        capture_permit: &cap_permit,
        expected_binding: &binding,
        capture: &capture,
        projected: &projected,
        ground_truth: &[2],
    };
    let mut ctx = AdaptiveContext {
        config: &config,
        ranker: Some(&ranker),
        grants: &mut grants,
        caller: &caller(),
        now,
    };

    let denied = rank_adaptive(&mut ctx, &req, || {
        (ProtectionState::default(), binding.clone())
    });
    assert!(!denied.used_adaptive && !denied.disclosed && ranker.calls.get() == 0);
    assert_eq!(denied.fallback, Some(FallbackReason::ConsentDenied));
    assert_eq!(denied.metrics.payload_bytes, 0);

    approve(ctx.grants, adaptive_access("surf-1", 4), 2, now);
    let blocked = ProtectionState {
        protected: true,
        ..ProtectionState::default()
    };
    let protected = rank_adaptive(&mut ctx, &req, || (blocked, binding.clone()));
    assert_eq!(protected.fallback, Some(FallbackReason::Protected));
    assert_eq!(ranker.calls.get(), 0);

    let accepted = rank_adaptive(&mut ctx, &req, || {
        (ProtectionState::default(), binding.clone())
    });
    assert!(accepted.used_adaptive && accepted.disclosed && accepted.ordered_ids == [2]);
    let sent = ranker.last_request.borrow().clone().expect("sent");
    assert!(sent.png_base64.is_none() && sent.candidates.iter().all(|c| c.id != 1));
    assert!(
        !serde_json::to_string(&sent)
            .expect("json")
            .contains("super-secret-password")
    );
}

#[test]
fn adaptive_rejects_forged_duplicate_and_over_budget_rankings() {
    let now = Instant::now();
    let capture = sample_capture();
    let binding = MarkBinding::from_capture(&capture);
    let candidates = vec![
        cand(1, Some("Alpha"), NameStatus::Ok, (10.0, true)),
        cand(2, Some("Beta"), NameStatus::Ok, (50.0, true)),
        cand(3, Some("Gamma"), NameStatus::Ok, (90.0, true)),
    ];
    let projected = project_candidates(&capture, &candidates);
    let config = enabled_config(false);
    let choice = |id| Choice {
        id,
        suggested_label: None,
    };
    let bad_rankings = [
        Ranking {
            choices: vec![choice(999)],
        },
        Ranking {
            choices: vec![choice(1), choice(1)],
        },
        Ranking {
            choices: vec![choice(1), choice(2), choice(3)],
        },
        Ranking { choices: vec![] },
    ];
    for bad in bad_rankings {
        let mut grants = Grants::new(caller(), now + TTL * 2).expect("grants");
        approve(&mut grants, capture_access("surf-1", 4), 1, now);
        approve(&mut grants, adaptive_access("surf-1", 4), 1, now);
        let cap_permit = grants
            .acquire(&caller(), &capture_access("surf-1", 4), now)
            .expect("cap permit");
        let ranker = StubRanker::new(Some(bad));
        let req = AdaptiveRequest {
            surface: "surf-1",
            generation: 4,
            max_marks: 2,
            intent: Some("pick beta"),
            send_crop: false,
            capture_permit: &cap_permit,
            expected_binding: &binding,
            capture: &capture,
            projected: &projected,
            ground_truth: &[2],
        };
        let mut ctx = AdaptiveContext {
            config: &config,
            ranker: Some(&ranker),
            grants: &mut grants,
            caller: &caller(),
            now,
        };
        let outcome = rank_adaptive(&mut ctx, &req, || {
            (ProtectionState::default(), binding.clone())
        });
        assert!(!outcome.used_adaptive);
        assert_eq!(outcome.fallback, Some(FallbackReason::InvalidRanking));
        assert_eq!(outcome.ordered_ids, [1, 2]);
    }
}

#[test]
fn adaptive_falls_back_on_post_rank_invalidation() {
    let now = Instant::now();
    let capture = sample_capture();
    let binding = MarkBinding::from_capture(&capture);
    let candidates = vec![
        cand(1, Some("Alpha"), NameStatus::Ok, (10.0, true)),
        cand(2, Some("Beta"), NameStatus::Ok, (50.0, true)),
        cand(3, Some("Gamma"), NameStatus::Ok, (90.0, true)),
    ];
    let projected = project_candidates(&capture, &candidates);
    let config = enabled_config(false);
    let mut grants = Grants::new(caller(), now + TTL * 2).expect("grants");
    approve(&mut grants, capture_access("surf-1", 4), 1, now);
    approve(&mut grants, adaptive_access("surf-1", 4), 1, now);
    let cap_permit = grants
        .acquire(&caller(), &capture_access("surf-1", 4), now)
        .expect("cap permit");
    let drift = std::rc::Rc::new(Cell::new(false));
    let drift_clone = std::rc::Rc::clone(&drift);
    let ranker = StubRanker {
        calls: Cell::new(0),
        last_request: RefCell::new(None),
        response: Some(Ranking {
            choices: vec![Choice {
                id: 3,
                suggested_label: None,
            }],
        }),
        on_call: Some(Box::new(move || drift_clone.set(true))),
    };
    let req = AdaptiveRequest {
        surface: "surf-1",
        generation: 4,
        max_marks: 1,
        intent: Some("pick gamma"),
        send_crop: false,
        capture_permit: &cap_permit,
        expected_binding: &binding,
        capture: &capture,
        projected: &projected,
        ground_truth: &[3],
    };
    let mut ctx = AdaptiveContext {
        config: &config,
        ranker: Some(&ranker),
        grants: &mut grants,
        caller: &caller(),
        now,
    };
    let outcome = rank_adaptive(&mut ctx, &req, || {
        let mut b = binding.clone();
        if drift.get() {
            b.frame_seq += 1;
        }
        (ProtectionState::default(), b)
    });
    assert!(!outcome.used_adaptive);
    assert_eq!(outcome.fallback, Some(FallbackReason::PostRankInvalidated));
}

fn browser_fixture() -> Vec<MarkCandidate> {
    vec![
        cand(1, None, NameStatus::IconOnly, (10.0, false)),
        cand(2, Some("Menu"), NameStatus::Ok, (14.0, true)),
        cand(3, Some("Menu"), NameStatus::Ok, (18.0, true)),
        cand(4, Some("Back"), NameStatus::Ok, (22.0, true)),
        cand(5, Some("secret"), NameStatus::Redacted, (40.0, true)),
        cand(6, Some("Mute Tab"), NameStatus::Ok, (120.0, true)),
        cand(7, Some("Checkout"), NameStatus::Ok, (180.0, true)),
    ]
}

#[test]
fn compares_raw_deterministic_and_adaptive_on_synthetic_and_browser_fixtures() {
    let now = Instant::now();
    let capture = sample_capture();
    let binding = MarkBinding::from_capture(&capture);
    let browser_tree = browser_fixture();
    let projected = project_candidates(&capture, &browser_tree);
    let ground_truth = [6, 7];
    let budget = 2;
    let raw_ids: Vec<u32> = projected
        .iter()
        .take(budget)
        .map(|p| p.candidate.id)
        .collect();
    let raw_metrics = compute_metrics(&raw_ids, &browser_tree, &ground_truth, zero_meta());
    let det_ids: Vec<u32> = rank_deterministic_ids(&projected)
        .into_iter()
        .take(budget)
        .collect();
    let det_metrics = compute_metrics(&det_ids, &browser_tree, &ground_truth, zero_meta());
    let (mut grants, cap_permit) = setup_grants(now, true);
    let choice = |id| Choice {
        id,
        suggested_label: None,
    };
    let ranker = StubRanker::new(Some(Ranking {
        choices: vec![choice(6), choice(7)],
    }));
    let config = enabled_config(false);
    let req = AdaptiveRequest {
        surface: "surf-1",
        generation: 4,
        max_marks: budget,
        intent: Some("mute tab and proceed to checkout"),
        send_crop: false,
        capture_permit: &cap_permit,
        expected_binding: &binding,
        capture: &capture,
        projected: &projected,
        ground_truth: &ground_truth,
    };
    let mut ctx = AdaptiveContext {
        config: &config,
        ranker: Some(&ranker),
        grants: &mut grants,
        caller: &caller(),
        now,
    };
    let ada = rank_adaptive(&mut ctx, &req, || {
        (ProtectionState::default(), binding.clone())
    });
    assert!(ada.used_adaptive && ada.metrics.payload_bytes > 0);
    assert_eq!(
        (raw_metrics.recall_at_budget, raw_metrics.bad_labels),
        (0.0, 1)
    );
    assert_eq!(
        (det_metrics.recall_at_budget, det_metrics.redundant_marks),
        (0.0, 1)
    );
    assert_eq!(
        (
            ada.metrics.recall_at_budget,
            ada.metrics.redundant_marks,
            ada.metrics.bad_labels
        ),
        (1.0, 0, 0)
    );
}

#[test]
fn adaptive_rejects_mismatched_surface_and_generation() {
    let now = Instant::now();
    let capture = sample_capture();
    let mut mismatched_capture = capture.clone();
    mismatched_capture.identity.generation = 99;
    let binding = MarkBinding::from_capture(&capture);
    let candidates = vec![cand(1, Some("Submit"), NameStatus::Ok, (10.0, true))];
    let projected = project_candidates(&capture, &candidates);
    let config = enabled_config(false);
    let (mut grants, cap_permit) = setup_grants(now, false);
    approve(&mut grants, adaptive_access("surf-other", 4), 1, now);
    approve(&mut grants, adaptive_access("surf-1", 99), 1, now);
    let ranker = StubRanker::new(Some(Ranking {
        choices: vec![Choice {
            id: 1,
            suggested_label: None,
        }],
    }));
    let mut ctx = AdaptiveContext {
        config: &config,
        ranker: Some(&ranker),
        grants: &mut grants,
        caller: &caller(),
        now,
    };

    let cases = [
        ("surf-other", 4, &capture),
        ("surf-1", 99, &capture),
        ("surf-1", 99, &mismatched_capture),
    ];
    for (surface, generation, frame) in cases {
        let req = AdaptiveRequest {
            surface,
            generation,
            max_marks: 1,
            intent: None,
            send_crop: false,
            capture_permit: &cap_permit,
            expected_binding: &binding,
            capture: frame,
            projected: &projected,
            ground_truth: &[1],
        };
        let outcome = rank_adaptive(&mut ctx, &req, || {
            (ProtectionState::default(), binding.clone())
        });
        assert!(!outcome.used_adaptive && !outcome.disclosed);
        assert_eq!(outcome.fallback, Some(FallbackReason::FrameInvalidated));
        assert_eq!(ranker.calls.get(), 0);
    }
}

#[test]
fn adaptive_falls_back_when_ranker_exceeds_permit_ttl() {
    let now = Instant::now();
    let capture = sample_capture();
    let binding = MarkBinding::from_capture(&capture);
    let candidates = vec![cand(1, Some("Alpha"), NameStatus::Ok, (10.0, true))];
    let projected = project_candidates(&capture, &candidates);
    let config = enabled_config(false);
    let mut grants = Grants::new(caller(), now + TTL).expect("grants");
    approve(&mut grants, capture_access("surf-1", 4), 1, now);
    let short_consent = grants
        .request(
            &caller(),
            adaptive_access("surf-1", 4),
            1,
            now + Duration::from_millis(20),
            now,
        )
        .expect("short consent");
    grants
        .resolve(&caller(), short_consent, true, now)
        .expect("approve");
    let cap_permit = grants
        .acquire(&caller(), &capture_access("surf-1", 4), now)
        .expect("cap permit");
    let ranker = StubRanker {
        calls: Cell::new(0),
        last_request: RefCell::new(None),
        response: Some(Ranking {
            choices: vec![Choice {
                id: 1,
                suggested_label: None,
            }],
        }),
        on_call: Some(Box::new(|| std::thread::sleep(Duration::from_millis(40)))),
    };
    let req = AdaptiveRequest {
        surface: "surf-1",
        generation: 4,
        max_marks: 1,
        intent: None,
        send_crop: false,
        capture_permit: &cap_permit,
        expected_binding: &binding,
        capture: &capture,
        projected: &projected,
        ground_truth: &[1],
    };
    let mut ctx = AdaptiveContext {
        config: &config,
        ranker: Some(&ranker),
        grants: &mut grants,
        caller: &caller(),
        now,
    };
    let outcome = rank_adaptive(&mut ctx, &req, || {
        (ProtectionState::default(), binding.clone())
    });
    assert!(!outcome.used_adaptive);
    assert!(outcome.disclosed);
    assert_eq!(outcome.fallback, Some(FallbackReason::PostRankInvalidated));
}
