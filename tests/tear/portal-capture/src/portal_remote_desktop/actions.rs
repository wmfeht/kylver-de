// SPDX-License-Identifier: MIT

use serde::{Deserialize, Serialize};
use tear_host::Choice;

pub const DIRECT_VP_COUNT: usize = 2;
pub const PORTAL_SESSION_COUNT: usize = 2;

pub const BTN_LEFT: u32 = 0x110;
pub const BTN_RIGHT: u32 = 0x111;
pub const BTN_MIDDLE: u32 = 0x112;

pub const EV_A: u32 = 30;
pub const EV_S: u32 = 31;
pub const EV_D: u32 = 32;
pub const EV_LEFTSHIFT: u32 = 42;

pub const DEVICE_KEYBOARD: u32 = 1;
pub const DEVICE_POINTER: u32 = 2;
pub const DEVICE_TOUCH: u32 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum PointerBtn {
    Left,
    Right,
    Middle,
}

impl PointerBtn {
    pub const fn evdev(self) -> u32 {
        match self {
            Self::Left => BTN_LEFT,
            Self::Right => BTN_RIGHT,
            Self::Middle => BTN_MIDDLE,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum KeySlot {
    A,
    S,
    D,
}

impl KeySlot {
    pub const fn evdev(self) -> u32 {
        match self {
            Self::A => EV_A,
            Self::S => EV_S,
            Self::D => EV_D,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DeviceMask {
    Keyboard,
    Pointer,
    Touch,
    PtrKbd,
    All,
}

impl DeviceMask {
    pub const fn bits(self) -> u32 {
        match self {
            Self::Keyboard => DEVICE_KEYBOARD,
            Self::Pointer => DEVICE_POINTER,
            Self::Touch => DEVICE_TOUCH,
            Self::PtrKbd => DEVICE_POINTER | DEVICE_KEYBOARD,
            Self::All => DEVICE_POINTER | DEVICE_KEYBOARD | DEVICE_TOUCH,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum PickerMode {
    #[default]
    ApproveAll,
    NarrowPointer,
    NarrowKeyboard,
    NoPersist,
    Cancel,
    Unavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum PortalApp {
    RustDesk,
    Sunshine,
}

impl PortalApp {
    pub const fn app_id(self) -> &'static str {
        match self {
            Self::RustDesk => "com.rustdesk.RustDesk",
            Self::Sunshine => "dev.lizardbyte.app.Sunshine",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PersistChoice {
    None,
    Application,
    Persistent,
}

impl PersistChoice {
    pub const fn as_u32(self) -> u32 {
        match self {
            Self::None => 0,
            Self::Application => 1,
            Self::Persistent => 2,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SourceChoice {
    MonitorPrimary,
    MonitorSecondary,
    Window,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RemoteDesktopAction {
    VpConnect {
        slot: u8,
        with_output: bool,
    },
    VpDestroy {
        slot: u8,
    },
    VpQueueMotion {
        slot: u8,
        dx: i32,
        dy: i32,
    },
    VpQueueMotionAbs {
        slot: u8,
        x: u32,
        y: u32,
        x_extent: u32,
        y_extent: u32,
    },
    VpQueueButton {
        slot: u8,
        btn: PointerBtn,
        pressed: bool,
    },
    VpQueueAxis {
        slot: u8,
        discrete: i32,
    },
    VpFrame {
        slot: u8,
    },
    VkConnect,
    VkDisconnect,
    VkKey {
        key: KeySlot,
        pressed: bool,
    },
    PortalCreate {
        sess: u8,
        app: PortalApp,
    },
    PortalSelectDevices {
        sess: u8,
        mask: DeviceMask,
        persist: PersistChoice,
        use_saved_token: bool,
    },
    PortalSelectSources {
        sess: u8,
        source: SourceChoice,
        persist: PersistChoice,
    },
    PortalStart {
        sess: u8,
        picker: PickerMode,
    },
    PortalNotifyMotion {
        sess: u8,
    },
    PortalNotifyButton {
        sess: u8,
        btn: PointerBtn,
        pressed: bool,
    },
    PortalNotifyAxis {
        sess: u8,
    },
    PortalNotifyKey {
        sess: u8,
        key: KeySlot,
        pressed: bool,
    },
    PortalNotifyKeysymUpperA {
        sess: u8,
        pressed: bool,
    },
    PortalNotifyTouch {
        sess: u8,
        down: bool,
    },
    PortalConnectEis {
        sess: u8,
    },
    PortalEisSendMotion {
        sess: u8,
    },
    PortalEisSendButton {
        sess: u8,
        btn: PointerBtn,
        pressed: bool,
    },
    PortalEisSendKey {
        sess: u8,
        key: KeySlot,
        pressed: bool,
    },
    PortalEisDisconnect {
        sess: u8,
    },
    PortalCloseSession {
        sess: u8,
    },
    PortalDisconnectCaller {
        sess: u8,
    },
    LockSession,
    UnlockSession,
    RestartCompositor,
    ProbeSecurityContextGating,
    ProbeAxisValidation,
    ProbeRestoreTokenCompat,
    ProbeEisRejectsReceiver,
    ProbeDbusWireAndWrongCaller,
    ProbeButtonCap32,
    ProbeKeysymWithShiftHeld,
    ProbeStartWhileLocked,
    ProbeTranslateAndBoundsHardening,
    ProbeVirtualInputAndRestoreHardening,
}

fn c(action: RemoteDesktopAction, weight: u32) -> Choice<RemoteDesktopAction> {
    Choice::exact(action).weight(weight)
}

pub fn build_choices() -> Vec<Choice<RemoteDesktopAction>> {
    let mut out = Vec::new();
    for slot in 0..u8::try_from(DIRECT_VP_COUNT).unwrap_or(2) {
        out.push(c(
            RemoteDesktopAction::VpConnect {
                slot,
                with_output: false,
            },
            20,
        ));
        out.push(c(
            RemoteDesktopAction::VpConnect {
                slot,
                with_output: true,
            },
            15,
        ));
        out.push(c(RemoteDesktopAction::VpDestroy { slot }, 20));
        out.push(c(
            RemoteDesktopAction::VpQueueMotion {
                slot,
                dx: 8,
                dy: -4,
            },
            20,
        ));
        out.push(c(
            RemoteDesktopAction::VpQueueMotionAbs {
                slot,
                x: 640,
                y: 360,
                x_extent: 1280,
                y_extent: 720,
            },
            15,
        ));
        out.push(c(
            RemoteDesktopAction::VpQueueMotionAbs {
                slot,
                x: 10,
                y: 10,
                x_extent: 0,
                y_extent: 720,
            },
            10,
        ));
        for btn in [PointerBtn::Left, PointerBtn::Right, PointerBtn::Middle] {
            out.push(c(
                RemoteDesktopAction::VpQueueButton {
                    slot,
                    btn,
                    pressed: true,
                },
                25,
            ));
            out.push(c(
                RemoteDesktopAction::VpQueueButton {
                    slot,
                    btn,
                    pressed: false,
                },
                25,
            ));
        }
        out.push(c(
            RemoteDesktopAction::VpQueueAxis { slot, discrete: 1 },
            15,
        ));
        out.push(c(RemoteDesktopAction::VpFrame { slot }, 50));
    }

    out.push(c(RemoteDesktopAction::VkConnect, 20));
    out.push(c(RemoteDesktopAction::VkDisconnect, 15));
    for key in [KeySlot::A, KeySlot::S, KeySlot::D] {
        out.push(c(RemoteDesktopAction::VkKey { key, pressed: true }, 20));
        out.push(c(
            RemoteDesktopAction::VkKey {
                key,
                pressed: false,
            },
            20,
        ));
    }

    for sess in 0..u8::try_from(PORTAL_SESSION_COUNT).unwrap_or(2) {
        out.push(c(
            RemoteDesktopAction::PortalCreate {
                sess,
                app: PortalApp::RustDesk,
            },
            40,
        ));
        out.push(c(
            RemoteDesktopAction::PortalCreate {
                sess,
                app: PortalApp::Sunshine,
            },
            20,
        ));
        for mask in [
            DeviceMask::Pointer,
            DeviceMask::Keyboard,
            DeviceMask::Touch,
            DeviceMask::PtrKbd,
            DeviceMask::All,
        ] {
            out.push(c(
                RemoteDesktopAction::PortalSelectDevices {
                    sess,
                    mask,
                    persist: PersistChoice::Persistent,
                    use_saved_token: false,
                },
                15,
            ));
        }
        out.push(c(
            RemoteDesktopAction::PortalSelectDevices {
                sess,
                mask: DeviceMask::PtrKbd,
                persist: PersistChoice::Persistent,
                use_saved_token: true,
            },
            20,
        ));
        out.push(c(
            RemoteDesktopAction::PortalSelectDevices {
                sess,
                mask: DeviceMask::Pointer,
                persist: PersistChoice::None,
                use_saved_token: true,
            },
            15,
        ));
        out.push(c(
            RemoteDesktopAction::PortalSelectSources {
                sess,
                source: SourceChoice::MonitorPrimary,
                persist: PersistChoice::Persistent,
            },
            25,
        ));
        out.push(c(
            RemoteDesktopAction::PortalSelectSources {
                sess,
                source: SourceChoice::MonitorSecondary,
                persist: PersistChoice::None,
            },
            12,
        ));
        out.push(c(
            RemoteDesktopAction::PortalSelectSources {
                sess,
                source: SourceChoice::Window,
                persist: PersistChoice::Application,
            },
            12,
        ));
        for picker in [
            PickerMode::ApproveAll,
            PickerMode::NarrowPointer,
            PickerMode::NarrowKeyboard,
            PickerMode::NoPersist,
            PickerMode::Cancel,
            PickerMode::Unavailable,
        ] {
            out.push(c(RemoteDesktopAction::PortalStart { sess, picker }, 20));
        }
        out.push(c(RemoteDesktopAction::PortalNotifyMotion { sess }, 20));
        out.push(c(
            RemoteDesktopAction::PortalNotifyButton {
                sess,
                btn: PointerBtn::Left,
                pressed: true,
            },
            25,
        ));
        out.push(c(
            RemoteDesktopAction::PortalNotifyButton {
                sess,
                btn: PointerBtn::Left,
                pressed: false,
            },
            20,
        ));
        out.push(c(RemoteDesktopAction::PortalNotifyAxis { sess }, 12));
        out.push(c(
            RemoteDesktopAction::PortalNotifyKey {
                sess,
                key: KeySlot::A,
                pressed: true,
            },
            20,
        ));
        out.push(c(
            RemoteDesktopAction::PortalNotifyKey {
                sess,
                key: KeySlot::A,
                pressed: false,
            },
            20,
        ));
        out.push(c(
            RemoteDesktopAction::PortalNotifyKeysymUpperA {
                sess,
                pressed: true,
            },
            12,
        ));
        out.push(c(
            RemoteDesktopAction::PortalNotifyKeysymUpperA {
                sess,
                pressed: false,
            },
            12,
        ));
        out.push(c(
            RemoteDesktopAction::PortalNotifyTouch { sess, down: true },
            12,
        ));
        out.push(c(
            RemoteDesktopAction::PortalNotifyTouch { sess, down: false },
            12,
        ));
        out.push(c(RemoteDesktopAction::PortalConnectEis { sess }, 30));
        out.push(c(RemoteDesktopAction::PortalEisSendMotion { sess }, 20));
        out.push(c(
            RemoteDesktopAction::PortalEisSendButton {
                sess,
                btn: PointerBtn::Right,
                pressed: true,
            },
            25,
        ));
        out.push(c(
            RemoteDesktopAction::PortalEisSendButton {
                sess,
                btn: PointerBtn::Right,
                pressed: false,
            },
            20,
        ));
        out.push(c(
            RemoteDesktopAction::PortalEisSendKey {
                sess,
                key: KeySlot::S,
                pressed: true,
            },
            20,
        ));
        out.push(c(
            RemoteDesktopAction::PortalEisSendKey {
                sess,
                key: KeySlot::S,
                pressed: false,
            },
            20,
        ));
        out.push(c(RemoteDesktopAction::PortalEisDisconnect { sess }, 15));
        out.push(c(RemoteDesktopAction::PortalCloseSession { sess }, 25));
        out.push(c(RemoteDesktopAction::PortalDisconnectCaller { sess }, 20));
    }

    out.push(c(RemoteDesktopAction::LockSession, 30));
    out.push(c(RemoteDesktopAction::UnlockSession, 30));
    out.push(c(RemoteDesktopAction::RestartCompositor, 10));
    out.push(c(RemoteDesktopAction::ProbeSecurityContextGating, 8));
    out.push(c(RemoteDesktopAction::ProbeAxisValidation, 8));
    out.push(c(RemoteDesktopAction::ProbeRestoreTokenCompat, 8));
    out.push(c(RemoteDesktopAction::ProbeEisRejectsReceiver, 8));
    out.push(c(RemoteDesktopAction::ProbeDbusWireAndWrongCaller, 8));
    out.push(c(RemoteDesktopAction::ProbeButtonCap32, 5));
    out.push(c(RemoteDesktopAction::ProbeKeysymWithShiftHeld, 5));
    out.push(c(RemoteDesktopAction::ProbeStartWhileLocked, 6));
    out.push(c(RemoteDesktopAction::ProbeTranslateAndBoundsHardening, 6));
    out.push(c(
        RemoteDesktopAction::ProbeVirtualInputAndRestoreHardening,
        6,
    ));
    out
}
