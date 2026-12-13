//! In-compositor Server-Side Decoration (SSD) pointer hit-testing, hover cursor feedback, and
//! action routing built on [`kylver_ssd`].
//!
//! This module is 100% safe Rust (zero `unsafe` blocks). It bridges live [`KylverState`] window
//! metadata, visual [`WindowPose`]s, and active [`kylver_tokens::SemanticTokens`] into pure
//! [`SsdWindowSpec`] descriptors, evaluates front-to-back pointer hit-testing, tracks hovered SSD
//! chrome zones for cursor icon feedback, and routes pointer button presses into
//! [`kylver_core::Action`]s or client pass-throughs.

use kylver_core::{Action, DecorationStyle, ResizeEdges, WindowId, WindowPose};
use kylver_ssd::{
    ResizeEdge, SsdHitZone, SsdNegotiationPolicy, SsdTabItem, SsdWindowSpec, SsdWindowState,
    hit_test_window, negotiate_decoration_style,
};
use smithay::{
    reexports::wayland_protocols::xdg::{
        decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode as DecorationMode,
        shell::server::xdg_toplevel,
    },
    wayland::{compositor::with_states, shell::xdg::XdgToplevelSurfaceData},
};

use crate::{state::KylverState, xwayland::ManagedWindow};

/// Semantic cursor icon corresponding to an active SSD chrome hit zone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SsdCursorIcon {
    /// Standard pointer arrow (client area or unhovered output).
    #[default]
    Default,
    /// Open-hand grab cursor over a draggable titlebar or tab-strip background.
    Grab,
    /// Interactive button/link pointer over close, float, maximize, or tab buttons.
    Pointer,
    /// North (top-edge) vertical resize arrow.
    ResizeN,
    /// South (bottom-edge) vertical resize arrow.
    ResizeS,
    /// East (right-edge) horizontal resize arrow.
    ResizeE,
    /// West (left-edge) horizontal resize arrow.
    ResizeW,
    /// North-east (top-right corner) diagonal resize arrow.
    ResizeNE,
    /// North-west (top-left corner) diagonal resize arrow.
    ResizeNW,
    /// South-east (bottom-right corner) diagonal resize arrow.
    ResizeSE,
    /// South-west (bottom-left corner) diagonal resize arrow.
    ResizeSW,
}

impl SsdCursorIcon {
    /// Maps an optional [`SsdHitZone`] to its semantic [`SsdCursorIcon`].
    #[must_use]
    pub const fn from_hit_zone(zone: Option<SsdHitZone>) -> Self {
        match zone {
            None | Some(SsdHitZone::ClientArea) => Self::Default,
            Some(SsdHitZone::TitlebarDrag) => Self::Grab,
            Some(
                SsdHitZone::ButtonClose
                | SsdHitZone::ButtonFloat
                | SsdHitZone::ButtonMaximize
                | SsdHitZone::TabSelect(_)
                | SsdHitZone::TabClose(_),
            ) => Self::Pointer,
            Some(SsdHitZone::BorderResize(edge)) => Self::from_resize_edge(edge),
        }
    }

    /// Maps an SSD border [`ResizeEdge`] to its directional resize [`SsdCursorIcon`].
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

/// Persistent hover state tracking which window's SSD chrome zone currently sits under the
/// pointer, along with its derived [`SsdCursorIcon`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SsdHoverState {
    window_id: Option<WindowId>,
    zone: Option<SsdHitZone>,
}

impl SsdHoverState {
    /// Creates an empty [`SsdHoverState`] with no hovered window or chrome zone.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            window_id: None,
            zone: None,
        }
    }

    /// Returns the currently hovered `(Option<WindowId>, Option<SsdHitZone>)` pair.
    #[must_use]
    pub const fn hovered(&self) -> (Option<WindowId>, Option<SsdHitZone>) {
        (self.window_id, self.zone)
    }

    /// Returns the hovered [`WindowId`], if any.
    #[must_use]
    pub const fn window_id(&self) -> Option<WindowId> {
        self.window_id
    }

    /// Returns the hovered [`SsdHitZone`], if any.
    #[must_use]
    pub const fn zone(&self) -> Option<SsdHitZone> {
        self.zone
    }

    /// Returns the hovered [`SsdHitZone`] for `window_id`, or `None` if another window (or no
    /// window) is currently hovered.
    #[must_use]
    pub fn hovered_zone_for(&self, window_id: WindowId) -> Option<SsdHitZone> {
        if self.window_id == Some(window_id) {
            self.zone
        } else {
            None
        }
    }

    /// Returns the semantic [`SsdCursorIcon`] corresponding to the current hover zone.
    #[must_use]
    pub const fn cursor_icon(&self) -> SsdCursorIcon {
        SsdCursorIcon::from_hit_zone(self.zone)
    }

    /// Replaces the tracked hover target with `hit`, returning `true` if either the window ID or
    /// hit zone changed (signaling that SSD hover highlights or cursor shape should refresh).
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

    /// Evaluates [`hit_test_windows_ssd`] at logical pointer `(point_x, point_y)` and updates this
    /// hover tracker, returning `true` if the hovered window or zone changed.
    pub fn update_from_pointer(&mut self, state: &KylverState, point_x: f32, point_y: f32) -> bool {
        let hit = hit_test_windows_ssd(state, point_x, point_y);
        self.update(hit)
    }

    /// Clears the current hover target, returning `true` if anything was previously hovered.
    pub fn clear(&mut self) -> bool {
        self.update(None)
    }
}

/// Result of routing a pointer button press against in-compositor SSD chrome.
#[derive(Debug, Clone, PartialEq)]
pub enum SsdPointerOutcome {
    /// The click landed inside the client content area and should pass through to the Wayland/X11
    /// client surface.
    ClientArea {
        /// Window whose client content area was hit.
        window_id: WindowId,
    },
    /// The click landed on an SSD decoration zone and was consumed by compositor chrome.
    HandledAction {
        /// Target managed window ID (for `TabSelect`/`TabClose`, the specific tab's window ID).
        window_id: WindowId,
        /// Exact SSD chrome zone that was clicked.
        zone: SsdHitZone,
        /// Optional [`kylver_core::Action`] ready for [`KylverState::dispatch`].
        action: Option<Action>,
        /// Whether the compositor should initiate an interactive window move drag.
        start_move: bool,
        /// Optional border edge when the compositor should initiate an interactive resize drag.
        start_resize: Option<ResizeEdge>,
        /// Whether the compositor should close `window_id` via [`KylverState::close_window`].
        close_window: bool,
    },
    /// The click did not hit any managed window on the active workspace.
    Miss,
}

/// Builds a complete [`SsdWindowSpec`] for `window_id` from live [`KylverState`] using the default
/// [`SsdNegotiationPolicy`] (`PreferSsd`).
///
/// Returns `None` if `window_id` is not present in `state.core`.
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

/// Builds a complete [`SsdWindowSpec`] for `window_id` using an explicit
/// [`SsdNegotiationPolicy`].
///
/// Returns `None` if `window_id` is not present in `state.core`.
#[must_use]
pub fn build_ssd_window_spec_with_policy(
    state: &KylverState,
    window_id: WindowId,
    hovered_zone: Option<SsdHitZone>,
    policy: SsdNegotiationPolicy,
) -> Option<SsdWindowSpec> {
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

    let style = negotiate_decoration_style(
        policy.mode,
        pose.decorations,
        client_prefers_csd,
        win.fullscreen,
    );

    let ssd_state = if state.core.grabbed_window() == Some(window_id) {
        SsdWindowState::Grabbed
    } else if state.core.active_drop_target() == Some(window_id) {
        SsdWindowState::DropTarget
    } else if state.core.focused_window() == Some(window_id) {
        SsdWindowState::Focused
    } else {
        SsdWindowState::Normal
    };

    let tabs = if style == DecorationStyle::TabStrip {
        collect_tab_strip_items(state, window_id, win.workspace)
    } else {
        Vec::new()
    };

    Some(SsdWindowSpec {
        window_id,
        title,
        app_id,
        style,
        state: ssd_state,
        is_floating: win.floating,
        is_maximized,
        pose,
        tabs,
        hovered_zone,
    })
}

/// Returns the effective [`kylver_ssd::SsdInsets`] that Stage B scene rendering reserves around
/// `window_id`'s client content (matching `StageBSceneHost`'s `use_ssd_builder` policy so pointer
/// hit-testing, `xdg_popup` positioning, and popup unconstraining stay pixel-aligned with rendered
/// frames).
#[must_use]
pub fn window_content_insets(
    state: &KylverState,
    window_id: WindowId,
    policy: SsdNegotiationPolicy,
) -> kylver_ssd::SsdInsets {
    if state.core.is_overview_active() {
        return kylver_ssd::SsdInsets::ZERO;
    }
    let Some(spec) = build_ssd_window_spec_with_policy(state, window_id, None, policy) else {
        return kylver_ssd::SsdInsets::ZERO;
    };
    insets_for_resolved_style(state, spec.style, spec.state)
}

/// Returns the authoritative target [`kylver_ssd::SsdInsets`] for `window_id` based on its
/// `desired_pose.decorations` (rather than the spring-interpolated `visual_pose`), suitable for
/// computing Wayland `xdg_toplevel::configure` and X11 `ConfigureWindow` inner client sizes
/// immediately on layout/floating transitions.
#[must_use]
pub fn desired_window_content_insets(
    state: &KylverState,
    window_id: WindowId,
    policy: SsdNegotiationPolicy,
) -> kylver_ssd::SsdInsets {
    let Some(win) = state.core.window(window_id) else {
        return kylver_ssd::SsdInsets::ZERO;
    };
    let client_prefers_csd = state
        .windows
        .get(&window_id)
        .map(|w| extract_managed_window_ssd_info(w).2)
        .unwrap_or(false);
    let style = negotiate_decoration_style(
        policy.mode,
        win.desired_pose.decorations,
        client_prefers_csd,
        win.fullscreen,
    );
    let ssd_state = ssd_window_state_for(state, window_id);
    insets_for_resolved_style(state, style, ssd_state)
}

/// Returns the [`kylver_ssd::SsdInsets`] that `window_id` will receive as a floating window
/// (`DecorationStyle::FloatingTitlebar` negotiated against its CSD/fullscreen state), used to
/// expand client-requested floating dimensions so SSD chrome never crops client content.
#[must_use]
pub fn floating_window_ssd_insets(
    state: &KylverState,
    window_id: WindowId,
    policy: SsdNegotiationPolicy,
) -> kylver_ssd::SsdInsets {
    let Some(win) = state.core.window(window_id) else {
        return kylver_ssd::SsdInsets::ZERO;
    };
    let client_prefers_csd = state
        .windows
        .get(&window_id)
        .map(|w| extract_managed_window_ssd_info(w).2)
        .unwrap_or(false);
    let style = negotiate_decoration_style(
        policy.mode,
        DecorationStyle::FloatingTitlebar,
        client_prefers_csd,
        win.fullscreen,
    );
    let ssd_state = ssd_window_state_for(state, window_id);
    insets_for_resolved_style(state, style, ssd_state)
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

fn insets_for_resolved_style(
    state: &KylverState,
    style: DecorationStyle,
    ssd_state: SsdWindowState,
) -> kylver_ssd::SsdInsets {
    let uses_ssd_insets = match style {
        DecorationStyle::FloatingTitlebar | DecorationStyle::TabStrip => true,
        DecorationStyle::TilingBorder => {
            state.track_renderer_buffers && !state.decoration_registry.is_plugin_loaded()
        }
        DecorationStyle::None => false,
    };
    if !uses_ssd_insets {
        return kylver_ssd::SsdInsets::ZERO;
    }
    let theme = state.theme_store.snapshot();
    kylver_ssd::SsdMetrics::from_tokens(&theme.tokens).insets(style, ssd_state)
}

/// Hit-tests logical pointer `(point_x, point_y)` against all managed windows on the active
/// workspace in front-to-back stacking order (`z_index` descending, matching visual compositing
/// order).
///
/// Returns `Some((window_id, zone))` for the topmost window whose [`WindowPose`] bounds contain
/// the pointer, or `None` if the pointer falls over empty workspace backdrop.
#[must_use]
pub fn hit_test_windows_ssd(
    state: &KylverState,
    point_x: f32,
    point_y: f32,
) -> Option<(WindowId, SsdHitZone)> {
    hit_test_windows_ssd_with_policy(state, point_x, point_y, SsdNegotiationPolicy::default())
}

/// Hit-tests logical pointer `(point_x, point_y)` front-to-back using an explicit
/// [`SsdNegotiationPolicy`].
#[must_use]
pub fn hit_test_windows_ssd_with_policy(
    state: &KylverState,
    point_x: f32,
    point_y: f32,
    policy: SsdNegotiationPolicy,
) -> Option<(WindowId, SsdHitZone)> {
    if state.core.is_overview_active() {
        return None;
    }
    let theme = state.theme_store.snapshot();
    let ordered = active_windows_front_to_back(state);

    for (win_id, _pose) in ordered {
        let Some(spec) = build_ssd_window_spec_with_policy(state, win_id, None, policy) else {
            continue;
        };
        if let Some(zone) = hit_test_window(&spec, &theme.tokens, point_x, point_y) {
            return Some((win_id, zone));
        }
    }
    None
}

/// Routes a pointer button press at logical `(point_x, point_y)` against SSD chrome using the
/// default [`SsdNegotiationPolicy`].
///
/// - [`SsdHitZone::ClientArea`] returns [`SsdPointerOutcome::ClientArea`] so the event passes
///   through to the underlying Wayland/X11 client.
/// - Left-button presses on SSD controls map directly to compositor actions:
///   - [`SsdHitZone::ButtonClose`] → `close_window = true`
///   - [`SsdHitZone::ButtonFloat`] → `Action::ToggleFloating { id }`
///   - [`SsdHitZone::ButtonMaximize`] → `Action::SetMaximized { id, maximized }`
///   - [`SsdHitZone::TitlebarDrag`] → `Action::BeginMove` + `start_move = true`
///   - [`SsdHitZone::BorderResize`] → `Action::BeginResize` + `start_resize = Some(edge)`
///   - [`SsdHitZone::TabSelect`] → `Action::FocusWindow { id: tab_window_id }`
///   - [`SsdHitZone::TabClose`] → `close_window = true` on `tab_window_id`
/// - Non-left clicks on SSD chrome focus the hit window without triggering left-click buttons or
///   leaking into the client surface.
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

/// Routes a pointer button press at logical `(point_x, point_y)` against SSD chrome using an
/// explicit [`SsdNegotiationPolicy`].
#[must_use]
pub fn route_ssd_button_press_with_policy(
    state: &KylverState,
    point_x: f32,
    point_y: f32,
    is_left_button: bool,
    policy: SsdNegotiationPolicy,
) -> SsdPointerOutcome {
    let Some((window_id, zone)) = hit_test_windows_ssd_with_policy(state, point_x, point_y, policy)
    else {
        return SsdPointerOutcome::Miss;
    };

    if zone == SsdHitZone::ClientArea {
        return SsdPointerOutcome::ClientArea { window_id };
    }

    if let Some(modal_id) = state.topmost_modal_descendant(window_id) {
        return SsdPointerOutcome::HandledAction {
            window_id: modal_id,
            zone,
            action: Some(Action::FocusWindow { id: modal_id }),
            start_move: false,
            start_resize: None,
            close_window: false,
        };
    }

    if !is_left_button {
        return SsdPointerOutcome::HandledAction {
            window_id,
            zone,
            action: Some(Action::FocusWindow { id: window_id }),
            start_move: false,
            start_resize: None,
            close_window: false,
        };
    }

    match zone {
        SsdHitZone::ClientArea => SsdPointerOutcome::ClientArea { window_id },
        SsdHitZone::ButtonClose => SsdPointerOutcome::HandledAction {
            window_id,
            zone,
            action: None,
            start_move: false,
            start_resize: None,
            close_window: true,
        },
        SsdHitZone::ButtonFloat => SsdPointerOutcome::HandledAction {
            window_id,
            zone,
            action: Some(Action::ToggleFloating { id: window_id }),
            start_move: false,
            start_resize: None,
            close_window: false,
        },
        SsdHitZone::ButtonMaximize => {
            let currently_maximized = state
                .core
                .window(window_id)
                .is_some_and(|win| win.maximized && !win.fullscreen);
            SsdPointerOutcome::HandledAction {
                window_id,
                zone,
                action: Some(Action::SetMaximized {
                    id: window_id,
                    maximized: !currently_maximized,
                }),
                start_move: false,
                start_resize: None,
                close_window: false,
            }
        }
        SsdHitZone::TitlebarDrag => SsdPointerOutcome::HandledAction {
            window_id,
            zone,
            action: Some(Action::BeginMove {
                window: window_id,
                pointer: (point_x, point_y),
            }),
            start_move: true,
            start_resize: None,
            close_window: false,
        },
        SsdHitZone::BorderResize(edge) => SsdPointerOutcome::HandledAction {
            window_id,
            zone,
            action: Some(Action::BeginResize {
                window: window_id,
                pointer: (point_x, point_y),
                edges: Some(resize_edge_to_core_edges(edge)),
            }),
            start_move: false,
            start_resize: Some(edge),
            close_window: false,
        },
        SsdHitZone::TabSelect(idx) => {
            let target_id = resolve_tab_window_id(state, window_id, idx, policy);
            SsdPointerOutcome::HandledAction {
                window_id: target_id,
                zone,
                action: Some(Action::FocusWindow { id: target_id }),
                start_move: false,
                start_resize: None,
                close_window: false,
            }
        }
        SsdHitZone::TabClose(idx) => {
            let target_id = resolve_tab_window_id(state, window_id, idx, policy);
            SsdPointerOutcome::HandledAction {
                window_id: target_id,
                zone,
                action: None,
                start_move: false,
                start_resize: None,
                close_window: true,
            }
        }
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

fn active_windows_front_to_back(state: &KylverState) -> Vec<(WindowId, WindowPose)> {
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
    ordered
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

fn collect_tab_strip_items(
    state: &KylverState,
    active_window_id: WindowId,
    workspace: u32,
) -> Vec<SsdTabItem> {
    let focused_id = state.core.focused_window();
    let mut tabs = Vec::new();
    for &id in state.core.window_order() {
        let Some(win) = state.core.window(id) else {
            continue;
        };
        if win.workspace != workspace || win.floating || win.fullscreen {
            continue;
        }
        let pose = state
            .visual_pose(id)
            .unwrap_or_else(|| win.desired_pose.clone());
        if pose.decorations != DecorationStyle::TabStrip && id != active_window_id {
            continue;
        }
        let (app_id, title, _, _) = state
            .windows
            .get(&id)
            .map(extract_managed_window_ssd_info)
            .unwrap_or_default();
        tabs.push(SsdTabItem {
            window_id: id,
            title,
            app_id,
            active: id == active_window_id,
            focused: focused_id == Some(id),
        });
    }

    if tabs.is_empty() {
        let (app_id, title, _, _) = state
            .windows
            .get(&active_window_id)
            .map(extract_managed_window_ssd_info)
            .unwrap_or_default();
        tabs.push(SsdTabItem {
            window_id: active_window_id,
            title,
            app_id,
            active: true,
            focused: focused_id == Some(active_window_id),
        });
    }
    tabs
}

/// Maps Smithay 0.7's `X11Surface::is_decorated()` to `client_prefers_csd`.
///
/// In Smithay 0.7 (`smithay::xwayland::xwm::surface::X11Surface::is_decorated`), the method
/// returns `true` when the X11 client explicitly set `_MOTIF_WM_HINTS` with
/// `MWM_HINTS_DECORATIONS_FIELD == 0` ("Returns true if the window is client-side decorated",
/// e.g. Steam/Electron/borderless apps) and `false` for standard X11 apps expecting WM SSD.
#[must_use]
pub(crate) const fn x11_client_prefers_csd(smithay_x11_is_decorated: bool) -> bool {
    smithay_x11_is_decorated
}

fn extract_managed_window_ssd_info(window: &ManagedWindow) -> (String, String, bool, bool) {
    match window {
        ManagedWindow::Wayland(toplevel) => {
            let (app_id, title) = with_states(toplevel.wl_surface(), |states| {
                let data = states
                    .data_map
                    .get::<XdgToplevelSurfaceData>()
                    .and_then(|mutex| mutex.lock().ok());
                (
                    data.as_ref()
                        .and_then(|d| d.app_id.clone())
                        .unwrap_or_default(),
                    data.as_ref()
                        .and_then(|d| d.title.clone())
                        .unwrap_or_default(),
                )
            });
            let current = toplevel.current_state();
            let prefers_csd = current.decoration_mode == Some(DecorationMode::ClientSide);
            let maximized = current.states.contains(xdg_toplevel::State::Maximized);
            (app_id, title, prefers_csd, maximized)
        }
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
    use kylver_core::{Action, DecorationStyle, Rect, Size, WindowId, WindowPose};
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

    fn add_floating_window(state: &mut KylverState, rect: Rect) -> WindowId {
        let id = state.core.allocate_window_id();
        state.dispatch(Action::WindowAdded { id });
        state.dispatch(Action::SetFloatingRect { id, rect });
        for _ in 0..180 {
            if !state.reconciler.reconcile(&state.core, 1.0 / 60.0) {
                break;
            }
        }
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
                        decorations: DecorationStyle::TabStrip,
                        ..WindowPose::default()
                    },
                );
            }
            Ok(out)
        }
    }

    #[test]
    fn floating_titlebar_hit_zones_route_drag_buttons_resize_and_client_pass_through() {
        let (_display, mut state) = create_test_state(Size::new(1280, 720));
        let rect = Rect::new(100.0, 80.0, 480.0, 320.0);
        let win_id = add_floating_window(&mut state, rect);

        let tokens = state.theme_store.snapshot().tokens.clone();
        let metrics = SsdMetrics::from_tokens(&tokens);
        let spec = build_ssd_window_spec(&state, win_id, None).expect("spec must exist");
        assert_eq!(spec.style, DecorationStyle::FloatingTitlebar);
        assert_eq!(spec.state, SsdWindowState::Focused);
        assert!(spec.is_floating);

        let layout = compute_titlebar_layout(rect.width, spec.state, &metrics);

        // 1. Titlebar drag region.
        let drag_x = rect.x + layout.title_rect.x + 12.0;
        let drag_y = rect.y + layout.bar_rect.y + layout.bar_rect.height * 0.5;
        assert_eq!(
            hit_test_windows_ssd(&state, drag_x, drag_y),
            Some((win_id, SsdHitZone::TitlebarDrag))
        );
        assert_eq!(
            route_ssd_button_press(&state, drag_x, drag_y, true),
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

        // 2. Close button.
        let close_btn = layout.close_button.expect("close button must fit");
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

        // 3. Float toggle button.
        let float_btn = layout.float_button.expect("float button must fit");
        let float_x = rect.x + float_btn.x + float_btn.width * 0.5;
        let float_y = rect.y + float_btn.y + float_btn.height * 0.5;
        assert_eq!(
            route_ssd_button_press(&state, float_x, float_y, true),
            SsdPointerOutcome::HandledAction {
                window_id: win_id,
                zone: SsdHitZone::ButtonFloat,
                action: Some(Action::ToggleFloating { id: win_id }),
                start_move: false,
                start_resize: None,
                close_window: false,
            }
        );

        // 4. Maximize button dispatches real maximize (not fullscreen).
        let max_btn = layout.maximize_button.expect("maximize button must fit");
        let max_x = rect.x + max_btn.x + max_btn.width * 0.5;
        let max_y = rect.y + max_btn.y + max_btn.height * 0.5;
        assert_eq!(
            route_ssd_button_press(&state, max_x, max_y, true),
            SsdPointerOutcome::HandledAction {
                window_id: win_id,
                zone: SsdHitZone::ButtonMaximize,
                action: Some(Action::SetMaximized {
                    id: win_id,
                    maximized: true,
                }),
                start_move: false,
                start_resize: None,
                close_window: false,
            }
        );

        // 5. Right-edge resize handle.
        let resize_x = rect.x + rect.width - 2.0;
        let resize_y = rect.y + rect.height * 0.5;
        assert_eq!(
            route_ssd_button_press(&state, resize_x, resize_y, true),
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

        // 6. Bottom-right corner resize handle.
        let corner_x = rect.x + rect.width - 2.0;
        let corner_y = rect.y + rect.height - 2.0;
        assert_eq!(
            route_ssd_button_press(&state, corner_x, corner_y, true),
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

        // 7. Client content area passes through untouched.
        let client_x = rect.x + rect.width * 0.5;
        let client_y = rect.y + rect.height * 0.6;
        assert_eq!(
            route_ssd_button_press(&state, client_x, client_y, true),
            SsdPointerOutcome::ClientArea { window_id: win_id }
        );

        // 8. Non-left click on close button focuses without closing.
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

        // 9. Outside any window returns Miss.
        assert_eq!(
            route_ssd_button_press(&state, 10.0, 10.0, true),
            SsdPointerOutcome::Miss
        );
    }

    #[test]
    fn front_to_back_overlap_prefers_higher_z_index_window() {
        let (_display, mut state) = create_test_state(Size::new(1280, 720));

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
        assert_eq!(
            hover.hovered(),
            (Some(win_id), Some(SsdHitZone::TitlebarDrag))
        );
        assert_eq!(hover.cursor_icon(), SsdCursorIcon::Grab);

        // Move onto close button -> Pointer.
        let close_btn = layout.close_button.expect("close button");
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
        for _ in 0..180 {
            if !state.reconciler.reconcile(&state.core, 1.0 / 60.0) {
                break;
            }
        }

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

        // Legacy X11 window receives full FloatingTitlebar under every non-fullscreen policy.
        for policy in [prefer_ssd, force_ssd, allow_csd] {
            assert_eq!(
                policy.negotiate(
                    DecorationStyle::FloatingTitlebar,
                    legacy_x11_prefers_csd,
                    false
                ),
                DecorationStyle::FloatingTitlebar
            );
        }

        // CSD X11/Wayland client:
        // - PreferSsd downgrades FloatingTitlebar -> TilingBorder (no double titlebars)
        // - ForceSsd retains FloatingTitlebar
        // - AllowCsd disables SSD (DecorationStyle::None)
        assert_eq!(
            prefer_ssd.negotiate(
                DecorationStyle::FloatingTitlebar,
                csd_x11_prefers_csd,
                false
            ),
            DecorationStyle::TilingBorder
        );
        assert_eq!(
            force_ssd.negotiate(
                DecorationStyle::FloatingTitlebar,
                csd_x11_prefers_csd,
                false
            ),
            DecorationStyle::FloatingTitlebar
        );
        assert_eq!(
            allow_csd.negotiate(
                DecorationStyle::FloatingTitlebar,
                csd_x11_prefers_csd,
                false
            ),
            DecorationStyle::None
        );

        // Fullscreen always resolves to DecorationStyle::None across all policies.
        let (_display, mut state) = create_test_state(Size::new(1280, 720));
        let win_id = add_floating_window(&mut state, Rect::new(100.0, 80.0, 480.0, 320.0));
        for policy in [prefer_ssd, force_ssd, allow_csd] {
            let spec = build_ssd_window_spec_with_policy(&state, win_id, None, policy)
                .expect("floating window spec");
            assert_eq!(spec.style, DecorationStyle::FloatingTitlebar);
        }

        state.dispatch(Action::SetFullscreen {
            id: win_id,
            fullscreen: true,
        });
        for _ in 0..180 {
            if !state.reconciler.reconcile(&state.core, 1.0 / 60.0) {
                break;
            }
        }
        for policy in [prefer_ssd, force_ssd, allow_csd] {
            let spec = build_ssd_window_spec_with_policy(&state, win_id, None, policy)
                .expect("fullscreen window spec");
            assert_eq!(spec.style, DecorationStyle::None);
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

    #[test]
    fn ssd_maximize_button_toggles_maximize_and_suppresses_border_resize_handles() {
        let (_display, mut state) = create_test_state(Size::new(1280, 720));
        let original = Rect::new(160.0, 90.0, 640.0, 420.0);
        let win_id = add_floating_window(&mut state, original);

        let tokens = state.theme_store.snapshot().tokens.clone();
        let metrics = SsdMetrics::from_tokens(&tokens);
        let layout = compute_titlebar_layout(original.width, SsdWindowState::Focused, &metrics);
        let max_btn = layout.maximize_button.expect("maximize button must fit");

        // Clicking maximize on an unmaximized window emits `SetMaximized { maximized: true }`.
        let first_click = route_ssd_button_press(
            &state,
            original.x + max_btn.x + max_btn.width * 0.5,
            original.y + max_btn.y + max_btn.height * 0.5,
            true,
        );
        assert_eq!(
            first_click,
            SsdPointerOutcome::HandledAction {
                window_id: win_id,
                zone: SsdHitZone::ButtonMaximize,
                action: Some(Action::SetMaximized {
                    id: win_id,
                    maximized: true,
                }),
                start_move: false,
                start_resize: None,
                close_window: false,
            }
        );

        state.dispatch(Action::SetMaximized {
            id: win_id,
            maximized: true,
        });
        for _ in 0..180 {
            if !state.reconciler.reconcile(&state.core, 1.0 / 60.0) {
                break;
            }
        }

        let spec = build_ssd_window_spec(&state, win_id, None).expect("maximized spec");
        assert!(spec.is_maximized);
        assert_eq!(spec.style, DecorationStyle::FloatingTitlebar);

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

        // Clicking maximize again on the maximized titlebar emits `SetMaximized { maximized: false }`.
        let max_layout = compute_titlebar_layout(max_rect.width, SsdWindowState::Focused, &metrics);
        let restore_btn = max_layout
            .maximize_button
            .expect("restore button must fit on maximized titlebar");
        assert_eq!(
            route_ssd_button_press(
                &state,
                max_rect.x + restore_btn.x + restore_btn.width * 0.5,
                max_rect.y + restore_btn.y + restore_btn.height * 0.5,
                true,
            ),
            SsdPointerOutcome::HandledAction {
                window_id: win_id,
                zone: SsdHitZone::ButtonMaximize,
                action: Some(Action::SetMaximized {
                    id: win_id,
                    maximized: false,
                }),
                start_move: false,
                start_resize: None,
                close_window: false,
            }
        );
    }
}
