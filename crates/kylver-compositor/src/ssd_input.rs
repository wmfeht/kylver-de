//! In-compositor Server-Side Decoration (SSD) pointer hit-testing, hover cursor feedback, and
//! action routing built on [`kylver_ssd`].
//!
//! This module is 100% safe Rust (zero `unsafe` blocks). It bridges live [`KylverState`] window
//! metadata, visual [`WindowPose`]s, and active [`kylver_tokens::SemanticTokens`] into pure
//! [`SsdWindowSpec`] descriptors, evaluates front-to-back pointer hit-testing, tracks hovered SSD
//! chrome zones for cursor icon feedback, and routes pointer button presses into
//! [`kylver_core::Action`]s or client pass-throughs.

use kylver_core::{Action, DecorationStyle, ResizeEdges, WindowId, WindowPose, WindowState};
use kylver_protocol::wayland::server::kylver_shell_manager_v1::{PanelLayer, PanelRole};
use kylver_ssd::{
    ResizeEdge, SsdHitGeometry, SsdHitZone, SsdMetrics, SsdNegotiationPolicy, SsdTabItem,
    SsdWindowSpec, SsdWindowState, hit_test_window_geometry_local,
    inverse_transform_point_with_y_offset, is_local_point_in_client_area,
    negotiate_decoration_style,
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

    /// Evaluates SSD pointer hover at logical `(point_x, point_y)` using the default
    /// [`SsdNegotiationPolicy`] and updates this hover tracker, returning `true` if the hovered
    /// window or zone changed.
    ///
    /// Uses a zero-allocation fast path when this hover state is not highlighting an SSD chrome
    /// zone (`None` or [`SsdHitZone::ClientArea`]) and the pointer remains strictly inside the
    /// topmost candidate window's inner client content area.
    pub fn update_from_pointer(&mut self, state: &KylverState, point_x: f32, point_y: f32) -> bool {
        self.update_from_pointer_with_policy(
            state,
            point_x,
            point_y,
            SsdNegotiationPolicy::default(),
        )
    }

    /// Evaluates SSD pointer hover at logical `(point_x, point_y)` using an explicit
    /// [`SsdNegotiationPolicy`] and updates this hover tracker, returning `true` if the hovered
    /// window or zone changed.
    ///
    /// Fast-paths pointer motion strictly inside the topmost candidate window's inner client
    /// content area without constructing [`SsdWindowSpec`] or cloning window `title`/`app_id`
    /// strings, falling back to full SSD hit-testing whenever the pointer enters a decoration
    /// zone, crosses into an overlapping window, or encounters an active hover highlight/grab.
    pub fn update_from_pointer_with_policy(
        &mut self,
        state: &KylverState,
        point_x: f32,
        point_y: f32,
        policy: SsdNegotiationPolicy,
    ) -> bool {
        self.update_from_pointer_with_policy_inner(state, point_x, point_y, policy)
            .0
    }

    fn update_from_pointer_with_policy_inner(
        &mut self,
        state: &KylverState,
        point_x: f32,
        point_y: f32,
        policy: SsdNegotiationPolicy,
    ) -> (bool, bool) {
        if matches!(self.zone, None | Some(SsdHitZone::ClientArea))
            && let Some(candidate_id) = self.window_id.or_else(|| state.core.focused_window())
            && let Some(win_id) =
                try_fast_client_area_window(state, candidate_id, point_x, point_y, policy)
        {
            return (self.update(Some((win_id, SsdHitZone::ClientArea))), true);
        }

        let hit = hit_test_windows_ssd_with_policy(state, point_x, point_y, policy);
        (self.update(hit), false)
    }

    #[cfg(test)]
    fn update_from_pointer_traced(
        &mut self,
        state: &KylverState,
        point_x: f32,
        point_y: f32,
        policy: SsdNegotiationPolicy,
    ) -> (bool, HoverUpdatePath) {
        let (changed, used_fast_path) =
            self.update_from_pointer_with_policy_inner(state, point_x, point_y, policy);
        let path = if used_fast_path {
            HoverUpdatePath::FastClientArea
        } else {
            HoverUpdatePath::FullHitTest
        };
        (changed, path)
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
        collect_tab_strip_items(state, window_id, win.workspace, &pose)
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
    let Some(win) = state.core.window(window_id) else {
        return kylver_ssd::SsdInsets::ZERO;
    };
    let (pose, _) = visual_pose_ref(state, win);
    let geom = resolve_window_hit_geometry(state, win, pose, policy);
    insets_for_resolved_style(state, geom.style, geom.state)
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
        .map(|w| extract_managed_window_ssd_flags(w).0)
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
        .map(|w| extract_managed_window_ssd_flags(w).0)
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

/// Returns the [`kylver_ssd::SsdInsets`] that `window_id` will receive during an interactive
/// resize grab (`SsdWindowState::Grabbed`), selecting `DecorationStyle::FloatingTitlebar` when
/// `as_floating` is `true` and preserving `desired_pose.decorations` otherwise.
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
    let client_prefers_csd = state
        .windows
        .get(&window_id)
        .map(|w| extract_managed_window_ssd_flags(w).0)
        .unwrap_or(false);
    let requested_style = if as_floating {
        DecorationStyle::FloatingTitlebar
    } else {
        win.desired_pose.decorations
    };
    let style = negotiate_decoration_style(
        policy.mode,
        requested_style,
        client_prefers_csd,
        win.fullscreen,
    );
    insets_for_resolved_style(state, style, SsdWindowState::Grabbed)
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
    if state.core.is_overview_active() || state.has_active_pointer_constraint() {
        return None;
    }
    let hit = topmost_window_at_point(state, point_x, point_y)?;
    let theme = state.theme_store.snapshot();
    let metrics = SsdMetrics::from_tokens(&theme.tokens);
    let geom = resolve_window_hit_geometry(state, hit.win, hit.pose, policy);
    let tab_count = if geom.style == DecorationStyle::TabStrip
        && hit.local_y < metrics.insets(geom.style, geom.state).top
    {
        count_tab_strip_items(state, hit.win.id, hit.win.workspace, hit.pose)
    } else {
        0
    };
    hit_test_window_geometry_local(&geom, tab_count, &metrics, hit.local_x, hit.local_y)
        .map(|zone| (hit.win.id, zone))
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

struct TopmostWindowHit<'a> {
    win: &'a WindowState,
    pose: &'a WindowPose,
    local_x: f32,
    local_y: f32,
}

/// Returns a reference to the live visual [`WindowPose`] for `win` along with its vertical
/// workspace-slide offset (`0.0` when idle), avoiding any [`WindowPose`] clone.
fn visual_pose_ref<'a>(state: &'a KylverState, win: &'a WindowState) -> (&'a WindowPose, f32) {
    state
        .reconciler
        .visual_pose_ref(win.id)
        .map_or((&win.desired_pose, 0.0), |(pose, _ox, oy)| (pose, oy))
}

/// Resolves lightweight [`SsdHitGeometry`] for `win` at `pose` without cloning `title`, `app_id`,
/// or `ToplevelState`.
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
    let style = negotiate_decoration_style(
        policy.mode,
        pose.decorations,
        client_prefers_csd,
        win.fullscreen,
    );
    let ssd_state = ssd_window_state_for(state, win.id);
    SsdHitGeometry {
        style,
        state: ssd_state,
        is_floating: win.floating,
        is_maximized,
        width: pose.rect.width,
        height: pose.rect.height,
    }
}

/// Returns `true` if a visible, interactive above-window shell panel (`Overlay` / `Top` / `Bar`,
/// excluding click-through `Hud` panels) accepts input at logical point `(px, py)` in its owning
/// output-local coordinate space (honoring both `panel.geometry` and the panel `wl_surface`'s
/// committed `input_region`), with zero heap allocations.
#[must_use]
pub(crate) fn has_obstructing_panel_at(state: &KylverState, px: f64, py: f64) -> bool {
    for panel in state.shell.panels() {
        if !panel.visible || panel.role == PanelRole::Hud {
            continue;
        }
        if matches!(panel.layer, PanelLayer::Background | PanelLayer::Bottom) {
            continue;
        }
        let (out_x, out_y, has_fullscreen) = if let Some(out) = state.panel_output(panel) {
            if !out.is_independent() {
                continue;
            }
            (
                f64::from(out.logical_rect.x),
                f64::from(out.logical_rect.y),
                state.core.has_fullscreen_on_output(out.id),
            )
        } else {
            (0.0, 0.0, state.core.has_active_fullscreen())
        };
        if has_fullscreen && panel.layer != PanelLayer::Overlay {
            continue;
        }
        if crate::state::shell_panel_contains_input_point(panel, px - out_x, py - out_y) {
            return true;
        }
    }
    false
}

/// Returns `true` if an alive X11 override-redirect window (menu, tooltip, dropdown) contains
/// logical point `(px, py)`, with zero heap allocations.
#[must_use]
pub(crate) fn has_override_redirect_at(state: &KylverState, px: f64, py: f64) -> bool {
    for or_win in state.override_redirect_windows.iter().rev() {
        if !or_win.alive() || or_win.wl_surface().is_none() {
            continue;
        }
        let geo = state.x11_surface_logical_rect(or_win);
        if px >= f64::from(geo.x)
            && py >= f64::from(geo.y)
            && px < f64::from(geo.x + geo.width.max(1.0))
            && py < f64::from(geo.y + geo.height.max(1.0))
        {
            return true;
        }
    }
    false
}

/// Zero-allocation fast-path check for pointer motion strictly inside `candidate_id`'s inner
/// client content area.
///
/// Returns `Some(candidate_id)` only when:
/// 1. Overview, session lock, active move/resize grabs, popup grabs, DnD, above-window shell
///    panels, and X11 override-redirect windows do not obstruct `(point_x, point_y)`;
/// 2. `candidate_id` is visible on an active workspace and `(point_x, point_y)` inverse-transforms
///    strictly inside its client content area (outside all resize borders, titlebar chrome, and
///    tab-strip chrome); and
/// 3. No higher-stacking visible window (`(effective_modal_z_index, window_id)` strictly greater)
///    overlaps `(point_x, point_y)`.
fn try_fast_client_area_window(
    state: &KylverState,
    candidate_id: WindowId,
    point_x: f32,
    point_y: f32,
    policy: SsdNegotiationPolicy,
) -> Option<WindowId> {
    if state.core.is_overview_active()
        || state.core.is_locked()
        || state.core.active_grab().is_some()
        || state.has_popup_grab()
        || state.dnd_active
        || state.has_active_pointer_constraint()
        || has_obstructing_panel_at(state, f64::from(point_x), f64::from(point_y))
        || has_override_redirect_at(state, f64::from(point_x), f64::from(point_y))
    {
        return None;
    }

    let win = state.core.window(candidate_id)?;
    if !state.core.is_workspace_visible(win.workspace) {
        return None;
    }

    let (pose, offset_y) = visual_pose_ref(state, win);
    let (local_x, local_y) =
        inverse_transform_point_with_y_offset(pose, offset_y, point_x, point_y)?;

    let theme = state.theme_store.snapshot();
    let metrics = SsdMetrics::from_tokens(&theme.tokens);
    let geom = resolve_window_hit_geometry(state, win, pose, policy);
    if !is_local_point_in_client_area(&geom, &metrics, local_x, local_y) {
        return None;
    }

    let candidate_key = (
        state.effective_modal_z_index(candidate_id, pose.z_index),
        candidate_id,
    );
    for &other_id in state.core.window_order() {
        if other_id == candidate_id {
            continue;
        }
        let Some(other_win) = state.core.window(other_id) else {
            continue;
        };
        if !state.core.is_workspace_visible(other_win.workspace) {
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
            return None;
        }
    }

    Some(candidate_id)
}

/// Finds the topmost visible managed window containing logical `(point_x, point_y)` in
/// front-to-back stacking order (`(effective_modal_z_index, window_id)` descending), with zero
/// heap allocations.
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
        if !state.core.is_workspace_visible(win.workspace) {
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

    let mut count = 0usize;
    for &id in state.core.window_order() {
        let Some(win) = state.core.window(id) else {
            continue;
        };
        if win.workspace != workspace || win.floating || win.fullscreen {
            continue;
        }
        let (other_pose, _) = visual_pose_ref(state, win);
        if other_pose.decorations != DecorationStyle::TabStrip && id != active_window_id {
            continue;
        }
        count += 1;
    }
    count.max(1)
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

    if let Some(tab_strip) = pose.tab_strip.as_ref().filter(|ts| !ts.tabs.is_empty()) {
        let mut tabs = Vec::with_capacity(tab_strip.tabs.len());
        for entry in &tab_strip.tabs {
            let Some(win) = state.core.window(entry.id) else {
                continue;
            };
            let (app_id, title) = window_tab_metadata(state, entry.id, Some(win));
            tabs.push(SsdTabItem {
                window_id: entry.id,
                title,
                app_id,
                active: entry.active,
                focused: focused_id == Some(entry.id),
            });
        }
        if !tabs.is_empty() {
            return tabs;
        }
        let (app_id, title) =
            window_tab_metadata(state, active_window_id, state.core.window(active_window_id));
        return vec![SsdTabItem {
            window_id: active_window_id,
            title,
            app_id,
            active: true,
            focused: focused_id == Some(active_window_id),
        }];
    }

    let mut tabs = Vec::new();
    for &id in state.core.window_order() {
        let Some(win) = state.core.window(id) else {
            continue;
        };
        if win.workspace != workspace || win.floating || win.fullscreen {
            continue;
        }
        let (other_pose, _) = visual_pose_ref(state, win);
        if other_pose.decorations != DecorationStyle::TabStrip && id != active_window_id {
            continue;
        }
        let (app_id, title) = window_tab_metadata(state, id, Some(win));
        tabs.push(SsdTabItem {
            window_id: id,
            title,
            app_id,
            active: id == active_window_id,
            focused: focused_id == Some(id),
        });
    }

    if tabs.is_empty() {
        let (app_id, title) =
            window_tab_metadata(state, active_window_id, state.core.window(active_window_id));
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

fn extract_managed_window_ssd_flags(window: &ManagedWindow) -> (bool, bool) {
    match window {
        ManagedWindow::Wayland(toplevel) => with_states(toplevel.wl_surface(), |states| {
            let Some(data) = states
                .data_map
                .get::<XdgToplevelSurfaceData>()
                .and_then(|mutex| mutex.lock().ok())
            else {
                return (false, false);
            };
            let prefers_csd = data.current.decoration_mode == Some(DecorationMode::ClientSide);
            let maximized = data.current.states.contains(xdg_toplevel::State::Maximized);
            (prefers_csd, maximized)
        }),
        ManagedWindow::X11(x11) => (
            x11_client_prefers_csd(x11.is_decorated()),
            x11.is_maximized(),
        ),
    }
}

fn extract_managed_window_ssd_info(window: &ManagedWindow) -> (String, String, bool, bool) {
    match window {
        ManagedWindow::Wayland(toplevel) => with_states(toplevel.wl_surface(), |states| {
            let Some(data) = states
                .data_map
                .get::<XdgToplevelSurfaceData>()
                .and_then(|mutex| mutex.lock().ok())
            else {
                return (String::new(), String::new(), false, false);
            };
            let app_id = data.app_id.clone().unwrap_or_default();
            let title = data.title.clone().unwrap_or_default();
            let prefers_csd = data.current.decoration_mode == Some(DecorationMode::ClientSide);
            let maximized = data.current.states.contains(xdg_toplevel::State::Maximized);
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

    fn reset_spec_build_count() {
        SSD_SPEC_BUILD_COUNT.with(|count| count.set(0));
    }

    fn spec_build_count() -> usize {
        SSD_SPEC_BUILD_COUNT.with(std::cell::Cell::get)
    }

    /// Reference oracle matching the pre-optimization `build_ssd_window_spec_with_policy` +
    /// `kylver_ssd::hit_test_window` path across every visible window in front-to-back order.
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
            let (changed, path) = hover.update_from_pointer_traced(&state, px, py, policy);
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
            assert_eq!(
                hover.hovered(),
                (Some(win_id), Some(SsdHitZone::ClientArea))
            );
            assert_eq!(hover.cursor_icon(), SsdCursorIcon::Default);
        }

        assert_eq!(
            spec_build_count(),
            0,
            "continuous client-area pointer motion must perform zero SsdWindowSpec builds"
        );

        // Verify fast path also engages for fullscreen (`DecorationStyle::None`) windows.
        state.dispatch(Action::SetFullscreen {
            id: win_id,
            fullscreen: true,
        });
        settle_reconciler(&mut state);
        reset_spec_build_count();
        let (changed, path) = hover.update_from_pointer_traced(&state, 4.0, 4.0, policy);
        assert_eq!(path, HoverUpdatePath::FastClientArea);
        assert!(!changed);
        assert_eq!(spec_build_count(), 0);
    }

    #[test]
    fn fast_path_falls_back_on_titlebar_buttons_resize_margins_and_recovers_on_reentry() {
        let (_display, mut state) = create_test_state(Size::new(1280, 720));
        let rect = Rect::new(100.0, 80.0, 480.0, 320.0);
        let win_id = add_floating_window(&mut state, rect);
        let policy = SsdNegotiationPolicy::default();

        let tokens = state.theme_store.snapshot().tokens.clone();
        let metrics = SsdMetrics::from_tokens(&tokens);
        let layout = compute_titlebar_layout(rect.width, SsdWindowState::Focused, &metrics);
        let close_btn = layout.close_button.expect("close button must fit");
        let max_btn = layout.maximize_button.expect("maximize button must fit");
        let float_btn = layout.float_button.expect("float button must fit");

        let mut hover = SsdHoverState::new();
        reset_spec_build_count();

        // Enter client area via fast path.
        let center_x = rect.x + rect.width * 0.5;
        let center_y = rect.y + rect.height * 0.6;
        let (changed, path) = hover.update_from_pointer_traced(&state, center_x, center_y, policy);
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
            hover.update_from_pointer_traced(&state, resize_margin_x, resize_margin_y, policy);
        assert!(changed);
        assert_eq!(path, HoverUpdatePath::FullHitTest);
        assert_eq!(
            hover.hovered(),
            (
                Some(win_id),
                Some(SsdHitZone::BorderResize(ResizeEdge::Left))
            )
        );
        assert_eq!(hover.cursor_icon(), SsdCursorIcon::ResizeW);

        // Moving back into client area while a chrome zone is highlighted must run full update to
        // clear the hover highlight, then subsequent client-area motion re-enters the fast path.
        let (changed, path) = hover.update_from_pointer_traced(&state, center_x, center_y, policy);
        assert!(changed);
        assert_eq!(path, HoverUpdatePath::FullHitTest);
        assert_eq!(
            hover.hovered(),
            (Some(win_id), Some(SsdHitZone::ClientArea))
        );
        assert_eq!(hover.cursor_icon(), SsdCursorIcon::Default);

        let (changed, path) =
            hover.update_from_pointer_traced(&state, center_x + 5.0, center_y + 5.0, policy);
        assert!(!changed);
        assert_eq!(path, HoverUpdatePath::FastClientArea);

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
            let (_changed, path) = hover.update_from_pointer_traced(&state, px, py, policy);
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

    #[test]
    fn fast_path_detects_overlapping_floating_window_above_focused_tiled_window() {
        let (_display, mut state) = create_test_state(Size::new(1280, 720));
        let policy = SsdNegotiationPolicy::default();

        // Full-output tiled window (focused, low z_index) with an unfocused floating window
        // overlapping its interior at higher z_index.
        let tiled_id = state.core.allocate_window_id();
        state.dispatch(Action::WindowAdded { id: tiled_id });
        settle_reconciler(&mut state);

        let float_rect = Rect::new(300.0, 180.0, 420.0, 280.0);
        let float_id = add_floating_window(&mut state, float_rect);

        // Refocus the tiled window underneath while keeping `float_id` stacked on top.
        state.dispatch(Action::FocusWindow { id: tiled_id });
        settle_reconciler(&mut state);
        assert_eq!(state.core.focused_window(), Some(tiled_id));
        let tiled_z = state.visual_pose(tiled_id).expect("tiled pose").z_index;
        let float_z = state.visual_pose(float_id).expect("float pose").z_index;
        assert!(
            float_z > tiled_z,
            "floating window (z={float_z}) must stack above tiled window (z={tiled_z})"
        );

        let mut hover = SsdHoverState::new();
        reset_spec_build_count();

        // 1. Inside tiled window's non-overlapped client area -> fast path hits `tiled_id`.
        let (changed, path) = hover.update_from_pointer_traced(&state, 80.0, 80.0, policy);
        assert!(changed);
        assert_eq!(path, HoverUpdatePath::FastClientArea);
        assert_eq!(
            hover.hovered(),
            (Some(tiled_id), Some(SsdHitZone::ClientArea))
        );

        // 2. Move onto overlapping floating window's titlebar (still inside `tiled_id`'s
        //    `content_rect`!): fast path MUST yield to `float_id`!
        let tokens = state.theme_store.snapshot().tokens.clone();
        let metrics = SsdMetrics::from_tokens(&tokens);
        let float_layout =
            compute_titlebar_layout(float_rect.width, SsdWindowState::Normal, &metrics);
        let float_title_x = float_rect.x + float_layout.title_rect.x + 12.0;
        let float_title_y =
            float_rect.y + float_layout.bar_rect.y + float_layout.bar_rect.height * 0.5;
        let (changed, path) =
            hover.update_from_pointer_traced(&state, float_title_x, float_title_y, policy);
        assert!(changed);
        assert_eq!(path, HoverUpdatePath::FullHitTest);
        assert_eq!(
            hover.hovered(),
            (Some(float_id), Some(SsdHitZone::TitlebarDrag))
        );
        assert_eq!(hover.cursor_icon(), SsdCursorIcon::Grab);

        // 3. Move onto overlapping floating window's close button -> `float_id` ButtonClose.
        let close_btn = float_layout.close_button.expect("close button");
        let (changed, path) = hover.update_from_pointer_traced(
            &state,
            float_rect.x + close_btn.x + close_btn.width * 0.5,
            float_rect.y + close_btn.y + close_btn.height * 0.5,
            policy,
        );
        assert!(changed);
        assert_eq!(path, HoverUpdatePath::FullHitTest);
        assert_eq!(
            hover.hovered(),
            (Some(float_id), Some(SsdHitZone::ButtonClose))
        );

        // 4. Enter `float_id`'s client area -> first move clears button highlight (`FullHitTest`),
        //    subsequent motion stays on `FastClientArea` targeting `float_id` even while unfocused.
        let float_client_x = float_rect.x + float_rect.width * 0.5;
        let float_client_y = float_rect.y + float_rect.height * 0.6;
        let (changed, path) =
            hover.update_from_pointer_traced(&state, float_client_x, float_client_y, policy);
        assert!(changed);
        assert_eq!(path, HoverUpdatePath::FullHitTest);
        assert_eq!(
            hover.hovered(),
            (Some(float_id), Some(SsdHitZone::ClientArea))
        );

        let (changed, path) = hover.update_from_pointer_traced(
            &state,
            float_client_x + 4.0,
            float_client_y + 4.0,
            policy,
        );
        assert!(!changed);
        assert_eq!(path, HoverUpdatePath::FastClientArea);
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
        let (changed, path) = hover.update_from_pointer_traced(&state, center_x, center_y, policy);
        assert!(changed);
        assert_eq!(path, HoverUpdatePath::FastClientArea);

        // 1. Active DnD disables fast-path short-circuiting.
        state.dnd_active = true;
        let (_changed, path) = hover.update_from_pointer_traced(&state, center_x, center_y, policy);
        assert_eq!(path, HoverUpdatePath::FullHitTest);
        state.dnd_active = false;

        // 2. Active move grab disables fast-path short-circuiting.
        state.dispatch(Action::BeginMove {
            window: win_id,
            pointer: (center_x, center_y),
        });
        assert!(state.core.active_grab().is_some());
        let (_changed, path) = hover.update_from_pointer_traced(&state, center_x, center_y, policy);
        assert_eq!(path, HoverUpdatePath::FullHitTest);
        state.dispatch(Action::EndGrab);

        // 3. Session lock disables fast-path short-circuiting.
        state.dispatch(Action::LockSession);
        assert!(state.core.is_locked());
        let (_changed, path) = hover.update_from_pointer_traced(&state, center_x, center_y, policy);
        assert_eq!(path, HoverUpdatePath::FullHitTest);
        state.dispatch(Action::SessionUnlocked);

        // 4. Overview mode bypasses fast path and clears hover cleanly.
        state.dispatch(Action::OpenOverview);
        assert!(state.core.is_overview_active());
        let (changed, path) = hover.update_from_pointer_traced(&state, center_x, center_y, policy);
        assert!(changed);
        assert_eq!(path, HoverUpdatePath::FullHitTest);
        assert_eq!(hover.hovered(), (None, None));
        state.dispatch(Action::CloseOverview {
            mode: kylver_core::CloseOverviewMode::Cancel,
        });
        settle_reconciler(&mut state);

        // 5. Re-enter client area via fast path, then move window away from pointer so pointer
        //    lands on its left resize edge: geometry change takes effect immediately.
        let (changed, path) = hover.update_from_pointer_traced(&state, center_x, center_y, policy);
        assert!(changed);
        assert_eq!(path, HoverUpdatePath::FastClientArea);

        state.dispatch(Action::SetFloatingRect {
            id: win_id,
            rect: Rect::new(center_x - 2.0, rect.y, rect.width, rect.height),
        });
        settle_reconciler(&mut state);

        let (changed, path) = hover.update_from_pointer_traced(&state, center_x, center_y, policy);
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

    #[test]
    fn fast_path_respects_obstructing_shell_panel_and_allows_background_or_hud_panels() {
        use std::os::unix::net::UnixStream;
        use std::sync::Arc;

        use kylver_protocol::wayland::client::{
            kylver_shell_manager_v1::{
                self, KylverShellManagerV1, PanelLayer as ClientLayer, PanelRole as ClientRole,
            },
            kylver_shell_panel_v1::{self, KylverShellPanelV1},
        };
        use wayland_client::{
            Connection, Dispatch, QueueHandle,
            protocol::{
                wl_compositor::{self, WlCompositor},
                wl_registry::{self, WlRegistry},
                wl_surface::{self, WlSurface as ClientWlSurface},
            },
        };

        #[derive(Default)]
        struct TestPanelClient {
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
                                version.min(5),
                                qh,
                                (),
                            ));
                        }
                        "kylver_shell_manager_v1" => {
                            state.manager = Some(registry.bind::<KylverShellManagerV1, _, _>(
                                name,
                                version.min(1),
                                qh,
                                (),
                            ));
                        }
                        _ => {}
                    }
                }
            }
        }
        impl Dispatch<WlCompositor, ()> for TestPanelClient {
            fn event(
                _: &mut Self,
                _: &WlCompositor,
                _: wl_compositor::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<ClientWlSurface, ()> for TestPanelClient {
            fn event(
                _: &mut Self,
                _: &ClientWlSurface,
                _: wl_surface::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<KylverShellManagerV1, ()> for TestPanelClient {
            fn event(
                _: &mut Self,
                _: &KylverShellManagerV1,
                _: kylver_shell_manager_v1::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<KylverShellPanelV1, ()> for TestPanelClient {
            fn event(
                _: &mut Self,
                _: &KylverShellPanelV1,
                _: kylver_shell_panel_v1::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }

        let (mut display, mut state) = create_test_state(Size::new(1280, 720));
        let (server_stream, client_stream) = UnixStream::pair().expect("unix stream pair");
        let _server_client = display
            .handle()
            .insert_client(
                server_stream,
                Arc::new(crate::state::ClientState::trusted_shell()),
            )
            .expect("insert trusted shell client");
        let conn = Connection::from_socket(client_stream).expect("client connection");
        let mut queue = conn.new_event_queue::<TestPanelClient>();
        let qh = queue.handle();
        let mut client = TestPanelClient::default();
        let _registry = conn.display().get_registry(&qh, ());

        let pump = |display: &mut Display<KylverState>,
                    state: &mut KylverState,
                    conn: &Connection,
                    queue: &mut wayland_client::EventQueue<TestPanelClient>,
                    client: &mut TestPanelClient| {
            for _ in 0..4 {
                let _ = conn.flush();
                let _ = display.dispatch_clients(state);
                let _ = display.flush_clients();
                let _ = queue.dispatch_pending(client);
                if let Some(guard) = conn.prepare_read() {
                    let _ = guard.read();
                }
                let _ = queue.dispatch_pending(client);
            }
        };

        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        let compositor = client.compositor.as_ref().expect("wl_compositor");
        let manager = client.manager.as_ref().expect("kylver_shell_manager_v1");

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

        pump(&mut display, &mut state, &conn, &mut queue, &mut client);

        let rect = Rect::new(100.0, 80.0, 480.0, 320.0);
        let win_id = add_floating_window(&mut state, rect);
        let policy = SsdNegotiationPolicy::default();
        let mut hover = SsdHoverState::new();

        // Point inside window + Background + Hud panels (outside interactive Top panel) -> fast path.
        let (changed, path) = hover.update_from_pointer_traced(&state, 180.0, 180.0, policy);
        assert!(changed);
        assert_eq!(path, HoverUpdatePath::FastClientArea);
        assert_eq!(
            hover.hovered(),
            (Some(win_id), Some(SsdHitZone::ClientArea))
        );
        assert!(!has_obstructing_panel_at(&state, 180.0, 180.0));

        // Point covered by interactive Top launcher panel -> fast path declines!
        assert!(has_obstructing_panel_at(&state, 360.0, 200.0));
        let (_changed, path) = hover.update_from_pointer_traced(&state, 360.0, 200.0, policy);
        assert_eq!(path, HoverUpdatePath::FullHitTest);
    }

    #[test]
    fn has_obstructing_panel_at_honors_wl_surface_input_region() {
        use std::os::unix::net::UnixStream;
        use std::sync::Arc;

        use kylver_protocol::wayland::client::{
            kylver_shell_manager_v1::{
                self, KylverShellManagerV1, PanelLayer as ClientLayer, PanelRole as ClientRole,
            },
            kylver_shell_panel_v1::{self, KylverShellPanelV1},
        };
        use wayland_client::protocol::{
            wl_compositor::{self, WlCompositor},
            wl_region::{self, WlRegion},
            wl_registry,
            wl_surface::{self, WlSurface as ClientWlSurface},
        };
        use wayland_client::{Connection, Dispatch, QueueHandle};

        #[derive(Default)]
        struct ToastPanelClient {
            compositor: Option<WlCompositor>,
            manager: Option<KylverShellManagerV1>,
        }

        impl Dispatch<wl_registry::WlRegistry, ()> for ToastPanelClient {
            fn event(
                state: &mut Self,
                registry: &wl_registry::WlRegistry,
                event: wl_registry::Event,
                (): &(),
                _: &Connection,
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
                                version.min(6),
                                qh,
                                (),
                            ));
                        }
                        "kylver_shell_manager_v1" => {
                            state.manager = Some(registry.bind::<KylverShellManagerV1, _, _>(
                                name,
                                version.min(5),
                                qh,
                                (),
                            ));
                        }
                        _ => {}
                    }
                }
            }
        }
        impl Dispatch<WlCompositor, ()> for ToastPanelClient {
            fn event(
                _: &mut Self,
                _: &WlCompositor,
                _: wl_compositor::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<ClientWlSurface, ()> for ToastPanelClient {
            fn event(
                _: &mut Self,
                _: &ClientWlSurface,
                _: wl_surface::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<WlRegion, ()> for ToastPanelClient {
            fn event(
                _: &mut Self,
                _: &WlRegion,
                _: wl_region::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<KylverShellManagerV1, ()> for ToastPanelClient {
            fn event(
                _: &mut Self,
                _: &KylverShellManagerV1,
                _: kylver_shell_manager_v1::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<KylverShellPanelV1, ()> for ToastPanelClient {
            fn event(
                _: &mut Self,
                _: &KylverShellPanelV1,
                _: kylver_shell_panel_v1::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }

        let (mut display, mut state) = create_test_state(Size::new(1280, 720));
        let (server_stream, client_stream) = UnixStream::pair().expect("unix stream pair");
        let _server_client = display
            .handle()
            .insert_client(
                server_stream,
                Arc::new(crate::state::ClientState::trusted_shell()),
            )
            .expect("insert trusted shell client");
        let conn = Connection::from_socket(client_stream).expect("client connection");
        let mut queue = conn.new_event_queue::<ToastPanelClient>();
        let qh = queue.handle();
        let mut client = ToastPanelClient::default();
        let _registry = conn.display().get_registry(&qh, ());

        let pump = |display: &mut Display<KylverState>,
                    state: &mut KylverState,
                    conn: &Connection,
                    queue: &mut wayland_client::EventQueue<ToastPanelClient>,
                    client: &mut ToastPanelClient| {
            for _ in 0..6 {
                let _ = conn.flush();
                let _ = display.dispatch_clients(state);
                let _ = display.flush_clients();
                let _ = queue.dispatch_pending(client);
                if let Some(guard) = conn.prepare_read() {
                    let _ = guard.read();
                }
                let _ = queue.dispatch_pending(client);
            }
        };

        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        let compositor = client.compositor.clone().expect("wl_compositor");
        let manager = client.manager.clone().expect("kylver_shell_manager_v1");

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

        pump(&mut display, &mut state, &conn, &mut queue, &mut client);

        let rect = Rect::new(100.0, 60.0, 960.0, 500.0);
        let win_id = add_floating_window(&mut state, rect);
        let policy = SsdNegotiationPolicy::default();
        let mut hover = SsdHoverState::new();

        // Point inside window client area (outside toast card) must NOT be obstructed by toast overlay.
        assert!(!has_obstructing_panel_at(&state, 300.0, 200.0));
        let (changed, path) = hover.update_from_pointer_traced(&state, 300.0, 200.0, policy);
        assert!(changed);
        assert_eq!(path, HoverUpdatePath::FastClientArea);
        assert_eq!(
            hover.hovered(),
            (Some(win_id), Some(SsdHitZone::ClientArea))
        );

        // Point inside toast card MUST obstruct SSD hover/fast-path.
        assert!(has_obstructing_panel_at(&state, 920.0, 100.0));
        let (_changed, path) = hover.update_from_pointer_traced(&state, 920.0, 100.0, policy);
        assert_eq!(path, HoverUpdatePath::FullHitTest);

        // Clearing toast input region to empty makes `(920, 100)` pass through cleanly too.
        let empty = compositor.create_region(&qh, ());
        toast_surface.set_input_region(Some(&empty));
        toast_surface.commit();
        empty.destroy();
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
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

    #[test]
    fn scroll_single_tabbed_column_lists_all_column_tabs_including_hidden_background_tab() {
        let (_display, mut state, mut scroll) = create_scroll_test_state(Size::new(1280, 720));
        let w1 = add_titled_window_scroll(&mut state, &mut scroll, "org.test.alpha", "Alpha");
        let w2 = add_titled_window_scroll(&mut state, &mut scroll, "org.test.beta", "Beta");

        dispatch_with_scroll(&mut state, &mut scroll, Action::FocusWindow { id: w1 });
        run_scroll_cmd(&mut state, &mut scroll, "consume_window_into_column");
        run_scroll_cmd(&mut state, &mut scroll, "toggle_column_tabbed_display");
        settle_reconciler(&mut state);

        let w1_pose = state.visual_pose(w1).expect("w1 pose");
        let w2_pose = state.visual_pose(w2).expect("w2 pose");
        assert!(!w1_pose.hidden);
        assert!(w2_pose.hidden);
        assert_eq!(w1_pose.decorations, DecorationStyle::TabStrip);
        assert_eq!(
            w1_pose
                .tab_strip
                .as_ref()
                .expect("w1 pose tab_strip")
                .tabs
                .iter()
                .map(|t| (t.id, t.active))
                .collect::<Vec<_>>(),
            vec![(w1, true), (w2, false)]
        );

        // Titlebar spec for W1 MUST list both W1 and hidden background tab W2 (not [W1] alone).
        let spec = build_ssd_window_spec(&state, w1, None).expect("w1 spec");
        assert_eq!(spec.style, DecorationStyle::TabStrip);
        assert_eq!(spec.tabs.len(), 2);
        assert_eq!(
            count_tab_strip_items(&state, w1, 1, &w1_pose),
            spec.tabs.len()
        );
        assert_eq!(spec.tabs[0].window_id, w1);
        assert_eq!(spec.tabs[0].title, "Alpha");
        assert_eq!(spec.tabs[0].app_id, "org.test.alpha");
        assert!(spec.tabs[0].active);
        assert!(spec.tabs[0].focused);
        assert_eq!(spec.tabs[1].window_id, w2);
        assert_eq!(spec.tabs[1].title, "Beta");
        assert_eq!(spec.tabs[1].app_id, "org.test.beta");
        assert!(!spec.tabs[1].active);
        assert!(!spec.tabs[1].focused);

        // Hit-testing tab slot 1 in W1's titlebar must return TabSelect(1) with zero spec builds.
        let tokens = state.theme_store.snapshot().tokens.clone();
        let metrics = SsdMetrics::from_tokens(&tokens);
        let slots = compute_tab_strip_layout(w1_pose.rect.width, spec.state, 2, &metrics);
        assert_eq!(slots.len(), 2);

        let tab1_x = w1_pose.rect.x + slots[1].rect.x + 12.0;
        let tab1_y = w1_pose.rect.y + slots[1].rect.y + slots[1].rect.height * 0.5;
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
        let outcome = route_ssd_button_press(&state, tab1_x, tab1_y, true);
        assert_eq!(
            outcome,
            SsdPointerOutcome::HandledAction {
                window_id: w2,
                zone: SsdHitZone::TabSelect(1),
                action: Some(Action::FocusWindow { id: w2 }),
                start_move: false,
                start_resize: None,
                close_window: false,
            }
        );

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
        let close0 = slots_after[0].close_button.expect("tab 0 close button");
        assert_eq!(
            route_ssd_button_press(
                &state,
                w2_after.rect.x + close0.x + close0.width * 0.5,
                w2_after.rect.y + close0.y + close0.height * 0.5,
                true,
            ),
            SsdPointerOutcome::HandledAction {
                window_id: w1,
                zone: SsdHitZone::TabClose(0),
                action: None,
                start_move: false,
                start_resize: None,
                close_window: true,
            }
        );
        let close1 = slots_after[1].close_button.expect("tab 1 close button");
        assert_eq!(
            route_ssd_button_press(
                &state,
                w2_after.rect.x + close1.x + close1.width * 0.5,
                w2_after.rect.y + close1.y + close1.height * 0.5,
                true,
            ),
            SsdPointerOutcome::HandledAction {
                window_id: w2,
                zone: SsdHitZone::TabClose(1),
                action: None,
                start_move: false,
                start_resize: None,
                close_window: true,
            }
        );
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

        let w1_pose = state.visual_pose(w1).expect("w1 pose");
        let w3_pose = state.visual_pose(w3).expect("w3 pose");
        assert!(!w1_pose.hidden);
        assert!(state.visual_pose(w2).expect("w2 pose").hidden);
        assert!(!w3_pose.hidden);
        assert!(state.visual_pose(w4).expect("w4 pose").hidden);
        assert!(state.visual_pose(w5).expect("w5 pose").hidden);
        assert_eq!(state.core.focused_window(), Some(w3));

        // Column A's SSD spec lists ONLY [W1, W2]; Column B's lists ONLY [W3, W4, W5].
        let col_a_spec = build_ssd_window_spec(&state, w1, None).expect("col A spec");
        assert_eq!(col_a_spec.style, DecorationStyle::TabStrip);
        assert_eq!(count_tab_strip_items(&state, w1, 1, &w1_pose), 2);
        assert_eq!(
            col_a_spec
                .tabs
                .iter()
                .map(|t| (t.window_id, t.title.as_str(), t.active, t.focused))
                .collect::<Vec<_>>(),
            vec![(w1, "ColA-1", true, false), (w2, "ColA-2", false, false)]
        );

        let col_b_spec = build_ssd_window_spec(&state, w3, None).expect("col B spec");
        assert_eq!(col_b_spec.style, DecorationStyle::TabStrip);
        assert_eq!(count_tab_strip_items(&state, w3, 1, &w3_pose), 3);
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

        let tokens = state.theme_store.snapshot().tokens.clone();
        let metrics = SsdMetrics::from_tokens(&tokens);

        // Verify hover fast-path in client area and zero-spec-build hit-testing on tab strip.
        let policy = SsdNegotiationPolicy::default();
        let mut hover = SsdHoverState::new();
        reset_spec_build_count();
        let (_, path) = hover.update_from_pointer_traced(
            &state,
            w3_pose.rect.x + w3_pose.rect.width * 0.5,
            w3_pose.rect.y + w3_pose.rect.height * 0.6,
            policy,
        );
        assert_eq!(path, HoverUpdatePath::FastClientArea);
        assert_eq!(spec_build_count(), 0);

        // Click tab 1 on Column A (W1's titlebar) -> MUST focus W2 (NOT W3 in Column B!).
        let col_a_slots =
            compute_tab_strip_layout(w1_pose.rect.width, col_a_spec.state, 2, &metrics);
        let col_a_tab1_x = w1_pose.rect.x + col_a_slots[1].rect.x + 12.0;
        let col_a_tab1_y =
            w1_pose.rect.y + col_a_slots[1].rect.y + col_a_slots[1].rect.height * 0.5;
        let click_col_a_tab1 = route_ssd_button_press(&state, col_a_tab1_x, col_a_tab1_y, true);
        assert_eq!(
            click_col_a_tab1,
            SsdPointerOutcome::HandledAction {
                window_id: w2,
                zone: SsdHitZone::TabSelect(1),
                action: Some(Action::FocusWindow { id: w2 }),
                start_move: false,
                start_resize: None,
                close_window: false,
            }
        );

        // Click tab 0 on Column A -> focuses W1; tab 1 close button -> closes W2.
        let col_a_tab0_x = w1_pose.rect.x + col_a_slots[0].rect.x + 12.0;
        let col_a_tab0_y =
            w1_pose.rect.y + col_a_slots[0].rect.y + col_a_slots[0].rect.height * 0.5;
        assert_eq!(
            route_ssd_button_press(&state, col_a_tab0_x, col_a_tab0_y, true),
            SsdPointerOutcome::HandledAction {
                window_id: w1,
                zone: SsdHitZone::TabSelect(0),
                action: Some(Action::FocusWindow { id: w1 }),
                start_move: false,
                start_resize: None,
                close_window: false,
            }
        );
        let col_a_close1 = col_a_slots[1]
            .close_button
            .expect("col A tab 1 close button");
        assert_eq!(
            route_ssd_button_press(
                &state,
                w1_pose.rect.x + col_a_close1.x + col_a_close1.width * 0.5,
                w1_pose.rect.y + col_a_close1.y + col_a_close1.height * 0.5,
                true,
            ),
            SsdPointerOutcome::HandledAction {
                window_id: w2,
                zone: SsdHitZone::TabClose(1),
                action: None,
                start_move: false,
                start_resize: None,
                close_window: true,
            }
        );

        // Click tab 1 and tab 2 on Column B (W3's titlebar) -> MUST target W4 and W5!
        let col_b_slots =
            compute_tab_strip_layout(w3_pose.rect.width, col_b_spec.state, 3, &metrics);
        let col_b_tab1_x = w3_pose.rect.x + col_b_slots[1].rect.x + 12.0;
        let col_b_tab1_y =
            w3_pose.rect.y + col_b_slots[1].rect.y + col_b_slots[1].rect.height * 0.5;
        assert_eq!(
            route_ssd_button_press(&state, col_b_tab1_x, col_b_tab1_y, true),
            SsdPointerOutcome::HandledAction {
                window_id: w4,
                zone: SsdHitZone::TabSelect(1),
                action: Some(Action::FocusWindow { id: w4 }),
                start_move: false,
                start_resize: None,
                close_window: false,
            }
        );
        let col_b_tab2_x = w3_pose.rect.x + col_b_slots[2].rect.x + 12.0;
        let col_b_tab2_y =
            w3_pose.rect.y + col_b_slots[2].rect.y + col_b_slots[2].rect.height * 0.5;
        assert_eq!(
            route_ssd_button_press(&state, col_b_tab2_x, col_b_tab2_y, true),
            SsdPointerOutcome::HandledAction {
                window_id: w5,
                zone: SsdHitZone::TabSelect(2),
                action: Some(Action::FocusWindow { id: w5 }),
                start_move: false,
                start_resize: None,
                close_window: false,
            }
        );

        // Dispatching Column A's TabSelect(1) unhides W2 in Column A without disturbing Column B!
        dispatch_with_scroll(&mut state, &mut scroll, Action::FocusWindow { id: w2 });
        settle_reconciler(&mut state);
        assert_eq!(state.core.focused_window(), Some(w2));
        assert!(!state.visual_pose(w2).expect("w2 visible").hidden);
        assert!(state.visual_pose(w1).expect("w1 hidden").hidden);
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
        let b_tab1_x = w3_after.rect.x + col_b_slots_after[1].rect.x + 12.0;
        let b_tab1_y =
            w3_after.rect.y + col_b_slots_after[1].rect.y + col_b_slots_after[1].rect.height * 0.5;
        assert_eq!(
            route_ssd_button_press(&state, b_tab1_x, b_tab1_y, true),
            SsdPointerOutcome::HandledAction {
                window_id: w4,
                zone: SsdHitZone::TabSelect(1),
                action: Some(Action::FocusWindow { id: w4 }),
                start_move: false,
                start_resize: None,
                close_window: false,
            }
        );
        dispatch_with_scroll(&mut state, &mut scroll, Action::FocusWindow { id: w4 });
        settle_reconciler(&mut state);
        assert_eq!(state.core.focused_window(), Some(w4));
        assert!(!state.visual_pose(w4).expect("w4 visible").hidden);
        assert!(state.visual_pose(w3).expect("w3 hidden").hidden);
        assert!(
            !state
                .visual_pose(w2)
                .expect("w2 still active in col A")
                .hidden
        );
        assert!(state.visual_pose(w1).expect("w1 still hidden").hidden);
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
            decorations: DecorationStyle::TabStrip,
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
        let collected = collect_tab_strip_items(&state, w1, 1, &pose_partial);
        assert_eq!(count_tab_strip_items(&state, w1, 1, &pose_partial), 1);
        assert_eq!(collected.len(), 1);
        assert_eq!(collected[0].window_id, w1);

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
        let fallback_items = collect_tab_strip_items(&state, w1, 1, &pose_partial);
        assert_eq!(count_tab_strip_items(&state, w1, 1, &pose_partial), 1);
        assert_eq!(fallback_items.len(), 1);
        assert_eq!(fallback_items[0].window_id, w1);
        assert!(fallback_items[0].active);
    }
}
