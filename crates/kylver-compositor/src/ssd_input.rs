// SPDX-License-Identifier: MIT

use kylver_core::{
    Action, ChromeMode, ChromeSpec, ResizeEdges, WindowDecorationContext, WindowId, WindowPose,
    WindowState,
};
use kylver_protocol::wayland::server::kylver_shell_manager_v1::{PanelLayer, PanelRole};
use kylver_ssd::{
    ResizeEdge, SsdHitGeometry, SsdHitZone, SsdMetrics, SsdNegotiationPolicy, SsdTabItem,
    SsdWindowSpec, SsdWindowState, TabStripHitState, hit_test_window_geometry_local,
    inverse_transform_point_with_y_offset, is_local_point_in_client_area, negotiate_chrome_mode,
};
use smithay::{
    reexports::wayland_protocols::xdg::{
        decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode as DecorationMode,
        shell::server::xdg_toplevel,
    },
    wayland::{compositor::with_states, shell::xdg::XdgToplevelSurfaceData},
};

use crate::{state::KylverState, xwayland::ManagedWindow};

#[cfg(test)]
std::thread_local! {
    static SSD_SPEC_BUILD_COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HoverUpdatePath {
    FastClientArea,
    FullHitTest,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SsdCursorIcon {
    #[default]
    Default,
    Grab,
    Pointer,
    ResizeN,
    ResizeS,
    ResizeE,
    ResizeW,
    ResizeNE,
    ResizeNW,
    ResizeSE,
    ResizeSW,
}

impl SsdCursorIcon {
    #[must_use]
    pub const fn from_hit_zone(zone: Option<SsdHitZone>) -> Self {
        match zone {
            None | Some(SsdHitZone::ClientArea) => Self::Default,
            Some(SsdHitZone::TitlebarDrag) => Self::Grab,
            Some(
                SsdHitZone::ButtonClose
                | SsdHitZone::ButtonMinimize
                | SsdHitZone::ButtonFloat
                | SsdHitZone::ButtonMaximize
                | SsdHitZone::TabSelect(_)
                | SsdHitZone::TabClose(_),
            ) => Self::Pointer,
            Some(SsdHitZone::BorderResize(edge)) => Self::from_resize_edge(edge),
        }
    }

    #[must_use]
    pub const fn from_resize_edge(edge: ResizeEdge) -> Self {
        match edge {
            ResizeEdge::Top => Self::ResizeN,
            ResizeEdge::Bottom => Self::ResizeS,
            ResizeEdge::Right => Self::ResizeE,
            ResizeEdge::Left => Self::ResizeW,
            ResizeEdge::TopRight => Self::ResizeNE,
            ResizeEdge::TopLeft => Self::ResizeNW,
            ResizeEdge::BottomRight => Self::ResizeSE,
            ResizeEdge::BottomLeft => Self::ResizeSW,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SsdHoverState {
    window_id: Option<WindowId>,
    zone: Option<SsdHitZone>,
}

impl SsdHoverState {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            window_id: None,
            zone: None,
        }
    }

    #[must_use]
    pub const fn hovered(&self) -> (Option<WindowId>, Option<SsdHitZone>) {
        (self.window_id, self.zone)
    }

    #[must_use]
    pub const fn window_id(&self) -> Option<WindowId> {
        self.window_id
    }

    #[must_use]
    pub const fn zone(&self) -> Option<SsdHitZone> {
        self.zone
    }

    #[must_use]
    pub fn hovered_zone_for(&self, window_id: WindowId) -> Option<SsdHitZone> {
        if self.window_id == Some(window_id) {
            self.zone
        } else {
            None
        }
    }

    #[must_use]
    pub const fn cursor_icon(&self) -> SsdCursorIcon {
        SsdCursorIcon::from_hit_zone(self.zone)
    }

    pub fn update(&mut self, hit: Option<(WindowId, SsdHitZone)>) -> bool {
        let (next_win, next_zone) = match hit {
            Some((id, zone)) => (Some(id), Some(zone)),
            None => (None, None),
        };
        if self.window_id == next_win && self.zone == next_zone {
            return false;
        }
        self.window_id = next_win;
        self.zone = next_zone;
        true
    }

    pub fn update_from_pointer(&mut self, state: &KylverState, point_x: f32, point_y: f32) -> bool {
        self.update_from_pointer_with_policy(
            state,
            point_x,
            point_y,
            SsdNegotiationPolicy::default(),
        )
    }

    pub fn update_from_pointer_with_policy(
        &mut self,
        state: &KylverState,
        point_x: f32,
        point_y: f32,
        policy: SsdNegotiationPolicy,
    ) -> bool {
        self.update_from_pointer_with_policy_inner(state, (point_x, point_y), policy)
            .0
    }

    fn update_from_pointer_with_policy_inner(
        &mut self,
        state: &KylverState,
        point: (f32, f32),
        policy: SsdNegotiationPolicy,
    ) -> (bool, bool) {
        if matches!(self.zone, None | Some(SsdHitZone::ClientArea))
            && let Some(win_id) = self
                .window_id
                .or_else(|| state.core.focused_window())
                .and_then(|id| try_fast_client_area_window(state, id, point, policy))
        {
            return (self.update(Some((win_id, SsdHitZone::ClientArea))), true);
        }

        let hit = hit_test_windows_ssd_with_policy_and_hover(
            state,
            point.0,
            point.1,
            policy,
            (self.window_id, self.zone),
        );
        (self.update(hit), false)
    }

    #[cfg(test)]
    fn update_from_pointer_traced(
        &mut self,
        state: &KylverState,
        point: (f32, f32),
        policy: SsdNegotiationPolicy,
    ) -> (bool, HoverUpdatePath) {
        let (changed, used_fast_path) =
            self.update_from_pointer_with_policy_inner(state, point, policy);
        let path = if used_fast_path {
            HoverUpdatePath::FastClientArea
        } else {
            HoverUpdatePath::FullHitTest
        };
        (changed, path)
    }

    pub fn clear(&mut self) -> bool {
        self.update(None)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum SsdPointerOutcome {
    ClientArea {
        window_id: WindowId,
    },
    HandledAction {
        window_id: WindowId,
        zone: SsdHitZone,
        action: Option<Action>,
        start_move: bool,
        start_resize: Option<ResizeEdge>,
        close_window: bool,
    },
    Miss,
}

#[must_use]
pub fn build_ssd_window_spec(
    state: &KylverState,
    window_id: WindowId,
    hovered_zone: Option<SsdHitZone>,
) -> Option<SsdWindowSpec> {
    build_ssd_window_spec_with_policy(
        state,
        window_id,
        hovered_zone,
        SsdNegotiationPolicy::default(),
    )
}

#[must_use]
pub fn build_ssd_window_spec_with_policy(
    state: &KylverState,
    window_id: WindowId,
    hovered_zone: Option<SsdHitZone>,
    policy: SsdNegotiationPolicy,
) -> Option<SsdWindowSpec> {
    #[cfg(test)]
    SSD_SPEC_BUILD_COUNT.with(|count| count.set(count.get() + 1));

    let win = state.core.window(window_id)?;
    let pose = state
        .visual_pose(window_id)
        .unwrap_or_else(|| win.desired_pose.clone());

    let (app_id, title, client_prefers_csd, surface_maximized) = state
        .windows
        .get(&window_id)
        .map(extract_managed_window_ssd_info)
        .unwrap_or_default();
    let is_maximized = !win.fullscreen && (win.maximized || surface_maximized);

    let chrome_mode = negotiate_chrome_mode(
        policy.mode,
        pose.chrome_mode(),
        client_prefers_csd,
        win.fullscreen,
    );

    let ssd_state = ssd_window_state_for(state, window_id);
    let tabs = if chrome_mode == ChromeMode::TabStrip {
        collect_tab_strip_items(state, window_id, win.workspace, &pose)
    } else {
        Vec::new()
    };
    let chrome = resolve_chrome_for_window(state, win, chrome_mode, (&app_id, &title));

    Some(SsdWindowSpec {
        window_id,
        title,
        app_id,
        chrome_mode,
        chrome,
        state: ssd_state,
        is_floating: state.uses_floating_placement(win),
        is_maximized,
        pose,
        tabs,
        hovered_zone,
    })
}

#[must_use]
pub fn window_content_insets(
    state: &KylverState,
    window_id: WindowId,
    policy: SsdNegotiationPolicy,
) -> kylver_ssd::SsdInsets {
    if state.core.is_overview_active() {
        return kylver_ssd::SsdInsets::ZERO;
    }
    let Some(win) = state.core.window(window_id) else {
        return kylver_ssd::SsdInsets::ZERO;
    };
    let (pose, _) = visual_pose_ref(state, win);
    let geom = resolve_window_hit_geometry(state, win, pose, policy);
    insets_for_resolved_style(state, win, geom.chrome_mode, geom.state)
}

#[must_use]
pub fn desired_window_content_insets(
    state: &KylverState,
    window_id: WindowId,
    policy: SsdNegotiationPolicy,
) -> kylver_ssd::SsdInsets {
    target_insets(state, window_id, policy, None)
}

pub(crate) fn configured_window_content_insets(
    state: &KylverState,
    window_id: WindowId,
) -> kylver_ssd::SsdInsets {
    let Some(win) = state.core.window(window_id) else {
        return kylver_ssd::SsdInsets::ZERO;
    };
    let requested = state.core.configured_chrome(window_id);
    insets_with_configured_activation(state, win, requested)
}

pub(crate) fn floating_commit_insets(
    state: &KylverState,
    win: &WindowState,
) -> kylver_ssd::SsdInsets {
    let style = state.core.floating_chrome_mode_for_key(win.workspace_key());
    insets_with_configured_activation(state, win, Some(style))
}

// Overview focus and move highlights can change without sending an activation configure.
fn insets_with_configured_activation(
    state: &KylverState,
    win: &WindowState,
    requested: Option<ChromeMode>,
) -> kylver_ssd::SsdInsets {
    let policy = SsdNegotiationPolicy::default();
    let Some(chrome_mode) = target_style(state, win.id, policy, requested) else {
        return kylver_ssd::SsdInsets::ZERO;
    };
    let ssd_state = if win.activated {
        SsdWindowState::Focused
    } else {
        SsdWindowState::Normal
    };
    insets_for_resolved_style(state, win, chrome_mode, ssd_state)
}

#[must_use]
pub fn floating_window_ssd_insets(
    state: &KylverState,
    window_id: WindowId,
    policy: SsdNegotiationPolicy,
) -> kylver_ssd::SsdInsets {
    let requested = floating_style_for_window(state, window_id);
    target_insets(state, window_id, policy, requested)
}

pub(crate) fn ssd_insets_for_managed(
    state: &KylverState,
    managed: &ManagedWindow,
    style: ChromeMode,
    is_focused: bool,
    policy: SsdNegotiationPolicy,
) -> kylver_ssd::SsdInsets {
    let client_prefers_csd = extract_managed_window_ssd_flags(managed).0;
    let resolved = negotiate_chrome_mode(policy.mode, style, client_prefers_csd, false);
    if resolved == ChromeMode::None {
        return kylver_ssd::SsdInsets::ZERO;
    }
    let theme = state.theme_store.snapshot();
    let (app_id, title) = crate::state::managed_window_metadata(managed);
    let ctx = WindowDecorationContext {
        focused: is_focused,
        is_light: theme.tokens.is_light,
        chrome_mode: resolved,
        app_id: &app_id,
        title: &title,
        ..WindowDecorationContext::default()
    };
    let chrome = kylver_core::ChromeProvider::resolve(&state.decoration_registry, &ctx);
    let ssd_state = if is_focused {
        SsdWindowState::Focused
    } else {
        SsdWindowState::Normal
    };
    SsdMetrics::from_tokens_and_chrome(&theme.tokens, &chrome)
        .without_border()
        .insets(resolved, ssd_state)
}

fn target_insets(
    state: &KylverState,
    window_id: WindowId,
    policy: SsdNegotiationPolicy,
    style: Option<ChromeMode>,
) -> kylver_ssd::SsdInsets {
    let Some(win) = state.core.window(window_id) else {
        return kylver_ssd::SsdInsets::ZERO;
    };
    let Some(chrome_mode) = target_style(state, window_id, policy, style) else {
        return kylver_ssd::SsdInsets::ZERO;
    };
    let ssd_state = ssd_window_state_for(state, window_id);
    insets_for_resolved_style(state, win, chrome_mode, ssd_state)
}

#[must_use]
pub fn resize_window_content_insets(
    state: &KylverState,
    window_id: WindowId,
    as_floating: bool,
    policy: SsdNegotiationPolicy,
) -> kylver_ssd::SsdInsets {
    let Some(win) = state.core.window(window_id) else {
        return kylver_ssd::SsdInsets::ZERO;
    };
    let requested = if as_floating {
        floating_style_for_window(state, window_id)
    } else {
        None
    };
    let Some(chrome_mode) = target_style(state, window_id, policy, requested) else {
        return kylver_ssd::SsdInsets::ZERO;
    };
    insets_for_resolved_style(state, win, chrome_mode, SsdWindowState::Grabbed)
}

fn floating_style_for_window(state: &KylverState, window_id: WindowId) -> Option<ChromeMode> {
    let win = state.core.window(window_id)?;
    Some(state.core.floating_chrome_mode_for_key(win.workspace_key()))
}

fn target_style(
    state: &KylverState,
    window_id: WindowId,
    policy: SsdNegotiationPolicy,
    requested: Option<ChromeMode>,
) -> Option<ChromeMode> {
    let win = state.core.window(window_id)?;
    let client_prefers_csd = state
        .windows
        .get(&window_id)
        .map(|w| extract_managed_window_ssd_flags(w).0)
        .unwrap_or(false);
    Some(negotiate_chrome_mode(
        policy.mode,
        requested.unwrap_or_else(|| win.desired_pose.chrome_mode()),
        client_prefers_csd,
        win.fullscreen,
    ))
}

fn ssd_window_state_for(state: &KylverState, window_id: WindowId) -> SsdWindowState {
    if state.core.grabbed_window() == Some(window_id) {
        SsdWindowState::Grabbed
    } else if state.core.active_drop_target() == Some(window_id) {
        SsdWindowState::DropTarget
    } else if state.core.focused_window() == Some(window_id) {
        SsdWindowState::Focused
    } else {
        SsdWindowState::Normal
    }
}

fn resolve_chrome_for_window(
    state: &KylverState,
    win: &WindowState,
    chrome_mode: ChromeMode,
    (app_id, title): (&str, &str),
) -> ChromeSpec {
    let theme = state.theme_store.snapshot();
    let grabbed = state.core.move_grabbed_window() == Some(win.id);
    let moving = !grabbed && state.moving_drag_windows.contains(&win.id);
    let ctx = WindowDecorationContext {
        window_id: win.id,
        focused: state.core.focused_window() == Some(win.id),
        moving,
        grabbed,
        drop_target: !moving && state.core.active_drop_target() == Some(win.id),
        floating: win.floating,
        fullscreen: win.fullscreen,
        urgent: win.urgent,
        xwayland: matches!(state.windows.get(&win.id), Some(ManagedWindow::X11(_))),
        is_light: theme.tokens.is_light,
        chrome_mode,
        layout_id: state.core.workspace_layout_id_for_key(win.workspace_key()),
        workspace: win.workspace,
        window_count: state.core.window_order().len(),
        app_id,
        title,
        in_overview: state.core.is_overview_active(),
        ..WindowDecorationContext::default()
    };
    kylver_core::ChromeProvider::resolve(&state.decoration_registry, &ctx)
}

fn ssd_metrics_for_state(state: &KylverState) -> SsdMetrics {
    let theme = state.theme_store.snapshot();
    SsdMetrics::from_tokens(&theme.tokens).without_border()
}

fn ssd_metrics_for_window(
    state: &KylverState,
    win: &WindowState,
    chrome_mode: ChromeMode,
) -> SsdMetrics {
    if chrome_mode == ChromeMode::None {
        return ssd_metrics_for_state(state);
    }
    let theme = state.theme_store.snapshot();
    let (app_id, title) = state
        .windows
        .get(&win.id)
        .map(crate::state::managed_window_metadata)
        .unwrap_or_else(|| (win.app_id.clone(), win.title.clone()));
    let chrome = resolve_chrome_for_window(state, win, chrome_mode, (&app_id, &title));
    SsdMetrics::from_tokens_and_chrome(&theme.tokens, &chrome).without_border()
}

fn insets_for_resolved_style(
    state: &KylverState,
    win: &WindowState,
    chrome_mode: ChromeMode,
    ssd_state: SsdWindowState,
) -> kylver_ssd::SsdInsets {
    match chrome_mode {
        ChromeMode::Titlebar | ChromeMode::TabStrip => {
            ssd_metrics_for_window(state, win, chrome_mode).insets(chrome_mode, ssd_state)
        }
        ChromeMode::None => kylver_ssd::SsdInsets::ZERO,
    }
}

#[must_use]
pub fn hit_test_windows_ssd(
    state: &KylverState,
    point_x: f32,
    point_y: f32,
) -> Option<(WindowId, SsdHitZone)> {
    hit_test_windows_ssd_with_policy(state, point_x, point_y, SsdNegotiationPolicy::default())
}

#[must_use]
pub fn hit_test_windows_ssd_with_policy(
    state: &KylverState,
    point_x: f32,
    point_y: f32,
    policy: SsdNegotiationPolicy,
) -> Option<(WindowId, SsdHitZone)> {
    hit_test_windows_ssd_with_policy_and_hover(state, point_x, point_y, policy, (None, None))
}

#[must_use]
pub fn hit_test_windows_ssd_with_policy_and_hover(
    state: &KylverState,
    point_x: f32,
    point_y: f32,
    policy: SsdNegotiationPolicy,
    (hovered_win, hovered_zone): (Option<WindowId>, Option<SsdHitZone>),
) -> Option<(WindowId, SsdHitZone)> {
    if state.core.is_overview_active()
        || state.has_exclusive_keyboard_overlay()
        || state.has_active_pointer_constraint()
    {
        return None;
    }
    let hit = topmost_window_at_point(state, point_x, point_y)?;
    let geom = resolve_window_hit_geometry(state, hit.win, hit.pose, policy);
    let metrics = ssd_metrics_for_window(state, hit.win, geom.chrome_mode);
    let tab_state = if geom.chrome_mode == ChromeMode::TabStrip
        && hit.local_y < metrics.insets(geom.chrome_mode, geom.state).top
    {
        let active_index = hit
            .pose
            .tab_strip
            .as_ref()
            .and_then(|ts| ts.tabs.iter().position(|t| t.active));
        let hovered_tab = if hovered_win == Some(hit.win.id) {
            match hovered_zone {
                Some(SsdHitZone::TabSelect(idx) | SsdHitZone::TabClose(idx)) => Some(idx),
                _ => None,
            }
        } else {
            None
        };
        TabStripHitState {
            tab_count: count_tab_strip_items(state, hit.win.id, hit.win.workspace, hit.pose),
            active_index,
            hovered_tab,
        }
    } else {
        TabStripHitState::default()
    };
    hit_test_window_geometry_local(&geom, tab_state, &metrics, hit.local_x, hit.local_y)
        .map(|zone| (hit.win.id, zone))
}

#[must_use]
pub fn route_ssd_button_press(
    state: &KylverState,
    point_x: f32,
    point_y: f32,
    is_left_button: bool,
) -> SsdPointerOutcome {
    route_ssd_button_press_with_policy(
        state,
        point_x,
        point_y,
        is_left_button,
        SsdNegotiationPolicy::default(),
    )
}

fn modal_redirect_outcome(
    state: &KylverState,
    window_id: WindowId,
    zone: SsdHitZone,
) -> Option<SsdPointerOutcome> {
    let modal_id = state.topmost_modal_descendant(window_id)?;
    if !state.should_restore_stashed_modal(window_id, modal_id) {
        return Some(focus_outcome(modal_id, zone));
    }
    let target_workspace = state
        .core
        .window(modal_id)
        .map_or_else(|| state.core.active_workspace(), |w| w.workspace);
    Some(SsdPointerOutcome::HandledAction {
        window_id: modal_id,
        zone,
        action: Some(Action::UnstashWindow {
            id: modal_id,
            target_workspace,
        }),
        start_move: false,
        start_resize: None,
        close_window: false,
    })
}

struct SsdButtonHit {
    window_id: WindowId,
    zone: SsdHitZone,
    pointer: (f32, f32),
}

fn left_button_ssd_outcome(
    state: &KylverState,
    hit: SsdButtonHit,
    policy: SsdNegotiationPolicy,
) -> SsdPointerOutcome {
    let SsdButtonHit {
        window_id,
        zone,
        pointer,
    } = hit;
    let action = match zone {
        SsdHitZone::ClientArea => return SsdPointerOutcome::ClientArea { window_id },
        SsdHitZone::ButtonClose => return button_outcome(window_id, zone, None),
        SsdHitZone::ButtonMinimize => Action::SetMinimized {
            id: window_id,
            minimized: true,
        },
        SsdHitZone::ButtonFloat => Action::ToggleFloating { id: window_id },
        SsdHitZone::ButtonMaximize => {
            let currently_maximized = state
                .core
                .window(window_id)
                .is_some_and(|win| win.maximized && !win.fullscreen);
            Action::SetMaximized {
                id: window_id,
                maximized: !currently_maximized,
            }
        }
        SsdHitZone::TitlebarDrag => Action::BeginMove {
            window: window_id,
            pointer,
        },
        SsdHitZone::BorderResize(edge) => Action::BeginResize {
            window: window_id,
            pointer,
            edges: Some(resize_edge_to_core_edges(edge)),
        },
        SsdHitZone::TabSelect(idx) => {
            let target_id = resolve_tab_window_id(state, window_id, idx, policy);
            return focus_outcome(target_id, zone);
        }
        SsdHitZone::TabClose(idx) => {
            let target_id = resolve_tab_window_id(state, window_id, idx, policy);
            return button_outcome(target_id, zone, None);
        }
    };
    SsdPointerOutcome::HandledAction {
        window_id,
        zone,
        action: Some(action),
        start_move: zone == SsdHitZone::TitlebarDrag,
        start_resize: match zone {
            SsdHitZone::BorderResize(edge) => Some(edge),
            _ => None,
        },
        close_window: false,
    }
}

#[must_use]
pub fn route_ssd_button_press_with_policy(
    state: &KylverState,
    point_x: f32,
    point_y: f32,
    is_left_button: bool,
    policy: SsdNegotiationPolicy,
) -> SsdPointerOutcome {
    route_ssd_button_press_with_policy_and_hover(
        state,
        point_x,
        point_y,
        is_left_button,
        policy,
        (None, None),
    )
}

#[must_use]
pub fn route_ssd_button_press_with_policy_and_hover(
    state: &KylverState,
    point_x: f32,
    point_y: f32,
    is_left_button: bool,
    policy: SsdNegotiationPolicy,
    hover: (Option<WindowId>, Option<SsdHitZone>),
) -> SsdPointerOutcome {
    let Some((window_id, zone)) =
        hit_test_windows_ssd_with_policy_and_hover(state, point_x, point_y, policy, hover)
    else {
        return SsdPointerOutcome::Miss;
    };
    if zone == SsdHitZone::ClientArea {
        return SsdPointerOutcome::ClientArea { window_id };
    }
    if let Some(outcome) = modal_redirect_outcome(state, window_id, zone) {
        return outcome;
    }
    if !is_left_button {
        return focus_outcome(window_id, zone);
    }
    let hit = SsdButtonHit {
        window_id,
        zone,
        pointer: (point_x, point_y),
    };
    left_button_ssd_outcome(state, hit, policy)
}

fn focus_outcome(window_id: WindowId, zone: SsdHitZone) -> SsdPointerOutcome {
    button_outcome(window_id, zone, Some(Action::FocusWindow { id: window_id }))
}

// Close requests are handled by the compositor rather than dispatched as core actions.
fn button_outcome(
    window_id: WindowId,
    zone: SsdHitZone,
    action: Option<Action>,
) -> SsdPointerOutcome {
    SsdPointerOutcome::HandledAction {
        window_id,
        zone,
        close_window: action.is_none(),
        action,
        start_move: false,
        start_resize: None,
    }
}

const fn resize_edge_to_core_edges(edge: ResizeEdge) -> ResizeEdges {
    match edge {
        ResizeEdge::Top => ResizeEdges::TOP,
        ResizeEdge::Bottom => ResizeEdges::BOTTOM,
        ResizeEdge::Left => ResizeEdges::LEFT,
        ResizeEdge::Right => ResizeEdges::RIGHT,
        ResizeEdge::TopLeft => ResizeEdges {
            left: true,
            right: false,
            top: true,
            bottom: false,
        },
        ResizeEdge::TopRight => ResizeEdges {
            left: false,
            right: true,
            top: true,
            bottom: false,
        },
        ResizeEdge::BottomLeft => ResizeEdges {
            left: true,
            right: false,
            top: false,
            bottom: true,
        },
        ResizeEdge::BottomRight => ResizeEdges {
            left: false,
            right: true,
            top: false,
            bottom: true,
        },
    }
}

struct TopmostWindowHit<'a> {
    win: &'a WindowState,
    pose: &'a WindowPose,
    local_x: f32,
    local_y: f32,
}

fn visual_pose_ref<'a>(state: &'a KylverState, win: &'a WindowState) -> (&'a WindowPose, f32) {
    state
        .reconciler
        .visual_pose_ref(win.id)
        .map_or((&win.desired_pose, 0.0), |(pose, _ox, oy)| (pose, oy))
}

fn resolve_window_hit_geometry(
    state: &KylverState,
    win: &WindowState,
    pose: &WindowPose,
    policy: SsdNegotiationPolicy,
) -> SsdHitGeometry {
    let (client_prefers_csd, surface_maximized) = state
        .windows
        .get(&win.id)
        .map(extract_managed_window_ssd_flags)
        .unwrap_or((false, false));
    let is_maximized = !win.fullscreen && (win.maximized || surface_maximized);
    let chrome_mode = negotiate_chrome_mode(
        policy.mode,
        pose.chrome_mode(),
        client_prefers_csd,
        win.fullscreen,
    );
    let ssd_state = ssd_window_state_for(state, win.id);
    SsdHitGeometry {
        chrome_mode,
        state: ssd_state,
        is_floating: state.uses_floating_placement(win),
        is_maximized,
        is_fullscreen: win.fullscreen,
        width: pose.rect.width,
        height: pose.rect.height,
    }
}

#[must_use]
pub(crate) fn has_obstructing_layer_surface_or_popup_at(
    state: &KylverState,
    px: f64,
    py: f64,
) -> bool {
    state
        .layer_popup_or_upper_surface_under_point((px, py).into())
        .is_some()
}

#[must_use]
pub(crate) fn has_obstructing_panel_at(state: &KylverState, px: f64, py: f64) -> bool {
    state
        .shell
        .panels()
        .any(|panel| panel_obstructs(state, panel, px, py))
        || has_obstructing_layer_surface_or_popup_at(state, px, py)
}

fn panel_obstructs(
    state: &KylverState,
    panel: &crate::shell_protocol::ShellPanelRecord,
    px: f64,
    py: f64,
) -> bool {
    if !panel.visible || panel.role == PanelRole::Hud {
        return false;
    }
    if matches!(panel.layer, PanelLayer::Background | PanelLayer::Bottom) {
        return false;
    }
    let (out_x, out_y, has_fullscreen) = if let Some(out) = state.panel_output(panel) {
        if !out.is_independent() {
            return false;
        }
        (
            f64::from(out.logical_rect.x),
            f64::from(out.logical_rect.y),
            state.core.has_fullscreen_on_output(out.id),
        )
    } else {
        (0.0, 0.0, state.core.has_active_fullscreen())
    };
    (!has_fullscreen || panel.layer == PanelLayer::Overlay)
        && crate::state::shell_panel_contains_input_point(panel, px - out_x, py - out_y)
}

#[must_use]
pub(crate) fn has_override_redirect_at(state: &KylverState, px: f64, py: f64) -> bool {
    for or_win in state.override_redirect_windows.iter().rev() {
        if !or_win.alive() || or_win.wl_surface().is_none() {
            continue;
        }
        let geo = state.x11_surface_logical_rect(or_win);
        if contains_x11_point(geo, px, py) {
            return true;
        }
    }
    false
}

fn contains_x11_point(geo: kylver_core::Rect, px: f64, py: f64) -> bool {
    px >= f64::from(geo.x)
        && py >= f64::from(geo.y)
        && px < f64::from(geo.x + geo.width.max(1.0))
        && py < f64::from(geo.y + geo.height.max(1.0))
}

fn pointer_is_reserved(state: &KylverState) -> bool {
    state.core.is_overview_active()
        || state.core.is_locked()
        || state.has_exclusive_keyboard_overlay()
        || state.core.active_grab().is_some()
        || state.has_popup_grab()
        || state.dnd_active
        || state.has_active_pointer_constraint()
}

fn try_fast_client_area_window(
    state: &KylverState,
    candidate_id: WindowId,
    (point_x, point_y): (f32, f32),
    policy: SsdNegotiationPolicy,
) -> Option<WindowId> {
    if pointer_is_reserved(state) {
        return None;
    }
    if has_obstructing_panel_at(state, f64::from(point_x), f64::from(point_y))
        || has_override_redirect_at(state, f64::from(point_x), f64::from(point_y))
    {
        return None;
    }

    let win = state.core.window(candidate_id)?;
    if !state.core.is_workspace_key_visible(win.workspace_key()) {
        return None;
    }

    let (pose, offset_y) = visual_pose_ref(state, win);
    let (local_x, local_y) =
        inverse_transform_point_with_y_offset(pose, offset_y, point_x, point_y)?;

    let geom = resolve_window_hit_geometry(state, win, pose, policy);
    let metrics = ssd_metrics_for_window(state, win, geom.chrome_mode);
    if !is_local_point_in_client_area(&geom, &metrics, local_x, local_y) {
        return None;
    }

    let candidate_key = (
        state.effective_modal_z_index(candidate_id, pose.z_index),
        candidate_id,
    );
    (!overlapped_at(state, candidate_key, point_x, point_y)).then_some(candidate_id)
}

fn overlapped_at(
    state: &KylverState,
    candidate_key: (i32, WindowId),
    point_x: f32,
    point_y: f32,
) -> bool {
    for &other_id in state.core.window_order() {
        if other_id == candidate_key.1 {
            continue;
        }
        let Some(other_win) = state.core.window(other_id) else {
            continue;
        };
        if !state
            .core
            .is_workspace_key_visible(other_win.workspace_key())
        {
            continue;
        }
        let (other_pose, other_offset_y) = visual_pose_ref(state, other_win);
        let other_key = (
            state.effective_modal_z_index(other_id, other_pose.z_index),
            other_id,
        );
        if other_key <= candidate_key {
            continue;
        }
        if inverse_transform_point_with_y_offset(other_pose, other_offset_y, point_x, point_y)
            .is_some()
        {
            return true;
        }
    }

    false
}

fn topmost_window_at_point(
    state: &KylverState,
    point_x: f32,
    point_y: f32,
) -> Option<TopmostWindowHit<'_>> {
    let mut best: Option<((i32, WindowId), TopmostWindowHit<'_>)> = None;
    for &win_id in state.core.window_order() {
        let Some(win) = state.core.window(win_id) else {
            continue;
        };
        if !state.core.is_workspace_key_visible(win.workspace_key()) {
            continue;
        }
        let (pose, offset_y) = visual_pose_ref(state, win);
        let key = (state.effective_modal_z_index(win_id, pose.z_index), win_id);
        if best.as_ref().is_some_and(|(best_key, _)| key <= *best_key) {
            continue;
        }
        let Some((local_x, local_y)) =
            inverse_transform_point_with_y_offset(pose, offset_y, point_x, point_y)
        else {
            continue;
        };
        best = Some((
            key,
            TopmostWindowHit {
                win,
                pose,
                local_x,
                local_y,
            },
        ));
    }
    best.map(|(_, hit)| hit)
}

fn count_tab_strip_items(
    state: &KylverState,
    active_window_id: WindowId,
    workspace: u32,
    pose: &WindowPose,
) -> usize {
    if let Some(tab_strip) = pose.tab_strip.as_ref().filter(|ts| !ts.tabs.is_empty()) {
        let count = tab_strip
            .tabs
            .iter()
            .filter(|entry| state.core.window(entry.id).is_some())
            .count();
        return count.max(1);
    }

    workspace_tabs(state, active_window_id, workspace)
        .count()
        .max(1)
}

fn workspace_tabs(
    state: &KylverState,
    active_window_id: WindowId,
    workspace: u32,
) -> impl Iterator<Item = (WindowId, &WindowState)> {
    state.core.window_order().iter().filter_map(move |&id| {
        let win = state.core.window(id)?;
        let tiled_here = win.workspace == workspace && !win.floating && !win.fullscreen;
        if !tiled_here {
            return None;
        }
        let (other_pose, _) = visual_pose_ref(state, win);
        (other_pose.chrome_mode() == ChromeMode::TabStrip || id == active_window_id)
            .then_some((id, win))
    })
}

fn resolve_tab_window_id(
    state: &KylverState,
    container_window_id: WindowId,
    tab_idx: usize,
    policy: SsdNegotiationPolicy,
) -> WindowId {
    build_ssd_window_spec_with_policy(state, container_window_id, None, policy)
        .and_then(|spec| spec.tabs.get(tab_idx).map(|tab| tab.window_id))
        .unwrap_or(container_window_id)
}

fn window_tab_metadata(
    state: &KylverState,
    id: WindowId,
    win: Option<&WindowState>,
) -> (String, String) {
    state
        .windows
        .get(&id)
        .map(crate::state::managed_window_metadata)
        .unwrap_or_else(|| {
            win.map(|w| (w.app_id.clone(), w.title.clone()))
                .unwrap_or_default()
        })
}

fn collect_tab_strip_items(
    state: &KylverState,
    active_window_id: WindowId,
    workspace: u32,
    pose: &WindowPose,
) -> Vec<SsdTabItem> {
    let focused_id = state.core.focused_window();

    let item = |id, win, active| {
        let (app_id, title) = window_tab_metadata(state, id, win);
        SsdTabItem {
            window_id: id,
            title,
            app_id,
            active,
            focused: focused_id == Some(id),
            urgent: win.is_some_and(|w| w.urgent),
        }
    };
    let fallback = || item(active_window_id, state.core.window(active_window_id), true);
    if let Some(tab_strip) = pose.tab_strip.as_ref().filter(|ts| !ts.tabs.is_empty()) {
        let mut tabs = Vec::with_capacity(tab_strip.tabs.len());
        for entry in &tab_strip.tabs {
            let Some(win) = state.core.window(entry.id) else {
                continue;
            };
            tabs.push(item(entry.id, Some(win), entry.active));
        }
        if tabs.is_empty() {
            return vec![fallback()];
        }
        return tabs;
    }

    let mut tabs = Vec::new();
    for (id, win) in workspace_tabs(state, active_window_id, workspace) {
        tabs.push(item(id, Some(win), id == active_window_id));
    }
    if tabs.is_empty() {
        tabs.push(fallback());
    }
    tabs
}

#[must_use]
pub(crate) const fn x11_client_prefers_csd(smithay_x11_is_decorated: bool) -> bool {
    smithay_x11_is_decorated
}

fn with_toplevel_ssd<T: Default>(
    toplevel: &smithay::wayland::shell::xdg::ToplevelSurface,
    read: impl FnOnce(&smithay::wayland::shell::xdg::XdgToplevelSurfaceRoleAttributes) -> T,
) -> T {
    with_states(toplevel.wl_surface(), |states| {
        states
            .data_map
            .get::<XdgToplevelSurfaceData>()
            .and_then(|mutex| mutex.lock().ok())
            .map(|data| read(&data))
            .unwrap_or_default()
    })
}

fn toplevel_flags(
    data: &smithay::wayland::shell::xdg::XdgToplevelSurfaceRoleAttributes,
) -> (bool, bool) {
    let prefers_csd = data.current.decoration_mode == Some(DecorationMode::ClientSide);
    let maximized = data.current.states.contains(xdg_toplevel::State::Maximized);
    (prefers_csd, maximized)
}

fn extract_managed_window_ssd_flags(window: &ManagedWindow) -> (bool, bool) {
    match window {
        ManagedWindow::Wayland(toplevel) => with_toplevel_ssd(toplevel, toplevel_flags),
        ManagedWindow::X11(x11) => (
            x11_client_prefers_csd(x11.is_decorated()),
            x11.is_maximized(),
        ),
    }
}

fn extract_managed_window_ssd_info(window: &ManagedWindow) -> (String, String, bool, bool) {
    match window {
        ManagedWindow::Wayland(toplevel) => with_toplevel_ssd(toplevel, |data| {
            let app_id = data.app_id.clone().unwrap_or_default();
            let title = data.title.clone().unwrap_or_default();
            let (prefers_csd, maximized) = toplevel_flags(data);
            (app_id, title, prefers_csd, maximized)
        }),
        ManagedWindow::X11(x11) => (
            x11.class(),
            x11.title(),
            x11_client_prefers_csd(x11.is_decorated()),
            x11.is_maximized(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use kylver_core::{Action, ChromeMode, Rect, Size, WindowId, WindowPose};
    use kylver_ssd::{
        ResizeEdge, SsdHitZone, SsdMetrics, SsdWindowState, compute_tab_strip_layout,
        compute_titlebar_layout,
    };
    use smithay::reexports::wayland_server::Display;

    use super::*;

    fn create_test_state(output_size: Size) -> (Display<KylverState>, KylverState) {
        let display: Display<KylverState> = Display::new().expect("create Wayland display");
        let state = KylverState::new(
            display.handle(),
            "kylver-ssd-input-test".to_owned(),
            output_size,
            false,
            None,
            None,
            None,
        )
        .expect("init KylverState");
        (display, state)
    }

    fn enable_floating_layout(state: &mut KylverState) {
        state.dispatch(Action::SetAvailableLayouts {
            layouts: vec![
                kylver_core::DEFAULT_LAYOUT_ID.to_owned(),
                kylver_core::FLOATING_LAYOUT_ID.to_owned(),
            ],
            default_layout: kylver_core::FLOATING_LAYOUT_ID.to_owned(),
        });
        // Select this workspace even if a previous test saved an explicit layout.
        let _ = kylver_core::reduce(
            &mut state.core,
            Action::SetWorkspaceLayout(kylver_core::FLOATING_LAYOUT_ID.to_owned()),
        );
    }

    fn add_floating_window(state: &mut KylverState, rect: Rect) -> WindowId {
        let id = state.core.allocate_window_id();
        state.dispatch(Action::WindowAdded { id });
        state.dispatch(Action::SetFloatingRect { id, rect });
        settle_reconciler(state);
        id
    }

    struct TestTabStripLayout {
        rect: Rect,
    }

    impl kylver_core::LayoutEngine for TestTabStripLayout {
        fn compute(
            &mut self,
            input: &kylver_core::LayoutInput,
        ) -> Result<kylver_core::LayoutOutput, String> {
            let mut out = kylver_core::LayoutOutput::new();
            for (idx, win) in input.windows.iter().enumerate() {
                let z = if win.focused { 10 } else { idx as i32 };
                out.insert(
                    win.id,
                    WindowPose {
                        rect: self.rect,
                        z_index: z,
                        tab_strip: Some(kylver_core::TabStripSpec {
                            position: kylver_core::TabPosition::Top,
                            place_within_column: true,
                            tabs: input
                                .windows
                                .iter()
                                .map(|tw| kylver_core::TabEntrySpec {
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

    fn assert_titlebar_drag(
        state: &KylverState,
        win_id: WindowId,
        rect: Rect,
        layout: &kylver_ssd::TitlebarLayout,
    ) {
        let drag_x = rect.x + layout.title_rect.x + 12.0;
        let drag_y = rect.y + layout.bar_rect.y + layout.bar_rect.height * 0.5;
        assert_eq!(
            hit_test_windows_ssd(state, drag_x, drag_y),
            Some((win_id, SsdHitZone::TitlebarDrag))
        );
        assert_eq!(
            route_ssd_button_press(state, drag_x, drag_y, true),
            SsdPointerOutcome::HandledAction {
                window_id: win_id,
                zone: SsdHitZone::TitlebarDrag,
                action: Some(Action::BeginMove {
                    window: win_id,
                    pointer: (drag_x, drag_y),
                }),
                start_move: true,
                start_resize: None,
                close_window: false,
            }
        );
    }

    fn assert_titlebar_buttons(
        state: &KylverState,
        win_id: WindowId,
        rect: Rect,
        layout: kylver_ssd::TitlebarLayout,
    ) {
        for (button, zone, action) in [
            (
                layout.float_button(),
                SsdHitZone::ButtonFloat,
                Action::ToggleFloating { id: win_id },
            ),
            (
                layout.maximize_button(),
                SsdHitZone::ButtonMaximize,
                Action::SetMaximized {
                    id: win_id,
                    maximized: true,
                },
            ),
        ] {
            let button = button.expect("button must fit");
            let x = rect.x + button.x + button.width * 0.5;
            let y = rect.y + button.y + button.height * 0.5;
            assert_eq!(
                route_ssd_button_press(state, x, y, true),
                button_outcome(win_id, zone, Some(action))
            );
        }
    }

    #[test]
    fn bundled_titlebars_minimize_the_clicked_window_without_stashing() {
        for pack in ["kylver.default", "kylver.compact", "kylver.left"] {
            let (_display, mut state) = create_test_state(Size::new(1280, 720));
            enable_floating_layout(&mut state);
            state
                .decoration_registry
                .set_active(pack)
                .expect("bundled decoration");
            let id = add_floating_window(&mut state, Rect::new(100., 80., 480., 320.));
            let spec = build_ssd_window_spec(&state, id, None).expect("titlebar");
            let theme = state.theme_store.snapshot();
            let metrics =
                SsdMetrics::from_tokens_and_chrome(&theme.tokens, &spec.chrome).without_border();
            let rect = spec.pose.rect;
            let layout = compute_titlebar_layout(rect.width, spec.state, &metrics);
            let button = layout.minimize_button().expect("minimize must fit");
            let x = rect.x + button.x + button.width * 0.5;
            let y = rect.y + button.y + button.height * 0.5;
            let outcome = route_ssd_button_press(&state, x, y, true);
            let action = Action::SetMinimized {
                id,
                minimized: true,
            };
            assert_eq!(
                outcome,
                button_outcome(id, SsdHitZone::ButtonMinimize, Some(action.clone())),
                "{pack}"
            );
            state.dispatch(action);
            let window = state.core.window(id).expect("window");
            assert!(window.minimized && !window.stashed, "{pack}");
        }
    }

    fn assert_resize_handles(state: &KylverState, win_id: WindowId, rect: Rect) {
        let resize_x = rect.x + rect.width - 2.0;
        let resize_y = rect.y + rect.height * 0.5;
        assert_eq!(
            route_ssd_button_press(state, resize_x, resize_y, true),
            SsdPointerOutcome::HandledAction {
                window_id: win_id,
                zone: SsdHitZone::BorderResize(ResizeEdge::Right),
                action: Some(Action::BeginResize {
                    window: win_id,
                    pointer: (resize_x, resize_y),
                    edges: Some(ResizeEdges::RIGHT),
                }),
                start_move: false,
                start_resize: Some(ResizeEdge::Right),
                close_window: false,
            }
        );

        let corner_x = rect.x + rect.width - 2.0;
        let corner_y = rect.y + rect.height - 2.0;
        assert_eq!(
            route_ssd_button_press(state, corner_x, corner_y, true),
            SsdPointerOutcome::HandledAction {
                window_id: win_id,
                zone: SsdHitZone::BorderResize(ResizeEdge::BottomRight),
                action: Some(Action::BeginResize {
                    window: win_id,
                    pointer: (corner_x, corner_y),
                    edges: Some(ResizeEdges {
                        left: false,
                        right: true,
                        top: false,
                        bottom: true,
                    }),
                }),
                start_move: false,
                start_resize: Some(ResizeEdge::BottomRight),
                close_window: false,
            }
        );
    }

    #[test]
    fn unpinned_floating_layout_window_has_a_resizable_border() {
        let (_display, mut state) = create_test_state(Size::new(1280, 720));
        enable_floating_layout(&mut state);
        let id = state.core.allocate_window_id();
        state.dispatch(Action::WindowAdded { id });
        settle_reconciler(&mut state);
        assert!(!state.core.window(id).expect("window").floating);
        let spec = build_ssd_window_spec(&state, id, None).expect("frame");
        assert!(spec.is_floating);
        let r = spec.pose.rect;
        assert_eq!(
            hit_test_windows_ssd(&state, r.x + 1.0, r.y + r.height * 0.5),
            Some((id, SsdHitZone::BorderResize(ResizeEdge::Left)))
        );
    }

    #[test]
    fn floating_titlebar_hit_zones_route_drag_buttons_resize_and_client_pass_through() {
        let (_display, mut state) = create_test_state(Size::new(1280, 720));
        enable_floating_layout(&mut state);
        let rect = Rect::new(100.0, 80.0, 480.0, 320.0);
        let win_id = add_floating_window(&mut state, rect);

        let tokens = state.theme_store.snapshot().tokens.clone();
        let metrics = SsdMetrics::from_tokens(&tokens);
        let spec = build_ssd_window_spec(&state, win_id, None).expect("spec must exist");
        assert_eq!(spec.chrome_mode, ChromeMode::Titlebar);
        assert_eq!(spec.state, SsdWindowState::Focused);
        assert!(spec.is_floating);

        let layout = compute_titlebar_layout(rect.width, spec.state, &metrics);

        assert_titlebar_drag(&state, win_id, rect, &layout);

        let close_btn = layout.close_button().expect("close button must fit");
        let close_x = rect.x + close_btn.x + close_btn.width * 0.5;
        let close_y = rect.y + close_btn.y + close_btn.height * 0.5;
        assert_eq!(
            route_ssd_button_press(&state, close_x, close_y, true),
            SsdPointerOutcome::HandledAction {
                window_id: win_id,
                zone: SsdHitZone::ButtonClose,
                action: None,
                start_move: false,
                start_resize: None,
                close_window: true,
            }
        );

        assert_titlebar_buttons(&state, win_id, rect, layout);
        assert_resize_handles(&state, win_id, rect);

        // Client content area passes through untouched.
        let client_x = rect.x + rect.width * 0.5;
        let client_y = rect.y + rect.height * 0.6;
        assert_eq!(
            route_ssd_button_press(&state, client_x, client_y, true),
            SsdPointerOutcome::ClientArea { window_id: win_id }
        );

        // Non-left click on close button focuses without closing.
        assert_eq!(
            route_ssd_button_press(&state, close_x, close_y, false),
            SsdPointerOutcome::HandledAction {
                window_id: win_id,
                zone: SsdHitZone::ButtonClose,
                action: Some(Action::FocusWindow { id: win_id }),
                start_move: false,
                start_resize: None,
                close_window: false,
            }
        );

        // Outside any window returns Miss.
        assert_eq!(
            route_ssd_button_press(&state, 10.0, 10.0, true),
            SsdPointerOutcome::Miss
        );
    }

    #[test]
    fn front_to_back_overlap_prefers_higher_z_index_window() {
        let (_display, mut state) = create_test_state(Size::new(1280, 720));
        enable_floating_layout(&mut state);

        // Lower floating window at (100, 100) 400x300.
        let back_id = add_floating_window(&mut state, Rect::new(100.0, 100.0, 400.0, 300.0));
        // Higher floating window overlapping at (200, 140) 400x300.
        let front_id = add_floating_window(&mut state, Rect::new(200.0, 140.0, 400.0, 300.0));

        // Ensure front_id strictly stacks above back_id.
        let back_z = state.visual_pose(back_id).expect("back pose").z_index;
        let front_z = state.visual_pose(front_id).expect("front pose").z_index;
        assert!(front_z >= back_z);

        // Overlap point inside front_id's titlebar hits front_id, not back_id's client area.
        let tokens = state.theme_store.snapshot().tokens.clone();
        let metrics = SsdMetrics::from_tokens(&tokens);
        let layout = compute_titlebar_layout(400.0, SsdWindowState::Focused, &metrics);
        let px = 200.0 + layout.title_rect.x + 12.0;
        let py = 140.0 + layout.bar_rect.y + layout.bar_rect.height * 0.5;
        assert_eq!(
            hit_test_windows_ssd(&state, px, py),
            Some((front_id, SsdHitZone::TitlebarDrag))
        );

        // Point visible only on back_id hits back_id.
        let back_only_x = 120.0;
        let back_only_y = 220.0;
        assert_eq!(
            route_ssd_button_press(&state, back_only_x, back_only_y, true),
            SsdPointerOutcome::ClientArea { window_id: back_id }
        );
    }

    #[test]
    fn hover_state_maps_all_zones_to_semantic_cursor_icons() {
        let (_display, mut state) = create_test_state(Size::new(1280, 720));
        enable_floating_layout(&mut state);
        let rect = Rect::new(100.0, 80.0, 480.0, 320.0);
        let win_id = add_floating_window(&mut state, rect);
        let tokens = state.theme_store.snapshot().tokens.clone();
        let metrics = SsdMetrics::from_tokens(&tokens);
        let layout = compute_titlebar_layout(rect.width, SsdWindowState::Focused, &metrics);

        let mut hover = SsdHoverState::new();
        assert_eq!(hover.cursor_icon(), SsdCursorIcon::Default);
        assert_eq!(hover.hovered(), (None, None));

        // Move onto titlebar drag area -> Grab.
        let drag_x = rect.x + layout.title_rect.x + 16.0;
        let drag_y = rect.y + layout.bar_rect.y + layout.bar_rect.height * 0.5;
        assert!(hover.update_from_pointer(&state, drag_x, drag_y));
        assert!(!hover.update_from_pointer(&state, drag_x, drag_y));
        assert_hover(
            &hover,
            win_id,
            SsdHitZone::TitlebarDrag,
            SsdCursorIcon::Grab,
        );

        // Move onto close button -> Pointer.
        let close_btn = layout.close_button().expect("close button");
        assert!(hover.update_from_pointer(
            &state,
            rect.x + close_btn.x + close_btn.width * 0.5,
            rect.y + close_btn.y + close_btn.height * 0.5,
        ));
        assert_eq!(hover.cursor_icon(), SsdCursorIcon::Pointer);

        // Verify every resize edge cursor icon mapping directly.
        let edge_cases = [
            (ResizeEdge::Top, SsdCursorIcon::ResizeN),
            (ResizeEdge::Bottom, SsdCursorIcon::ResizeS),
            (ResizeEdge::Right, SsdCursorIcon::ResizeE),
            (ResizeEdge::Left, SsdCursorIcon::ResizeW),
            (ResizeEdge::TopRight, SsdCursorIcon::ResizeNE),
            (ResizeEdge::TopLeft, SsdCursorIcon::ResizeNW),
            (ResizeEdge::BottomRight, SsdCursorIcon::ResizeSE),
            (ResizeEdge::BottomLeft, SsdCursorIcon::ResizeSW),
        ];
        for (edge, expected_icon) in edge_cases {
            hover.update(Some((win_id, SsdHitZone::BorderResize(edge))));
            assert_eq!(hover.cursor_icon(), expected_icon);
        }

        // Clear hover -> Default.
        assert!(hover.clear());
        assert!(!hover.clear());
        assert_eq!(hover.cursor_icon(), SsdCursorIcon::Default);
    }

    #[test]
    fn tab_strip_select_and_close_route_to_specific_tab_window() {
        let (_display, mut state) = create_test_state(Size::new(1280, 720));
        let tab_a = state.core.allocate_window_id();
        let tab_b = state.core.allocate_window_id();
        state.dispatch(Action::WindowAdded { id: tab_a });
        state.dispatch(Action::WindowAdded { id: tab_b });

        // Run a TabStrip layout so both windows share a tabbed container rect.
        let rect = Rect::new(40.0, 40.0, 600.0, 400.0);
        let mut tab_layout = TestTabStripLayout { rect };
        let _ = kylver_core::reduce_with_layout(
            &mut state.core,
            Action::Relayout,
            Some(&mut tab_layout),
        );
        settle_reconciler(&mut state);

        let tokens = state.theme_store.snapshot().tokens.clone();
        let metrics = SsdMetrics::from_tokens(&tokens);
        let slots = compute_tab_strip_layout(rect.width, SsdWindowState::Focused, 2, &metrics);
        assert_eq!(slots.len(), 2);

        // Clicking tab 0's body focuses tab_a.
        let tab0_x = rect.x + slots[0].rect.x + 10.0;
        let tab0_y = rect.y + slots[0].rect.y + slots[0].rect.height * 0.5;
        assert_eq!(
            route_ssd_button_press(&state, tab0_x, tab0_y, true),
            SsdPointerOutcome::HandledAction {
                window_id: tab_a,
                zone: SsdHitZone::TabSelect(0),
                action: Some(Action::FocusWindow { id: tab_a }),
                start_move: false,
                start_resize: None,
                close_window: false,
            }
        );

        // Clicking tab 0's close button closes tab_a.
        let close0 = slots[0].close_button.expect("tab 0 close button");
        let close0_x = rect.x + close0.x + close0.width * 0.5;
        let close0_y = rect.y + close0.y + close0.height * 0.5;
        assert_eq!(
            route_ssd_button_press(&state, close0_x, close0_y, true),
            SsdPointerOutcome::HandledAction {
                window_id: tab_a,
                zone: SsdHitZone::TabClose(0),
                action: None,
                start_move: false,
                start_resize: None,
                close_window: true,
            }
        );
    }

    #[test]
    fn negotiation_policy_modes_and_x11_csd_mapping_behave_consistently() {
        use kylver_ssd::SsdNegotiationMode;

        // Verify Smithay 0.7 `X11Surface::is_decorated()` mapping:
        // `false` (default X11 window without Motif no-decor hint) -> wants SSD (`prefers_csd = false`).
        // `true` (Motif `decorations == 0`, i.e. client-side decorated/borderless) -> `prefers_csd = true`.
        let legacy_x11_prefers_csd = x11_client_prefers_csd(false);
        let csd_x11_prefers_csd = x11_client_prefers_csd(true);
        assert!(!legacy_x11_prefers_csd);
        assert!(csd_x11_prefers_csd);

        let prefer_ssd = SsdNegotiationPolicy::new(SsdNegotiationMode::PreferSsd);
        let force_ssd = SsdNegotiationPolicy::new(SsdNegotiationMode::ForceSsd);
        let allow_csd = SsdNegotiationPolicy::new(SsdNegotiationMode::AllowCsd);

        // Legacy X11 window receives full Titlebar under every non-fullscreen policy.
        for policy in [prefer_ssd, force_ssd, allow_csd] {
            assert_eq!(
                policy.negotiate(ChromeMode::Titlebar, legacy_x11_prefers_csd, false),
                ChromeMode::Titlebar
            );
        }

        // CSD client:
        // - PreferSsd drops redundant Titlebar -> None (window_styles still owns frame border)
        // - ForceSsd retains Titlebar
        // - AllowCsd disables chrome (ChromeMode::None)
        assert_eq!(
            prefer_ssd.negotiate(ChromeMode::Titlebar, csd_x11_prefers_csd, false),
            ChromeMode::None
        );
        assert_eq!(
            force_ssd.negotiate(ChromeMode::Titlebar, csd_x11_prefers_csd, false),
            ChromeMode::Titlebar
        );
        assert_eq!(
            allow_csd.negotiate(ChromeMode::Titlebar, csd_x11_prefers_csd, false),
            ChromeMode::None
        );

        // Fullscreen always resolves to ChromeMode::None across all policies.
        let (_display, mut state) = create_test_state(Size::new(1280, 720));
        enable_floating_layout(&mut state);
        let win_id = add_floating_window(&mut state, Rect::new(100.0, 80.0, 480.0, 320.0));
        for policy in [prefer_ssd, force_ssd, allow_csd] {
            let spec = build_ssd_window_spec_with_policy(&state, win_id, None, policy)
                .expect("floating window spec");
            assert_eq!(spec.chrome_mode, ChromeMode::Titlebar);
        }

        state.dispatch(Action::SetFullscreen {
            id: win_id,
            fullscreen: true,
        });
        settle_reconciler(&mut state);
        for policy in [prefer_ssd, force_ssd, allow_csd] {
            let spec = build_ssd_window_spec_with_policy(&state, win_id, None, policy)
                .expect("fullscreen window spec");
            assert_eq!(spec.chrome_mode, ChromeMode::None);
            // Fullscreen window routes clicks at top-left directly to ClientArea.
            assert_eq!(
                route_ssd_button_press_with_policy(&state, 16.0, 12.0, true, policy),
                SsdPointerOutcome::ClientArea { window_id: win_id }
            );
        }
    }

    #[test]
    fn overview_mode_bypasses_ssd_hit_testing_and_button_routing_on_floating_windows() {
        let (_display, mut state) = create_test_state(Size::new(1280, 720));
        enable_floating_layout(&mut state);

        let win_id = add_floating_window(&mut state, Rect::new(120.0, 80.0, 500.0, 360.0));
        let floating_rect = state.visual_pose(win_id).expect("floating pose").rect;
        let titlebar_x = floating_rect.x + floating_rect.width * 0.5;
        let titlebar_y = floating_rect.y + 10.0;

        // Outside overview, the floating titlebar is hit-testable as SSD chrome.
        assert_eq!(
            hit_test_windows_ssd(&state, titlebar_x, titlebar_y),
            Some((win_id, SsdHitZone::TitlebarDrag))
        );

        // Entering overview suppresses all SSD hit-testing so clicks reach overview card selection.
        state.dispatch(Action::OpenOverview);
        for _ in 0..120 {
            state.last_tick = state
                .last_tick
                .checked_sub(std::time::Duration::from_millis(16))
                .unwrap_or(state.last_tick);
            if !state.tick_animations() {
                break;
            }
        }
        assert!(state.core.is_overview_active());

        let ov_rect = state.visual_pose(win_id).expect("overview pose").rect;
        let probe_x = ov_rect.x + ov_rect.width * 0.5;
        let probe_y = ov_rect.y + 10.0;
        assert_eq!(hit_test_windows_ssd(&state, probe_x, probe_y), None);
        assert_eq!(
            route_ssd_button_press(&state, probe_x, probe_y, true),
            SsdPointerOutcome::Miss
        );
    }

    fn assert_maximize_button_click(
        state: &KylverState,
        metrics: &SsdMetrics,
        (win_id, rect): (WindowId, Rect),
        maximized: bool,
    ) {
        let layout = compute_titlebar_layout(rect.width, SsdWindowState::Focused, metrics);
        let btn = layout.maximize_button().expect("maximize button must fit");
        let outcome = route_ssd_button_press(
            state,
            rect.x + btn.x + btn.width * 0.5,
            rect.y + btn.y + btn.height * 0.5,
            true,
        );
        assert_eq!(
            outcome,
            SsdPointerOutcome::HandledAction {
                window_id: win_id,
                zone: SsdHitZone::ButtonMaximize,
                action: Some(Action::SetMaximized {
                    id: win_id,
                    maximized,
                }),
                start_move: false,
                start_resize: None,
                close_window: false,
            }
        );
    }

    #[test]
    fn ssd_maximize_button_toggles_maximize_and_suppresses_border_resize_handles() {
        let (_display, mut state) = create_test_state(Size::new(1280, 720));
        enable_floating_layout(&mut state);
        let original = Rect::new(160.0, 90.0, 640.0, 420.0);
        let win_id = add_floating_window(&mut state, original);

        let tokens = state.theme_store.snapshot().tokens.clone();
        let metrics = SsdMetrics::from_tokens(&tokens);
        assert_maximize_button_click(&state, &metrics, (win_id, original), true);

        state.dispatch(Action::SetMaximized {
            id: win_id,
            maximized: true,
        });
        settle_reconciler(&mut state);

        let spec = build_ssd_window_spec(&state, win_id, None).expect("maximized spec");
        assert!(spec.is_maximized);
        assert_eq!(spec.chrome_mode, ChromeMode::Titlebar);

        // Border resize handle on the right edge is suppressed while maximized.
        let max_rect = state.visual_pose(win_id).expect("maximized pose").rect;
        assert_eq!(
            hit_test_windows_ssd(
                &state,
                max_rect.x + max_rect.width - 2.0,
                max_rect.y + max_rect.height * 0.5,
            ),
            Some((win_id, SsdHitZone::ClientArea))
        );
        assert_maximize_button_click(&state, &metrics, (win_id, max_rect), false);
    }

    fn reset_spec_build_count() {
        SSD_SPEC_BUILD_COUNT.with(|count| count.set(0));
    }

    fn spec_build_count() -> usize {
        SSD_SPEC_BUILD_COUNT.with(std::cell::Cell::get)
    }

    fn reference_full_hit_test(
        state: &KylverState,
        point_x: f32,
        point_y: f32,
        policy: SsdNegotiationPolicy,
    ) -> Option<(WindowId, SsdHitZone)> {
        if state.core.is_overview_active() {
            return None;
        }
        let theme = state.theme_store.snapshot();
        let mut ordered: Vec<(WindowId, WindowPose)> = state
            .core
            .windows_back_to_front()
            .into_iter()
            .map(|win| {
                let pose = state
                    .visual_pose(win.id)
                    .unwrap_or_else(|| win.desired_pose.clone());
                (win.id, pose)
            })
            .collect();
        ordered.sort_by_key(|(id, pose)| (state.effective_modal_z_index(*id, pose.z_index), *id));
        ordered.reverse();

        for (win_id, _pose) in ordered {
            let Some(spec) = build_ssd_window_spec_with_policy(state, win_id, None, policy) else {
                continue;
            };
            if let Some(zone) = kylver_ssd::hit_test_window(&spec, &theme.tokens, point_x, point_y)
            {
                return Some((win_id, zone));
            }
        }
        None
    }

    fn settle_reconciler(state: &mut KylverState) {
        for _ in 0..180 {
            if !state.reconciler.reconcile(&state.core, 1.0 / 60.0) {
                break;
            }
        }
    }

    #[test]
    fn fast_path_skips_spec_rebuilds_during_continuous_client_area_motion() {
        let (_display, mut state) = create_test_state(Size::new(1280, 720));
        let rect = Rect::new(100.0, 80.0, 480.0, 320.0);
        let win_id = add_floating_window(&mut state, rect);
        let policy = SsdNegotiationPolicy::default();

        let mut hover = SsdHoverState::new();
        reset_spec_build_count();

        // Simulate 1,000 Hz pointer motion strictly inside the focused window's inner client area
        // (well clear of the floating titlebar and 6px resize margins).
        for step in 0..1_000usize {
            let px = rect.x + 40.0 + ((step * 7) % 380) as f32;
            let py = rect.y + 60.0 + ((step * 11) % 220) as f32;
            let (changed, path) = hover.update_from_pointer_traced(&state, (px, py), policy);
            assert_eq!(
                path,
                HoverUpdatePath::FastClientArea,
                "step {step} at ({px}, {py}) must hit fast client-area path"
            );
            assert_eq!(
                changed,
                step == 0,
                "only the initial None -> ClientArea transition should report changed"
            );
            assert_hover(
                &hover,
                win_id,
                SsdHitZone::ClientArea,
                SsdCursorIcon::Default,
            );
        }

        assert_eq!(
            spec_build_count(),
            0,
            "continuous client-area pointer motion must perform zero SsdWindowSpec builds"
        );

        // Verify fast path also engages for fullscreen (`ChromeMode::None`) windows.
        state.dispatch(Action::SetFullscreen {
            id: win_id,
            fullscreen: true,
        });
        settle_reconciler(&mut state);
        reset_spec_build_count();
        let (changed, path) = hover.update_from_pointer_traced(&state, (4.0, 4.0), policy);
        assert_eq!(path, HoverUpdatePath::FastClientArea);
        assert!(!changed);
        assert_eq!(spec_build_count(), 0);
    }

    fn assert_hover(hover: &SsdHoverState, id: WindowId, zone: SsdHitZone, icon: SsdCursorIcon) {
        assert_eq!(hover.hovered(), (Some(id), Some(zone)));
        assert_eq!(hover.cursor_icon(), icon);
    }

    fn assert_resize_reentry(
        state: &KylverState,
        hover: &mut SsdHoverState,
        window: (WindowId, Rect),
        policy: SsdNegotiationPolicy,
    ) {
        let (win_id, rect) = window;
        // Enter client area via fast path.
        let center_x = rect.x + rect.width * 0.5;
        let center_y = rect.y + rect.height * 0.6;
        let (changed, path) = hover.update_from_pointer_traced(state, (center_x, center_y), policy);
        assert!(changed);
        assert_eq!(path, HoverUpdatePath::FastClientArea);
        assert_eq!(
            hover.hovered(),
            (Some(win_id), Some(SsdHitZone::ClientArea))
        );

        // Cross into the inner floating resize handle (3px from left edge: inside 2px border
        // `content_rect`, yet inside the 6px floating `resize_handle_thickness`!).
        let resize_margin_x = rect.x + 3.0;
        let resize_margin_y = rect.y + rect.height * 0.5;
        let (changed, path) =
            hover.update_from_pointer_traced(state, (resize_margin_x, resize_margin_y), policy);
        assert!(changed);
        assert_eq!(path, HoverUpdatePath::FullHitTest);
        assert_hover(
            hover,
            win_id,
            SsdHitZone::BorderResize(ResizeEdge::Left),
            SsdCursorIcon::ResizeW,
        );

        // Moving back into client area while a chrome zone is highlighted must run full update to
        // clear the hover highlight, then subsequent client-area motion re-enters the fast path.
        let (changed, path) = hover.update_from_pointer_traced(state, (center_x, center_y), policy);
        assert!(changed);
        assert_eq!(path, HoverUpdatePath::FullHitTest);
        assert_hover(
            hover,
            win_id,
            SsdHitZone::ClientArea,
            SsdCursorIcon::Default,
        );

        let (changed, path) =
            hover.update_from_pointer_traced(state, (center_x + 5.0, center_y + 5.0), policy);
        assert!(!changed);
        assert_eq!(path, HoverUpdatePath::FastClientArea);
    }

    #[test]
    fn fast_path_falls_back_on_titlebar_buttons_resize_margins_and_recovers_on_reentry() {
        let (_display, mut state) = create_test_state(Size::new(1280, 720));
        enable_floating_layout(&mut state);
        let rect = Rect::new(100.0, 80.0, 480.0, 320.0);
        let win_id = add_floating_window(&mut state, rect);
        let policy = SsdNegotiationPolicy::default();

        let tokens = state.theme_store.snapshot().tokens.clone();
        let metrics = SsdMetrics::from_tokens(&tokens);
        let layout = compute_titlebar_layout(rect.width, SsdWindowState::Focused, &metrics);
        let close_btn = layout.close_button().expect("close button must fit");
        let max_btn = layout.maximize_button().expect("maximize button must fit");
        let float_btn = layout.float_button().expect("float button must fit");

        let mut hover = SsdHoverState::new();
        reset_spec_build_count();

        assert_resize_reentry(&state, &mut hover, (win_id, rect), policy);

        // Traverse every chrome zone + outside backdrop and verify exact parity with the
        // reference full-spec oracle.
        let probe_points = [
            (
                rect.x + layout.title_rect.x + 12.0,
                rect.y + layout.bar_rect.y + layout.bar_rect.height * 0.5,
                SsdCursorIcon::Grab,
            ),
            (
                rect.x + close_btn.x + close_btn.width * 0.5,
                rect.y + close_btn.y + close_btn.height * 0.5,
                SsdCursorIcon::Pointer,
            ),
            (
                rect.x + max_btn.x + max_btn.width * 0.5,
                rect.y + max_btn.y + max_btn.height * 0.5,
                SsdCursorIcon::Pointer,
            ),
            (
                rect.x + float_btn.x + float_btn.width * 0.5,
                rect.y + float_btn.y + float_btn.height * 0.5,
                SsdCursorIcon::Pointer,
            ),
            (
                rect.x + rect.width - 2.0,
                rect.y + rect.height - 2.0,
                SsdCursorIcon::ResizeSE,
            ),
            (10.0, 10.0, SsdCursorIcon::Default),
        ];

        assert_eq!(spec_build_count(), 0);
        for (px, py, expected_icon) in probe_points {
            let (_changed, path) = hover.update_from_pointer_traced(&state, (px, py), policy);
            assert_eq!(path, HoverUpdatePath::FullHitTest);
            assert_eq!(hover.cursor_icon(), expected_icon);

            let oracle = reference_full_hit_test(&state, px, py, policy);
            let expected_hovered = match oracle {
                Some((id, zone)) => (Some(id), Some(zone)),
                None => (None, None),
            };
            assert_eq!(
                hover.hovered(),
                expected_hovered,
                "mismatch at ({px}, {py})"
            );
        }
    }

    fn overlapping_windows(state: &mut KylverState) -> (WindowId, WindowId, Rect) {
        // Full-output tiled window (focused, low z_index) with an unfocused floating window
        // overlapping its interior at higher z_index.
        let tiled_id = state.core.allocate_window_id();
        state.dispatch(Action::WindowAdded { id: tiled_id });
        settle_reconciler(state);

        let float_rect = Rect::new(300.0, 180.0, 420.0, 280.0);
        let float_id = add_floating_window(state, float_rect);

        // Refocus the tiled window underneath while keeping `float_id` stacked on top.
        state.dispatch(Action::FocusWindow { id: tiled_id });
        settle_reconciler(state);
        assert_eq!(state.core.focused_window(), Some(tiled_id));
        let tiled_z = state.visual_pose(tiled_id).expect("tiled pose").z_index;
        let float_z = state.visual_pose(float_id).expect("float pose").z_index;
        assert!(
            float_z > tiled_z,
            "floating window (z={float_z}) must stack above tiled window (z={tiled_z})"
        );

        (tiled_id, float_id, float_rect)
    }

    #[test]
    fn fast_path_detects_overlapping_floating_window_above_focused_tiled_window() {
        let (_display, mut state) = create_test_state(Size::new(1280, 720));
        let policy = SsdNegotiationPolicy::default();

        let (tiled_id, float_id, float_rect) = overlapping_windows(&mut state);
        let mut hover = SsdHoverState::new();
        reset_spec_build_count();

        // 1. Inside tiled window's non-overlapped client area -> fast path hits `tiled_id`.
        let (changed, path) = hover.update_from_pointer_traced(&state, (80.0, 80.0), policy);
        assert!(changed);
        assert_eq!(path, HoverUpdatePath::FastClientArea);
        assert_eq!(
            hover.hovered(),
            (Some(tiled_id), Some(SsdHitZone::ClientArea))
        );

        // 2. Move onto overlapping floating window's top border resize edge (still inside
        //    `tiled_id`'s `content_rect`!): fast path MUST yield to `float_id`!
        let (changed, path) = hover.update_from_pointer_traced(
            &state,
            (float_rect.x + float_rect.width * 0.5, float_rect.y + 1.0),
            policy,
        );
        assert!(changed);
        assert_eq!(path, HoverUpdatePath::FullHitTest);
        assert_hover(
            &hover,
            float_id,
            SsdHitZone::BorderResize(ResizeEdge::Top),
            SsdCursorIcon::ResizeN,
        );

        // 3. Move onto overlapping floating window's upper interior (no titlebar on tiling
        //    layout) -> `float_id` ClientArea.
        let (changed, path) = hover.update_from_pointer_traced(
            &state,
            (float_rect.x + float_rect.width * 0.5, float_rect.y + 14.0),
            policy,
        );
        assert!(changed);
        assert_eq!(path, HoverUpdatePath::FullHitTest);
        assert_eq!(
            hover.hovered(),
            (Some(float_id), Some(SsdHitZone::ClientArea))
        );

        // 4. Subsequent motion inside `float_id`'s client area stays on `FastClientArea`
        //    targeting `float_id` even while unfocused.
        let float_client_x = float_rect.x + float_rect.width * 0.5;
        let float_client_y = float_rect.y + float_rect.height * 0.6;
        let (changed, path) =
            hover.update_from_pointer_traced(&state, (float_client_x, float_client_y), policy);
        assert!(!changed);
        assert_eq!(path, HoverUpdatePath::FastClientArea);
        assert_eq!(
            hover.hovered(),
            (Some(float_id), Some(SsdHitZone::ClientArea))
        );
        assert_eq!(spec_build_count(), 0);
    }

    #[test]
    fn fast_path_respects_overview_lock_grab_dnd_and_geometry_changes() {
        let (_display, mut state) = create_test_state(Size::new(1280, 720));
        let rect = Rect::new(100.0, 80.0, 480.0, 320.0);
        let win_id = add_floating_window(&mut state, rect);
        let policy = SsdNegotiationPolicy::default();

        let mut hover = SsdHoverState::new();
        let center_x = rect.x + rect.width * 0.5;
        let center_y = rect.y + rect.height * 0.6;

        // Baseline: inside client area -> fast path.
        let (changed, path) =
            hover.update_from_pointer_traced(&state, (center_x, center_y), policy);
        assert!(changed);
        assert_eq!(path, HoverUpdatePath::FastClientArea);

        // 1. Active DnD disables fast-path short-circuiting.
        state.dnd_active = true;
        let (_changed, path) =
            hover.update_from_pointer_traced(&state, (center_x, center_y), policy);
        assert_eq!(path, HoverUpdatePath::FullHitTest);
        state.dnd_active = false;

        // 2. Active move grab disables fast-path short-circuiting.
        state.dispatch(Action::BeginMove {
            window: win_id,
            pointer: (center_x, center_y),
        });
        assert!(state.core.active_grab().is_some());
        let (_changed, path) =
            hover.update_from_pointer_traced(&state, (center_x, center_y), policy);
        assert_eq!(path, HoverUpdatePath::FullHitTest);
        state.dispatch(Action::EndGrab);

        // 3. Session lock disables fast-path short-circuiting.
        state.dispatch(Action::LockSession);
        assert!(state.core.is_locked());
        let (_changed, path) =
            hover.update_from_pointer_traced(&state, (center_x, center_y), policy);
        assert_eq!(path, HoverUpdatePath::FullHitTest);
        state.dispatch(Action::SessionUnlocked);

        // 4. Overview mode bypasses fast path and clears hover cleanly.
        state.dispatch(Action::OpenOverview);
        assert!(state.core.is_overview_active());
        let (changed, path) =
            hover.update_from_pointer_traced(&state, (center_x, center_y), policy);
        assert!(changed);
        assert_eq!(path, HoverUpdatePath::FullHitTest);
        assert_eq!(hover.hovered(), (None, None));
        state.dispatch(Action::CloseOverview {
            mode: kylver_core::CloseOverviewMode::Cancel,
        });
        settle_reconciler(&mut state);

        // 5. Re-enter client area via fast path, then move window away from pointer so pointer
        //    lands on its left resize edge: geometry change takes effect immediately.
        let (changed, path) =
            hover.update_from_pointer_traced(&state, (center_x, center_y), policy);
        assert!(changed);
        assert_eq!(path, HoverUpdatePath::FastClientArea);

        state.dispatch(Action::SetFloatingRect {
            id: win_id,
            rect: Rect::new(center_x - 2.0, rect.y, rect.width, rect.height),
        });
        settle_reconciler(&mut state);

        let (changed, path) =
            hover.update_from_pointer_traced(&state, (center_x, center_y), policy);
        assert!(changed);
        assert_eq!(path, HoverUpdatePath::FullHitTest);
        assert_eq!(
            hover.hovered(),
            (
                Some(win_id),
                Some(SsdHitZone::BorderResize(ResizeEdge::Left))
            )
        );
    }

    use std::os::unix::net::UnixStream;
    use std::sync::Arc;

    use kylver_protocol::wayland::client::{
        kylver_shell_manager_v1::{
            KylverShellManagerV1, PanelLayer as ClientLayer, PanelRole as ClientRole,
        },
        kylver_shell_panel_v1::KylverShellPanelV1,
    };
    use wayland_client::{
        Connection, Dispatch, QueueHandle,
        protocol::{
            wl_compositor::WlCompositor,
            wl_region::WlRegion,
            wl_registry::{self, WlRegistry},
            wl_surface::WlSurface as ClientWlSurface,
        },
    };
    struct TestPanelClient {
        compositor_version: u32,
        manager_version: u32,
        compositor: Option<WlCompositor>,
        manager: Option<KylverShellManagerV1>,
    }

    impl Dispatch<WlRegistry, ()> for TestPanelClient {
        fn event(
            state: &mut Self,
            registry: &WlRegistry,
            event: wl_registry::Event,
            (): &(),
            _conn: &Connection,
            qh: &QueueHandle<Self>,
        ) {
            if let wl_registry::Event::Global {
                name,
                interface,
                version,
            } = event
            {
                match interface.as_str() {
                    "wl_compositor" => {
                        state.compositor = Some(registry.bind::<WlCompositor, _, _>(
                            name,
                            version.min(state.compositor_version),
                            qh,
                            (),
                        ));
                    }
                    "kylver_shell_manager_v1" => {
                        state.manager = Some(registry.bind::<KylverShellManagerV1, _, _>(
                            name,
                            version.min(state.manager_version),
                            qh,
                            (),
                        ));
                    }
                    _ => {}
                }
            }
        }
    }

    wayland_client::delegate_noop!(TestPanelClient: ignore WlCompositor);
    wayland_client::delegate_noop!(TestPanelClient: ignore ClientWlSurface);
    wayland_client::delegate_noop!(TestPanelClient: ignore WlRegion);
    wayland_client::delegate_noop!(TestPanelClient: ignore KylverShellManagerV1);
    wayland_client::delegate_noop!(TestPanelClient: ignore KylverShellPanelV1);

    struct PanelConnection {
        _registry: WlRegistry,
        client: TestPanelClient,
        queue: wayland_client::EventQueue<TestPanelClient>,
        conn: Connection,
        _server_client: smithay::reexports::wayland_server::Client,
        rounds: usize,
    }

    impl PanelConnection {
        fn new(
            display: &Display<KylverState>,
            compositor_version: u32,
            manager_version: u32,
            rounds: usize,
        ) -> Self {
            let (server_stream, client_stream) = UnixStream::pair().expect("unix stream pair");
            let _server_client = display
                .handle()
                .insert_client(
                    server_stream,
                    Arc::new(crate::state::ClientState::trusted_shell()),
                )
                .expect("insert trusted shell client");
            let conn = Connection::from_socket(client_stream).expect("client connection");
            let queue = conn.new_event_queue::<TestPanelClient>();
            let qh = queue.handle();
            let _registry = conn.display().get_registry(&qh, ());
            Self {
                _server_client,
                _registry,
                conn,
                queue,
                client: TestPanelClient {
                    compositor_version,
                    manager_version,
                    compositor: None,
                    manager: None,
                },
                rounds,
            }
        }

        fn pump(&mut self, display: &mut Display<KylverState>, state: &mut KylverState) {
            let Self {
                conn,
                queue,
                client,
                rounds,
                ..
            } = self;
            for _ in 0..*rounds {
                let _ = conn.flush();
                let _ = display.dispatch_clients(state);
                let _ = display.flush_clients();
                let _ = queue.dispatch_pending(client);
                if let Some(guard) = conn.prepare_read() {
                    let _ = guard.read();
                }
                let _ = queue.dispatch_pending(client);
            }
        }
    }

    fn assert_fast_entry(
        state: &KylverState,
        hover: &mut SsdHoverState,
        win_id: WindowId,
        point: (f32, f32),
    ) {
        let (changed, path) =
            hover.update_from_pointer_traced(state, point, SsdNegotiationPolicy::default());
        assert!(changed);
        assert_eq!(path, HoverUpdatePath::FastClientArea);
        assert_eq!(
            hover.hovered(),
            (Some(win_id), Some(SsdHitZone::ClientArea))
        );
    }

    #[test]
    fn fast_path_respects_obstructing_shell_panel_and_allows_background_or_hud_panels() {
        let (mut display, mut state) = create_test_state(Size::new(1280, 720));
        let mut panels = PanelConnection::new(&display, 5, 1, 4);
        let qh = panels.queue.handle();
        panels.pump(&mut display, &mut state);
        let compositor = panels.client.compositor.as_ref().expect("wl_compositor");
        let manager = panels
            .client
            .manager
            .as_ref()
            .expect("kylver_shell_manager_v1");

        // Background panel covering the whole output (must NOT block fast path).
        let bg_surface = compositor.create_surface(&qh, ());
        let bg_panel = manager.create_panel(
            &bg_surface,
            None,
            ClientRole::Panel,
            ClientLayer::Background,
            "bg".to_owned(),
            &qh,
            (),
        );
        bg_panel.set_geometry(0, 0, 1280, 720);
        bg_panel.set_visible(1);

        // Click-through HUD panel over the window (must NOT block fast path).
        let hud_surface = compositor.create_surface(&qh, ());
        let hud_panel = manager.create_panel(
            &hud_surface,
            None,
            ClientRole::Hud,
            ClientLayer::Top,
            "hud".to_owned(),
            &qh,
            (),
        );
        hud_panel.set_geometry(100, 80, 200, 200);
        hud_panel.set_visible(1);

        // Interactive Top panel covering (300..500, 150..260) (MUST block fast path).
        let top_surface = compositor.create_surface(&qh, ());
        let top_panel = manager.create_panel(
            &top_surface,
            None,
            ClientRole::Launcher,
            ClientLayer::Top,
            "launcher".to_owned(),
            &qh,
            (),
        );
        top_panel.set_geometry(300, 150, 200, 110);
        top_panel.set_visible(1);

        panels.pump(&mut display, &mut state);

        let rect = Rect::new(100.0, 80.0, 480.0, 320.0);
        let win_id = add_floating_window(&mut state, rect);
        let policy = SsdNegotiationPolicy::default();
        let mut hover = SsdHoverState::new();

        // Point inside window + Background + Hud panels (outside interactive Top panel) -> fast path.
        assert_fast_entry(&state, &mut hover, win_id, (180.0, 180.0));
        assert!(!has_obstructing_panel_at(&state, 180.0, 180.0));

        // Point covered by interactive Top launcher panel -> fast path declines!
        assert!(has_obstructing_panel_at(&state, 360.0, 200.0));
        let (_changed, path) = hover.update_from_pointer_traced(&state, (360.0, 200.0), policy);
        assert_eq!(path, HoverUpdatePath::FullHitTest);
    }

    #[test]
    fn has_obstructing_panel_at_honors_wl_surface_input_region() {
        let (mut display, mut state) = create_test_state(Size::new(1280, 720));
        let mut panels = PanelConnection::new(&display, 6, 5, 6);
        let qh = panels.queue.handle();
        panels.pump(&mut display, &mut state);
        let compositor = panels.client.compositor.clone().expect("wl_compositor");
        let manager = panels
            .client
            .manager
            .clone()
            .expect("kylver_shell_manager_v1");

        // Full-screen Overlay notification toast surface with input restricted to `(886, 52, 380, 90)`.
        let toast_surface = compositor.create_surface(&qh, ());
        let toast_panel = manager.create_panel(
            &toast_surface,
            None,
            ClientRole::Notification,
            ClientLayer::Overlay,
            "notifications-toast".to_owned(),
            &qh,
            (),
        );
        toast_panel.set_geometry(0, 0, 1280, 720);
        let region = compositor.create_region(&qh, ());
        region.add(886, 52, 380, 90);
        toast_surface.set_input_region(Some(&region));
        toast_surface.commit();
        region.destroy();
        toast_panel.set_visible(1);

        panels.pump(&mut display, &mut state);

        let rect = Rect::new(100.0, 60.0, 960.0, 500.0);
        let win_id = add_floating_window(&mut state, rect);
        let policy = SsdNegotiationPolicy::default();
        let mut hover = SsdHoverState::new();

        // Point inside window client area (outside toast card) must NOT be obstructed by toast overlay.
        assert!(!has_obstructing_panel_at(&state, 300.0, 200.0));
        assert_fast_entry(&state, &mut hover, win_id, (300.0, 200.0));

        // Point inside toast card MUST obstruct SSD hover/fast-path.
        assert!(has_obstructing_panel_at(&state, 920.0, 100.0));
        let (_changed, path) = hover.update_from_pointer_traced(&state, (920.0, 100.0), policy);
        assert_eq!(path, HoverUpdatePath::FullHitTest);

        // Clearing toast input region to empty makes `(920, 100)` pass through cleanly too.
        let empty = compositor.create_region(&qh, ());
        toast_surface.set_input_region(Some(&empty));
        toast_surface.commit();
        empty.destroy();
        panels.pump(&mut display, &mut state);
        assert!(!has_obstructing_panel_at(&state, 920.0, 100.0));
    }

    fn create_scroll_test_state(
        output_size: Size,
    ) -> (
        Display<KylverState>,
        KylverState,
        kylver_luau::LuauLayoutPlugin,
    ) {
        let (display, mut state) = create_test_state(output_size);
        let scroll_dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts/scroll");
        let scroll = kylver_luau::LuauLayoutPlugin::load_dir_with_budget(
            &scroll_dir,
            std::time::Duration::from_secs(5),
        )
        .expect("load kylver.scroll layout plugin");
        let _ = kylver_core::reduce(
            &mut state.core,
            Action::SetAvailableLayouts {
                layouts: vec!["kylver.scroll".to_owned()],
                default_layout: "kylver.scroll".to_owned(),
            },
        );
        (display, state, scroll)
    }

    fn dispatch_with_scroll(
        state: &mut KylverState,
        scroll: &mut kylver_luau::LuauLayoutPlugin,
        action: Action,
    ) {
        let _ = kylver_core::reduce_with_layout(&mut state.core, action, Some(scroll));
    }

    fn add_titled_window_scroll(
        state: &mut KylverState,
        scroll: &mut kylver_luau::LuauLayoutPlugin,
        app_id: &str,
        title: &str,
    ) -> WindowId {
        let id = state.core.allocate_window_id();
        dispatch_with_scroll(state, scroll, Action::WindowAdded { id });
        dispatch_with_scroll(
            state,
            scroll,
            Action::WindowMetadataChanged {
                id,
                app_id: app_id.to_owned(),
                title: title.to_owned(),
            },
        );
        id
    }

    fn run_scroll_cmd(
        state: &mut KylverState,
        scroll: &mut kylver_luau::LuauLayoutPlugin,
        command: &str,
    ) {
        dispatch_with_scroll(
            state,
            scroll,
            Action::LayoutCommand {
                command: command.to_owned(),
                args: std::collections::BTreeMap::new(),
            },
        );
    }

    fn assert_tab_metadata(tab: &SsdTabItem, id: WindowId, title: &str, app_id: &str) {
        assert_eq!(tab.window_id, id);
        assert_eq!(tab.title, title);
        assert_eq!(tab.app_id, app_id);
    }

    fn assert_initial_tabs(
        state: &KylverState,
        w1: WindowId,
        w2: WindowId,
    ) -> (WindowPose, SsdWindowSpec) {
        let w1_pose = state.visual_pose(w1).expect("w1 pose");
        let w2_pose = state.visual_pose(w2).expect("w2 pose");
        assert!(!w1_pose.hidden);
        assert!(w2_pose.hidden);
        assert_eq!(w1_pose.chrome_mode(), ChromeMode::TabStrip);
        let strip = w1_pose.tab_strip.as_ref().expect("w1 pose tab_strip");
        assert_eq!(
            strip
                .tabs
                .iter()
                .map(|t| (t.id, t.active))
                .collect::<Vec<_>>(),
            vec![(w1, true), (w2, false)]
        );
        // Titlebar spec for W1 MUST list both W1 and hidden background tab W2 (not [W1] alone).
        let spec = build_ssd_window_spec(state, w1, None).expect("w1 spec");
        assert_eq!(spec.chrome_mode, ChromeMode::TabStrip);
        assert_eq!(spec.tabs.len(), 2);
        assert_eq!(
            count_tab_strip_items(state, w1, 1, &w1_pose),
            spec.tabs.len()
        );
        assert_tab_metadata(&spec.tabs[0], w1, "Alpha", "org.test.alpha");
        assert!(spec.tabs[0].active);
        assert!(spec.tabs[0].focused);
        assert_tab_metadata(&spec.tabs[1], w2, "Beta", "org.test.beta");
        assert!(!spec.tabs[1].active);
        assert!(!spec.tabs[1].focused);
        (w1_pose, spec)
    }

    struct TabBar<'a> {
        state: &'a KylverState,
        rect: Rect,
        slots: Vec<kylver_ssd::TabSlotLayout>,
    }

    impl TabBar<'_> {
        fn select_point(&self, index: usize) -> (f32, f32) {
            let slot = self.slots[index].rect;
            (
                self.rect.x + slot.x + 12.0,
                self.rect.y + slot.y + slot.height * 0.5,
            )
        }

        fn assert_select(&self, index: usize, id: WindowId) -> SsdPointerOutcome {
            let (x, y) = self.select_point(index);
            let outcome = route_ssd_button_press(self.state, x, y, true);
            assert_eq!(
                outcome,
                SsdPointerOutcome::HandledAction {
                    window_id: id,
                    zone: SsdHitZone::TabSelect(index),
                    action: Some(Action::FocusWindow { id }),
                    start_move: false,
                    start_resize: None,
                    close_window: false
                }
            );
            outcome
        }

        fn assert_close(&self, index: usize, id: WindowId, message: &str) {
            let close = self.slots[index].close_button.expect(message);
            assert_eq!(
                route_ssd_button_press(
                    self.state,
                    self.rect.x + close.x + close.width * 0.5,
                    self.rect.y + close.y + close.height * 0.5,
                    true
                ),
                SsdPointerOutcome::HandledAction {
                    window_id: id,
                    zone: SsdHitZone::TabClose(index),
                    action: None,
                    start_move: false,
                    start_resize: None,
                    close_window: true
                }
            );
        }
    }

    #[test]
    fn scroll_single_tabbed_column_lists_all_column_tabs_including_hidden_background_tab() {
        let (_display, mut state, mut scroll) = create_scroll_test_state(Size::new(1280, 720));
        let w1 = add_titled_window_scroll(&mut state, &mut scroll, "org.test.alpha", "Alpha");
        let w2 = add_titled_window_scroll(&mut state, &mut scroll, "org.test.beta", "Beta");

        dispatch_with_scroll(&mut state, &mut scroll, Action::FocusWindow { id: w1 });
        run_scroll_cmd(&mut state, &mut scroll, "consume_window_into_column");
        run_scroll_cmd(&mut state, &mut scroll, "toggle_column_tabbed_display");
        settle_reconciler(&mut state);

        let (w1_pose, spec) = assert_initial_tabs(&state, w1, w2);
        // Hit-testing tab slot 1 in W1's titlebar must return TabSelect(1) with zero spec builds.
        let tokens = state.theme_store.snapshot().tokens.clone();
        let metrics = SsdMetrics::from_tokens(&tokens);
        let slots = compute_tab_strip_layout(w1_pose.rect.width, spec.state, 2, &metrics);
        assert_eq!(slots.len(), 2);

        let bar = TabBar {
            state: &state,
            rect: w1_pose.rect,
            slots,
        };
        let (tab1_x, tab1_y) = bar.select_point(1);
        reset_spec_build_count();
        assert_eq!(
            hit_test_windows_ssd(&state, tab1_x, tab1_y),
            Some((w1, SsdHitZone::TabSelect(1)))
        );
        assert_eq!(
            spec_build_count(),
            0,
            "TabStrip hit-testing must remain allocation-free without building SsdWindowSpec"
        );

        // Clicking tab slot 1 routes to FocusWindow(w2), unhiding and activating w2.
        let outcome = bar.assert_select(1, w2);
        let SsdPointerOutcome::HandledAction {
            action: Some(focus_w2),
            ..
        } = outcome
        else {
            panic!("expected FocusWindow action");
        };
        dispatch_with_scroll(&mut state, &mut scroll, focus_w2);
        settle_reconciler(&mut state);

        assert_eq!(state.core.focused_window(), Some(w2));
        let w1_after = state.visual_pose(w1).expect("w1 pose after switch");
        let w2_after = state.visual_pose(w2).expect("w2 pose after switch");
        assert!(w1_after.hidden);
        assert!(!w2_after.hidden);

        let w2_spec = build_ssd_window_spec(&state, w2, None).expect("w2 spec");
        assert_eq!(
            w2_spec
                .tabs
                .iter()
                .map(|t| (t.window_id, t.active, t.focused))
                .collect::<Vec<_>>(),
            vec![(w1, false, false), (w2, true, true)]
        );

        // Close buttons on tab 0 and tab 1 target w1 and w2 respectively.
        let slots_after = compute_tab_strip_layout(w2_after.rect.width, w2_spec.state, 2, &metrics);
        let bar = TabBar {
            state: &state,
            rect: w2_after.rect,
            slots: slots_after,
        };
        bar.assert_close(0, w1, "tab 0 close button");
        bar.assert_close(1, w2, "tab 1 close button");
    }

    fn assert_column(state: &KylverState, active: &WindowPose, hidden: &[(WindowId, &str)]) {
        assert!(!active.hidden);
        for &(id, message) in hidden {
            assert!(state.visual_pose(id).expect(message).hidden);
        }
    }

    fn assert_column_specs(
        state: &KylverState,
        [w1, w2, w3, w4, w5]: [WindowId; 5],
        w1_pose: &WindowPose,
        w3_pose: &WindowPose,
    ) -> (SsdWindowSpec, SsdWindowSpec) {
        // Column A's SSD spec lists ONLY [W1, W2]; Column B's lists ONLY [W3, W4, W5].
        let col_a_spec = build_ssd_window_spec(state, w1, None).expect("col A spec");
        assert_eq!(col_a_spec.chrome_mode, ChromeMode::TabStrip);
        assert_eq!(count_tab_strip_items(state, w1, 1, w1_pose), 2);
        assert_eq!(
            col_a_spec
                .tabs
                .iter()
                .map(|t| (t.window_id, t.title.as_str(), t.active, t.focused))
                .collect::<Vec<_>>(),
            vec![(w1, "ColA-1", true, false), (w2, "ColA-2", false, false)]
        );

        let col_b_spec = build_ssd_window_spec(state, w3, None).expect("col B spec");
        assert_eq!(col_b_spec.chrome_mode, ChromeMode::TabStrip);
        assert_eq!(count_tab_strip_items(state, w3, 1, w3_pose), 3);
        assert_eq!(
            col_b_spec
                .tabs
                .iter()
                .map(|t| (t.window_id, t.title.as_str(), t.active, t.focused))
                .collect::<Vec<_>>(),
            vec![
                (w3, "ColB-1", true, true),
                (w4, "ColB-2", false, false),
                (w5, "ColB-3", false, false),
            ]
        );

        (col_a_spec, col_b_spec)
    }

    fn assert_focused_column(state: &KylverState, active: WindowId, previous: WindowId) {
        assert_eq!(state.core.focused_window(), Some(active));
        assert!(
            !state
                .visual_pose(active)
                .expect("selected tab visible")
                .hidden
        );
        assert!(
            state
                .visual_pose(previous)
                .expect("previous tab hidden")
                .hidden
        );
    }

    fn assert_column_clicks(
        state: &KylverState,
        [w1, w2, w3, w4, w5]: [WindowId; 5],
    ) -> SsdMetrics {
        let w1_pose = state.visual_pose(w1).expect("w1 pose");
        let w3_pose = state.visual_pose(w3).expect("w3 pose");
        assert_column(state, &w1_pose, &[(w2, "w2 pose")]);
        assert_column(state, &w3_pose, &[(w4, "w4 pose"), (w5, "w5 pose")]);
        assert_eq!(state.core.focused_window(), Some(w3));
        let (col_a_spec, col_b_spec) =
            assert_column_specs(state, [w1, w2, w3, w4, w5], &w1_pose, &w3_pose);
        let tokens = state.theme_store.snapshot().tokens.clone();
        let metrics = SsdMetrics::from_tokens(&tokens);

        // Verify hover fast-path in client area and zero-spec-build hit-testing on tab strip.
        let policy = SsdNegotiationPolicy::default();
        let mut hover = SsdHoverState::new();
        reset_spec_build_count();
        let (_, path) = hover.update_from_pointer_traced(
            state,
            (
                w3_pose.rect.x + w3_pose.rect.width * 0.5,
                w3_pose.rect.y + w3_pose.rect.height * 0.6,
            ),
            policy,
        );
        assert_eq!(path, HoverUpdatePath::FastClientArea);
        assert_eq!(spec_build_count(), 0);

        // Click tab 1 on Column A (W1's titlebar) -> MUST focus W2 (NOT W3 in Column B!).
        let col_a_slots =
            compute_tab_strip_layout(w1_pose.rect.width, col_a_spec.state, 2, &metrics);
        let a = TabBar {
            state,
            rect: w1_pose.rect,
            slots: col_a_slots,
        };
        a.assert_select(1, w2);
        a.assert_select(0, w1);
        a.assert_close(1, w2, "col A tab 1 close button");
        // Click tab 1 and tab 2 on Column B (W3's titlebar) -> MUST target W4 and W5!
        let col_b_slots =
            compute_tab_strip_layout(w3_pose.rect.width, col_b_spec.state, 3, &metrics);
        let b = TabBar {
            state,
            rect: w3_pose.rect,
            slots: col_b_slots,
        };
        b.assert_select(1, w4);
        b.assert_select(2, w5);
        metrics
    }

    #[test]
    fn scroll_two_tabbed_columns_isolate_column_tabs_and_click_routing() {
        let (_display, mut state, mut scroll) = create_scroll_test_state(Size::new(1920, 1080));
        let w1 = add_titled_window_scroll(&mut state, &mut scroll, "org.test.a1", "ColA-1");
        let w2 = add_titled_window_scroll(&mut state, &mut scroll, "org.test.a2", "ColA-2");
        let w3 = add_titled_window_scroll(&mut state, &mut scroll, "org.test.b1", "ColB-1");
        let w4 = add_titled_window_scroll(&mut state, &mut scroll, "org.test.b2", "ColB-2");
        let w5 = add_titled_window_scroll(&mut state, &mut scroll, "org.test.b3", "ColB-3");

        // Column A = [W1, W2] tabbed with W1 active.
        dispatch_with_scroll(&mut state, &mut scroll, Action::FocusWindow { id: w1 });
        run_scroll_cmd(&mut state, &mut scroll, "consume_window_into_column");
        run_scroll_cmd(&mut state, &mut scroll, "toggle_column_tabbed_display");

        // Column B = [W3, W4, W5] tabbed with W3 active (asymmetric count 2 vs 3!).
        dispatch_with_scroll(&mut state, &mut scroll, Action::FocusWindow { id: w3 });
        run_scroll_cmd(&mut state, &mut scroll, "consume_window_into_column");
        run_scroll_cmd(&mut state, &mut scroll, "consume_window_into_column");
        run_scroll_cmd(&mut state, &mut scroll, "toggle_column_tabbed_display");
        settle_reconciler(&mut state);

        let metrics = assert_column_clicks(&state, [w1, w2, w3, w4, w5]);
        // Dispatching Column A's TabSelect(1) unhides W2 in Column A without disturbing Column B!
        dispatch_with_scroll(&mut state, &mut scroll, Action::FocusWindow { id: w2 });
        settle_reconciler(&mut state);
        assert_focused_column(&state, w2, w1);
        assert!(
            !state
                .visual_pose(w3)
                .expect("w3 still active in col B")
                .hidden
        );
        assert!(state.visual_pose(w4).expect("w4 still hidden").hidden);

        // Click TabSelect(1) on Column B (W3) and dispatch -> unhides W4 without disturbing Column A!
        let w3_after = state.visual_pose(w3).expect("w3 pose");
        let col_b_spec_after = build_ssd_window_spec(&state, w3, None).expect("col B spec after");
        let col_b_slots_after =
            compute_tab_strip_layout(w3_after.rect.width, col_b_spec_after.state, 3, &metrics);
        let b = TabBar {
            state: &state,
            rect: w3_after.rect,
            slots: col_b_slots_after,
        };
        b.assert_select(1, w4);
        dispatch_with_scroll(&mut state, &mut scroll, Action::FocusWindow { id: w4 });
        settle_reconciler(&mut state);
        assert_focused_column(&state, w4, w3);
        assert!(
            !state
                .visual_pose(w2)
                .expect("w2 still active in col A")
                .hidden
        );
        assert!(state.visual_pose(w1).expect("w1 still hidden").hidden);
    }

    fn assert_only_live_tab(
        state: &KylverState,
        id: WindowId,
        pose: &WindowPose,
    ) -> Vec<SsdTabItem> {
        let items = collect_tab_strip_items(state, id, 1, pose);
        assert_eq!(count_tab_strip_items(state, id, 1, pose), 1);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].window_id, id);
        items
    }

    #[test]
    fn explicit_pose_tab_strip_skips_stale_window_ids_consistently_in_count_and_collect() {
        use kylver_core::{TabEntrySpec, TabPosition, TabStripSpec};

        let (_display, mut state) = create_test_state(Size::new(1280, 720));
        let w1 = state.core.allocate_window_id();
        let w2 = state.core.allocate_window_id();
        let stale_id = WindowId(9999);
        state.dispatch(Action::WindowAdded { id: w1 });
        state.dispatch(Action::WindowAdded { id: w2 });
        settle_reconciler(&mut state);

        // Partially stale pose.tab_strip keeps only live windows in both count and collect.
        let mut pose_partial = WindowPose {
            rect: Rect::new(0.0, 0.0, 600.0, 400.0),
            tab_strip: Some(TabStripSpec {
                position: TabPosition::Left,
                place_within_column: false,
                tabs: vec![
                    TabEntrySpec {
                        id: w1,
                        active: true,
                        urgent: false,
                    },
                    TabEntrySpec {
                        id: stale_id,
                        active: false,
                        urgent: false,
                    },
                ],
            }),
            ..WindowPose::default()
        };
        let _collected = assert_only_live_tab(&state, w1, &pose_partial);

        // Fully stale pose.tab_strip falls back to active_window_id alone (never leaks w2!).
        pose_partial.tab_strip = Some(TabStripSpec {
            position: TabPosition::Left,
            place_within_column: false,
            tabs: vec![TabEntrySpec {
                id: stale_id,
                active: false,
                urgent: false,
            }],
        });
        let fallback = assert_only_live_tab(&state, w1, &pose_partial);
        assert!(fallback[0].active);
    }

    #[test]
    fn floating_window_omits_titlebar_on_tiling_layout_and_restores_on_floating_layout() {
        let (_display, mut state) = create_test_state(Size::new(1280, 720));
        state.dispatch(Action::SetAvailableLayouts {
            layouts: vec![
                kylver_core::DEFAULT_LAYOUT_ID.to_owned(),
                kylver_core::FLOATING_LAYOUT_ID.to_owned(),
            ],
            default_layout: kylver_core::DEFAULT_LAYOUT_ID.to_owned(),
        });
        let rect = Rect::new(120.0, 90.0, 480.0, 320.0);
        let win_id = add_floating_window(&mut state, rect);
        let policy = SsdNegotiationPolicy::default();

        // Tiling layout: no titlebar chrome, zero top inset, former titlebar hits ClientArea.
        let tiled_spec = build_ssd_window_spec(&state, win_id, None).expect("tiled spec");
        assert_eq!(tiled_spec.chrome_mode, ChromeMode::None);
        let tiled_insets = floating_window_ssd_insets(&state, win_id, policy);
        assert!(
            tiled_insets.top <= 2.0,
            "tiling layout floating window must not reserve titlebar inset, got {tiled_insets:?}"
        );
        assert_eq!(
            hit_test_windows_ssd(&state, rect.x + rect.width * 0.5, rect.y + 12.0),
            Some((win_id, SsdHitZone::ClientArea))
        );
        assert_eq!(
            hit_test_windows_ssd(&state, rect.x + rect.width * 0.5, rect.y + 1.0),
            Some((win_id, SsdHitZone::BorderResize(ResizeEdge::Top)))
        );

        // Switching to the floating layout restores titlebar chrome, top inset, and drag zone.
        state.dispatch(Action::SetWorkspaceLayout(
            kylver_core::FLOATING_LAYOUT_ID.to_owned(),
        ));
        settle_reconciler(&mut state);
        let float_spec = build_ssd_window_spec(&state, win_id, None).expect("float spec");
        assert_eq!(float_spec.chrome_mode, ChromeMode::Titlebar);
        let float_insets = floating_window_ssd_insets(&state, win_id, policy);
        assert!(
            float_insets.top > 20.0,
            "floating layout must reserve titlebar top inset, got {float_insets:?}"
        );
        assert_eq!(
            hit_test_windows_ssd(&state, rect.x + rect.width * 0.5, rect.y + 12.0),
            Some((win_id, SsdHitZone::TitlebarDrag))
        );

        // Switching back to the tiling layout strips titlebar chrome, inset, and drag zone.
        state.dispatch(Action::SetWorkspaceLayout(
            kylver_core::DEFAULT_LAYOUT_ID.to_owned(),
        ));
        settle_reconciler(&mut state);
        let back_spec = build_ssd_window_spec(&state, win_id, None).expect("back spec");
        assert_eq!(back_spec.chrome_mode, ChromeMode::None);
        assert!(floating_window_ssd_insets(&state, win_id, policy).top <= 2.0);
        assert_eq!(
            hit_test_windows_ssd(&state, rect.x + rect.width * 0.5, rect.y + 12.0),
            Some((win_id, SsdHitZone::ClientArea))
        );
    }

    #[test]
    fn hover_only_tab_close_routes_close_when_hovered_and_select_when_not() {
        let (_display, mut state, mut scroll) = create_scroll_test_state(Size::new(1280, 720));
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let pack_dir = tmp.path().join("hover-close");
        std::fs::create_dir_all(&pack_dir).expect("mkdir");
        std::fs::write(
            pack_dir.join("manifest.toml"),
            "id = \"test.hover-close\"\nname = \"Hover Close\"\nversion = \"0.1.0\"\nkind = \"decoration\"\nentry = \"decoration.luau\"\n",
        )
        .expect("write manifest");
        std::fs::write(
            pack_dir.join("decoration.luau"),
            r#"return { base = { tab_strip = { height = 30, style = "compact", close_visibility = "hover", close_size = 24, padding_x = 6, padding_y = 2, gap = 2 } } }"#,
        )
        .expect("write decoration");
        state.decoration_registry = kylver_luau::DecorationPluginRegistry::discover(
            vec![tmp.path().to_path_buf()],
            Some("test.hover-close"),
        );

        let win_a = add_titled_window_scroll(&mut state, &mut scroll, "org.test.alpha", "Alpha");
        let _win_b = add_titled_window_scroll(&mut state, &mut scroll, "org.test.beta", "Beta");
        dispatch_with_scroll(&mut state, &mut scroll, Action::FocusWindow { id: win_a });
        run_scroll_cmd(&mut state, &mut scroll, "consume_window_into_column");
        run_scroll_cmd(&mut state, &mut scroll, "toggle_column_tabbed_display");
        settle_reconciler(&mut state);

        let policy = SsdNegotiationPolicy::default();
        let spec =
            build_ssd_window_spec_with_policy(&state, win_a, None, policy).expect("tab strip spec");
        assert_eq!(spec.chrome_mode, ChromeMode::TabStrip);
        let theme = state.theme_store.snapshot();
        let metrics =
            SsdMetrics::from_tokens_and_chrome(&theme.tokens, &spec.chrome).without_border();
        let hovered_slots = kylver_ssd::compute_tab_strip_layout_for_state(
            spec.pose.rect.width,
            spec.state,
            TabStripHitState {
                tab_count: spec.tabs.len().max(1),
                active_index: spec.tabs.iter().position(|t| t.active),
                hovered_tab: Some(0),
            },
            &metrics,
        );
        let close_rect = hovered_slots[0]
            .close_button
            .expect("close button when hovered");
        let px = spec.pose.rect.x + close_rect.x + close_rect.width * 0.5;
        let py = spec.pose.rect.y + close_rect.y + close_rect.height * 0.5;

        let without_hover = route_ssd_button_press_with_policy(&state, px, py, true, policy);
        assert!(
            matches!(
                without_hover,
                SsdPointerOutcome::HandledAction {
                    zone: SsdHitZone::TabSelect(0),
                    close_window: false,
                    ..
                }
            ),
            "expected TabSelect(0) without hover, got {without_hover:?}"
        );

        let with_hover = route_ssd_button_press_with_policy_and_hover(
            &state,
            px,
            py,
            true,
            policy,
            (Some(win_a), Some(SsdHitZone::TabSelect(0))),
        );
        assert!(
            matches!(
                with_hover,
                SsdPointerOutcome::HandledAction {
                    zone: SsdHitZone::TabClose(0),
                    close_window: true,
                    ..
                }
            ),
            "expected TabClose(0) with hover, got {with_hover:?}"
        );
    }

    #[test]
    fn fast_client_area_respects_active_chrome_recipe_height() {
        let (_display, mut state) = create_test_state(Size::new(1280, 720));
        enable_floating_layout(&mut state);
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let pack_dir = tmp.path().join("tall-bar");
        std::fs::create_dir_all(&pack_dir).expect("mkdir");
        std::fs::write(
            pack_dir.join("manifest.toml"),
            "id = \"test.tall-bar\"\nname = \"Tall Bar\"\nversion = \"0.1.0\"\nkind = \"decoration\"\nentry = \"decoration.luau\"\n",
        )
        .expect("write manifest");
        std::fs::write(
            pack_dir.join("decoration.luau"),
            "return { base = { titlebar = { height = 56 } } }",
        )
        .expect("write decoration");
        state.decoration_registry = kylver_luau::DecorationPluginRegistry::discover(
            vec![tmp.path().to_path_buf()],
            Some("test.tall-bar"),
        );

        let win_id = add_floating_window(&mut state, Rect::new(100.0, 80.0, 500.0, 360.0));
        let pose = state.visual_pose(win_id).expect("pose");
        let policy = SsdNegotiationPolicy::default();
        let px = pose.rect.x + pose.rect.width * 0.5;
        let py = pose.rect.y + 48.0;
        assert_eq!(
            try_fast_client_area_window(&state, win_id, (px, py), policy),
            None
        );
        assert_eq!(
            hit_test_windows_ssd_with_policy(&state, px, py, policy),
            Some((win_id, SsdHitZone::TitlebarDrag))
        );
    }
}
