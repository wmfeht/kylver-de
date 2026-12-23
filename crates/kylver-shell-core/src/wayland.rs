// SPDX-License-Identifier: MIT

//! `wayland-client` + `xkbcommon` client plumbing for `kylver_shell_v1`.
//!
//! Connects automatically via `WAYLAND_SOCKET` (trusted pre-connected FD from `kylver`) or
//! `WAYLAND_DISPLAY`, binds `wl_compositor`, `wl_seat` (`wl_pointer` + `wl_keyboard` with safe
//! `xkbcommon` keymap loading), `wl_output` (multi-monitor hotplug), and `kylver_shell_manager_v1`,
//! and emits structured [`WaylandEvent`]s consumed by [`crate::ShellHost`].

use std::collections::{BTreeMap, HashMap, VecDeque};

use kylver_protocol::wayland::client::kylver_shell_manager_v1::{
    self, Edge as ProtocolEdge, KylverShellManagerV1,
};
use kylver_protocol::wayland::client::kylver_shell_panel_v1::{self, KylverShellPanelV1};
use kylver_services::IdleNotificationKind;
use rune::TouchPhase;
use wayland_client::backend::ObjectId;
use wayland_client::protocol::{
    wl_compositor, wl_keyboard, wl_output, wl_pointer, wl_region, wl_registry, wl_seat, wl_surface,
    wl_touch,
};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::ext::idle_notify::v1::client::{
    ext_idle_notification_v1::{self, ExtIdleNotificationV1},
    ext_idle_notifier_v1::ExtIdleNotifierV1,
};
use wayland_protocols::wp::text_input::zv3::client::{
    zwp_text_input_manager_v3::ZwpTextInputManagerV3,
    zwp_text_input_v3::{self, ZwpTextInputV3},
};

use crate::surface::{
    BarEdge, DpmsMode, KeyboardMode, OutputChangeEvent, OutputInfo, PanelRole, SurfaceLayer,
    bar_edge_to_protocol,
};

mod axis;
mod client;
mod events;
mod idle;
mod keyboard;
mod manager;
mod observation;
mod panel;
mod pointer;
mod registry;
mod seat;
mod text_input;

pub use axis::{PointerAxisState, WHEEL_DETENT_POINTS};
pub use client::{WaylandClientError, WaylandShellClient};
pub use events::{InspectionTarget, TrackedTouchEvent, WaylandEvent};
use keyboard::XkbState;
pub use keyboard::{KeyRepeatInfo, translate_xkb_key};
pub use pointer::translate_linux_button;
use registry::OutputRecord;
pub use text_input::{
    TextInputEvent, TextInputRequest, TextInputV3State, apply_text_input_requests,
};

#[derive(Clone, Debug)]
struct ActiveTouchSlot {
    surface_id: ObjectId,
    x: f32,
    y: f32,
    last_time_ms: u32,
}

/// Tracks active `wl_touch` slot ownership `(surface_id, x, y)` so `motion`, `up`, and `cancel`
/// route accurately to each finger's original target surface.
#[derive(Clone, Debug, Default)]
pub struct TouchTracker {
    slots: BTreeMap<i32, ActiveTouchSlot>,
}

impl TouchTracker {
    /// Creates an empty [`TouchTracker`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the number of currently pressed touch slots.
    #[must_use]
    pub fn active_count(&self) -> usize {
        self.slots.len()
    }

    /// Records a `wl_touch.down` contact and returns its [`TrackedTouchEvent`].
    pub fn on_down(
        &mut self,
        surface_id: ObjectId,
        id: i32,
        x: f32,
        y: f32,
        time_ms: u32,
    ) -> TrackedTouchEvent {
        self.slots.insert(
            id,
            ActiveTouchSlot {
                surface_id: surface_id.clone(),
                x,
                y,
                last_time_ms: time_ms,
            },
        );
        TrackedTouchEvent {
            surface_id,
            id,
            phase: TouchPhase::Started,
            x,
            y,
            time_ms,
        }
    }

    /// Updates a tracked touch slot on `wl_touch.motion`, returning `None` if `id` is unknown.
    pub fn on_motion(
        &mut self,
        id: i32,
        x: f32,
        y: f32,
        time_ms: u32,
    ) -> Option<TrackedTouchEvent> {
        let slot = self.slots.get_mut(&id)?;
        slot.x = x;
        slot.y = y;
        slot.last_time_ms = time_ms;
        Some(TrackedTouchEvent {
            surface_id: slot.surface_id.clone(),
            id,
            phase: TouchPhase::Moved,
            x,
            y,
            time_ms,
        })
    }

    /// Removes a tracked touch slot on `wl_touch.up`, returning `None` if `id` is unknown.
    pub fn on_up(&mut self, id: i32, time_ms: u32) -> Option<TrackedTouchEvent> {
        let slot = self.slots.remove(&id)?;
        Some(TrackedTouchEvent {
            surface_id: slot.surface_id,
            id,
            phase: TouchPhase::Ended,
            x: slot.x,
            y: slot.y,
            time_ms,
        })
    }

    /// Cancels and drains all currently active touch slots in deterministic slot-ID order.
    pub fn on_cancel(&mut self) -> Vec<TrackedTouchEvent> {
        std::mem::take(&mut self.slots)
            .into_iter()
            .map(|(id, slot)| TrackedTouchEvent {
                surface_id: slot.surface_id,
                id,
                phase: TouchPhase::Cancelled,
                x: slot.x,
                y: slot.y,
                time_ms: slot.last_time_ms,
            })
            .collect()
    }
}

/// Handle to a bound `wl_surface` + `kylver_shell_panel_v1` pair created through
/// [`WaylandShellState::create_panel`].
pub struct WaylandPanelHandle {
    panel_id: String,
    surface: wl_surface::WlSurface,
    panel: KylverShellPanelV1,
    compositor: wl_compositor::WlCompositor,
    qh: QueueHandle<WaylandShellState>,
    supports_protection: bool,
    destroyed: bool,
}

impl WaylandPanelHandle {
    /// Returns the panel's stable identifier.
    #[must_use]
    pub fn panel_id(&self) -> &str {
        &self.panel_id
    }

    /// Returns the Wayland [`ObjectId`] of the panel's `wl_surface` for seat input routing.
    #[must_use]
    pub fn surface_id(&self) -> ObjectId {
        self.surface.id()
    }

    /// Sets the panel's output-local logical bounding rectangle.
    pub fn set_geometry(&self, x: i32, y: i32, width: u32, height: u32) {
        self.panel.set_geometry(x, y, width.max(1), height.max(1));
    }

    /// Sets or clears the panel's exclusive edge reservation.
    pub fn set_exclusive_zone(&self, zone: Option<(BarEdge, u32)>) {
        match zone {
            Some((edge, size)) => {
                let size_i32 = i32::try_from(size).unwrap_or(i32::MAX);
                self.panel
                    .set_exclusive_zone(bar_edge_to_protocol(edge), size_i32);
            }
            None => {
                self.panel.set_exclusive_zone(ProtocolEdge::None, 0);
            }
        }
    }

    /// Updates keyboard focus interactivity mode on the compositor.
    pub fn set_keyboard_interactivity(&self, mode: KeyboardMode) {
        self.panel.set_keyboard_interactivity(mode.to_protocol());
    }

    /// Shows or hides this panel on the compositor.
    pub fn set_visible(&self, visible: bool) {
        self.panel.set_visible(u32::from(visible));
    }

    /// Sets or clears the `wl_surface` input region (in surface-local logical coordinates) and
    /// commits the surface so the compositor updates hit-testing immediately.
    ///
    /// - `None` restores the Wayland default (entire panel geometry accepts input).
    /// - `Some(&[])` installs an empty `wl_region` (full pointer/touch pass-through).
    /// - `Some(rects)` installs the union of `(x, y, width, height)` rectangles.
    pub fn set_input_region(&self, rects: Option<&[(i32, i32, i32, i32)]>) {
        if self.destroyed {
            return;
        }
        match rects {
            None => {
                self.surface.set_input_region(None);
                self.surface.commit();
            }
            Some(rects) => {
                let region = self.compositor.create_region(&self.qh, ());
                for &(x, y, width, height) in rects {
                    if width > 0 && height > 0 {
                        region.add(x, y, width, height);
                    }
                }
                self.surface.set_input_region(Some(&region));
                self.surface.commit();
                region.destroy();
            }
        }
    }
}

/// Shared Wayland client state dispatched by `wayland-client` inside `calloop`.
pub struct WaylandShellState {
    qh: QueueHandle<Self>,
    compositor: Option<wl_compositor::WlCompositor>,
    manager: Option<KylverShellManagerV1>,
    manager_version: u32,
    pub(crate) offline_observations: bool,
    seat: Option<wl_seat::WlSeat>,
    pointer: Option<wl_pointer::WlPointer>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    touch: Option<wl_touch::WlTouch>,
    touch_tracker: TouchTracker,
    text_input_manager: Option<ZwpTextInputManagerV3>,
    text_input_manager_global: Option<u32>,
    text_input: Option<ZwpTextInputV3>,
    text_input_state: TextInputV3State,
    idle_notifier: Option<ExtIdleNotifierV1>,
    idle_notifier_global: Option<u32>,
    idle_notifications: HashMap<IdleNotificationKind, (u64, ExtIdleNotificationV1)>,
    next_idle_generation: u64,
    outputs: BTreeMap<u32, OutputRecord>,
    xkb: XkbState,
    repeat_info: KeyRepeatInfo,
    pointer_focus: Option<ObjectId>,
    pointer_pos: (f32, f32),
    pointer_axis: PointerAxisState,
    keyboard_focus: Option<ObjectId>,
    events: VecDeque<WaylandEvent>,
    surface_to_panel: HashMap<ObjectId, String>,
}

impl WaylandShellState {
    /// Creates a new `wl_surface` + `kylver_shell_panel_v1` bound to an optional `wl_output`.
    ///
    /// # Errors
    /// Returns [`WaylandClientError::MissingGlobal`] if `wl_compositor` or
    /// `kylver_shell_manager_v1` has not been bound.
    pub fn create_panel(
        &mut self,
        panel_id: impl Into<String>,
        output_global_name: Option<u32>,
        role: PanelRole,
        layer: SurfaceLayer,
    ) -> Result<WaylandPanelHandle, WaylandClientError> {
        let compositor = self
            .compositor
            .as_ref()
            .ok_or(WaylandClientError::MissingGlobal {
                global: "wl_compositor",
            })?;
        let manager = self
            .manager
            .as_ref()
            .ok_or(WaylandClientError::MissingGlobal {
                global: "kylver_shell_manager_v1",
            })?;

        let panel_id = panel_id.into();
        let surface = compositor.create_surface(&self.qh, ());
        let output_proxy = output_global_name
            .and_then(|gid| self.outputs.get(&gid))
            .map(|rec| &rec.proxy);
        let panel = manager.create_panel(
            &surface,
            output_proxy,
            role.to_protocol(),
            layer.to_protocol(),
            panel_id.clone(),
            &self.qh,
            panel_id.clone(),
        );
        self.surface_to_panel.insert(surface.id(), panel_id.clone());

        Ok(WaylandPanelHandle {
            panel_id,
            surface,
            panel,
            compositor: compositor.clone(),
            qh: self.qh.clone(),
            supports_protection: manager.version() >= 10,
            destroyed: false,
        })
    }
}

delegate_noop!(WaylandShellState: ignore wl_compositor::WlCompositor);
delegate_noop!(WaylandShellState: ignore wl_surface::WlSurface);
delegate_noop!(WaylandShellState: ignore wl_region::WlRegion);
delegate_noop!(WaylandShellState: ignore ZwpTextInputManagerV3);
delegate_noop!(WaylandShellState: ignore ExtIdleNotifierV1);

impl Dispatch<wl_registry::WlRegistry, ()> for WaylandShellState {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _data: &(),
        _conn: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        state.handle_registry(registry, event, qh);
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for WaylandShellState {
    fn event(
        state: &mut Self,
        seat: &wl_seat::WlSeat,
        event: wl_seat::Event,
        _data: &(),
        _conn: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(caps),
        } = event
        {
            state.update_pointer(seat, caps, qh);
            state.update_keyboard(seat, caps, qh);
            state.update_touch(seat, caps, qh);
        }
    }
}

impl Dispatch<wl_touch::WlTouch, ()> for WaylandShellState {
    fn event(
        state: &mut Self,
        _touch: &wl_touch::WlTouch,
        event: wl_touch::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_touch::Event::Down {
                time,
                surface,
                id,
                x,
                y,
                ..
            } => {
                let ev = state
                    .touch_tracker
                    .on_down(surface.id(), id, x as f32, y as f32, time);
                state.events.push_back(ev.into());
            }
            wl_touch::Event::Motion { time, id, x, y } => {
                if let Some(ev) = state.touch_tracker.on_motion(id, x as f32, y as f32, time) {
                    state.events.push_back(ev.into());
                }
            }
            wl_touch::Event::Up { time, id, .. } => {
                if let Some(ev) = state.touch_tracker.on_up(id, time) {
                    state.events.push_back(ev.into());
                }
            }
            wl_touch::Event::Cancel => {
                for ev in state.touch_tracker.on_cancel() {
                    state.events.push_back(ev.into());
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwpTextInputV3, ()> for WaylandShellState {
    fn event(
        state: &mut Self,
        _proxy: &ZwpTextInputV3,
        event: zwp_text_input_v3::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            zwp_text_input_v3::Event::Enter { surface } => {
                let ev = state.text_input_state.on_enter(surface.id());
                state.events.push_back(ev.into());
            }
            zwp_text_input_v3::Event::Leave { surface } => {
                let ev = state.text_input_state.on_leave(surface.id());
                state.events.push_back(ev.into());
            }
            zwp_text_input_v3::Event::PreeditString {
                text,
                cursor_begin,
                cursor_end,
            } => {
                state
                    .text_input_state
                    .on_preedit_string(text, cursor_begin, cursor_end);
            }
            zwp_text_input_v3::Event::CommitString { text } => {
                state.text_input_state.on_commit_string(text);
            }
            zwp_text_input_v3::Event::DeleteSurroundingText {
                before_length,
                after_length,
            } => {
                state
                    .text_input_state
                    .on_delete_surrounding_text(before_length, after_length);
            }
            zwp_text_input_v3::Event::Done { serial } => {
                for ev in state.text_input_state.on_done(serial) {
                    state.events.push_back(ev.into());
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for WaylandShellState {
    fn event(
        state: &mut Self,
        pointer: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_pointer::Event::Enter {
                surface,
                surface_x,
                surface_y,
                ..
            } => {
                let surface_id = surface.id();
                let x = surface_x as f32;
                let y = surface_y as f32;
                state.pointer_focus = Some(surface_id.clone());
                state.pointer_pos = (x, y);
                state
                    .events
                    .push_back(WaylandEvent::PointerMove { surface_id, x, y });
            }
            wl_pointer::Event::Leave { surface, .. } => state.pointer_leave(surface.id()),
            wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } => {
                state.pointer_motion(surface_x as f32, surface_y as f32);
            }
            wl_pointer::Event::Button {
                button,
                state: WEnum::Value(btn_state),
                ..
            } => {
                state.pointer_button(button, btn_state);
            }
            wl_pointer::Event::Axis {
                axis: WEnum::Value(axis),
                value,
                ..
            } => {
                state.pointer_axis.on_axis(axis, value);
                if pointer.version() < 5 {
                    state.flush_axis(false);
                }
            }
            wl_pointer::Event::AxisSource {
                axis_source: WEnum::Value(source),
            } => state.pointer_axis.on_axis_source(source),
            wl_pointer::Event::AxisDiscrete {
                axis: WEnum::Value(axis),
                discrete,
            } => state.pointer_axis.on_axis_discrete(axis, discrete),
            wl_pointer::Event::AxisValue120 {
                axis: WEnum::Value(axis),
                value120,
            } => state.pointer_axis.on_axis_value120(axis, value120),
            wl_pointer::Event::AxisStop {
                axis: WEnum::Value(axis),
                ..
            } => state.pointer_axis.on_axis_stop(axis),
            wl_pointer::Event::Frame => state.flush_axis(true),
            _ => {}
        }
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for WaylandShellState {
    fn event(
        state: &mut Self,
        _keyboard: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_keyboard::Event::Keymap {
                format: WEnum::Value(wl_keyboard::KeymapFormat::XkbV1),
                fd,
                size,
            } => {
                state.xkb.load_keymap_fd(fd, size);
            }
            wl_keyboard::Event::Enter { surface, .. } => {
                let surface_id = surface.id();
                state.keyboard_focus = Some(surface_id.clone());
                state
                    .events
                    .push_back(WaylandEvent::KeyboardEnter { surface_id });
            }
            wl_keyboard::Event::Leave { surface, .. } => {
                let surface_id = surface.id();
                if state.keyboard_focus.as_ref() == Some(&surface_id) {
                    state.keyboard_focus = None;
                }
                state
                    .events
                    .push_back(WaylandEvent::KeyboardLeave { surface_id });
            }
            wl_keyboard::Event::Key {
                key,
                state: WEnum::Value(key_state),
                ..
            } => {
                state.keyboard_key(key, key_state);
            }
            wl_keyboard::Event::Modifiers {
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
                ..
            } => {
                state.keyboard_modifiers([mods_depressed, mods_latched, mods_locked], group);
            }
            wl_keyboard::Event::RepeatInfo { rate, delay } => {
                state.repeat_info = KeyRepeatInfo {
                    rate_hz: rate,
                    delay_ms: delay,
                };
                state
                    .events
                    .push_back(WaylandEvent::KeyboardRepeatInfo(state.repeat_info));
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_output::WlOutput, u32> for WaylandShellState {
    fn event(
        state: &mut Self,
        _output: &wl_output::WlOutput,
        event: wl_output::Event,
        global_name: &u32,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let Some(output) = state.outputs.get_mut(global_name)
            && let Some(change) = output.update(event)
        {
            state.events.push_back(WaylandEvent::OutputChanged(change));
        }
    }
}

impl Dispatch<KylverShellManagerV1, ()> for WaylandShellState {
    fn event(
        state: &mut Self,
        manager: &KylverShellManagerV1,
        event: kylver_shell_manager_v1::Event,
        _data: &(),
        conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        use kylver_shell_manager_v1::Event;
        let (target, surface, client, decision) = match event {
            Event::ObservePanel {
                wl_surface_id,
                reply,
            } => {
                state.observe_panel(manager, conn, wl_surface_id, reply);
                return;
            }
            Event::RequestPanelUpdatesConsent {
                wl_surface_id,
                client,
                decision,
            } => (InspectionTarget::StatusBar, wl_surface_id, client, decision),
            #[cfg(debug_assertions)]
            Event::RequestWindowConsent {
                wl_surface_id,
                client,
                decision,
            } => (
                InspectionTarget::FocusedWindow,
                wl_surface_id,
                client,
                decision,
            ),
            #[cfg(debug_assertions)]
            Event::RequestWindowUpdatesConsent {
                wl_surface_id,
                client,
                decision,
            } => (
                InspectionTarget::FocusedWindowUpdates,
                wl_surface_id,
                client,
                decision,
            ),
            #[cfg(debug_assertions)]
            Event::RequestXwaylandWindowConsent {
                wl_surface_id,
                client,
                decision,
            } => (
                InspectionTarget::XWaylandWindow,
                wl_surface_id,
                client,
                decision,
            ),
            #[cfg(debug_assertions)]
            Event::RequestXwaylandWindowUpdatesConsent {
                wl_surface_id,
                client,
                decision,
            } => (
                InspectionTarget::XWaylandWindowUpdates,
                wl_surface_id,
                client,
                decision,
            ),
            #[cfg(debug_assertions)]
            Event::RequestLauncherConsent {
                wl_surface_id,
                client,
                decision,
            } => (InspectionTarget::Launcher, wl_surface_id, client, decision),
            event => {
                if let Some(event) = manager::manager_event(manager, event) {
                    state.events.push_back(event);
                }
                return;
            }
        };
        state.panel_consent(manager, conn, surface, target, client, decision);
    }
}

impl Dispatch<ExtIdleNotificationV1, (IdleNotificationKind, u64)> for WaylandShellState {
    fn event(
        state: &mut Self,
        _proxy: &ExtIdleNotificationV1,
        event: ext_idle_notification_v1::Event,
        data: &(IdleNotificationKind, u64),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        let (kind, generation) = *data;
        state.idle_changed(kind, generation, event);
    }
}

impl Dispatch<KylverShellPanelV1, String> for WaylandShellState {
    fn event(
        state: &mut Self,
        _panel: &KylverShellPanelV1,
        event: kylver_shell_panel_v1::Event,
        panel_id: &String,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            kylver_shell_panel_v1::Event::Configure {
                width,
                height,
                scale_120,
                output_name,
            } => {
                state.events.push_back(WaylandEvent::PanelConfigure {
                    panel_id: panel_id.clone(),
                    width,
                    height,
                    scale_120,
                    output_name,
                });
            }
            kylver_shell_panel_v1::Event::FrameDone {
                slot_idx,
                frame_seq,
            } => {
                state.events.push_back(WaylandEvent::PanelFrameDone {
                    panel_id: panel_id.clone(),
                    slot_idx,
                    frame_seq,
                });
            }
            kylver_shell_panel_v1::Event::Closed => {
                state.events.push_back(WaylandEvent::PanelClosed {
                    panel_id: panel_id.clone(),
                });
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests;
