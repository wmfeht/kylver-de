use std::collections::BTreeSet;

use kylver_core::{
    Action, CompositorState, Size, SpringConfig, SpringReconciler, WindowId, reduce,
};
use serde::{Deserialize, Serialize};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum SpringAction {
    AddWindow,
    RemoveWindow(u64),
    SwitchWorkspace(u32),
    MoveFocusedToWorkspace(u32),
    ToggleFloating,
    ToggleFullscreen,
    OpenOverview,
    CloseOverview { confirm: bool },
    OverviewSwitchWorkspaceDelta(i32),
    BeginMove { id: u64, x: i32, y: i32 },
    UpdateGrab { x: i32, y: i32 },
    EndGrab,
    OutputResized { w: i32, h: i32 },
    StepFrame { dt_ms: u32, animations: bool },
    SettleAll,
}

pub struct SpringApp {
    pub state: CompositorState,
    pub reconciler: SpringReconciler,
    pub settled_last: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct SpringSnap {
    pub active_workspace: u32,
    pub is_animating: bool,
    pub is_workspace_sliding: bool,
    pub visible_count: usize,
    pub offset_y: f32,
}

pub struct SpringHost;

impl Host for SpringHost {
    type App = SpringApp;
    type Action = SpringAction;
    type Reply = ();
    type Snap = SpringSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<SpringApp, Failure> {
        Ok(SpringApp {
            state: CompositorState::new(Size::new(1920, 1080)),
            reconciler: SpringReconciler::new(SpringConfig::default()),
            settled_last: false,
        })
    }

    fn act(
        &self,
        app: &mut SpringApp,
        action: SpringAction,
        _ctx: &HostCtx,
    ) -> Result<(), Failure> {
        app.settled_last = false;
        let mut mutated_core = true;
        match action {
            SpringAction::AddWindow => {
                let id = app.state.allocate_window_id();
                let _ = reduce(&mut app.state, Action::WindowAdded { id });
            }
            SpringAction::RemoveWindow(id) => {
                let _ = reduce(&mut app.state, Action::WindowRemoved { id: WindowId(id) });
            }
            SpringAction::SwitchWorkspace(ws) => {
                let _ = reduce(&mut app.state, Action::SwitchWorkspace(ws));
            }
            SpringAction::MoveFocusedToWorkspace(ws) => {
                let _ = reduce(&mut app.state, Action::MoveFocusedToWorkspace(ws));
            }
            SpringAction::ToggleFloating => {
                let _ = reduce(&mut app.state, Action::ToggleFocusedFloating);
            }
            SpringAction::ToggleFullscreen => {
                let _ = reduce(&mut app.state, Action::ToggleFullscreen);
            }
            SpringAction::OpenOverview => {
                let _ = reduce(&mut app.state, Action::OpenOverview);
            }
            SpringAction::CloseOverview { confirm } => {
                let mode = if confirm {
                    kylver_core::CloseOverviewMode::Confirm
                } else {
                    kylver_core::CloseOverviewMode::Cancel
                };
                let _ = reduce(&mut app.state, Action::CloseOverview { mode });
            }
            SpringAction::OverviewSwitchWorkspaceDelta(d) => {
                let _ = reduce(&mut app.state, Action::OverviewSwitchWorkspaceDelta(d));
            }
            SpringAction::BeginMove { id, x, y } => {
                let _ = reduce(
                    &mut app.state,
                    Action::BeginMove {
                        window: WindowId(id),
                        pointer: (x as f32, y as f32),
                    },
                );
            }
            SpringAction::UpdateGrab { x, y } => {
                let _ = reduce(
                    &mut app.state,
                    Action::UpdateGrab {
                        pointer: (x as f32, y as f32),
                    },
                );
            }
            SpringAction::EndGrab => {
                let _ = reduce(&mut app.state, Action::EndGrab);
            }
            SpringAction::OutputResized { w, h } => {
                let _ = reduce(&mut app.state, Action::OutputResized(Size::new(w, h)));
            }
            SpringAction::StepFrame { dt_ms, animations } => {
                mutated_core = false;
                let _ = app.reconciler.reconcile_with_animations(
                    &app.state,
                    (dt_ms as f32) / 1000.0,
                    animations,
                );
            }
            SpringAction::SettleAll => {
                mutated_core = false;
                for _ in 0..120 {
                    if !app.reconciler.reconcile(&app.state, 1.0 / 60.0) {
                        break;
                    }
                }
                app.settled_last = true;
            }
        }
        if mutated_core {
            let _ = app
                .reconciler
                .reconcile_with_animations(&app.state, 0.0, true);
        }
        Ok(())
    }

    fn observe(&self, app: &SpringApp, _ctx: &HostCtx) -> Option<SpringSnap> {
        Some(SpringSnap {
            active_workspace: app.state.active_workspace(),
            is_animating: app.reconciler.is_animating(),
            is_workspace_sliding: app.reconciler.is_workspace_sliding(),
            visible_count: app.reconciler.visible_windows(&app.state).len(),
            offset_y: app.reconciler.active_workspace_offset_y(),
        })
    }
}

pub struct SpringReconcilerTest;

impl Test for SpringReconcilerTest {
    type State = ();
    type Action = SpringAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "spring-reconciler".to_owned(),
            description: Some(
                "SpringReconciler workspace slides, overview transitions, and settling invariants"
                    .to_owned(),
            ),
            max_steps: Some(25),
            bug: None,
            services: None,
            hosts: vec!["spring".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("spring", SpringHost)
    }

    fn state(&self) -> () {}

    fn choices(&self, w: &World<'_, ()>) -> Vec<Choice<SpringAction>> {
        let s = &w.app::<SpringApp>("spring").state;
        let ids: Vec<u64> = s.window_order().iter().map(|id| id.0).collect();

        let mut out = vec![
            Choice::exact(SpringAction::StepFrame {
                dt_ms: 16,
                animations: true,
            })
            .weight(4),
            Choice::exact(SpringAction::StepFrame {
                dt_ms: 16,
                animations: false,
            }),
            Choice::exact(SpringAction::StepFrame {
                dt_ms: 0,
                animations: true,
            }),
            Choice::exact(SpringAction::SettleAll).weight(2),
            Choice::exact(SpringAction::ToggleFloating),
            Choice::exact(SpringAction::ToggleFullscreen),
            Choice::exact(SpringAction::OutputResized { w: 1280, h: 720 }),
            Choice::exact(SpringAction::OutputResized { w: 1920, h: 1080 }),
        ];

        if ids.len() < 4 {
            out.push(Choice::exact(SpringAction::AddWindow).weight(3));
        }
        for &id in &ids {
            out.push(Choice::exact(SpringAction::RemoveWindow(id)).weight(2));
        }
        for id in s.active_workspace_window_order() {
            out.push(Choice::exact(SpringAction::BeginMove {
                id: id.0,
                x: 300,
                y: 300,
            }));
        }
        for ws in 1..=5 {
            out.push(Choice::exact(SpringAction::SwitchWorkspace(ws)).weight(2));
            out.push(Choice::exact(SpringAction::MoveFocusedToWorkspace(ws)));
        }
        if s.active_grab().is_some() {
            out.push(Choice::exact(SpringAction::UpdateGrab { x: 600, y: 400 }).weight(2));
            out.push(Choice::exact(SpringAction::EndGrab).weight(2));
        }
        if s.is_overview_active() {
            out.push(Choice::exact(SpringAction::CloseOverview { confirm: true }).weight(2));
            out.push(Choice::exact(SpringAction::CloseOverview { confirm: false }).weight(2));
            out.push(Choice::exact(SpringAction::OverviewSwitchWorkspaceDelta(1)).weight(2));
        } else {
            out.push(Choice::exact(SpringAction::OpenOverview).weight(2));
        }
        out
    }

    fn act(&self, w: &mut World<'_, ()>, action: SpringAction) -> Result<(), Failure> {
        w.send("spring", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        let app = w.app::<SpringApp>("spring");
        let s = &app.state;
        let r = &app.reconciler;

        let visible = r.visible_windows(s);
        let mut seen = BTreeSet::new();
        for rw in &visible {
            if !seen.insert(rw.id) {
                return Err(Failure::assert(
                    "visible-unique",
                    format!("duplicate window {:?} in visible_windows", rw.id),
                ));
            }
            if s.window(rw.id).is_none() {
                return Err(Failure::assert(
                    "visible-exists",
                    format!("visible window {:?} no longer exists in state", rw.id),
                ));
            }
            let p = &rw.pose;
            if !p.rect.x.is_finite()
                || !p.rect.y.is_finite()
                || !p.rect.width.is_finite()
                || !p.rect.height.is_finite()
                || !p.scale.is_finite()
                || !p.opacity.is_finite()
                || !p.rotation.is_finite()
            {
                return Err(Failure::assert(
                    "reconciled-pose-finite",
                    format!("window {:?} non-finite reconciled pose: {:?}", rw.id, p),
                ));
            }
            if rw.outgoing && rw.workspace == s.active_workspace() {
                return Err(Failure::assert(
                    "active-workspace-not-outgoing",
                    format!(
                        "window {:?} on active ws {} marked outgoing=true",
                        rw.id, rw.workspace
                    ),
                ));
            }
        }

        if !r.active_workspace_offset_y().is_finite() {
            return Err(Failure::assert(
                "offset-y-finite",
                format!("offset_y={}", r.active_workspace_offset_y()),
            ));
        }

        if let Some((hit_id, _, _)) = r.window_at(400.0, 400.0) {
            if s.window(hit_id).is_none() {
                return Err(Failure::assert(
                    "hit-test-window-exists",
                    format!("window_at returned removed window {:?}", hit_id),
                ));
            }
        }

        if app.settled_last {
            if r.is_animating() || r.is_workspace_sliding() {
                return Err(Failure::assert(
                    "settles-within-2s",
                    format!(
                        "still animating after 2s: animating={} sliding={}",
                        r.is_animating(),
                        r.is_workspace_sliding()
                    ),
                ));
            }
            if r.active_workspace_offset_y().abs() > 1e-2 {
                return Err(Failure::assert(
                    "settled-offset-zero",
                    format!("settled offset_y={}", r.active_workspace_offset_y()),
                ));
            }
            if visible.iter().any(|rw| rw.outgoing) {
                return Err(Failure::assert(
                    "settled-no-outgoing",
                    "outgoing windows remained after settling",
                ));
            }
            let expected_active: BTreeSet<WindowId> = if s.is_overview_active() {
                s.overview().all_items.iter().copied().collect()
            } else {
                s.active_workspace_window_order().into_iter().collect()
            };
            let actual_visible: BTreeSet<WindowId> = visible.iter().map(|rw| rw.id).collect();
            if expected_active != actual_visible {
                return Err(Failure::assert(
                    "settled-visible-matches-active",
                    format!(
                        "expected visible {:?} but got {:?}",
                        expected_active, actual_visible
                    ),
                ));
            }
        }

        Ok(())
    }
}
