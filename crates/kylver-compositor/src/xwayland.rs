//! XWayland (`X11`) window manager, override-redirect popup support, and bidirectional
//! Wayland ↔ X11 clipboard bridge for Steam, Proton/DXVK games, and legacy X11 apps.

use std::{
    os::fd::{AsFd, OwnedFd},
    process::{Command, Stdio},
    time::Duration,
};

use anyhow::Context;
use kylver_core::{Action, Rect, ResizeEdges, WindowId};
use smithay::{
    reexports::{
        calloop::EventLoop,
        wayland_server::{Resource, protocol::wl_surface::WlSurface},
    },
    utils::{Logical, Rectangle, SERIAL_COUNTER},
    wayland::{
        seat::WaylandFocus,
        selection::{
            SelectionTarget,
            data_device::{
                clear_data_device_selection, current_data_device_selection_userdata,
                request_data_device_client_selection, set_data_device_selection,
            },
            primary_selection::{
                clear_primary_selection, current_primary_selection_userdata,
                request_primary_client_selection, set_primary_selection,
            },
        },
        shell::xdg::ToplevelSurface,
        xwayland_keyboard_grab::XWaylandKeyboardGrabHandler,
        xwayland_shell::{XWaylandShellHandler, XWaylandShellState},
    },
    xwayland::{
        X11Surface, X11Wm, XWayland, XWaylandEvent, XwmHandler,
        xwm::{Reorder, ResizeEdge, WmWindowProperty, WmWindowType, XwmId},
    },
};
use tracing::{debug, info, warn};

use crate::{
    cursor_theme::{CursorThemeCache, effective_cursor_size, effective_cursor_theme_name},
    focus::FocusTarget,
    state::KylverState,
};

/// Unified managed toplevel window backed by either native Wayland (`xdg_toplevel`) or XWayland
/// (`X11Surface`).
#[derive(Debug, Clone)]
pub enum ManagedWindow {
    /// Native Wayland `xdg_toplevel`.
    Wayland(ToplevelSurface),
    /// XWayland-managed `X11Surface` (e.g. Steam, Proton games, legacy X11 apps).
    X11(X11Surface),
}

impl ManagedWindow {
    /// Returns the underlying `wl_surface` when currently associated.
    #[must_use]
    pub fn wl_surface(&self) -> Option<WlSurface> {
        match self {
            Self::Wayland(t) => Some(t.wl_surface().clone()),
            Self::X11(x) => x.wl_surface(),
        }
    }

    /// Returns the native `xdg_toplevel`, if this is a Wayland window.
    #[must_use]
    pub const fn as_wayland(&self) -> Option<&ToplevelSurface> {
        match self {
            Self::Wayland(t) => Some(t),
            Self::X11(_) => None,
        }
    }

    /// Returns the `X11Surface`, if this is an XWayland window.
    #[must_use]
    pub const fn as_x11(&self) -> Option<&X11Surface> {
        match self {
            Self::Wayland(_) => None,
            Self::X11(x) => Some(x),
        }
    }
}

/// Hosts the `Xwayland` child process and its Smithay [`X11Wm`] on a dedicated `calloop` event
/// loop whose readiness fd can be embedded cleanly into both `drm` (`epoll_wait`) and `nested`
/// (`winit`) backends.
pub struct XWaylandHost {
    event_loop: EventLoop<'static, KylverState>,
}

impl XWaylandHost {
    /// Spawns `Xwayland` and registers its readiness handler to bring up [`X11Wm`] automatically.
    ///
    /// # Errors
    /// Returns an error if `Xwayland` is not installed/executable or the calloop registration fails.
    pub fn start(state: &mut KylverState) -> anyhow::Result<Self> {
        let event_loop: EventLoop<'static, KylverState> =
            EventLoop::try_new().context("failed to create XWayland calloop EventLoop")?;
        let loop_handle = event_loop.handle();
        let wm_handle = event_loop.handle();
        state.xwayland_loop_handle = Some(event_loop.handle());

        let xcursor_size = effective_cursor_size().to_string();
        let xcursor_theme = effective_cursor_theme_name();
        let (xwayland, client) = XWayland::spawn(
            &state.display_handle,
            None,
            [
                ("XCURSOR_SIZE", xcursor_size.as_str()),
                ("XCURSOR_THEME", xcursor_theme.as_str()),
            ],
            true,
            Stdio::null(),
            Stdio::null(),
            |_| (),
        )
        .context("failed to spawn Xwayland (is xorg-xwayland installed?)")?;

        let xwayland_client = client.clone();
        loop_handle
            .insert_source(xwayland, move |event, (), state| match event {
                XWaylandEvent::Ready {
                    x11_socket,
                    display_number,
                } => {
                    let display_str = format!(":{display_number}");
                    match X11Wm::start_wm(wm_handle.clone(), x11_socket, xwayland_client.clone()) {
                        Ok(mut wm) => {
                            let mut cursor_cache = CursorThemeCache::from_env();
                            let default_cursor =
                                cursor_cache.get(smithay::input::pointer::CursorIcon::Default);
                            let cw = u16::try_from(default_cursor.width).unwrap_or(24);
                            let ch = u16::try_from(default_cursor.height).unwrap_or(24);
                            let hx = u16::try_from(default_cursor.hotspot_x.max(0)).unwrap_or(0);
                            let hy = u16::try_from(default_cursor.hotspot_y.max(0)).unwrap_or(0);
                            if let Err(err) = wm.set_cursor(
                                &default_cursor.argb8888_premul,
                                (cw, ch).into(),
                                (hx, hy).into(),
                            ) {
                                debug!(error = %err, "failed to set default XWayland root cursor");
                            }
                            state.xwm = Some(wm);
                            state.xwayland_display = Some(display_str.clone());
                            state.xwayland_client = Some(xwayland_client.clone());
                            state.push_shell_state_snapshot();
                            if !state.headless_mode {
                                sync_activation_environment(&state.socket_name, &display_str);
                            }
                            info!(
                                display = %display_str,
                                "XWayland ready (Steam and X11 apps enabled)"
                            );
                        }
                        Err(err) => {
                            warn!(error = %err, "failed to start Smithay X11Wm");
                        }
                    }
                }
                XWaylandEvent::Error => {
                    warn!("XWayland server exited unexpectedly during startup");
                }
            })
            .map_err(|err| anyhow::anyhow!("failed to insert XWayland event source: {err}"))?;

        Ok(Self { event_loop })
    }

    /// Clones the underlying `epoll` file descriptor for zero-CPU readiness polling in `drm.rs`.
    ///
    /// # Errors
    /// Returns an error if duplicating the poll fd fails.
    pub fn poll_fd(&self) -> anyhow::Result<OwnedFd> {
        self.event_loop
            .as_fd()
            .try_clone_to_owned()
            .context("failed to clone XWayland calloop poll fd")
    }

    /// Drains all pending XWayland / X11WM events without blocking.
    pub fn dispatch(&mut self, state: &mut KylverState) {
        if let Err(err) = self.event_loop.dispatch(Some(Duration::ZERO), state) {
            warn!(error = %err, "XWayland event loop dispatch error");
        }
    }
}

impl XWaylandShellHandler for KylverState {
    fn xwayland_shell_state(&mut self) -> &mut XWaylandShellState {
        &mut self.xwayland_shell_state
    }

    fn surface_associated(&mut self, _xwm: XwmId, wl_surface: WlSurface, surface: X11Surface) {
        self.output.enter(&wl_surface);
        if let Some(&win_id) = self.x11_to_window.get(&surface.window_id()) {
            self.surface_to_window.insert(wl_surface.id(), win_id);
            if self.core.focused_window() == Some(win_id) {
                if let Some(xwm) = self.xwm.as_mut() {
                    let _ = xwm.raise_window(&surface);
                }
                if self.shell.exclusive_keyboard_surface().is_none() {
                    let keyboard = self.keyboard.clone();
                    if keyboard.is_grabbed() {
                        keyboard.unset_grab(self);
                    }
                    // Force a fresh `X11Surface::enter` now that `wl_surface` is bound so both X11
                    // `SetInputFocus` / `WM_TAKE_FOCUS` and Wayland `wl_keyboard::enter` are sent.
                    let s1 = SERIAL_COUNTER.next_serial();
                    keyboard.set_focus(self, None, s1);
                    let s2 = SERIAL_COUNTER.next_serial();
                    keyboard.set_focus(self, Some(FocusTarget::X11(surface)), s2);
                }
            }
        }
        self.needs_redraw = true;
    }
}

impl XWaylandKeyboardGrabHandler for KylverState {
    fn keyboard_focus_for_xsurface(&self, surface: &WlSurface) -> Option<Self::KeyboardFocus> {
        if let Some(&win_id) = self.surface_to_window.get(&surface.id())
            && let Some(ManagedWindow::X11(x11)) = self.windows.get(&win_id)
        {
            return Some(FocusTarget::X11(x11.clone()));
        }
        if let Some(or_win) = self
            .override_redirect_windows
            .iter()
            .rev()
            .find(|w| w.wl_surface().as_ref() == Some(surface))
        {
            return Some(FocusTarget::X11(or_win.clone()));
        }
        Some(FocusTarget::Wayland(surface.clone()))
    }
}

impl XwmHandler for KylverState {
    fn xwm_state(&mut self, _xwm: XwmId) -> &mut X11Wm {
        self.xwm
            .as_mut()
            .expect("X11Wm active during XwmHandler callback")
    }

    fn new_window(&mut self, _xwm: XwmId, window: X11Surface) {
        debug!(x11_id = window.window_id(), "new X11 window created");
    }

    fn new_override_redirect_window(&mut self, _xwm: XwmId, window: X11Surface) {
        debug!(
            x11_id = window.window_id(),
            "new X11 override-redirect window created"
        );
    }

    fn map_window_request(&mut self, _xwm: XwmId, window: X11Surface) {
        if let Err(err) = window.set_mapped(true) {
            warn!(
                x11_id = window.window_id(),
                error = %err,
                "failed to map X11 window"
            );
            return;
        }
        self.register_managed_x11_window(window);
    }

    fn mapped_override_redirect_window(&mut self, _xwm: XwmId, window: X11Surface) {
        let x11_id = window.window_id();
        if let Some(wl) = window.wl_surface() {
            self.output.enter(&wl);
        }
        if !self
            .override_redirect_windows
            .iter()
            .any(|w| w.window_id() == x11_id)
        {
            self.override_redirect_windows.push(window);
        }
        self.needs_redraw = true;
    }

    fn unmapped_window(&mut self, _xwm: XwmId, window: X11Surface) {
        if !window.is_override_redirect() {
            let _ = window.set_mapped(false);
        }
        self.remove_x11_window(&window);
    }

    fn destroyed_window(&mut self, _xwm: XwmId, window: X11Surface) {
        self.remove_x11_window(&window);
    }

    fn configure_request(
        &mut self,
        _xwm: XwmId,
        window: X11Surface,
        x: Option<i32>,
        y: Option<i32>,
        w: Option<u32>,
        h: Option<u32>,
        _reorder: Option<Reorder>,
    ) {
        let current = window.geometry();
        let req_x = x.unwrap_or(current.loc.x);
        let req_y = y.unwrap_or(current.loc.y);
        let req_w = w
            .and_then(|v| i32::try_from(v).ok())
            .unwrap_or(current.size.w)
            .max(1);
        let req_h = h
            .and_then(|v| i32::try_from(v).ok())
            .unwrap_or(current.size.h)
            .max(1);

        if window.is_override_redirect() {
            let _ = window.configure(Rectangle::new((req_x, req_y).into(), (req_w, req_h).into()));
            self.needs_redraw = true;
            return;
        }

        if let Some(&win_id) = self.x11_to_window.get(&window.window_id()) {
            let allow_client_rect = self.core.is_floating_layout()
                || self.core.window(win_id).is_some_and(|w| w.floating);
            if allow_client_rect {
                let insets = crate::ssd_input::floating_window_ssd_insets(
                    self,
                    win_id,
                    kylver_ssd::SsdNegotiationPolicy::default(),
                );
                let out = self.core.output_size();
                let top = self.core.top_inset();
                let max_w = (out.width as f32).max(1.0);
                let max_h = ((out.height - top).max(1)) as f32;
                let outer_w = (req_w as f32 + insets.left + insets.right).min(max_w);
                let outer_h = (req_h as f32 + insets.top + insets.bottom).min(max_h);
                let outer_x = (req_x as f32 - insets.left).clamp(0.0, (max_w - outer_w).max(0.0));
                let outer_y = (req_y as f32 - insets.top)
                    .clamp(top as f32, (out.height as f32 - outer_h).max(top as f32));
                let outer_rect = Rect::new(outer_x, outer_y, outer_w, outer_h);
                self.dispatch(Action::SetFloatingRect {
                    id: win_id,
                    rect: outer_rect,
                });
                let content_rect = insets.content_rect(outer_rect);
                let content_w = (content_rect.width.round() as i32).max(1);
                let content_h = (content_rect.height.round() as i32).max(1);
                self.dispatch(Action::WindowCommittedSize {
                    id: win_id,
                    size: kylver_core::Size::new(content_w, content_h),
                });
                let x11_rect = Rectangle::new(
                    (content_rect.x.round() as i32, content_rect.y.round() as i32).into(),
                    (content_w, content_h).into(),
                );
                let _ = window.configure(x11_rect);
            } else if let Some(pose) = self.core.window(win_id).map(|w| w.desired_pose.clone()) {
                // Keep compositor's authoritative tiled content geometry so menus align properly.
                let insets = crate::ssd_input::desired_window_content_insets(
                    self,
                    win_id,
                    kylver_ssd::SsdNegotiationPolicy::default(),
                );
                let content_rect = insets.content_rect(pose.rect);
                let rect = Rectangle::new(
                    (content_rect.x.round() as i32, content_rect.y.round() as i32).into(),
                    (
                        (content_rect.width.round() as i32).max(1),
                        (content_rect.height.round() as i32).max(1),
                    )
                        .into(),
                );
                let _ = window.configure(rect);
            }
        } else {
            let _ = window.configure(Rectangle::new((req_x, req_y).into(), (req_w, req_h).into()));
        }
        self.needs_redraw = true;
    }

    fn configure_notify(
        &mut self,
        _xwm: XwmId,
        _window: X11Surface,
        _geometry: Rectangle<i32, Logical>,
        _above: Option<u32>,
    ) {
        self.needs_redraw = true;
    }

    fn property_notify(&mut self, _xwm: XwmId, window: X11Surface, property: WmWindowProperty) {
        if matches!(property, WmWindowProperty::Title | WmWindowProperty::Class)
            && let Some(&win_id) = self.x11_to_window.get(&window.window_id())
        {
            let _ = self.sync_window_metadata(win_id);
        }
    }

    fn maximize_request(&mut self, _xwm: XwmId, window: X11Surface) {
        let _ = window.set_maximized(true);
        self.sync_x11_geometries();
    }

    fn unmaximize_request(&mut self, _xwm: XwmId, window: X11Surface) {
        let _ = window.set_maximized(false);
        self.sync_x11_geometries();
    }

    fn fullscreen_request(&mut self, _xwm: XwmId, window: X11Surface) {
        let _ = window.set_fullscreen(true);
        if let Some(&id) = self.x11_to_window.get(&window.window_id()) {
            self.dispatch(Action::SetFullscreen {
                id,
                fullscreen: true,
            });
        }
    }

    fn unfullscreen_request(&mut self, _xwm: XwmId, window: X11Surface) {
        let _ = window.set_fullscreen(false);
        if let Some(&id) = self.x11_to_window.get(&window.window_id()) {
            self.dispatch(Action::SetFullscreen {
                id,
                fullscreen: false,
            });
        }
    }

    fn resize_request(
        &mut self,
        _xwm: XwmId,
        window: X11Surface,
        _button: u32,
        resize_edge: ResizeEdge,
    ) {
        if let Some(&id) = self.x11_to_window.get(&window.window_id()) {
            let pointer = (
                self.pointer_location.x as f32,
                self.pointer_location.y as f32,
            );
            let edges = match resize_edge {
                ResizeEdge::Top => ResizeEdges::TOP,
                ResizeEdge::Bottom => ResizeEdges::BOTTOM,
                ResizeEdge::Left => ResizeEdges::LEFT,
                ResizeEdge::Right => ResizeEdges::RIGHT,
                ResizeEdge::TopLeft => ResizeEdges::TOP_LEFT,
                ResizeEdge::TopRight => ResizeEdges::TOP_RIGHT,
                ResizeEdge::BottomLeft => ResizeEdges::BOTTOM_LEFT,
                ResizeEdge::BottomRight => ResizeEdges::BOTTOM_RIGHT,
            };
            self.dispatch(Action::BeginResize {
                window: id,
                pointer,
                edges: Some(edges),
            });
        }
    }

    fn move_request(&mut self, _xwm: XwmId, window: X11Surface, _button: u32) {
        if let Some(&id) = self.x11_to_window.get(&window.window_id()) {
            let pointer = (
                self.pointer_location.x as f32,
                self.pointer_location.y as f32,
            );
            self.dispatch(Action::BeginMove {
                window: id,
                pointer,
            });
        }
    }

    fn allow_selection_access(&mut self, _xwm: XwmId, _selection: SelectionTarget) -> bool {
        let Some(ref xwayland_client) = self.xwayland_client else {
            return false;
        };
        let Some(focused) = self.keyboard.current_focus() else {
            return false;
        };
        let Some(wl) = focused.wl_surface() else {
            return false;
        };
        self.display_handle
            .get_client(wl.id())
            .ok()
            .is_some_and(|client| client == *xwayland_client)
    }

    fn send_selection(
        &mut self,
        _xwm: XwmId,
        selection: SelectionTarget,
        mime_type: String,
        fd: OwnedFd,
    ) {
        match selection {
            SelectionTarget::Clipboard => {
                if let Err(err) = request_data_device_client_selection(&self.seat, mime_type, fd) {
                    debug!(?selection, error = %err, "failed to forward Wayland clipboard to X11");
                }
            }
            SelectionTarget::Primary => {
                if let Err(err) = request_primary_client_selection(&self.seat, mime_type, fd) {
                    debug!(?selection, error = %err, "failed to forward Wayland primary selection to X11");
                }
            }
        }
    }

    fn new_selection(&mut self, xwm: XwmId, selection: SelectionTarget, mime_types: Vec<String>) {
        match selection {
            SelectionTarget::Clipboard => {
                set_data_device_selection(&self.display_handle, &self.seat, mime_types, Some(xwm));
            }
            SelectionTarget::Primary => {
                set_primary_selection(&self.display_handle, &self.seat, mime_types, Some(xwm));
            }
        }
    }

    fn cleared_selection(&mut self, xwm: XwmId, selection: SelectionTarget) {
        match selection {
            SelectionTarget::Clipboard => {
                let owns = current_data_device_selection_userdata(&self.seat)
                    .is_some_and(|ud| *ud == Some(xwm));
                if owns {
                    clear_data_device_selection(&self.display_handle, &self.seat);
                }
            }
            SelectionTarget::Primary => {
                let owns = current_primary_selection_userdata(&self.seat)
                    .is_some_and(|ud| *ud == Some(xwm));
                if owns {
                    clear_primary_selection(&self.display_handle, &self.seat);
                }
            }
        }
    }

    fn disconnected(&mut self, _xwm: XwmId) {
        warn!("X11Wm disconnected from XWayland");
        self.xwm = None;
        self.xwayland_display = None;
        self.xwayland_client = None;
        self.push_shell_state_snapshot();
        self.override_redirect_windows.clear();
        let x11_ids: Vec<WindowId> = self.x11_to_window.values().copied().collect();
        self.x11_to_window.clear();
        for id in x11_ids {
            if let Some(win) = self.windows.remove(&id)
                && let Some(wl) = win.wl_surface()
            {
                self.surface_to_window.remove(&wl.id());
            }
            self.dispatch(Action::WindowRemoved { id });
        }
    }
}

impl KylverState {
    fn register_managed_x11_window(&mut self, window: X11Surface) {
        let x11_id = window.window_id();
        if self.x11_to_window.contains_key(&x11_id) {
            return;
        }

        let id = self.core.allocate_window_id();
        let auto_float = should_auto_float_x11(&window);
        let initial_geo = window.geometry();
        let title = window.title();
        let class = window.class();

        if let Some(wl) = window.wl_surface() {
            self.output.enter(&wl);
            self.surface_to_window.insert(wl.id(), id);
        }

        self.x11_to_window.insert(x11_id, id);
        self.windows.insert(id, ManagedWindow::X11(window));
        info!(
            ?id,
            x11_id,
            %class,
            %title,
            auto_float,
            "mapped X11 window"
        );
        self.dispatch(Action::WindowAdded { id });
        let _ = self.sync_window_metadata(id);

        let honor_floating_size = auto_float
            || (self.core.is_floating_layout()
                && initial_geo.size.w >= 160
                && initial_geo.size.h >= 120);
        if honor_floating_size {
            let insets = crate::ssd_input::floating_window_ssd_insets(
                self,
                id,
                kylver_ssd::SsdNegotiationPolicy::default(),
            );
            let out = self.core.output_size();
            let top = self.core.top_inset();
            let max_w = out.width.max(200);
            let max_h = (out.height - top).max(120);
            let extra_w = (insets.left + insets.right).round() as i32;
            let extra_h = (insets.top + insets.bottom).round() as i32;
            let w = initial_geo
                .size
                .w
                .max(200)
                .saturating_add(extra_w)
                .min(max_w);
            let h = initial_geo
                .size
                .h
                .max(120)
                .saturating_add(extra_h)
                .min(max_h);
            let desired_x = initial_geo.loc.x - insets.left.round() as i32;
            let desired_y = initial_geo.loc.y - insets.top.round() as i32;
            let x = if initial_geo.loc.x > 0 && desired_x >= 0 && desired_x + w <= out.width {
                desired_x
            } else {
                ((out.width - w) / 2).max(0)
            };
            let y = if initial_geo.loc.y >= top && desired_y >= top && desired_y + h <= out.height {
                desired_y
            } else {
                (top + ((out.height - top - h) / 2).max(0)).max(top)
            };
            self.dispatch(Action::SetFloatingRect {
                id,
                rect: Rect::new(x as f32, y as f32, w as f32, h as f32),
            });
        }

        self.sync_x11_geometries();
    }

    fn remove_x11_window(&mut self, window: &X11Surface) {
        let x11_id = window.window_id();
        let prev_or_len = self.override_redirect_windows.len();
        self.override_redirect_windows
            .retain(|w| w.window_id() != x11_id);
        if self.override_redirect_windows.len() != prev_or_len {
            self.needs_redraw = true;
            return;
        }

        if let Some(id) = self.x11_to_window.remove(&x11_id) {
            if let Some(win) = self.windows.remove(&id)
                && let Some(wl) = win.wl_surface()
            {
                self.surface_to_window.remove(&wl.id());
            }
            info!(?id, x11_id, "unmapped/destroyed X11 window");
            self.dispatch(Action::WindowRemoved { id });
        }
    }

    /// Synchronizes every active-workspace X11 window's authoritative `(x, y, w, h)` geometry and
    /// activation state with XWayland so Steam/X11 override-redirect menus spawn at the exact right
    /// screen coordinates.
    pub fn sync_x11_geometries(&self) {
        let focused = self.core.focused_window();
        for win in self.core.windows_back_to_front() {
            let Some(ManagedWindow::X11(x11)) = self.windows.get(&win.id) else {
                continue;
            };
            let insets = crate::ssd_input::desired_window_content_insets(
                self,
                win.id,
                kylver_ssd::SsdNegotiationPolicy::default(),
            );
            let content_rect = insets.content_rect(win.desired_pose.rect);
            let rect = Rectangle::new(
                (content_rect.x.round() as i32, content_rect.y.round() as i32).into(),
                (
                    (content_rect.width.round() as i32).max(1),
                    (content_rect.height.round() as i32).max(1),
                )
                    .into(),
            );
            if x11.geometry() != rect {
                let _ = x11.configure(rect);
            }
            let _ = x11.set_activated(focused == Some(win.id));
        }
    }
}

/// Returns `true` for secondary X11 dialogs, splashes, utilities, or fixed-size windows (such as
/// Steam's updater/sign-in/notification dialogs) that should float at their requested size instead
/// of being stretched into a full tiled slot.
#[must_use]
pub fn should_auto_float_x11(window: &X11Surface) -> bool {
    if window.is_popup() {
        return true;
    }
    if matches!(
        window.window_type(),
        Some(
            WmWindowType::Dialog
                | WmWindowType::Splash
                | WmWindowType::Utility
                | WmWindowType::Notification
                | WmWindowType::Toolbar
                | WmWindowType::Menu
                | WmWindowType::PopupMenu
                | WmWindowType::DropdownMenu
                | WmWindowType::Tooltip
        )
    ) {
        return true;
    }
    if let Some(hints) = window.size_hints()
        && let (Some(min), Some(max)) = (hints.min_size, hints.max_size)
        && min.0 > 0
        && min.1 > 0
        && min == max
    {
        return true;
    }
    false
}

/// Best-effort propagation of `WAYLAND_DISPLAY` and `DISPLAY` to the user's D-Bus and `systemd
/// --user` activation environments once XWayland is ready, so D-Bus-activated helpers, Steam,
/// and Electron/X11 services launched outside direct compositor children inherit Kylver's XWayland
/// display.
fn sync_activation_environment(wayland_display: &str, xwayland_display: &str) {
    let xcursor_size = effective_cursor_size().to_string();
    let xcursor_theme = effective_cursor_theme_name();
    let _ = Command::new("dbus-update-activation-environment")
        .args([
            "--systemd",
            "WAYLAND_DISPLAY",
            "DISPLAY",
            "XDG_SESSION_TYPE",
            "XCURSOR_SIZE",
            "XCURSOR_THEME",
        ])
        .env("WAYLAND_DISPLAY", wayland_display)
        .env("DISPLAY", xwayland_display)
        .env("XDG_SESSION_TYPE", "wayland")
        .env("XCURSOR_SIZE", &xcursor_size)
        .env("XCURSOR_THEME", &xcursor_theme)
        .env_remove("WAYLAND_SOCKET")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}
