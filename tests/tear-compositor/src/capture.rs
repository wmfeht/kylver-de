// SPDX-License-Identifier: MIT

use std::path::PathBuf;

use kylver_compositor::capture::{CaptureActionOutcome, CaptureManager, resolve_target_region};
use kylver_core::Size;
use kylver_gpu::CaptureCropRect;
use kylver_protocol::ipc::{
    CaptureAction, CaptureAudioMode, CaptureOverlayMode, CaptureTarget, WindowSummary,
};
use serde::{Deserialize, Serialize};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};
use tempfile::TempDir;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum CaptureModelAction {
    ResolveRegion {
        out_w: i32,
        out_h: i32,
        target: RegionCase,
        even_dimensions: bool,
    },
    QueueScreenshot(RegionCase),
    StartRecording {
        target: RegionCase,
        fps: u32,
    },
    StopRecording,
    ToggleRecording {
        target: RegionCase,
        fps: u32,
    },
    OpenOverlay,
    ProcessHeadless,
    PollCompletions,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RegionCase {
    FullScreen,
    ValidSubRegion,
    OddSubRegion,
    NegativeOriginPartial,
    CompletelyOffLeft,
    CompletelyOffRight,
    ZeroWidth,
    HugeU32Width,
    ValidWindow,
    OffScreenWindow,
    ZeroGeomWindow,
    MissingWindow,
}

pub struct CaptureApp {
    pub _tmp: TempDir,
    pub dir: PathBuf,
    pub mgr: CaptureManager,
    pub seq: u32,
    pub err: Option<(String, String)>,
}

#[derive(Clone, Debug, Serialize)]
pub struct CaptureSnap {
    pub is_recording: bool,
    pub has_pending_one_shot: bool,
    pub has_work_due: bool,
}

pub struct CaptureHost;

fn sample_windows() -> Vec<WindowSummary> {
    vec![
        WindowSummary {
            id: 1,
            workspace_id: 1,
            app_id: "term".to_owned(),
            title: "Term".to_owned(),
            focused: true,
            floating: false,
            fullscreen: false,
            geometry: [100, 100, 401, 301],
            ..WindowSummary::default()
        },
        WindowSummary {
            id: 2,
            workspace_id: 1,
            app_id: "offscreen".to_owned(),
            title: "Off".to_owned(),
            focused: false,
            floating: true,
            fullscreen: false,
            geometry: [-500, -500, 200, 200],
            ..WindowSummary::default()
        },
        WindowSummary {
            id: 3,
            workspace_id: 1,
            app_id: "zero".to_owned(),
            title: "Zero".to_owned(),
            focused: false,
            floating: false,
            fullscreen: false,
            geometry: [10, 10, 0, 100],
            ..WindowSummary::default()
        },
    ]
}

fn to_target(case: RegionCase) -> CaptureTarget {
    match case {
        RegionCase::FullScreen => CaptureTarget::FullScreen,
        RegionCase::ValidSubRegion => CaptureTarget::Region {
            x: 100,
            y: 80,
            width: 320,
            height: 240,
        },
        RegionCase::OddSubRegion => CaptureTarget::Region {
            x: 15,
            y: 15,
            width: 101,
            height: 77,
        },
        RegionCase::NegativeOriginPartial => CaptureTarget::Region {
            x: -50,
            y: -40,
            width: 200,
            height: 150,
        },
        RegionCase::CompletelyOffLeft => CaptureTarget::Region {
            x: -500,
            y: -500,
            width: 100,
            height: 100,
        },
        RegionCase::CompletelyOffRight => CaptureTarget::Region {
            x: 5000,
            y: 5000,
            width: 100,
            height: 100,
        },
        RegionCase::ZeroWidth => CaptureTarget::Region {
            x: 10,
            y: 10,
            width: 0,
            height: 100,
        },
        RegionCase::HugeU32Width => CaptureTarget::Region {
            x: -100,
            y: 0,
            width: u32::MAX,
            height: 500,
        },
        RegionCase::ValidWindow => CaptureTarget::Window { id: 1 },
        RegionCase::OffScreenWindow => CaptureTarget::Window { id: 2 },
        RegionCase::ZeroGeomWindow => CaptureTarget::Window { id: 3 },
        RegionCase::MissingWindow => CaptureTarget::Window { id: 999 },
    }
}

struct CaptureOutput {
    size: Size,
    windows: Vec<WindowSummary>,
}

impl CaptureOutput {
    fn send(
        &self,
        mgr: &mut CaptureManager,
        action: CaptureAction,
    ) -> Result<CaptureActionOutcome, String> {
        mgr.handle_action(action, self.size, &self.windows, "wayland-tear", true)
    }
}

// Keep the action's bounds independent of the Size passed to the resolver.
struct RegionOutput {
    out_w: i32,
    out_h: i32,
    sz: Size,
}

impl RegionOutput {
    fn supports_even_crop(&self) -> bool {
        self.out_w >= 2 && self.out_h >= 2
    }
}

fn invalid_even_dimensions(w: i32, h: i32) -> bool {
    w % 2 != 0 || h % 2 != 0 || w < 2 || h < 2
}

fn check_region(
    target: RegionCase,
    (out_w, out_h): (i32, i32),
    even_dimensions: bool,
    wins: &[WindowSummary],
) -> Result<(), (String, String)> {
    let sz = Size::new(out_w, out_h);
    let output = RegionOutput { out_w, out_h, sz };
    let Ok((rect, _)) = resolve_target_region(to_target(target), sz, wins, even_dimensions) else {
        if target == RegionCase::FullScreen && output.supports_even_crop() {
            return Err((
                "fullscreen-valid".to_owned(),
                format!("FullScreen failed on {sz:?}"),
            ));
        }
        return Ok(());
    };
    check_dimensions(rect, target, sz, even_dimensions)?;
    check_crop(rect, target, &output, even_dimensions)?;
    check_coverage(rect, target, &output, even_dimensions)
}

fn check_dimensions(
    [x, y, w, h]: [i32; 4],
    target: RegionCase,
    sz: Size,
    even_dimensions: bool,
) -> Result<(), (String, String)> {
    // Invariant 1: non-empty & positive
    let invalid_origin = x < 0 || y < 0;
    if invalid_origin || non_positive_extent(w, h) {
        return Err((
            "region-positive".to_owned(),
            format!(
                "resolve_target_region({target:?}, {sz:?}, even={even_dimensions}) -> [{x},{y},{w},{h}]"
            ),
        ));
    }
    // Invariant 2: even_dimensions => w and h are even >= 2
    if even_dimensions && invalid_even_dimensions(w, h) {
        return Err((
            "region-even-dims".to_owned(),
            format!("even_dimensions=true returned [{x},{y},{w},{h}]"),
        ));
    }
    Ok(())
}

fn check_crop(
    [x, y, w, h]: [i32; 4],
    target: RegionCase,
    output: &RegionOutput,
    even_dimensions: bool,
) -> Result<(), (String, String)> {
    let RegionOutput { out_w, out_h, sz } = *output;
    // Invariant 3: resolved region MUST fit strictly inside the actual output_size
    // (so CaptureCropRect::validate((out_w, out_h)) succeeds!).
    if out_w > 0 && out_h > 0 {
        let crop = CaptureCropRect::new(x as u32, y as u32, w as u32, h as u32);
        if let Err(e) = crop.validate((out_w as u32, out_h as u32)) {
            return Err((
                "region-fits-actual-output".to_owned(),
                format!(
                    "resolve_target_region({target:?}, {sz:?}, even={even_dimensions}) returned [{x},{y},{w},{h}] which fails CaptureCropRect::validate(({out_w},{out_h})): {e}"
                ),
            ));
        }
    }
    Ok(())
}

fn check_coverage(
    [x, y, w, h]: [i32; 4],
    target: RegionCase,
    output: &RegionOutput,
    even_dimensions: bool,
) -> Result<(), (String, String)> {
    // Invariant 4: completely disjoint off-screen regions must be rejected, not silently clamped to a 1x1 corner!
    if matches!(
        target,
        RegionCase::CompletelyOffLeft
            | RegionCase::CompletelyOffRight
            | RegionCase::OffScreenWindow
    ) {
        return Err((
            "reject-disjoint-offscreen-region".to_owned(),
            format!(
                "resolve_target_region accepted completely off-screen {target:?} as [{x},{y},{w},{h}] instead of returning Err"
            ),
        ));
    }
    // Invariant 5: HugeU32Width (x=-100, width=u32::MAX) spans [-100, ~4.29B)
    // which covers the entire output width 0..out_w (modulo even rounding).
    if target == RegionCase::HugeU32Width && output.supports_even_crop() {
        let RegionOutput { out_w, sz, .. } = *output;
        let expected_w = if even_dimensions { out_w & !1 } else { out_w };
        if x != 0 || w != expected_w {
            return Err((
                "huge-u32-width-covers-output".to_owned(),
                format!(
                    "resolve_target_region(HugeU32Width, {sz:?}, even={even_dimensions}) returned [{x},{y},{w},{h}], expected x=0 w={expected_w}"
                ),
            ));
        }
    }
    Ok(())
}

fn non_positive_extent(w: i32, h: i32) -> bool {
    w <= 0 || h <= 0
}

impl CaptureApp {
    fn queue_screenshot(&mut self, output: &CaptureOutput, case: RegionCase) {
        let path = self
            .dir
            .join(format!("shot-{}.png", self.seq))
            .to_string_lossy()
            .into_owned();
        self.seq += 1;
        let res = output.send(
            &mut self.mgr,
            CaptureAction::Screenshot {
                target: to_target(case),
                include_cursor: false,
                copy_to_clipboard: false,
                save_path: Some(path),
                annotate: false,
            },
        );
        if res.is_ok() && !self.mgr.has_pending_one_shot() {
            self.err = Some((
                "screenshot-sets-pending".to_owned(),
                "queued screenshot but has_pending_one_shot is false".to_owned(),
            ));
        }
    }

    fn start_recording(&mut self, output: &CaptureOutput, target: RegionCase, fps: u32) {
        let was_rec = self.mgr.is_recording();
        let path = self
            .dir
            .join(format!("rec-{}.mp4", self.seq))
            .to_string_lossy()
            .into_owned();
        self.seq += 1;
        let res = output.send(
            &mut self.mgr,
            CaptureAction::RecordStart {
                target: to_target(target),
                include_cursor: true,
                audio: CaptureAudioMode::None,
                fps,
                save_path: Some(path),
            },
        );
        if was_rec && res.is_ok() {
            self.err = Some((
                "no-double-recording".to_owned(),
                "RecordStart succeeded while recording already active".to_owned(),
            ));
            return;
        }
        if res.is_ok() {
            let snap = self.mgr.status_snapshot();
            if !snap.recording || !(10..=120).contains(&snap.fps) {
                self.err = Some((
                    "recording-snap-valid".to_owned(),
                    format!("invalid recording snapshot: {snap:?}"),
                ));
            }
        }
    }

    fn stop_recording(&mut self, output: &CaptureOutput) {
        let was_rec = self.mgr.is_recording();
        let res = output.send(&mut self.mgr, CaptureAction::RecordStop);
        if was_rec != res.is_ok() {
            self.err = Some((
                "stop-matches-active".to_owned(),
                format!("was_rec={was_rec} but RecordStop res={res:?}"),
            ));
            return;
        }
        if self.mgr.is_recording() {
            self.err = Some((
                "stop-clears-recording".to_owned(),
                "still recording after RecordStop".to_owned(),
            ));
        }
    }

    fn toggle_recording(&mut self, output: &CaptureOutput, target: RegionCase, fps: u32) {
        let was_rec = self.mgr.is_recording();
        let res = output.send(
            &mut self.mgr,
            CaptureAction::RecordToggle {
                target: to_target(target),
                include_cursor: false,
                audio: CaptureAudioMode::None,
                fps,
            },
        );
        if was_rec && res.is_err() {
            self.err = Some((
                "toggle-stops-active".to_owned(),
                format!("RecordToggle failed to stop active recording: {res:?}"),
            ));
        }
    }

    fn open_overlay(&mut self, output: &CaptureOutput) {
        let res = output.send(
            &mut self.mgr,
            CaptureAction::Overlay {
                mode: Some(CaptureOverlayMode::Screenshot),
            },
        );
        if !matches!(
            res,
            Ok(CaptureActionOutcome::OpenOverlay {
                mode: CaptureOverlayMode::Screenshot
            })
        ) {
            self.err = Some(("open-overlay".to_owned(), format!("got {res:?}")));
        }
    }
}

impl Host for CaptureHost {
    type App = CaptureApp;
    type Action = CaptureModelAction;
    type Reply = ();
    type Snap = CaptureSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<CaptureApp, Failure> {
        let tmp = tempfile::tempdir()
            .map_err(|e| Failure::assert("tempdir", format!("tempdir failed: {e}")))?;
        let dir = tmp.path().to_path_buf();
        Ok(CaptureApp {
            _tmp: tmp,
            dir,
            mgr: CaptureManager::new(),
            seq: 1,
            err: None,
        })
    }

    fn act(
        &self,
        app: &mut CaptureApp,
        action: CaptureModelAction,
        _ctx: &HostCtx,
    ) -> Result<(), Failure> {
        app.err = None;
        let wins = sample_windows();
        let output_size = Size::new(1920, 1080);
        let output = CaptureOutput {
            size: output_size,
            windows: wins,
        };
        match action {
            CaptureModelAction::ResolveRegion {
                out_w,
                out_h,
                target,
                even_dimensions,
            } => {
                app.err =
                    check_region(target, (out_w, out_h), even_dimensions, &output.windows).err();
            }
            CaptureModelAction::QueueScreenshot(case) => app.queue_screenshot(&output, case),
            CaptureModelAction::StartRecording { target, fps } => {
                app.start_recording(&output, target, fps)
            }
            CaptureModelAction::StopRecording => app.stop_recording(&output),
            CaptureModelAction::ToggleRecording { target, fps } => {
                app.toggle_recording(&output, target, fps)
            }
            CaptureModelAction::OpenOverlay => app.open_overlay(&output),
            CaptureModelAction::ProcessHeadless => {
                app.mgr.process_headless_captures();
            }
            CaptureModelAction::PollCompletions => {
                let _ = app.mgr.poll_completions();
            }
        }
        Ok(())
    }

    fn observe(&self, app: &CaptureApp, _ctx: &HostCtx) -> Option<CaptureSnap> {
        Some(CaptureSnap {
            is_recording: app.mgr.is_recording(),
            has_pending_one_shot: app.mgr.has_pending_one_shot(),
            has_work_due: app.mgr.has_work_due(),
        })
    }
}

pub struct CaptureTest;

impl Test for CaptureTest {
    type State = ();
    type Action = CaptureModelAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "capture".to_owned(),
            description: Some(
                "CaptureManager headless screenshot/recording lifecycle and resolve_target_region geometry clamping"
                    .to_owned(),
            ),
            max_steps: Some(20),
            bug: None,
            services: None,
            hosts: vec!["cap".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("cap", CaptureHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<CaptureModelAction>> {
        let mut out = Vec::new();
        // Representative ResolveRegion cases (including known-buggy inputs at low weight so
        // CaptureManager lifecycle actions still explore deep multi-step sequences).
        for (ow, oh, target, even) in [
            (1920, 1080, RegionCase::FullScreen, false),
            (1920, 1080, RegionCase::ValidSubRegion, false),
            (1920, 1080, RegionCase::OddSubRegion, true),
            (1920, 1080, RegionCase::NegativeOriginPartial, true),
            (1920, 1080, RegionCase::HugeU32Width, false),
            (1920, 1080, RegionCase::ZeroWidth, false),
            (1920, 1080, RegionCase::ValidWindow, true),
            (1920, 1080, RegionCase::ZeroGeomWindow, false),
            (1920, 1080, RegionCase::MissingWindow, false),
            (1367, 769, RegionCase::FullScreen, true),
            (1367, 769, RegionCase::CompletelyOffLeft, false),
            (1920, 1080, RegionCase::CompletelyOffRight, true),
            (1920, 1080, RegionCase::OffScreenWindow, false),
            (1, 1, RegionCase::FullScreen, false),
            (0, 0, RegionCase::FullScreen, true),
        ] {
            out.push(Choice::exact(CaptureModelAction::ResolveRegion {
                out_w: ow,
                out_h: oh,
                target,
                even_dimensions: even,
            }));
        }
        for case in [
            RegionCase::FullScreen,
            RegionCase::ValidSubRegion,
            RegionCase::OddSubRegion,
            RegionCase::ValidWindow,
            RegionCase::MissingWindow,
            RegionCase::ZeroWidth,
        ] {
            out.push(Choice::exact(CaptureModelAction::QueueScreenshot(case)).weight(4));
            out.push(
                Choice::exact(CaptureModelAction::StartRecording {
                    target: case,
                    fps: 60,
                })
                .weight(3),
            );
        }
        out.push(
            Choice::exact(CaptureModelAction::StartRecording {
                target: RegionCase::FullScreen,
                fps: 0,
            })
            .weight(2),
        );
        out.push(
            Choice::exact(CaptureModelAction::StartRecording {
                target: RegionCase::FullScreen,
                fps: 999,
            })
            .weight(2),
        );
        out.push(Choice::exact(CaptureModelAction::StopRecording).weight(8));
        out.push(Choice::exact(CaptureModelAction::OpenOverlay).weight(2));
        out.push(Choice::exact(CaptureModelAction::ProcessHeadless).weight(8));
        out.push(Choice::exact(CaptureModelAction::PollCompletions).weight(6));
        out
    }

    fn act(&self, w: &mut World<'_, ()>, action: CaptureModelAction) -> Result<(), Failure> {
        w.send("cap", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        let app = w.app::<CaptureApp>("cap");
        if let Some((name, msg)) = &app.err {
            return Err(Failure::assert(name.clone(), msg.clone()));
        }
        Ok(())
    }
}
