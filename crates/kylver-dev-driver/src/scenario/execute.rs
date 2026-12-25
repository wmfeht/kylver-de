// SPDX-License-Identifier: MIT

use std::collections::HashMap;
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use image::RgbaImage;
use kylver_protocol::automation::{
    ErrorCode as Code, HelloRequest, Operation, VERSION, command::DesktopAction,
    geometry::Transform,
};
use serde_json::{Value, json};

use super::headless::{Backend, Run, Step, WindowAction};
use super::scene::{Bindings, Scene};
use super::snap::{self, SavedCapture};
use crate::isolated::Isolated;
use crate::isolated::private_host::{
    ParentDisplay, PrivateHost, PrivateHostConfig, backend_max_strength, check_require_strength,
};

#[derive(Debug)]
struct Refused(Code);

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "refused ({})", code_name(self.0))
    }
}

impl std::error::Error for Refused {}

fn code_name(code: Code) -> String {
    serde_json::to_value(code)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_else(|| format!("{code:?}").to_lowercase())
}

fn ensure_backend_supported(run: &Run) -> Result<()> {
    if run.backend == Backend::Headless
        && let Some(outputs) = &run.outputs
    {
        let default_only = outputs.len() == 1 && outputs[0].is_default_headless();
        ensure!(
            default_only,
            "{}:1 custom headless output layouts are preflighted, but kylver-test-host currently only launches a single 1440x900@120 output",
            run.name()
        );
    }
    if run.backend == Backend::Nested
        && let Some(outputs) = &run.outputs
    {
        ensure!(
            outputs.len() == 1,
            "{}:1 multi-output nested topology requires compositor dynamic virtual output IPC (currently single nested window output)",
            run.name()
        );
    }
    Ok(())
}

pub(super) fn headless(run: &Run) -> Result<()> {
    ensure_backend_supported(run)?;
    match run.backend {
        Backend::Headless => run_headless(run),
        Backend::Nested => run_nested(run),
    }
}

fn run_headless(run: &Run) -> Result<()> {
    let ceiling = backend_max_strength(Backend::Headless);
    let hello = HelloRequest {
        version: VERSION,
        timing: Some(run.timing),
        request: ["inspect", "window_manage", "desktop_manage"]
            .map(String::from)
            .to_vec(),
        client_name: None,
        dry_run: false,
        journal: false,
    };
    let (mut host, _) = Isolated::open(hello, run.clients, vec![], None).map_err(|code| {
        anyhow::anyhow!("{}:1 failed to start headless host ({code:?})", run.name())
    })?;
    let mut bridge = ClosureHost {
        route: |request| {
            let (op, args, deadline) = match request {
                Request::Command(op, args, deadline) => (op, args, deadline),
                Request::Hotplug(connected) => {
                    return host
                        .hotplug_output(connected)
                        .map(|()| Value::Null)
                        .map_err(|code| anyhow::Error::new(Refused(code)));
                }
                Request::SetModal { dialog, parent } => {
                    return host
                        .set_window_modal_ref(&dialog, &parent)
                        .map(|()| Value::Null)
                        .map_err(|code| anyhow::Error::new(Refused(code)));
                }
                Request::SetLocked(locked) => {
                    return host
                        .set_session_locked(locked)
                        .map(|()| Value::Null)
                        .map_err(|code| anyhow::Error::new(Refused(code)));
                }
            };
            check_require_strength(&args, ceiling)
                .map_err(|code| anyhow::Error::new(Refused(code)))?;
            match (op, deadline) {
                (Operation::DesktopSnapshot, Some(end)) => host.observation_before(end),
                (Operation::UiWait, Some(end)) => {
                    host.settle_before(end, args["timeout_ms"].as_u64().context("missing timeout")?)
                }
                _ => host.route(op, args),
            }
            .map_err(|code| anyhow::Error::new(Refused(code)))
        },
        capture: |_| anyhow::bail!("snap is rejected on backend \"headless\""),
    };
    run_steps_with_host(run, Path::new("target/scenario-failures"), &mut bridge)
}

fn run_nested(run: &Run) -> Result<()> {
    let parent = ParentDisplay::from_env().ok_or_else(|| {
        anyhow::anyhow!(
            "{}:1 nested backend requires a parent graphical display (WAYLAND_DISPLAY or DISPLAY)",
            run.name()
        )
    })?;
    let size = run
        .outputs
        .as_ref()
        .and_then(|o| o.first())
        .map_or([1440, 900], |spec| spec.size);
    let host = PrivateHost::spawn_nested(PrivateHostConfig {
        size,
        parent: &parent,
        compositor_bin: None,
        shell_bin: None,
        broker_bin: None,
    })?;
    let ceiling = host.max_outcome_strength();
    let mut backend = NestedBackend { host, ceiling };
    run_steps_with_host(run, Path::new("target/scenario-failures"), &mut backend)
}

struct NestedBackend {
    host: PrivateHost,
    ceiling: kylver_protocol::automation::OutcomeStrength,
}

impl StepHost for NestedBackend {
    fn request(&mut self, req: Request) -> Result<Value> {
        match req {
            Request::Hotplug(_) | Request::SetModal { .. } | Request::SetLocked(_) => {
                anyhow::bail!("fault injection requires headless backend")
            }
            Request::Command(op, args, _) => {
                check_require_strength(&args, self.ceiling)
                    .map_err(|code| anyhow::anyhow!("{op:?} strength refused ({code:?})"))?;
                self.host
                    .ensure_alive()
                    .map_err(|code| anyhow::anyhow!("private host unavailable ({code:?})"))?;
                anyhow::bail!("{op:?} is not yet bridged over nested control IPC")
            }
        }
    }

    fn capture(&mut self, region: Option<[u32; 4]>) -> Result<(RgbaImage, u32, Transform)> {
        let image = self
            .host
            .capture_gpu_frame(region, Duration::from_secs(5))
            .map_err(|code| anyhow::anyhow!("nested GPU readback refused ({code:?})"))?;
        let snap = self
            .host
            .snapshot()
            .map_err(|code| anyhow::anyhow!("nested snapshot refused ({code:?})"))?;
        let output = snap.outputs.first();
        let scale_120 = output.map_or(120, |o| o.scale_120);
        let transform = output.map_or(Transform::Normal, |o| quarter_turn_transform(o.transform));
        Ok((image, scale_120, transform))
    }
}

trait StepHost {
    fn request(&mut self, req: Request) -> Result<Value>;
    fn capture(&mut self, region: Option<[u32; 4]>) -> Result<(RgbaImage, u32, Transform)> {
        let _ = region;
        anyhow::bail!("nested GPU readback source is unavailable for snap")
    }
}

struct ClosureHost<R, C> {
    route: R,
    capture: C,
}

impl<R, C> StepHost for ClosureHost<R, C>
where
    R: FnMut(Request) -> Result<Value>,
    C: FnMut(Option<[u32; 4]>) -> Result<(RgbaImage, u32, Transform)>,
{
    fn request(&mut self, req: Request) -> Result<Value> {
        (self.route)(req)
    }

    fn capture(&mut self, region: Option<[u32; 4]>) -> Result<(RgbaImage, u32, Transform)> {
        (self.capture)(region)
    }
}

fn quarter_turn_transform(turns: u8) -> Transform {
    match turns % 4 {
        1 => Transform::Rotate90,
        2 => Transform::Rotate180,
        3 => Transform::Rotate270,
        _ => Transform::Normal,
    }
}

pub(crate) enum Request {
    Command(Operation, Value, Option<Instant>),
    Hotplug(bool),
    SetModal { dialog: String, parent: String },
    SetLocked(bool),
}

struct ExecState {
    bindings: Bindings,
    closing: Vec<String>,
    captures: HashMap<String, SavedCapture>,
    capture_meta: HashMap<String, (u32, Transform)>,
}

#[cfg(test)]
fn run_steps(run: &Run, route: impl FnMut(Request) -> Result<Value>) -> Result<()> {
    let mut bridge = ClosureHost {
        route,
        capture: |_| anyhow::bail!("capture unavailable"),
    };
    run_steps_with_host(run, Path::new("target/scenario-failures"), &mut bridge)
}

#[cfg(test)]
pub(crate) fn run_steps_with_capture(
    run: &Run,
    failure_root: &Path,
    route: impl FnMut(Request) -> Result<Value>,
    capture: impl FnMut(Option<[u32; 4]>) -> Result<(RgbaImage, u32, Transform)>,
) -> Result<()> {
    let mut bridge = ClosureHost { route, capture };
    run_steps_with_host(run, failure_root, &mut bridge)
}

fn run_steps_with_host(run: &Run, failure_root: &Path, host: &mut dyn StepHost) -> Result<()> {
    let mut state = ExecState {
        bindings: Bindings::default(),
        closing: Vec::new(),
        captures: HashMap::new(),
        capture_meta: HashMap::new(),
    };
    let mut failures = Vec::new();
    for (index, step) in run.steps.iter().enumerate() {
        let line = index + 2;
        let assertion = matches!(step, Step::Expect { .. });
        if !failures.is_empty() && !assertion {
            break;
        }
        let ctx = DispatchContext {
            run,
            failure_root,
            line,
        };
        if let Err(error) = dispatch(host, &mut state, &ctx, step) {
            failures.push(format!("{}:{line} {error:#}", run.name()));
            if !assertion {
                break;
            }
        }
    }
    ensure!(failures.is_empty(), "{}", failures.join("\n"));
    Ok(())
}

struct DispatchContext<'a> {
    run: &'a Run,
    failure_root: &'a Path,
    line: usize,
}

fn snapshot(host: &mut dyn StepHost, deadline: Option<Instant>) -> Result<Scene> {
    Ok(serde_json::from_value(host.request(Request::Command(
        Operation::DesktopSnapshot,
        json!({}),
        deadline,
    ))?)?)
}

fn dispatch_window(
    host: &mut dyn StepHost,
    state: &mut ExecState,
    window: &super::headless::Window,
    meta: ManageCtx<'_>,
) -> Result<()> {
    let target = state.bindings.get(&window.target)?;
    let mut args = serde_json::to_value(&window.action)?;
    args["window"] = json!(target);
    if let WindowAction::MoveOutput { output } = &window.action {
        args["output"] = json!(state.bindings.get(output)?);
    }
    let expect_error = meta.expect_error;
    manage(host, meta, args)?;
    if expect_error.is_none() && matches!(window.action, WindowAction::Close {}) {
        state.closing.push(target.to_owned());
    }
    Ok(())
}

fn dispatch_desktop(
    host: &mut dyn StepHost,
    bindings: &Bindings,
    desktop: &DesktopAction,
    meta: ManageCtx<'_>,
) -> Result<()> {
    let mut args = serde_json::to_value(desktop)?;
    if let DesktopAction::SwitchWorkspace { output, .. }
    | DesktopAction::SetLayout { output, .. }
    | DesktopAction::CycleLayout { output } = desktop
    {
        args["output"] = json!(bindings.get(output)?);
    }
    manage(host, meta, args)
}

fn dispatch(
    host: &mut dyn StepHost,
    state: &mut ExecState,
    ctx: &DispatchContext<'_>,
    step: &Step,
) -> Result<()> {
    match step {
        Step::Remember { remember, alias } => {
            state
                .bindings
                .remember(&snapshot(host, None)?, remember, alias)
        }
        Step::Window {
            window,
            expect_error,
        } => {
            let meta = ManageCtx {
                op: Operation::WindowManage,
                line: ctx.line,
                expect_error: expect_error.as_deref(),
            };
            dispatch_window(host, state, window, meta)
        }
        Step::Desktop {
            desktop,
            expect_error,
        } => {
            let meta = ManageCtx {
                op: Operation::DesktopManage,
                line: ctx.line,
                expect_error: expect_error.as_deref(),
            };
            dispatch_desktop(host, &state.bindings, desktop, meta)
        }
        Step::Fault { fault } => dispatch_fault(host, &state.bindings, fault),
        Step::Settle { settle } => {
            settle_scene(host, &state.closing, settle.timeout_ms)?;
            state.closing.clear();
            Ok(())
        }
        Step::Expect { expect, message } => {
            let result =
                snapshot(host, None).and_then(|scene| scene.matches(expect, &state.bindings));
            ensure!(
                result.with_context(|| message.clone())?,
                "{message} (expected {})",
                json!(expect)
            );
            Ok(())
        }
        Step::Snap { snap, alias } => {
            ensure!(
                ctx.run.backend == Backend::Nested,
                "snap is rejected on backend \"headless\": placeholder pixels cannot satisfy visual assertions"
            );
            run_readback_snap(ctx, (snap, alias.as_deref()), host, state)
        }
    }
}

struct AcquiredReadback {
    surface: Option<RgbaImage>,
    image: RgbaImage,
    scale_120: u32,
    transform: Transform,
    crop: [u32; 4],
    requested_region: Option<[u32; 4]>,
}

fn acquire_readback_image(
    spec: &snap::Snap,
    host: &mut dyn StepHost,
    state: &ExecState,
) -> Result<AcquiredReadback> {
    if let Some(parent_alias) = &spec.parent {
        let saved = state
            .captures
            .get(parent_alias)
            .with_context(|| format!("missing parent capture `{parent_alias}`"))?;
        let (scale_120, transform) = state
            .capture_meta
            .get(parent_alias)
            .copied()
            .unwrap_or((120, Transform::Normal));
        let region = spec.region_px.context("zoom snap requires region_px")?;
        let cropped = snap::crop_image(&saved.image, region)?;
        return Ok(AcquiredReadback {
            surface: Some(saved.image.clone()),
            image: cropped,
            scale_120,
            transform,
            crop: region,
            requested_region: Some(region),
        });
    }
    let (image, scale_120, transform) = host.capture(spec.region_px)?;
    if spec.region_px.is_none() {
        snap::reject_placeholder_pixels(&image)?;
    }
    let crop = [0, 0, image.width(), image.height()];
    Ok(AcquiredReadback {
        surface: None,
        image,
        scale_120,
        transform,
        crop,
        requested_region: spec.region_px,
    })
}

fn run_readback_snap(
    ctx: &DispatchContext<'_>,
    step: (&snap::Snap, Option<&str>),
    host: &mut dyn StepHost,
    state: &mut ExecState,
) -> Result<()> {
    let (spec, alias) = step;
    snap::ensure_supported_readback_snap(spec)?;
    let acquired = acquire_readback_image(spec, host, state)?;
    if let Some(expect) = &spec.expect {
        let frame = snap::ReadbackFrame {
            image: &acquired.image,
            scale_120: acquired.scale_120,
            transform: acquired.transform,
        };
        let outcome = snap::check_readback_snap(expect, &frame, &state.captures);
        if !outcome.errors.is_empty() {
            let prefix = expect.message.as_deref().unwrap_or("snap assertion failed");
            let reason = format!("{prefix}: {}", outcome.errors.join("; "));
            let dir = ctx.failure_root.join(ctx.run.name());
            let surface = acquired.surface.as_ref().unwrap_or(&acquired.image);
            let failure = snap::ReadbackFailure {
                scenario: &ctx.run.scenario,
                variant: &ctx.run.id,
                line: ctx.line,
                reason: &reason,
                expected: expect,
                surface,
                image: &acquired.image,
                crop: acquired.crop,
                requested_region: acquired.requested_region,
                scale_120: acquired.scale_120,
                transform: acquired.transform,
                errors: &outcome.errors,
            };
            snap::write_readback_failure_bundle(&dir, &failure)?;
            anyhow::bail!("{reason}");
        }
    }
    if let Some(name) = alias {
        state
            .capture_meta
            .insert(name.to_owned(), (acquired.scale_120, acquired.transform));
        state.captures.insert(
            name.to_owned(),
            SavedCapture {
                id: format!("nested-line-{}", ctx.line),
                image: acquired.image,
            },
        );
    }
    Ok(())
}

fn settle_scene(host: &mut dyn StepHost, closing: &[String], timeout_ms: u64) -> Result<()> {
    // xdg_toplevel.close is asynchronous. A settled snapshot may still contain the closing window.
    let deadline =
        (!closing.is_empty()).then(|| Instant::now() + Duration::from_millis(timeout_ms));
    if let Some(end) = deadline {
        loop {
            ensure!(Instant::now() < end, "timed out waiting for window removal");
            if !snapshot(host, Some(end))?.contains_any(closing) {
                break;
            }
            std::thread::sleep(
                end.saturating_duration_since(Instant::now())
                    .min(Duration::from_millis(5)),
            );
        }
    }
    let args = json!({"until":{"settled":true},"timeout_ms":timeout_ms});
    let scene: Scene = serde_json::from_value(host.request(Request::Command(
        Operation::UiWait,
        args,
        deadline,
    ))?)?;
    ensure!(
        scene.settled() && !scene.contains_any(closing),
        "desktop still moving"
    );
    Ok(())
}

fn dispatch_fault(
    host: &mut dyn StepHost,
    bindings: &Bindings,
    fault: &super::headless::Fault,
) -> Result<()> {
    let req = match fault {
        super::headless::Fault::Hotplug { hotplug_output } => Request::Hotplug(*hotplug_output),
        super::headless::Fault::SetModal { set_modal, parent } => Request::SetModal {
            dialog: bindings.get(set_modal)?.to_owned(),
            parent: bindings.get(parent)?.to_owned(),
        },
        super::headless::Fault::SetLocked { set_locked } => Request::SetLocked(*set_locked),
    };
    host.request(req).map(|_| ())
}

struct ManageCtx<'a> {
    op: Operation,
    line: usize,
    expect_error: Option<&'a str>,
}

fn manage(host: &mut dyn StepHost, meta: ManageCtx<'_>, mut args: Value) -> Result<()> {
    args["request_id"] = json!(format!("line-{}", meta.line));
    match host.request(Request::Command(meta.op, args, None)) {
        Ok(result) => {
            if let Some(expected) = meta.expect_error {
                anyhow::bail!(
                    "{:?} unexpectedly succeeded (expected error `{expected}`)",
                    meta.op
                );
            }
            ensure!(
                result["status"] == "accepted" && result["delivered"] == true,
                "{:?} delivery unconfirmed",
                meta.op
            );
            Ok(())
        }
        Err(error) => {
            let Some(expected) = meta.expect_error else {
                return Err(error);
            };
            let actual = error
                .downcast_ref::<Refused>()
                .map(|r| code_name(r.0))
                .with_context(|| {
                    format!("{:?} failed with unexpected error: {error:#}", meta.op)
                })?;
            ensure!(
                actual == expected,
                "{:?} returned error `{actual}` (expected `{expected}`)",
                meta.op
            );
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scenario::headless;

    fn commands(
        run: &Run,
        mut route: impl FnMut(Operation, Value, Option<Instant>) -> Result<Value>,
    ) -> Result<()> {
        run_steps(run, |request| match request {
            Request::Command(op, args, deadline) => route(op, args, deadline),
            Request::Hotplug(_) | Request::SetModal { .. } | Request::SetLocked(_) => {
                panic!("unexpected fault")
            }
        })
    }

    fn scenario(steps: &str) -> Run {
        let header = r#"{"version":1,"scenario":"tiles","host":"isolated","backend":"headless"}"#;
        headless::parse(&format!("{header}\n{steps}"))
            .expect("valid scenario")
            .remove(0)
    }

    fn scene() -> Value {
        json!({
            "outputs":[{"ref":"o1","active_workspace":1,"active_layout":"kylver.master","bounds_logical":[0,0,1440,900],"scale_120":120,"transform":0}],
            "windows":[
                {"ref":"w1","app_id":"org.kylver.Fixture1","workspace":1,"output":"o1","focused":true,
                "stashed":false,"floating":false,"settling":false,
                "desired_bounds_logical":[0,0,100,60],"visual_bounds_logical":[0,0,100,60]},
                {"ref":"w2","app_id":"org.kylver.Fixture2","workspace":1,"output":"o1","focused":false,
                "stashed":false,"floating":false,"settling":false,
                "desired_bounds_logical":[100,0,50,60],"visual_bounds_logical":[100,0,50,60]}
            ],
            "overview":false,"settling":false
        })
    }

    #[test]
    fn gathers_adjacent_assertion_failures_then_stops_before_mutations() {
        let run = scenario(
            r#"{"expect":{"overview":{"active":true}},"message":"overview missing"}
{"expect":{"settled":false},"message":"animation ended"}
{"desktop":{"action":"overview.open"}}"#,
        );
        let error = commands(&run, |op, _, _| {
            assert_eq!(op, Operation::DesktopSnapshot);
            Ok(scene())
        })
        .expect_err("false assertions")
        .to_string();
        assert!(error.contains("tiles/default:2 overview missing"));
        assert!(error.contains("tiles/default:3 animation ended"));
    }

    #[test]
    fn no_retry_or_next_action_on_uncertain_delivery() {
        let run = scenario(
            r#"{"remember":{"output":0},"as":"screen"}
{"desktop":{"action":"switch_workspace","output":"screen","workspace":2}}
{"desktop":{"action":"cycle_layout","output":"screen"}}"#,
        );
        let mut calls = 0;
        let error = commands(&run, |op, args, _| {
            if op == Operation::DesktopSnapshot {
                return Ok(scene());
            }
            calls += 1;
            assert_eq!(op, Operation::DesktopManage);
            assert_eq!(args["output"], "o1");
            Ok(json!({"status":"unknown"}))
        })
        .expect_err("unknown result");
        assert_eq!(calls, 1);
        assert!(error.to_string().contains("tiles/default:3"));
    }

    #[test]
    fn delayed_close_shares_a_deadline_with_layout_settlement() {
        let run = scenario(
            r#"{"remember":{"window":{"app_id":"org.kylver.Fixture1"}},"as":"one"}
{"window":{"ref":"one","action":"close"}}
{"settle":{"timeout_ms":5000}}
{"expect":{"window":{"ref":"one","absent":true}},"message":"still visible"}
{"settle":{"timeout_ms":1500}}"#,
        );
        let mut closed = scene();
        closed["windows"].as_array_mut().expect("windows").remove(0);
        let mut moving = closed.clone();
        moving["settling"] = json!(true);
        let accepted = json!({"status":"accepted","delivered":true});
        let mut replies = [
            (Operation::DesktopSnapshot, false, scene()),
            (Operation::WindowManage, false, accepted),
            (Operation::DesktopSnapshot, true, scene()),
            (Operation::DesktopSnapshot, true, moving),
            (Operation::UiWait, true, closed.clone()),
            (Operation::DesktopSnapshot, false, closed.clone()),
            (Operation::UiWait, false, closed),
        ]
        .into_iter();
        let mut end = None;
        commands(&run, |op, args, deadline| {
            let (expected, bounded, reply) = replies.next().expect("unexpected operation");
            assert_eq!((op, deadline.is_some()), (expected, bounded));
            if let Some(deadline) = deadline {
                assert_eq!(*end.get_or_insert(deadline), deadline);
            }
            if op == Operation::WindowManage {
                assert_eq!(args["window"], "w1");
            }
            Ok(reply)
        })
        .expect("settled after removal");
        assert_eq!(replies.len(), 0);
    }

    #[test]
    fn missing_close_times_out_without_replaying_or_continuing() {
        let run = scenario(
            r#"{"remember":{"window":{"app_id":"org.kylver.Fixture1"}},"as":"one"}
{"window":{"ref":"one","action":"close"}}
{"settle":{"timeout_ms":5}}
{"desktop":{"action":"overview.open"}}"#,
        );
        let mut closes = 0;
        let error = commands(&run, |op, _, _| match op {
            Operation::DesktopSnapshot => Ok(scene()),
            Operation::WindowManage => {
                closes += 1;
                Ok(json!({"status":"accepted","delivered":true}))
            }
            _ => panic!("unexpected operation {op:?}"),
        })
        .expect_err("window remained mapped");
        assert_eq!(closes, 1);
        assert!(
            error
                .to_string()
                .contains("tiles/default:4 timed out waiting for window removal")
        );
    }

    #[test]
    fn membership_checks_use_observed_output_and_workspace() {
        let run = scenario(
            r#"{"remember":{"output":0},"as":"screen"}
{"remember":{"window":{"app_id":"org.kylver.Fixture1"}},"as":"one"}
{"expect":{"window":{"ref":"one","workspace":1,"output":"screen"}},"message":"wrong place"}"#,
        );
        commands(&run, |_, _, _| Ok(scene())).expect("matching window");
        for (field, value) in [
            ("workspace", json!(2)),
            ("output", json!("screen")),
            ("output", json!("o2")),
            ("output", Value::Null),
        ] {
            let mut observed = scene();
            observed["windows"][0][field] = value;
            let error = commands(&run, |_, _, _| Ok(observed.clone())).expect_err(field);
            assert!(error.to_string().contains("tiles/default:4 wrong place"));
        }
    }

    #[test]
    fn geometry_requires_concrete_nonempty_tiles_and_resolved_bounds() {
        let run = scenario(
            r#"{"remember":{"window":{"app_id":"org.kylver.Fixture1"}},"as":"one"}
{"expect":{"window":{"ref":"one","bounds_match":true}},"message":"moved"}
{"expect":{"tiled_nonoverlap":true},"message":"overlap"}"#,
        );
        commands(&run, |_, _, _| Ok(scene())).expect("touching edges");
        for (window, key, value) in [
            (0, "desired_bounds_logical", Value::Null),
            (0, "visual_bounds_logical", json!([0, 0, 0, 20])),
            (0, "visual_bounds_logical", json!([-1, 0, 99, 60])),
            (1, "visual_bounds_logical", json!([99, 0, 25, 60])),
            (1, "workspace", json!(2)),
            (1, "output", json!("o2")),
            (1, "stashed", json!(true)),
            (1, "floating", json!(true)),
        ] {
            let mut invalid = scene();
            invalid["windows"][window][key] = value;
            assert!(
                commands(&run, |_, _, _| Ok(invalid.clone())).is_err(),
                "{key}"
            );
        }
    }

    #[test]
    fn inset_usable_hit_target_and_modal_predicates_match_exact_geometry() {
        let rich_scene = json!({
            "outputs":[{
                "ref":"o1","active_workspace":1,"active_layout":"kylver.master",
                "bounds_logical":[0,0,1440,900],"scale_120":120,"transform":0,
                "exclusive_zones":[32,0,0,0],"usable_bounds_logical":[0,32,1440,868]
            }],
            "windows":[
                {
                    "ref":"w1","app_id":"org.kylver.Fixture1","workspace":1,"output":"o1","focused":false,
                    "stashed":false,"floating":false,"settling":false,
                    "desired_bounds_logical":[0,32,720,868],"visual_bounds_logical":[0,32,720,868],
                    "decoration_insets":[28,2,2,2],"content_bounds_logical":[2,60,716,838],
                    "modal_parent":null
                },
                {
                    "ref":"w2","app_id":"org.kylver.Fixture2","workspace":1,"output":"o1","focused":true,
                    "stashed":false,"floating":true,"settling":false,
                    "desired_bounds_logical":[200,150,400,300],"visual_bounds_logical":[200,150,400,300],
                    "decoration_insets":[28,2,2,2],"content_bounds_logical":[202,178,396,270],
                    "modal_parent":"w1"
                }
            ],
            "blocking_modal":{"ref":"w2","protected":false},
            "overview":false,"settling":false
        });
        let run = scenario(
            r#"{"remember":{"output":0},"as":"screen"}
{"remember":{"window":{"app_id":"org.kylver.Fixture1"}},"as":"parent"}
{"remember":{"window":{"app_id":"org.kylver.Fixture2"}},"as":"dialog"}
{"expect":{"output":{"ref":"screen","exclusive_zones":[32,0,0,0],"usable_bounds_logical":[0,32,1440,868],"usable_insets_consistent":true}},"message":"usable"}
{"expect":{"window":{"ref":"parent","decoration_insets":[28,2,2,2],"content_bounds_logical":[2,60,716,838],"content_insets_consistent":true,"hit_target_in_content":true}},"message":"parent geometry"}
{"expect":{"window":{"ref":"dialog","modal_parent":"parent","hit_target_in_content":true}},"message":"dialog parent"}
{"expect":{"blocking_modal":{"active":true,"ref":"dialog"}},"message":"blocking modal"}"#,
        );
        commands(&run, |_, _, _| Ok(rich_scene.clone())).expect("geometry and modal predicates");

        let mut bad_usable = rich_scene.clone();
        bad_usable["outputs"][0]["usable_bounds_logical"] = json!([0, 0, 1440, 900]);
        assert!(commands(&run, |_, _, _| Ok(bad_usable.clone())).is_err());

        let mut bad_content = rich_scene.clone();
        bad_content["windows"][0]["content_bounds_logical"] = json!([0, 32, 720, 868]);
        assert!(commands(&run, |_, _, _| Ok(bad_content.clone())).is_err());

        let mut outside_usable = rich_scene.clone();
        outside_usable["windows"][0]["content_bounds_logical"] = json!([2, 0, 716, 20]);
        assert!(commands(&run, |_, _, _| Ok(outside_usable.clone())).is_err());
    }

    #[test]
    fn expect_error_verifies_refusal_code_and_fails_on_unexpected_success() {
        let run = scenario(
            r#"{"remember":{"window":{"app_id":"org.kylver.Fixture1"}},"as":"one"}
{"window":{"ref":"one","action":"focus"},"expect_error":"blocked"}"#,
        );
        commands(&run, |op, _, _| match op {
            Operation::DesktopSnapshot => Ok(scene()),
            Operation::WindowManage => Err(anyhow::Error::new(Refused(Code::Blocked))),
            _ => panic!("unexpected {op:?}"),
        })
        .expect("matching refusal");

        let wrong = commands(&run, |op, _, _| match op {
            Operation::DesktopSnapshot => Ok(scene()),
            Operation::WindowManage => Err(anyhow::Error::new(Refused(Code::StaleTarget))),
            _ => panic!("unexpected {op:?}"),
        })
        .expect_err("wrong error code");
        assert!(wrong.to_string().contains("expected `blocked`"), "{wrong}");

        let ok = commands(&run, |op, _, _| match op {
            Operation::DesktopSnapshot => Ok(scene()),
            Operation::WindowManage => Ok(json!({"status":"accepted","delivered":true})),
            _ => panic!("unexpected {op:?}"),
        })
        .expect_err("unexpected success");
        assert!(ok.to_string().contains("unexpectedly succeeded"), "{ok}");
    }
}
