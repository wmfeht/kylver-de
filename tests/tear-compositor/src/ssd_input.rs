use kylver_compositor::monitors::MonitorConfigStore;
use kylver_compositor::ssd_input::{
    SsdCursorIcon, SsdHoverState, SsdPointerOutcome, build_ssd_window_spec_with_policy,
    desired_window_content_insets, floating_window_ssd_insets, hit_test_windows_ssd_with_policy,
    route_ssd_button_press_with_policy, window_content_insets,
};
use kylver_compositor::state::KylverState;
use kylver_core::{
    Action, DecorationStyle, LayoutEngine, LayoutInput, LayoutOutput, Rect, Size, WindowId,
    WindowPose,
};
use kylver_ssd::{
    SsdHitZone, SsdMetrics, SsdNegotiationMode, SsdNegotiationPolicy, compute_tab_strip_layout,
    compute_titlebar_layout,
};
use serde::{Deserialize, Serialize};
use smithay::reexports::wayland_server::Display;
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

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
                    decorations: DecorationStyle::TabStrip,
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
        Ok(SsdApp {
            _display: display,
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
            SsdAction::AddTiledWindow => {
                if app.state.core.window_order().len() < 5 {
                    let id = app.state.core.allocate_window_id();
                    app.state.dispatch(Action::WindowAdded { id });
                    Self::settle(&mut app.state, app.use_tab_strip);
                }
            }
            SsdAction::AddFloatingWindow { x, y, w, h } => {
                if app.state.core.window_order().len() < 5 {
                    let id = app.state.core.allocate_window_id();
                    app.state.dispatch(Action::WindowAdded { id });
                    app.state.dispatch(Action::SetFloatingRect {
                        id,
                        rect: Rect::new(x, y, w, h),
                    });
                    Self::settle(&mut app.state, app.use_tab_strip);
                }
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
            SsdAction::ToggleOverview => {
                app.state.dispatch(Action::ToggleOverview);
                Self::settle(&mut app.state, app.use_tab_strip);
            }
            SsdAction::ToggleFullscreenFocused => {
                app.state.dispatch(Action::ToggleFullscreen);
                Self::settle(&mut app.state, app.use_tab_strip);
            }
            SsdAction::ToggleFloatingFocused => {
                app.state.dispatch(Action::ToggleFocusedFloating);
                Self::settle(&mut app.state, app.use_tab_strip);
            }
            SsdAction::FocusWindowIdx(idx) => {
                let ids = Self::window_ids(&app.state);
                if let Some(&id) = ids.get(idx) {
                    app.state.dispatch(Action::FocusWindow { id });
                    Self::settle(&mut app.state, app.use_tab_strip);
                }
            }
            SsdAction::CloseWindowIdx(idx) => {
                let ids = Self::window_ids(&app.state);
                if let Some(&id) = ids.get(idx) {
                    app.state.dispatch(Action::WindowRemoved { id });
                    Self::settle(&mut app.state, app.use_tab_strip);
                }
            }
            SsdAction::SetPolicy(p) => {
                app.policy = p.to_policy();
            }
            SsdAction::StepAnimations => {
                let _ = app.state.reconciler.reconcile(&app.state.core, 1.0 / 60.0);
            }
            SsdAction::ClearHover => {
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
            }
            SsdAction::HoverAt { x, y } => {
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
            }
            SsdAction::HoverTitlebarOfIdx(idx) => {
                let ids = Self::window_ids(&app.state);
                if let Some(&id) = ids.get(idx)
                    && let Some(spec) =
                        build_ssd_window_spec_with_policy(&app.state, id, None, app.policy)
                {
                    let x = spec.pose.rect.x + spec.pose.rect.width * 0.5;
                    let y = spec.pose.rect.y + 12.0;
                    let _ = app.hover.update_from_pointer(&app.state, x, y);
                }
            }
            SsdAction::ClickZone {
                win_idx,
                zone_target,
                left_button,
                execute_action,
            } => {
                let ids = Self::window_ids(&app.state);
                let Some(&id) = ids.get(win_idx) else {
                    return Ok(());
                };
                let Some(spec) =
                    build_ssd_window_spec_with_policy(&app.state, id, None, app.policy)
                else {
                    return Ok(());
                };
                let tokens = app.state.theme_store.snapshot().tokens.clone();
                let metrics = SsdMetrics::from_tokens(&tokens);
                let r = spec.pose.rect;
                let tb = compute_titlebar_layout(r.width, spec.state, &metrics);
                let (px, py) = match zone_target {
                    ZoneTarget::TitlebarDrag => (
                        r.x + tb.title_rect.x + (tb.title_rect.width * 0.25).max(2.0),
                        r.y + tb.bar_rect.y + tb.bar_rect.height * 0.5,
                    ),
                    ZoneTarget::CloseBtn => tb
                        .close_button
                        .map_or((r.x + r.width - 10.0, r.y + 12.0), |b| {
                            (r.x + b.x + b.width * 0.5, r.y + b.y + b.height * 0.5)
                        }),
                    ZoneTarget::FloatBtn => tb
                        .float_button
                        .map_or((r.x + r.width - 40.0, r.y + 12.0), |b| {
                            (r.x + b.x + b.width * 0.5, r.y + b.y + b.height * 0.5)
                        }),
                    ZoneTarget::MaximizeBtn => tb
                        .maximize_button
                        .map_or((r.x + r.width - 70.0, r.y + 12.0), |b| {
                            (r.x + b.x + b.width * 0.5, r.y + b.y + b.height * 0.5)
                        }),
                    ZoneTarget::ClientCenter => (r.x + r.width * 0.5, r.y + r.height * 0.5),
                    ZoneTarget::TopBorder => (r.x + r.width * 0.5, r.y + 1.0),
                    ZoneTarget::BottomRightCorner => (r.x + r.width - 1.0, r.y + r.height - 1.0),
                    ZoneTarget::TabSecond => {
                        let ts = compute_tab_strip_layout(
                            r.width,
                            spec.state,
                            spec.tabs.len(),
                            &metrics,
                        );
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
                        let ts = compute_tab_strip_layout(
                            r.width,
                            spec.state,
                            spec.tabs.len(),
                            &metrics,
                        );
                        if let Some(tab) = ts.get(1)
                            && let Some(cb) = tab.close_button
                        {
                            (r.x + cb.x + cb.width * 0.5, r.y + cb.y + cb.height * 0.5)
                        } else {
                            (r.x + 20.0, r.y + 12.0)
                        }
                    }
                    ZoneTarget::Outside => (1279.0, 719.0),
                };

                let hit = hit_test_windows_ssd_with_policy(&app.state, px, py, app.policy);
                let outcome =
                    route_ssd_button_press_with_policy(&app.state, px, py, left_button, app.policy);

                // Invariant 1: hit_test and route_ssd_button_press must agree on Miss / ClientArea / HandledAction!
                match (hit, &outcome) {
                    (None, SsdPointerOutcome::Miss) => {}
                    (
                        Some((hid, SsdHitZone::ClientArea)),
                        SsdPointerOutcome::ClientArea { window_id },
                    ) if hid == *window_id => {}
                    (
                        Some((hid, hz)),
                        SsdPointerOutcome::HandledAction {
                            window_id,
                            zone,
                            start_move,
                            start_resize,
                            close_window,
                            action,
                        },
                    ) if hz != SsdHitZone::ClientArea && *zone == hz => {
                        // Non-left button MUST never trigger move, resize, or close!
                        if !left_button && (*start_move || start_resize.is_some() || *close_window)
                        {
                            app.err = Some((
                                "non-left-button-safe".to_owned(),
                                format!("non-left click triggered mutating outcome {outcome:?}"),
                            ));
                            return Ok(());
                        }
                        // Target window_id must exist in CoreState!
                        if app.state.core.window(*window_id).is_none() {
                            app.err = Some((
                                "routed-window-exists".to_owned(),
                                format!("routed to nonexistent window {window_id:?} (hit={hid:?})"),
                            ));
                            return Ok(());
                        }
                        // Check non-left click on TabSelect/TabClose focuses the hit window (not stale/invalid).
                        if execute_action {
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
                    other => {
                        app.err = Some((
                            "hit-and-route-agree".to_owned(),
                            format!("hit={:?} disagreed with outcome={:?}", other.0, other.1),
                        ));
                        return Ok(());
                    }
                }
            }
        }

        // Global invariants checked after every step:
        for &id in app.state.core.window_order() {
            let insets = window_content_insets(&app.state, id, app.policy);
            let desired = desired_window_content_insets(&app.state, id, app.policy);
            let floating = floating_window_ssd_insets(&app.state, id, app.policy);
            if app.state.core.is_overview_active() && insets != kylver_ssd::SsdInsets::ZERO {
                app.err = Some((
                    "overview-zero-insets".to_owned(),
                    format!("overview active yet window_content_insets({id:?}) = {insets:?}"),
                ));
                return Ok(());
            }
            if insets.top < 0.0
                || insets.bottom < 0.0
                || insets.left < 0.0
                || insets.right < 0.0
                || desired.top < 0.0
                || floating.top < 0.0
            {
                app.err = Some((
                    "insets-non-negative".to_owned(),
                    format!("negative insets for {id:?}: {insets:?} / {desired:?} / {floating:?}"),
                ));
                return Ok(());
            }
            if let Some(spec) = build_ssd_window_spec_with_policy(&app.state, id, None, app.policy)
            {
                // When style == TabStrip, tabs must NEVER be empty!
                if spec.style == DecorationStyle::TabStrip && spec.tabs.is_empty() {
                    app.err = Some((
                        "tabstrip-nonempty-tabs".to_owned(),
                        format!("TabStrip window {id:?} has empty tabs"),
                    ));
                    return Ok(());
                }
                // Fullscreen window must NEVER get SSD chrome!
                if let Some(win) = app.state.core.window(id)
                    && win.fullscreen
                    && spec.style != DecorationStyle::None
                {
                    app.err = Some((
                        "fullscreen-no-ssd".to_owned(),
                        format!("fullscreen window {id:?} got style {:?}", spec.style),
                    ));
                    return Ok(());
                }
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
        let mut out = Vec::new();
        out.push(Choice::exact(SsdAction::AddTiledWindow).weight(4));
        out.push(
            Choice::exact(SsdAction::AddFloatingWindow {
                x: 100.0,
                y: 80.0,
                w: 480.0,
                h: 320.0,
            })
            .weight(3),
        );
        out.push(Choice::exact(SsdAction::AddFloatingWindow {
            x: 240.0,
            y: 140.0,
            w: 420.0,
            h: 280.0,
        }));
        out.push(Choice::exact(SsdAction::SwitchToTabStripLayout).weight(3));
        out.push(Choice::exact(SsdAction::SwitchToMasterLayout).weight(2));
        out.push(Choice::exact(SsdAction::ToggleOverview).weight(2));
        out.push(Choice::exact(SsdAction::ToggleFullscreenFocused).weight(2));
        out.push(Choice::exact(SsdAction::ToggleFloatingFocused).weight(2));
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
