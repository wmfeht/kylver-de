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
            maximized: false,
            urgent: false,
            geometry: [100, 100, 401, 301],
        },
        WindowSummary {
            id: 2,
            workspace_id: 1,
            app_id: "offscreen".to_owned(),
            title: "Off".to_owned(),
            focused: false,
            floating: true,
            fullscreen: false,
            maximized: false,
            urgent: false,
            geometry: [-500, -500, 200, 200],
        },
        WindowSummary {
            id: 3,
            workspace_id: 1,
            app_id: "zero".to_owned(),
            title: "Zero".to_owned(),
            focused: false,
            floating: false,
            fullscreen: false,
            maximized: false,
            urgent: false,
            geometry: [10, 10, 0, 100],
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

        match action {
            CaptureModelAction::ResolveRegion {
                out_w,
                out_h,
                target,
                even_dimensions,
            } => {
                let sz = Size::new(out_w, out_h);
                let tgt = to_target(target);
                let res = resolve_target_region(tgt, sz, &wins, even_dimensions);
                match res {
                    Ok(([x, y, w, h], _only_win)) => {
                        // Invariant 1: non-empty & positive
                        if x < 0 || y < 0 || w <= 0 || h <= 0 {
                            app.err = Some((
                                "region-positive".to_owned(),
                                format!(
                                    "resolve_target_region({target:?}, {sz:?}, even={even_dimensions}) -> [{x},{y},{w},{h}]"
                                ),
                            ));
                            return Ok(());
                        }
                        // Invariant 2: even_dimensions => w and h are even >= 2
                        if even_dimensions && (w % 2 != 0 || h % 2 != 0 || w < 2 || h < 2) {
                            app.err = Some((
                                "region-even-dims".to_owned(),
                                format!("even_dimensions=true returned [{x},{y},{w},{h}]"),
                            ));
                            return Ok(());
                        }
                        // Invariant 3: resolved region MUST fit strictly inside the actual output_size
                        // (so CaptureCropRect::validate((out_w, out_h)) succeeds!).
                        if out_w > 0 && out_h > 0 {
                            let crop = CaptureCropRect::new(x as u32, y as u32, w as u32, h as u32);
                            if let Err(e) = crop.validate((out_w as u32, out_h as u32)) {
                                app.err = Some((
                                    "region-fits-actual-output".to_owned(),
                                    format!(
                                        "resolve_target_region({target:?}, {sz:?}, even={even_dimensions}) returned [{x},{y},{w},{h}] which fails CaptureCropRect::validate(({out_w},{out_h})): {e}"
                                    ),
                                ));
                                return Ok(());
                            }
                        }
                        // Invariant 4: completely disjoint off-screen regions must be rejected, not silently clamped to a 1x1 corner!
                        if matches!(
                            target,
                            RegionCase::CompletelyOffLeft
                                | RegionCase::CompletelyOffRight
                                | RegionCase::OffScreenWindow
                        ) {
                            app.err = Some((
                                "reject-disjoint-offscreen-region".to_owned(),
                                format!(
                                    "resolve_target_region accepted completely off-screen {target:?} as [{x},{y},{w},{h}] instead of returning Err"
                                ),
                            ));
                            return Ok(());
                        }
                        // Invariant 5: HugeU32Width (x=-100, width=u32::MAX) spans [-100, ~4.29B)
                        // which covers the entire output width 0..out_w (modulo even rounding).
                        if target == RegionCase::HugeU32Width && out_w >= 2 && out_h >= 2 {
                            let expected_w = if even_dimensions { out_w & !1 } else { out_w };
                            if x != 0 || w != expected_w {
                                app.err = Some((
                                    "huge-u32-width-covers-output".to_owned(),
                                    format!(
                                        "resolve_target_region(HugeU32Width, {sz:?}, even={even_dimensions}) returned [{x},{y},{w},{h}], expected x=0 w={expected_w}"
                                    ),
                                ));
                                return Ok(());
                            }
                        }
                    }
                    Err(_) => {
                        // FullScreen on valid >= 2x2 output must never fail.
                        if target == RegionCase::FullScreen && out_w >= 2 && out_h >= 2 {
                            app.err = Some((
                                "fullscreen-valid".to_owned(),
                                format!("FullScreen failed on {sz:?}"),
                            ));
                        }
                    }
                }
            }
            CaptureModelAction::QueueScreenshot(case) => {
                let path = app
                    .dir
                    .join(format!("shot-{}.png", app.seq))
                    .to_string_lossy()
                    .into_owned();
                app.seq += 1;
                let res = app.mgr.handle_action(
                    CaptureAction::Screenshot {
                        target: to_target(case),
                        include_cursor: false,
                        copy_to_clipboard: false,
                        save_path: Some(path),
                    },
                    output_size,
                    &wins,
                    "wayland-tear",
                    true,
                );
                if res.is_ok() && !app.mgr.has_pending_one_shot() {
                    app.err = Some((
                        "screenshot-sets-pending".to_owned(),
                        "queued screenshot but has_pending_one_shot is false".to_owned(),
                    ));
                }
            }
            CaptureModelAction::StartRecording { target, fps } => {
                let was_rec = app.mgr.is_recording();
                let path = app
                    .dir
                    .join(format!("rec-{}.mp4", app.seq))
                    .to_string_lossy()
                    .into_owned();
                app.seq += 1;
                let res = app.mgr.handle_action(
                    CaptureAction::RecordStart {
                        target: to_target(target),
                        include_cursor: true,
                        audio: CaptureAudioMode::None,
                        fps,
                        save_path: Some(path),
                    },
                    output_size,
                    &wins,
                    "wayland-tear",
                    true,
                );
                if was_rec && res.is_ok() {
                    app.err = Some((
                        "no-double-recording".to_owned(),
                        "RecordStart succeeded while recording already active".to_owned(),
                    ));
                    return Ok(());
                }
                if res.is_ok() {
                    let snap = app.mgr.status_snapshot();
                    if !snap.recording || !(10..=120).contains(&snap.fps) {
                        app.err = Some((
                            "recording-snap-valid".to_owned(),
                            format!("invalid recording snapshot: {snap:?}"),
                        ));
                    }
                }
            }
            CaptureModelAction::StopRecording => {
                let was_rec = app.mgr.is_recording();
                let res = app.mgr.handle_action(
                    CaptureAction::RecordStop,
                    output_size,
                    &wins,
                    "wayland-tear",
                    true,
                );
                if was_rec != res.is_ok() {
                    app.err = Some((
                        "stop-matches-active".to_owned(),
                        format!("was_rec={was_rec} but RecordStop res={res:?}"),
                    ));
                    return Ok(());
                }
                if app.mgr.is_recording() {
                    app.err = Some((
                        "stop-clears-recording".to_owned(),
                        "still recording after RecordStop".to_owned(),
                    ));
                }
            }
            CaptureModelAction::ToggleRecording { target, fps } => {
                let was_rec = app.mgr.is_recording();
                let res = app.mgr.handle_action(
                    CaptureAction::RecordToggle {
                        target: to_target(target),
                        include_cursor: false,
                        audio: CaptureAudioMode::None,
                        fps,
                    },
                    output_size,
                    &wins,
                    "wayland-tear",
                    true,
                );
                if was_rec && !res.is_ok() {
                    app.err = Some((
                        "toggle-stops-active".to_owned(),
                        format!("RecordToggle failed to stop active recording: {res:?}"),
                    ));
                }
            }
            CaptureModelAction::OpenOverlay => {
                let res = app.mgr.handle_action(
                    CaptureAction::Overlay {
                        mode: Some(CaptureOverlayMode::Screenshot),
                    },
                    output_size,
                    &wins,
                    "wayland-tear",
                    true,
                );
                if !matches!(
                    res,
                    Ok(CaptureActionOutcome::OpenOverlay {
                        mode: CaptureOverlayMode::Screenshot
                    })
                ) {
                    app.err = Some(("open-overlay".to_owned(), format!("got {res:?}")));
                }
            }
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
