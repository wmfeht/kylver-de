// SPDX-License-Identifier: MIT

use serde::{Deserialize, Serialize};
use tear_host::Choice;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FormatCase {
    ValidXrgbLinear,
    ValidMultiModifierDontFixate,
    OddDimNv12Fallback,
    ShmOnlyFallback,
    CorruptPodBytes,
    WrongObjectTypePod,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TamperKind {
    InvalidJson,
    WrongVersion,
    SymlinkTarget,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DmabufCase {
    ValidLinear,
    ValidTiledSmallStride,
    ZeroPlanes,
    TooManyPlanes,
    DuplicatePlaneIdx,
    LinearUnderStride,
    OddDimNv12,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestBeginSpec {
    pub slot: u8,
    pub duplicate: bool,
    pub invalid_path: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRegSpec {
    pub slot: u8,
    pub owner: u8,
    pub duplicate: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShortcutsSpec {
    pub slot: u8,
    pub invalid_trigger: bool,
    pub duplicate_id: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScreenCastSpec {
    pub slot: u8,
    pub picker_accepts: bool,
    pub persist: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenIssueSpec {
    pub app_slot: u8,
    pub persist_mode: u32,
    pub target_monitor: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PoolResizeSpec {
    pub width: u32,
    pub height: u32,
    pub alt_format: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncStepSpec {
    pub non_monotonic: bool,
    pub ioctl_unsupported: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PickerStepSpec {
    pub allow_monitors: bool,
    pub allow_windows: bool,
    pub bad_selection: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingsSpec {
    pub color_scheme: u32,
    pub accent_variant: u8,
    pub contrast: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PortalAction {
    BeginRequest(RequestBeginSpec),
    CancelRequest(u8),
    FinishRequest { slot: u8, drop_guard: bool },
    CancelAllRequests,
    RegisterSession(SessionRegSpec),
    CloseSessionByCaller { slot: u8, caller: u8 },
    DisconnectOwner(u8),
    CloseAllSessions,
    ShortcutsCreateAndBind(ShortcutsSpec),
    ScreenCastFullLifecycle(ScreenCastSpec),
    IssueRestoreToken(TokenIssueSpec),
    RedeemRestoreToken { app_slot: u8, wrong_app: bool },
    RotateRestoreToken { app_slot: u8, persist_mode: u32 },
    RevokeRestoreToken(u8),
    AdvanceTokenClock { days: u64 },
    ReloadRestoreStore,
    TamperRestoreStore(TamperKind),
    NegotiatePwFormat(FormatCase),
    PwStreamStateStep(u8),
    PoolAcquire,
    PoolQueue(u8),
    PoolRelease(u8),
    PoolResize(PoolResizeSpec),
    ValidateDmabuf(DmabufCase),
    SyncTimelineStep(SyncStepSpec),
    PickerCatalogAndStorageStep(PickerStepSpec),
    UpdatePortalSettings(SettingsSpec),
}

pub fn build_choices() -> Vec<Choice<PortalAction>> {
    let mut out = Vec::new();
    push_registry_choices(&mut out);
    push_backend_choices(&mut out);
    push_token_choices(&mut out);
    push_media_choices(&mut out);
    push_picker_and_settings_choices(&mut out);
    out
}

fn push_registry_choices(out: &mut Vec<Choice<PortalAction>>) {
    push_request_choices(out);
    push_session_choices(out);
}

fn push_request_choices(out: &mut Vec<Choice<PortalAction>>) {
    for slot in 0..3 {
        out.push(
            Choice::exact(PortalAction::BeginRequest(RequestBeginSpec {
                slot,
                duplicate: false,
                invalid_path: false,
            }))
            .weight(5),
        );
        out.push(Choice::exact(PortalAction::CancelRequest(slot)).weight(3));
        for (drop_guard, weight) in [(false, 4), (true, 3)] {
            out.push(
                Choice::exact(PortalAction::FinishRequest { slot, drop_guard }).weight(weight),
            );
        }
    }
    out.push(
        Choice::exact(PortalAction::BeginRequest(RequestBeginSpec {
            slot: 0,
            duplicate: true,
            invalid_path: false,
        }))
        .weight(2),
    );
    out.push(
        Choice::exact(PortalAction::BeginRequest(RequestBeginSpec {
            slot: 0,
            duplicate: false,
            invalid_path: true,
        }))
        .weight(2),
    );
    out.push(Choice::exact(PortalAction::CancelAllRequests).weight(2));
}

fn push_session_choices(out: &mut Vec<Choice<PortalAction>>) {
    for slot in 0..3 {
        let owner = slot % 2;
        out.push(
            Choice::exact(PortalAction::RegisterSession(SessionRegSpec {
                slot,
                owner,
                duplicate: false,
            }))
            .weight(5),
        );
        out.push(
            Choice::exact(PortalAction::CloseSessionByCaller {
                slot,
                caller: owner,
            })
            .weight(4),
        );
        out.push(
            Choice::exact(PortalAction::CloseSessionByCaller {
                slot,
                caller: 1 - owner,
            })
            .weight(3),
        );
    }
    out.push(
        Choice::exact(PortalAction::RegisterSession(SessionRegSpec {
            slot: 0,
            owner: 0,
            duplicate: true,
        }))
        .weight(2),
    );
    out.push(Choice::exact(PortalAction::DisconnectOwner(0)).weight(4));
    out.push(Choice::exact(PortalAction::DisconnectOwner(1)).weight(4));
    out.push(Choice::exact(PortalAction::CloseAllSessions).weight(2));
}

fn push_backend_choices(out: &mut Vec<Choice<PortalAction>>) {
    for (spec, weight) in [
        (
            ShortcutsSpec {
                slot: 0,
                invalid_trigger: false,
                duplicate_id: false,
            },
            4,
        ),
        (
            ShortcutsSpec {
                slot: 1,
                invalid_trigger: true,
                duplicate_id: false,
            },
            3,
        ),
        (
            ShortcutsSpec {
                slot: 1,
                invalid_trigger: false,
                duplicate_id: true,
            },
            3,
        ),
    ] {
        out.push(Choice::exact(PortalAction::ShortcutsCreateAndBind(spec)).weight(weight));
    }
    out.push(
        Choice::exact(PortalAction::ScreenCastFullLifecycle(ScreenCastSpec {
            slot: 0,
            picker_accepts: true,
            persist: true,
        }))
        .weight(5),
    );
    out.push(
        Choice::exact(PortalAction::ScreenCastFullLifecycle(ScreenCastSpec {
            slot: 1,
            picker_accepts: false,
            persist: false,
        }))
        .weight(3),
    );
}

fn push_token_choices(out: &mut Vec<Choice<PortalAction>>) {
    for app_slot in 0..2 {
        for (persist_mode, target_monitor, weight) in [(2, true, 5), (1, false, 4), (0, true, 2)] {
            out.push(
                Choice::exact(PortalAction::IssueRestoreToken(TokenIssueSpec {
                    app_slot,
                    persist_mode,
                    target_monitor,
                }))
                .weight(weight),
            );
        }
        out.push(
            Choice::exact(PortalAction::RedeemRestoreToken {
                app_slot,
                wrong_app: false,
            })
            .weight(5),
        );
        out.push(
            Choice::exact(PortalAction::RedeemRestoreToken {
                app_slot,
                wrong_app: true,
            })
            .weight(3),
        );
        out.push(
            Choice::exact(PortalAction::RotateRestoreToken {
                app_slot,
                persist_mode: 2,
            })
            .weight(4),
        );
        out.push(Choice::exact(PortalAction::RevokeRestoreToken(app_slot)).weight(3));
    }
    out.push(Choice::exact(PortalAction::AdvanceTokenClock { days: 10 }).weight(3));
    out.push(Choice::exact(PortalAction::AdvanceTokenClock { days: 95 }).weight(3));
    out.push(Choice::exact(PortalAction::ReloadRestoreStore).weight(4));
    for tamper in [
        TamperKind::InvalidJson,
        TamperKind::WrongVersion,
        TamperKind::SymlinkTarget,
    ] {
        out.push(Choice::exact(PortalAction::TamperRestoreStore(tamper)).weight(2));
    }
}

fn push_media_choices(out: &mut Vec<Choice<PortalAction>>) {
    for case in [
        FormatCase::ValidXrgbLinear,
        FormatCase::ValidMultiModifierDontFixate,
        FormatCase::OddDimNv12Fallback,
        FormatCase::ShmOnlyFallback,
        FormatCase::CorruptPodBytes,
        FormatCase::WrongObjectTypePod,
    ] {
        out.push(Choice::exact(PortalAction::NegotiatePwFormat(case)).weight(4));
    }
    for step in 0..6 {
        out.push(Choice::exact(PortalAction::PwStreamStateStep(step)).weight(3));
    }
    out.push(Choice::exact(PortalAction::PoolAcquire).weight(6));
    for slot in 0..5 {
        out.push(Choice::exact(PortalAction::PoolQueue(slot)).weight(4));
        out.push(Choice::exact(PortalAction::PoolRelease(slot)).weight(5));
    }
    for spec in [
        PoolResizeSpec {
            width: 320,
            height: 240,
            alt_format: false,
        },
        PoolResizeSpec {
            width: 480,
            height: 270,
            alt_format: true,
        },
    ] {
        out.push(Choice::exact(PortalAction::PoolResize(spec)).weight(3));
    }
    for case in [
        DmabufCase::ValidLinear,
        DmabufCase::ValidTiledSmallStride,
        DmabufCase::ZeroPlanes,
        DmabufCase::TooManyPlanes,
        DmabufCase::DuplicatePlaneIdx,
        DmabufCase::LinearUnderStride,
        DmabufCase::OddDimNv12,
    ] {
        out.push(Choice::exact(PortalAction::ValidateDmabuf(case)).weight(3));
    }
    for (spec, weight) in [
        (
            SyncStepSpec {
                non_monotonic: false,
                ioctl_unsupported: false,
            },
            3,
        ),
        (
            SyncStepSpec {
                non_monotonic: true,
                ioctl_unsupported: true,
            },
            2,
        ),
    ] {
        out.push(Choice::exact(PortalAction::SyncTimelineStep(spec)).weight(weight));
    }
}

fn push_picker_and_settings_choices(out: &mut Vec<Choice<PortalAction>>) {
    out.push(
        Choice::exact(PortalAction::PickerCatalogAndStorageStep(PickerStepSpec {
            allow_monitors: true,
            allow_windows: true,
            bad_selection: false,
        }))
        .weight(4),
    );
    out.push(
        Choice::exact(PortalAction::PickerCatalogAndStorageStep(PickerStepSpec {
            allow_monitors: true,
            allow_windows: false,
            bad_selection: true,
        }))
        .weight(3),
    );
    for (color_scheme, accent_variant, contrast) in [(0, 0, 0), (1, 1, 0), (2, 2, 1), (99, 3, 42)] {
        out.push(
            Choice::exact(PortalAction::UpdatePortalSettings(SettingsSpec {
                color_scheme,
                accent_variant,
                contrast,
            }))
            .weight(3),
        );
    }
}
