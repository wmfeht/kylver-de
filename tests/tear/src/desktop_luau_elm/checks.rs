// SPDX-License-Identifier: MIT

use std::path::Path;

use kylver_luau::desktop::{
    DesktopClock, DesktopEffect, DesktopModuleBundle, DesktopScene, DesktopValue,
    DesktopWidgetInstance, QueuedEvent, ReconciledSubscription, SceneTrackState,
};
use kylver_luau::{ExtensionManifest, compile_desktop_permissions};

use super::scripts::{
    BASE_UNIX, CtxSpec, FAILING_UPDATE_SCRIPT, ModelKey, PermProbe, STATEFUL_REPLAY_SCRIPT,
    STATIC_THEME_SCRIPT, build_context, model_f64, perm_denied_script,
};

type CheckRes = Result<(), (String, String)>;

fn fail(name: &str, msg: impl Into<String>) -> CheckRes {
    Err((name.to_owned(), msg.into()))
}

fn err_pair(name: &str, err: impl std::fmt::Display) -> (String, String) {
    (name.to_owned(), err.to_string())
}

struct ReplayTrace {
    models: Vec<DesktopValue>,
    effects: Vec<Vec<DesktopEffect>>,
    scenes: Vec<DesktopScene>,
    subs: Vec<Vec<(String, u64)>>,
}

struct RollbackSnapshot {
    clock: DesktopClock,
    poll: ReconciledSubscription,
    frame_last: Option<u64>,
    req_count: usize,
}

fn replay_event_for(
    inst: &DesktopWidgetInstance,
    seed: u64,
    step: u64,
) -> Result<QueuedEvent, (String, String)> {
    let rev = inst
        .subscriptions()
        .get("seconds")
        .ok_or_else(|| err_pair("replay-sub-missing", "seconds missing"))?
        .revision;
    if ((seed >> (step & 31)) & 1) == 1 && step.is_multiple_of(2) {
        return Ok(QueuedEvent::Activate {
            node_key: "mode".to_owned(),
            tag: "Toggle".to_owned(),
        });
    }
    Ok(QueuedEvent::WallClockTick {
        key: "seconds".to_owned(),
        revision: rev,
        clock: DesktopClock {
            unix_s: BASE_UNIX + step as i64,
            time: format!("18:43:{step:02}"),
            weekday: "Fri".to_owned(),
            date: "1 Jan".to_owned(),
            timezone: Some("UTC".to_owned()),
        },
    })
}

fn record_trace_step(
    trace: &mut ReplayTrace,
    inst: &DesktopWidgetInstance,
    emitted: Vec<DesktopEffect>,
) {
    trace.models.push(inst.model().clone());
    trace.effects.push(emitted);
    trace.scenes.push(inst.scene().clone());
    trace.subs.push(
        inst.subscriptions()
            .iter()
            .map(|(k, v)| (k.clone(), v.revision))
            .collect(),
    );
}

fn execute_replay(seed: u64) -> Result<ReplayTrace, (String, String)> {
    let bundle = DesktopModuleBundle::compile_from_source("local.replay", STATEFUL_REPLAY_SCRIPT)
        .map_err(|e| err_pair("replay-compile", e))?;
    let ctx = build_context(CtxSpec::dark(BASE_UNIX, "18:42:56"));
    let (mut inst, init_out) = DesktopWidgetInstance::mount("r-1", bundle, ctx, 0)
        .map_err(|e| err_pair("replay-mount", e))?;
    let mut tracks = SceneTrackState::default();
    tracks.sync_scene(inst.scene(), 0, false);

    let mut trace = ReplayTrace {
        models: Vec::new(),
        effects: Vec::new(),
        scenes: Vec::new(),
        subs: Vec::new(),
    };
    record_trace_step(&mut trace, &inst, init_out.emitted_effects);

    for step in 1..=6u64 {
        let now_ms = step * 1_000;
        let ev = replay_event_for(&inst, seed, step)?;
        let out = inst
            .dispatch_event(ev, now_ms)
            .map_err(|e| err_pair("replay-step", e))?;
        tracks.sync_scene(inst.scene(), now_ms, false);
        if model_f64(&inst, ModelKey::Upvalue) != Some(1.0) {
            return Err(err_pair(
                "stateful-upvalue-leaked",
                format!(
                    "expected upvalue==1.0, got {:?}",
                    model_f64(&inst, ModelKey::Upvalue)
                ),
            ));
        }
        record_trace_step(&mut trace, &inst, out.emitted_effects);
    }
    Ok(trace)
}

pub(super) fn check_pure_replay_determinism(seed: u64) -> CheckRes {
    let a = execute_replay(seed)?;
    let b = execute_replay(seed)?;
    let checks = [
        (a.models == b.models, "replay-models-diverged", "models"),
        (a.effects == b.effects, "replay-effects-diverged", "effects"),
        (a.scenes == b.scenes, "replay-scenes-diverged", "scenes"),
        (a.subs == b.subs, "replay-subs-diverged", "subscriptions"),
    ];
    for (same, code, label) in checks {
        if !same {
            return fail(code, format!("{label} differed across identical replays"));
        }
    }
    Ok(())
}

pub(super) fn check_static_theme_refresh_and_immutability() -> CheckRes {
    let bundle = DesktopModuleBundle::compile_from_source("local.static", STATIC_THEME_SCRIPT)
        .map_err(|e| err_pair("static-compile", e))?;
    let ctx_dark = build_context(CtxSpec::dark(BASE_UNIX, "18:42:56"));
    let (mut inst, _) = DesktopWidgetInstance::mount("st-1", bundle, ctx_dark, 0)
        .map_err(|e| err_pair("static-mount", e))?;
    if !inst.subscriptions().is_empty() {
        return fail(
            "static-has-subs",
            "static widget must have zero subscriptions",
        );
    }
    let ctx_light = build_context(CtxSpec {
        unix_s: BASE_UNIX,
        time: "18:42:56",
        tz: "UTC",
        rev: 2,
        light: true,
    });
    let out = inst
        .dispatch_event(
            QueuedEvent::ContextRefresh {
                context: Box::new(ctx_light.clone()),
            },
            500,
        )
        .map_err(|e| err_pair("static-refresh", e))?;
    if !out.scene_changed {
        return fail(
            "static-theme-no-refresh",
            "static widget did not refresh scene on theme change",
        );
    }
    if model_f64(&inst, ModelKey::InitCalls) != Some(1.0) {
        return fail("static-rerun-init", "theme refresh re-ran init");
    }
    if inst.context().theme.revision != ctx_light.theme.revision {
        return fail("static-ctx-mismatch", "context theme revision not updated");
    }
    Ok(())
}

fn mount_rollback_fixture() -> Result<DesktopWidgetInstance, (String, String)> {
    let manifest_toml = r#"
id = "local.fail-rb"
name = "FailRollback"
version = "1.0.0"
kinds = ["desktop"]
capabilities = ["ui", "clock", "timer", "system"]
[desktop]
api = 1
preferred_size = [100, 100]
min_size = [50, 50]
[permissions.services]
read = ["system.cpu"]
"#;
    let manifest = ExtensionManifest::from_toml_str(manifest_toml, Path::new("manifest.toml"))
        .map_err(|e| err_pair("rb-manifest", e))?;
    let perms = compile_desktop_permissions(&manifest).map_err(|e| err_pair("rb-perms", e))?;
    let bundle = DesktopModuleBundle::compile_from_source("local.fail-rb", FAILING_UPDATE_SCRIPT)
        .map_err(|e| err_pair("rb-compile", e))?;
    let ctx = build_context(CtxSpec::dark(BASE_UNIX, "18:42:56"));
    let (mut inst, _) =
        DesktopWidgetInstance::mount_with_permissions("rb-1", (bundle, Some(perms)), ctx, 0)
            .map_err(|e| err_pair("rb-mount", e))?;
    let out = inst
        .dispatch_event(
            QueuedEvent::Activate {
                node_key: "req".to_owned(),
                tag: "StartReq".to_owned(),
            },
            100,
        )
        .map_err(|e| err_pair("rb-start-req", e))?;
    if out.emitted_effects.len() != 1 || inst.active_requests().len() != 1 {
        return Err(err_pair("rb-req-setup", "expected 1 active request"));
    }
    Ok(inst)
}

fn rollback_events(inst: &DesktopWidgetInstance) -> Result<Vec<QueuedEvent>, (String, String)> {
    let corr = inst
        .active_requests()
        .get("r1")
        .ok_or_else(|| err_pair("rb-missing-req", "r1 missing"))?
        .correlation
        .clone();
    Ok(vec![
        QueuedEvent::WallClockTick {
            key: "clk".to_owned(),
            revision: inst.subscriptions()["clk"].revision,
            clock: DesktopClock {
                unix_s: BASE_UNIX + 99,
                time: "19:00:00".to_owned(),
                weekday: "Fri".to_owned(),
                date: "1 Jan".to_owned(),
                timezone: Some("UTC".to_owned()),
            },
        },
        QueuedEvent::EveryTick {
            key: "poll".to_owned(),
            revision: inst.subscriptions()["poll"].revision,
            now_ms: 3_500,
        },
        QueuedEvent::FrameSample {
            key: "anim".to_owned(),
            revision: inst.subscriptions()["anim"].revision,
            now_ms: 4_000,
        },
        QueuedEvent::EffectResult {
            correlation: corr,
            ok: true,
            value: Some(DesktopValue::Number(42.0)),
            error: None,
        },
    ])
}

fn assert_rollback_unchanged(inst: &DesktopWidgetInstance, snap: &RollbackSnapshot) -> CheckRes {
    if inst.context().clock != snap.clock {
        return fail("rb-clock-mutated", "failed update mutated context.clock");
    }
    let poll_after = &inst.subscriptions()["poll"];
    if poll_after.tick_index != snap.poll.tick_index
        || poll_after.next_due_ms != snap.poll.next_due_ms
    {
        return fail(
            "rb-every-mutated",
            "failed update mutated every tick_index/next_due_ms",
        );
    }
    if inst.subscriptions()["anim"].last_frame_ms != snap.frame_last {
        return fail(
            "rb-frame-mutated",
            "failed update mutated frame last_frame_ms",
        );
    }
    if inst.active_requests().len() != snap.req_count {
        return fail(
            "rb-request-mutated",
            "failed update mutated active_requests",
        );
    }
    Ok(())
}

pub(super) fn check_failed_update_atomic_rollback() -> CheckRes {
    let mut inst = mount_rollback_fixture()?;
    let snap = RollbackSnapshot {
        clock: inst.context().clock.clone(),
        poll: inst.subscriptions()["poll"].clone(),
        frame_last: inst.subscriptions()["anim"].last_frame_ms,
        req_count: inst.active_requests().len(),
    };
    for (idx, ev) in rollback_events(&inst)?.into_iter().enumerate() {
        if inst.dispatch_event(ev, 1_000 + idx as u64 * 100).is_ok() {
            return fail(
                "rb-expected-err",
                format!("event {idx} unexpectedly succeeded"),
            );
        }
        assert_rollback_unchanged(&inst, &snap)?;
        inst.clear_quarantine();
    }
    Ok(())
}

fn assert_mount_denies(label: &str, probe: PermProbe<'_>) -> CheckRes {
    let src = perm_denied_script(probe);
    let bundle = DesktopModuleBundle::compile_from_source("local.fc", &src)
        .map_err(|e| err_pair("fc-compile", e))?;
    let ctx = build_context(CtxSpec::dark(BASE_UNIX, "00:00:00"));
    if DesktopWidgetInstance::mount("fc", bundle, ctx, 0).is_ok() {
        return fail(
            "perm-fail-open",
            format!("default mount() allowed undeclared {label}"),
        );
    }
    Ok(())
}

fn assert_manifest_denies(label: &str, caps_line: &str) -> CheckRes {
    let toml = format!(
        "id = \"local.bare\"\nname = \"Bare\"\nversion = \"1.0.0\"\nkinds = [\"desktop\"]\n{caps_line}\n[desktop]\napi = 1\npreferred_size = [100, 100]\nmin_size = [50, 50]\n"
    );
    if ExtensionManifest::from_toml_str(&toml, Path::new("m.toml")).is_ok() {
        return fail(
            "manifest-fail-open",
            format!("manifest accepted {label} without rules"),
        );
    }
    Ok(())
}

pub(super) fn check_permission_fail_closed() -> CheckRes {
    let denied_effects = [
        (
            "ipc.call",
            r#"{ kind = "ipc.call", key = "k", rule = "r", tag = "T" }"#,
        ),
        (
            "process.run",
            r#"{ kind = "process.run", key = "k", rule = "r", tag = "T" }"#,
        ),
        (
            "request",
            r#"{ kind = "request", key = "k", source = "system.cpu", tag = "T" }"#,
        ),
    ];
    for (label, lit) in denied_effects {
        assert_mount_denies(
            label,
            PermProbe {
                effects: lit,
                subs: "",
            },
        )?;
    }
    let denied_subs = [
        (
            "ipc.receive",
            r#"{ kind = "ipc.receive", key = "k", rule = "r", tag = "T" }"#,
        ),
        (
            "service",
            r#"{ kind = "service", key = "k", source = "system.cpu", tag = "T" }"#,
        ),
    ];
    for (label, lit) in denied_subs {
        assert_mount_denies(
            label,
            PermProbe {
                effects: "",
                subs: lit,
            },
        )?;
    }
    let bare_caps = [
        ("bare-ipc", r#"capabilities = ["ui", "ipc"]"#),
        ("bare-process", r#"capabilities = ["ui", "process"]"#),
        ("bare-system", r#"capabilities = ["ui", "system"]"#),
    ];
    for (label, caps_line) in bare_caps {
        assert_manifest_denies(label, caps_line)?;
    }
    Ok(())
}
