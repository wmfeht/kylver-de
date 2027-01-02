// SPDX-License-Identifier: MIT

use kylver_compositor::monitors::MonitorConfigStore;
use kylver_compositor::ssd_input::{
    SsdCursorIcon, SsdHoverState, SsdPointerOutcome, build_ssd_window_spec_with_policy,
    hit_test_windows_ssd_with_policy, hit_test_windows_ssd_with_policy_and_hover,
    route_ssd_button_press_with_policy_and_hover,
};
use kylver_compositor::state::KylverState;
use kylver_core::{
    Action, LayoutEngine, LayoutInput, LayoutOutput, Rect, Size, TabEntrySpec, TabPosition,
    TabStripSpec, WindowId, WindowPose,
};
use kylver_ssd::{
    SsdHitZone, SsdMetrics, SsdNegotiationMode, SsdNegotiationPolicy, SsdWindowSpec,
    compute_tab_strip_layout, compute_titlebar_layout,
};
use serde::{Deserialize, Serialize};
use smithay::reexports::wayland_server::Display;
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

use tempfile::TempDir;

mod chrome_probes;
mod window_checks;

use chrome_probes::{DecoPackKind, HoverProbeMode};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum SsdAction {
    AddTiledWindow,
    AddFloatingWindow {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
    },
    SwitchToTabStripLayout,
    SwitchToMasterLayout,
    ToggleOverview,
    ToggleFullscreenFocused,
    ToggleFloatingFocused,
    FocusWindowIdx(usize),
    CloseWindowIdx(usize),
    HoverAt {
        x: f32,
        y: f32,
    },
    HoverTitlebarOfIdx(usize),
    ClickZone {
        win_idx: usize,
        zone_target: ZoneTarget,
        left_button: bool,
        execute_action: bool,
    },
    ClearHover,
    SetPolicy(PolicyKind),
    SwitchPack(DecoPackKind),
    ProbeHoverTabClose {
        tab_idx: usize,
        hover_mode: HoverProbeMode,
        left_button: bool,
    },
    ProbeBorderlessCompactResize,
    ProbeTallTitlebarFastPath,
    StepAnimations,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ZoneTarget {
    TitlebarDrag,
    CloseBtn,
    FloatBtn,
    MaximizeBtn,
    ClientCenter,
    TopBorder,
    BottomRightCorner,
    TabSecond,
    TabCloseSecond,
    Outside,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PolicyKind {
    PreferSsd,
    ForceSsd,
    PreferCsd,
}

impl PolicyKind {
    fn to_policy(self) -> SsdNegotiationPolicy {
        let mode = match self {
            Self::PreferSsd => SsdNegotiationMode::PreferSsd,
            Self::ForceSsd => SsdNegotiationMode::ForceSsd,
            Self::PreferCsd => SsdNegotiationMode::AllowCsd,
        };
        SsdNegotiationPolicy { mode }
    }
}

struct TabStripTestLayout;

impl LayoutEngine for TabStripTestLayout {
    fn compute(&mut self, input: &LayoutInput) -> Result<LayoutOutput, String> {
        let mut out = LayoutOutput::new();
        let rect = Rect::new(40.0, 40.0, 800.0, 560.0);
        for (idx, win) in input.windows.iter().enumerate() {
            let z = if win.focused { 50 } else { idx as i32 };
            out.insert(
                win.id,
                WindowPose {
                    rect,
                    z_index: z,
                    tab_strip: Some(TabStripSpec {
                        position: TabPosition::Top,
                        place_within_column: true,
                        tabs: input
                            .windows
                            .iter()
                            .map(|tw| TabEntrySpec {
                                id: tw.id,
                                active: tw.id == win.id,
                                urgent: false,
                            })
                            .collect(),
                    }),
                    ..WindowPose::default()
                },
            );
        }
        Ok(out)
    }
}

use crate::local_box::LocalBox;

pub struct SsdApp {
    pub _display: Display<KylverState>,
    pub _deco_tmp: TempDir,
    pub state: KylverState,
    pub hover: SsdHoverState,
    pub policy: SsdNegotiationPolicy,
    pub use_tab_strip: bool,
    pub err: Option<(String, String)>,
}

#[derive(Clone, Debug, Serialize)]
pub struct SsdSnap {
    pub window_count: usize,
    pub overview: bool,
    pub hovered_win: Option<u64>,
    pub cursor_is_default: bool,
}

pub struct SsdHost;

struct ZoneClick {
    win_idx: usize,
    zone_target: ZoneTarget,
    left_button: bool,
    execute_action: bool,
}

impl SsdHost {
    fn settle(state: &mut KylverState, use_tab_strip: bool) {
        if use_tab_strip {
            let mut tab_layout = TabStripTestLayout;
            let _ = kylver_core::reduce_with_layout(
                &mut state.core,
                Action::Relayout,
                Some(&mut tab_layout),
            );
        }
        for _ in 0..180 {
            if !state.reconciler.reconcile(&state.core, 1.0 / 60.0) {
                break;
            }
        }
    }

    fn window_ids(state: &KylverState) -> Vec<WindowId> {
        state.core.window_order().to_vec()
    }

    fn open_inner() -> Result<SsdApp, Failure> {
        let display: Display<KylverState> = Display::new()
            .map_err(|e| Failure::assert("display-new", format!("Display::new failed: {e}")))?;
        let mut state = KylverState::new(
            display.handle(),
            "kylver-tear-ssd".to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .map_err(|e| Failure::assert("state-new", format!("KylverState::new failed: {e}")))?;
        state.monitor_store = MonitorConfigStore::in_memory();
        let (deco_tmp, registry) =
            chrome_probes::init_registry().map_err(|(name, msg)| Failure::assert(name, msg))?;
        state.decoration_registry = registry;
        Ok(SsdApp {
            _display: display,
            _deco_tmp: deco_tmp,
            state,
            hover: SsdHoverState::new(),
            policy: SsdNegotiationPolicy::default(),
            use_tab_strip: false,
            err: None,
        })
    }

    fn act_inner(app: &mut SsdApp, action: SsdAction) -> Result<(), Failure> {
        app.err = None;
        match action {
            SsdAction::AddTiledWindow => Self::add_window(app, None),
            SsdAction::AddFloatingWindow { x, y, w, h } => {
                Self::add_window(app, Some((x, y, w, h)));
            }
            SsdAction::SwitchToTabStripLayout => {
                app.use_tab_strip = true;
                Self::settle(&mut app.state, true);
            }
            SsdAction::SwitchToMasterLayout => {
                app.use_tab_strip = false;
                app.state.dispatch(Action::Relayout);
                Self::settle(&mut app.state, false);
            }
            SsdAction::ToggleOverview => Self::dispatch_and_settle(app, Action::ToggleOverview),
            SsdAction::ToggleFullscreenFocused => {
                Self::dispatch_and_settle(app, Action::ToggleFullscreen)
            }
            SsdAction::ToggleFloatingFocused => {
                Self::dispatch_and_settle(app, Action::ToggleFocusedFloating)
            }
            SsdAction::FocusWindowIdx(idx) => {
                let ids = Self::window_ids(&app.state);
                if let Some(&id) = ids.get(idx) {
                    Self::dispatch_and_settle(app, Action::FocusWindow { id });
                }
            }
            SsdAction::CloseWindowIdx(idx) => {
                let ids = Self::window_ids(&app.state);
                if let Some(&id) = ids.get(idx) {
                    Self::dispatch_and_settle(app, Action::WindowRemoved { id });
                }
            }
            SsdAction::SetPolicy(p) => {
                app.policy = p.to_policy();
            }
            SsdAction::SwitchPack(kind) => chrome_probes::switch_pack(app, kind),
            SsdAction::ProbeHoverTabClose {
                tab_idx,
                hover_mode,
                left_button,
            } => {
                chrome_probes::probe_hover_tab_close(app, tab_idx, hover_mode, left_button);
                return Self::check_windows(app);
            }
            SsdAction::ProbeBorderlessCompactResize => {
                chrome_probes::probe_borderless_compact_resize(app);
                return Self::check_windows(app);
            }
            SsdAction::ProbeTallTitlebarFastPath => {
                chrome_probes::probe_tall_titlebar_fast_path(app);
                return Self::check_windows(app);
            }
            SsdAction::StepAnimations => {
                let _ = app.state.reconciler.reconcile(&app.state.core, 1.0 / 60.0);
            }
            SsdAction::ClearHover => return Self::clear_hover(app),
            SsdAction::HoverAt { x, y } => return Self::hover_at(app, x, y),
            SsdAction::HoverTitlebarOfIdx(idx) => Self::hover_titlebar(app, idx),
            SsdAction::ClickZone {
                win_idx,
                zone_target,
                left_button,
                execute_action,
            } => {
                return Self::click_zone(
                    app,
                    ZoneClick {
                        win_idx,
                        zone_target,
                        left_button,
                        execute_action,
                    },
                );
            }
        }
        Self::check_windows(app)
    }

    fn dispatch_and_settle(app: &mut SsdApp, action: Action) {
        app.state.dispatch(action);
        Self::settle(&mut app.state, app.use_tab_strip);
    }

    fn add_window(app: &mut SsdApp, floating: Option<(f32, f32, f32, f32)>) {
        if app.state.core.window_order().len() >= 5 {
            return;
        }
        let id = app.state.core.allocate_window_id();
        app.state.dispatch(Action::WindowAdded { id });
        if let Some((x, y, w, h)) = floating {
            app.state.dispatch(Action::SetFloatingRect {
                id,
                rect: Rect::new(x, y, w, h),
            });
        }
        Self::settle(&mut app.state, app.use_tab_strip);
    }

    fn clear_hover(app: &mut SsdApp) -> Result<(), Failure> {
        let had = app.hover.window_id().is_some();
        let changed = app.hover.clear();
        if changed != had {
            app.err = Some((
                "hover-clear-return".to_owned(),
                format!("hover.clear() returned {changed} when had={had}"),
            ));
            return Ok(());
        }
        if app.hover.cursor_icon() != SsdCursorIcon::Default {
            app.err = Some((
                "hover-clear-default-cursor".to_owned(),
                format!("cursor after clear was {:?}", app.hover.cursor_icon()),
            ));
        }
        Self::check_windows(app)
    }

    fn hover_at(app: &mut SsdApp, x: f32, y: f32) -> Result<(), Failure> {
        let prev = app.hover.hovered();
        let hit = hit_test_windows_ssd_with_policy(&app.state, x, y, app.policy);
        let changed = app.hover.update(hit);
        let expected_changed = prev
            != match hit {
                Some((id, z)) => (Some(id), Some(z)),
                None => (None, None),
            };
        if changed != expected_changed {
            app.err = Some((
                "hover-update-changed".to_owned(),
                format!("hover.update changed={changed} expected={expected_changed}"),
            ));
            return Ok(());
        }
        if app.state.core.is_overview_active() && hit.is_some() {
            app.err = Some((
                "overview-disables-ssd-hit".to_owned(),
                format!("overview active yet hit_test returned {hit:?}"),
            ));
            return Ok(());
        }
        if app.hover.cursor_icon() != SsdCursorIcon::from_hit_zone(app.hover.zone()) {
            app.err = Some((
                "hover-cursor-matches-zone".to_owned(),
                "cursor_icon mismatch".to_owned(),
            ));
        }
        Self::check_windows(app)
    }

    fn hover_titlebar(app: &mut SsdApp, idx: usize) {
        let ids = Self::window_ids(&app.state);
        if let Some(&id) = ids.get(idx)
            && let Some(spec) = build_ssd_window_spec_with_policy(&app.state, id, None, app.policy)
        {
            let x = spec.pose.rect.x + spec.pose.rect.width * 0.5;
            let y = spec.pose.rect.y + 12.0;
            let _ = app.hover.update_from_pointer(&app.state, x, y);
        }
    }

    fn click_zone(app: &mut SsdApp, click: ZoneClick) -> Result<(), Failure> {
        let ids = Self::window_ids(&app.state);
        let Some(&id) = ids.get(click.win_idx) else {
            return Ok(());
        };
        let Some(spec) = build_ssd_window_spec_with_policy(&app.state, id, None, app.policy) else {
            return Ok(());
        };
        let tokens = app.state.theme_store.snapshot().tokens.clone();
        let metrics = SsdMetrics::from_tokens_and_chrome(&tokens, &spec.chrome).without_border();
        let (px, py) = Self::zone_point(&spec, &metrics, click.zone_target);
        let hover = app.hover.hovered();
        let hit = hit_test_windows_ssd_with_policy_and_hover(&app.state, px, py, app.policy, hover);
        let outcome = route_ssd_button_press_with_policy_and_hover(
            &app.state,
            px,
            py,
            click.left_button,
            app.policy,
            hover,
        );
        Self::check_route(app, hit, &outcome, &click)
    }

    fn zone_point(
        spec: &SsdWindowSpec,
        metrics: &SsdMetrics,
        zone_target: ZoneTarget,
    ) -> (f32, f32) {
        let r = spec.pose.rect;
        let tb = compute_titlebar_layout(r.width, spec.state, metrics);
        match zone_target {
            ZoneTarget::TitlebarDrag => (
                r.x + tb.title_rect.x + (tb.title_rect.width * 0.25).max(2.0),
                r.y + tb.bar_rect.y + tb.bar_rect.height * 0.5,
            ),
            ZoneTarget::CloseBtn => tb
                .close_button()
                .map_or((r.x + r.width - 10.0, r.y + 12.0), |b| {
                    (r.x + b.x + b.width * 0.5, r.y + b.y + b.height * 0.5)
                }),
            ZoneTarget::FloatBtn => tb
                .float_button()
                .map_or((r.x + r.width - 40.0, r.y + 12.0), |b| {
                    (r.x + b.x + b.width * 0.5, r.y + b.y + b.height * 0.5)
                }),
            ZoneTarget::MaximizeBtn => tb
                .maximize_button()
                .map_or((r.x + r.width - 70.0, r.y + 12.0), |b| {
                    (r.x + b.x + b.width * 0.5, r.y + b.y + b.height * 0.5)
                }),
            ZoneTarget::ClientCenter => (r.x + r.width * 0.5, r.y + r.height * 0.5),
            ZoneTarget::TopBorder => (r.x + r.width * 0.5, r.y + 1.0),
            ZoneTarget::BottomRightCorner => (r.x + r.width - 1.0, r.y + r.height - 1.0),
            ZoneTarget::TabSecond => {
                let ts = compute_tab_strip_layout(r.width, spec.state, spec.tabs.len(), metrics);
                if let Some(tab) = ts.get(1) {
                    (
                        r.x + tab.rect.x + tab.rect.width * 0.3,
                        r.y + tab.rect.y + tab.rect.height * 0.5,
                    )
                } else {
                    (r.x + 20.0, r.y + 12.0)
                }
            }
            ZoneTarget::TabCloseSecond => {
                let ts = compute_tab_strip_layout(r.width, spec.state, spec.tabs.len(), metrics);
                if let Some(tab) = ts.get(1)
                    && let Some(cb) = tab.close_button
                {
                    (r.x + cb.x + cb.width * 0.5, r.y + cb.y + cb.height * 0.5)
                } else {
                    (r.x + 20.0, r.y + 12.0)
                }
            }
            ZoneTarget::Outside => (1279.0, 719.0),
        }
    }

    fn check_route(
        app: &mut SsdApp,
        hit: Option<(WindowId, SsdHitZone)>,
        outcome: &SsdPointerOutcome,
        click: &ZoneClick,
    ) -> Result<(), Failure> {
        // Invariant 1: hit_test and route_ssd_button_press must agree on Miss / ClientArea / HandledAction!
        match (hit, outcome) {
            (None, SsdPointerOutcome::Miss) => {}
            (Some((hid, SsdHitZone::ClientArea)), SsdPointerOutcome::ClientArea { window_id })
                if hid == *window_id => {}
            (Some((hid, hz)), SsdPointerOutcome::HandledAction { zone, .. })
                if hz != SsdHitZone::ClientArea && *zone == hz =>
            {
                if let Some(error) = Self::route_error(app, hid, outcome, click) {
                    app.err = Some(error);
                    return Ok(());
                }
                if click.execute_action {
                    Self::execute_click(app, outcome);
                }
            }
            other => {
                app.err = Some((
                    "hit-and-route-agree".to_owned(),
                    format!("hit={:?} disagreed with outcome={:?}", other.0, other.1),
                ));
                return Ok(());
            }
        }
        Self::check_windows(app)
    }

    fn route_error(
        app: &SsdApp,
        hid: WindowId,
        outcome: &SsdPointerOutcome,
        click: &ZoneClick,
    ) -> Option<(String, String)> {
        let SsdPointerOutcome::HandledAction {
            window_id,
            close_window,
            start_move,
            start_resize,
            ..
        } = outcome
        else {
            return None;
        };
        let mutates_window = || *start_move || start_resize.is_some() || *close_window;
        if !click.left_button && mutates_window() {
            return Some((
                "non-left-button-safe".to_owned(),
                format!("non-left click triggered mutating outcome {outcome:?}"),
            ));
        }
        if app.state.core.window(*window_id).is_none() {
            return Some((
                "routed-window-exists".to_owned(),
                format!("routed to nonexistent window {window_id:?} (hit={hid:?})"),
            ));
        }
        None
    }

    fn execute_click(app: &mut SsdApp, outcome: &SsdPointerOutcome) {
        if let SsdPointerOutcome::HandledAction {
            window_id,
            close_window,
            action,
            start_move,
            start_resize,
            ..
        } = outcome
        {
            if *close_window {
                app.state.dispatch(Action::WindowRemoved { id: *window_id });
            } else if let Some(act) = action.clone() {
                app.state.dispatch(act);
                if *start_move || start_resize.is_some() {
                    app.state.dispatch(Action::EndGrab);
                }
            }
            Self::settle(&mut app.state, app.use_tab_strip);
        }
    }

    fn check_windows(app: &mut SsdApp) -> Result<(), Failure> {
        for &id in app.state.core.window_order() {
            if let Some(error) = window_checks::window_error(app, id) {
                app.err = Some(error);
                break;
            }
        }
        Ok(())
    }

    fn observe_inner(app: &SsdApp) -> Option<SsdSnap> {
        Some(SsdSnap {
            window_count: app.state.core.window_order().len(),
            overview: app.state.core.is_overview_active(),
            hovered_win: app.hover.window_id().map(|id| id.0),
            cursor_is_default: app.hover.cursor_icon() == SsdCursorIcon::Default,
        })
    }
}

impl Host for SsdHost {
    type App = LocalBox<SsdApp>;
    type Action = SsdAction;
    type Reply = ();
    type Snap = SsdSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<LocalBox<SsdApp>, Failure> {
        LocalBox::new(Self::open_inner)
    }

    fn act(
        &self,
        app: &mut LocalBox<SsdApp>,
        action: SsdAction,
        _ctx: &HostCtx,
    ) -> Result<(), Failure> {
        app.exec(move |inner| Self::act_inner(inner, action))
    }

    fn observe(&self, app: &LocalBox<SsdApp>, _ctx: &HostCtx) -> Option<SsdSnap> {
        app.exec(|inner| Self::observe_inner(inner))
    }
}

pub struct SsdInputTest;

impl Test for SsdInputTest {
    type State = ();
    type Action = SsdAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "ssd-input".to_owned(),
            description: Some(
                "SSD pointer hit-testing, hover cursor feedback, button/tab routing, and insets on KylverState"
                    .to_owned(),
            ),
            max_steps: Some(25),
            bug: None,
            services: None,
            hosts: vec!["ssd".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("ssd", SsdHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<SsdAction>> {
        let mut out = vec![
            Choice::exact(SsdAction::AddTiledWindow).weight(4),
            Choice::exact(SsdAction::AddFloatingWindow {
                x: 100.0,
                y: 80.0,
                w: 480.0,
                h: 320.0,
            })
            .weight(3),
            Choice::exact(SsdAction::AddFloatingWindow {
                x: 240.0,
                y: 140.0,
                w: 420.0,
                h: 280.0,
            }),
            Choice::exact(SsdAction::SwitchToTabStripLayout).weight(3),
            Choice::exact(SsdAction::SwitchToMasterLayout).weight(2),
            Choice::exact(SsdAction::ToggleOverview).weight(2),
            Choice::exact(SsdAction::ToggleFullscreenFocused).weight(2),
            Choice::exact(SsdAction::ToggleFloatingFocused).weight(2),
        ];
        for idx in 0..3 {
            out.push(Choice::exact(SsdAction::FocusWindowIdx(idx)));
            out.push(Choice::exact(SsdAction::CloseWindowIdx(idx)));
            out.push(Choice::exact(SsdAction::HoverTitlebarOfIdx(idx)));
        }
        for (x, y) in [(0.0, 0.0), (150.0, 95.0), (400.0, 300.0), (-5.0, -5.0)] {
            out.push(Choice::exact(SsdAction::HoverAt { x, y }));
        }
        for z in [
            ZoneTarget::TitlebarDrag,
            ZoneTarget::CloseBtn,
            ZoneTarget::FloatBtn,
            ZoneTarget::MaximizeBtn,
            ZoneTarget::ClientCenter,
            ZoneTarget::TopBorder,
            ZoneTarget::BottomRightCorner,
            ZoneTarget::TabSecond,
            ZoneTarget::TabCloseSecond,
            ZoneTarget::Outside,
        ] {
            out.push(
                Choice::exact(SsdAction::ClickZone {
                    win_idx: 0,
                    zone_target: z,
                    left_button: true,
                    execute_action: true,
                })
                .weight(2),
            );
            out.push(Choice::exact(SsdAction::ClickZone {
                win_idx: 0,
                zone_target: z,
                left_button: false,
                execute_action: false,
            }));
        }
        out.push(Choice::exact(SsdAction::ClearHover));
        out.push(Choice::exact(SsdAction::SetPolicy(PolicyKind::PreferSsd)));
        out.push(Choice::exact(SsdAction::SetPolicy(PolicyKind::ForceSsd)));
        out.push(Choice::exact(SsdAction::SetPolicy(PolicyKind::PreferCsd)));
        out.push(Choice::exact(SsdAction::SwitchPack(DecoPackKind::Default)));
        out.push(Choice::exact(SsdAction::SwitchPack(DecoPackKind::Compact)).weight(2));
        out.push(Choice::exact(SsdAction::SwitchPack(DecoPackKind::TallBar)).weight(2));
        for hover_mode in [
            HoverProbeMode::None,
            HoverProbeMode::SameTabSelect,
            HoverProbeMode::SameTabClose,
            HoverProbeMode::OtherTabSelect,
            HoverProbeMode::OtherWindowTabSelect,
        ] {
            out.push(
                Choice::exact(SsdAction::ProbeHoverTabClose {
                    tab_idx: 0,
                    hover_mode,
                    left_button: true,
                })
                .weight(2),
            );
            out.push(Choice::exact(SsdAction::ProbeHoverTabClose {
                tab_idx: 1,
                hover_mode,
                left_button: false,
            }));
        }
        out.push(Choice::exact(SsdAction::ProbeBorderlessCompactResize).weight(3));
        out.push(Choice::exact(SsdAction::ProbeTallTitlebarFastPath).weight(3));
        out.push(Choice::exact(SsdAction::StepAnimations));
        out
    }

    fn act(&self, w: &mut World<'_, ()>, action: SsdAction) -> Result<(), Failure> {
        w.send("ssd", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        let err = w.app::<LocalBox<SsdApp>>("ssd").exec(|app| app.err.clone());
        if let Some((name, msg)) = err {
            return Err(Failure::assert(name, msg));
        }
        Ok(())
    }
}
