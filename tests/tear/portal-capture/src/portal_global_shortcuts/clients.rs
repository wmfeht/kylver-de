// SPDX-License-Identifier: MIT

use std::{collections::BTreeMap, path::PathBuf};

use kylver_compositor::state::{ClientState, KylverState};
use kylver_protocol::wayland::client::{
    kylver_portal_bridge_manager_v1::KylverPortalBridgeManagerV1,
    xx_hotkey_manager_v1::XxHotkeyManagerV1,
    xx_hotkey_v1::{self, XxHotkeyV1},
};
use smithay::backend::input::{
    Axis, AxisRelativeDirection, AxisSource, Device, DeviceCapability, Event as InputEventTrait,
    InputBackend, InputEvent, PointerAxisEvent, UnusedEvent,
};
use wayland_client::{
    Connection, Dispatch, QueueHandle, WEnum, delegate_noop,
    protocol::wl_registry::{self, WlRegistry},
};
use wayland_protocols::wp::security_context::v1::client::{
    wp_security_context_manager_v1::WpSecurityContextManagerV1,
    wp_security_context_v1::WpSecurityContextV1,
};

use kylver_tear_support::portal::{CompositorServer, PortalPeer, SurfacePeer, SurfaceSpec};
use kylver_tear_support::wayland::ShmSpec;

pub fn connect_and_focus(server: &mut CompositorServer) -> Result<SurfacePeer, String> {
    let spec = SurfaceSpec {
        app_id: "org.tear.FocusTarget",
        title: "Focus Target",
        buffer: ShmSpec::argb(64, 64, [255, 0, 0, 255]),
        // Ensure pointer is over the window too so pointer button events deliver if unconsumed.
        pointer: (100.0, 100.0),
    };
    SurfacePeer::connect_and_focus(server, spec)
}

#[derive(Default)]
pub struct XxSlotEvents {
    pub triggered: Vec<(u32, String)>,
    pub released: Vec<u32>,
    pub revoked: Vec<(u32, String)>,
}

#[derive(Default)]
pub struct XxClientData {
    pub globals: BTreeMap<String, u32>,
    pub xx_mgr: Option<XxHotkeyManagerV1>,
    pub bridge_mgr: Option<KylverPortalBridgeManagerV1>,
    pub sec_ctx_mgr: Option<WpSecurityContextManagerV1>,
    pub slot_events: BTreeMap<u8, XxSlotEvents>,
}

impl Dispatch<WlRegistry, ()> for XxClientData {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            state.globals.insert(interface.clone(), version);
            match interface.as_str() {
                "xx_hotkey_manager_v1" if state.xx_mgr.is_none() => {
                    state.xx_mgr = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "kylver_portal_bridge_manager_v1" if state.bridge_mgr.is_none() => {
                    state.bridge_mgr = Some(registry.bind(name, version.min(3), qh, ()));
                }
                "wp_security_context_manager_v1" if state.sec_ctx_mgr.is_none() => {
                    state.sec_ctx_mgr = Some(registry.bind(name, version.min(1), qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<XxHotkeyV1, u8> for XxClientData {
    fn event(
        state: &mut Self,
        _: &XxHotkeyV1,
        event: xx_hotkey_v1::Event,
        slot: &u8,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let bucket = state.slot_events.entry(*slot).or_default();
        match event {
            xx_hotkey_v1::Event::Triggered {
                time_msec,
                activation_token,
            } => bucket.triggered.push((time_msec, activation_token)),
            xx_hotkey_v1::Event::Released { time_msec } => bucket.released.push(time_msec),
            xx_hotkey_v1::Event::Revoked { reason, message } => {
                let raw = match reason {
                    WEnum::Value(val) => val as u32,
                    WEnum::Unknown(raw) => raw,
                };
                bucket.revoked.push((raw, message));
            }
            _ => {}
        }
    }
}

delegate_noop!(XxClientData: ignore XxHotkeyManagerV1);
delegate_noop!(XxClientData: ignore KylverPortalBridgeManagerV1);
delegate_noop!(XxClientData: ignore WpSecurityContextManagerV1);
delegate_noop!(XxClientData: ignore WpSecurityContextV1);

pub struct XxPeer {
    peer: PortalPeer<XxClientData>,
    pub slots: BTreeMap<u8, XxHotkeyV1>,
}

impl std::ops::Deref for XxPeer {
    type Target = PortalPeer<XxClientData>;

    fn deref(&self) -> &Self::Target {
        &self.peer
    }
}

impl std::ops::DerefMut for XxPeer {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.peer
    }
}

impl XxPeer {
    pub fn connect(server: &mut CompositorServer, app_id: &str) -> Result<Self, String> {
        let peer = PortalPeer::connect(server, ClientState::default(), XxClientData::default())?;
        if let Some(mgr) = peer.data.xx_mgr.as_ref() {
            mgr.set_app_id(app_id.to_owned());
            peer.flush_out();
            server.pump_once()?;
        }
        Ok(Self {
            peer,
            slots: BTreeMap::new(),
        })
    }

    pub fn drain_slot(&mut self, slot: u8) -> XxSlotEvents {
        self.peer.data.slot_events.remove(&slot).unwrap_or_default()
    }

    pub fn clear_all_events(&mut self) {
        self.peer.data.slot_events.clear();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct WheelDevice;

impl Device for WheelDevice {
    fn id(&self) -> String {
        "tear-wheel".to_owned()
    }

    fn name(&self) -> String {
        "Tear Wheel".to_owned()
    }

    fn has_capability(&self, cap: DeviceCapability) -> bool {
        cap == DeviceCapability::Pointer
    }

    fn usb_id(&self) -> Option<(u32, u32)> {
        None
    }

    fn syspath(&self) -> Option<PathBuf> {
        None
    }
}

struct WheelAxisEvent {
    time_us: u64,
}

impl InputEventTrait<WheelBackend> for WheelAxisEvent {
    fn time(&self) -> u64 {
        self.time_us
    }

    fn device(&self) -> WheelDevice {
        WheelDevice
    }
}

impl PointerAxisEvent<WheelBackend> for WheelAxisEvent {
    fn amount(&self, axis: Axis) -> Option<f64> {
        match axis {
            Axis::Vertical => Some(15.0),
            Axis::Horizontal => None,
        }
    }

    fn amount_v120(&self, axis: Axis) -> Option<f64> {
        match axis {
            Axis::Vertical => Some(120.0),
            Axis::Horizontal => None,
        }
    }

    fn source(&self) -> AxisSource {
        AxisSource::Wheel
    }

    fn relative_direction(&self, _axis: Axis) -> AxisRelativeDirection {
        AxisRelativeDirection::Identical
    }
}

struct WheelBackend;

impl InputBackend for WheelBackend {
    type Device = WheelDevice;
    type KeyboardKeyEvent = UnusedEvent;
    type PointerAxisEvent = WheelAxisEvent;
    type PointerButtonEvent = UnusedEvent;
    type PointerMotionEvent = UnusedEvent;
    type PointerMotionAbsoluteEvent = UnusedEvent;
    type GestureSwipeBeginEvent = UnusedEvent;
    type GestureSwipeUpdateEvent = UnusedEvent;
    type GestureSwipeEndEvent = UnusedEvent;
    type GesturePinchBeginEvent = UnusedEvent;
    type GesturePinchUpdateEvent = UnusedEvent;
    type GesturePinchEndEvent = UnusedEvent;
    type GestureHoldBeginEvent = UnusedEvent;
    type GestureHoldEndEvent = UnusedEvent;
    type TouchDownEvent = UnusedEvent;
    type TouchUpEvent = UnusedEvent;
    type TouchMotionEvent = UnusedEvent;
    type TouchCancelEvent = UnusedEvent;
    type TouchFrameEvent = UnusedEvent;
    type TabletToolAxisEvent = UnusedEvent;
    type TabletToolProximityEvent = UnusedEvent;
    type TabletToolTipEvent = UnusedEvent;
    type TabletToolButtonEvent = UnusedEvent;
    type SpecialEvent = UnusedEvent;
    type SwitchToggleEvent = UnusedEvent;
}

pub fn inject_pointer_axis(state: &mut KylverState, time_msec: u32) {
    state.handle_input_event::<WheelBackend>(InputEvent::PointerAxis {
        event: WheelAxisEvent {
            time_us: u64::from(time_msec) * 1000,
        },
    });
}
