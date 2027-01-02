// SPDX-License-Identifier: MIT

mod actions;
mod client;
mod invariants;
mod probes;
mod probes_oversized;
mod probes_quotas;

use kylver_compositor::state::KylverState;
use kylver_core::Size;
use serde::{Deserialize, Serialize};
use smithay::reexports::wayland_server::Display;
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

use self::client::{BufferPreset, ConnectedIconClient, NamePreset};
use kylver_tear_support::LocalBox;
use kylver_tear_support::wayland::{
    create_headless_display, pump_client_once, pump_server_only, record_first_error,
};

pub const ICON_APP_ID: &str = "tear-icon-app";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum IconProbeKind {
    ImmutableSetName,
    ImmutableAddBuffer,
    ImmutableEmptyIconSetName,
    InvalidNonSquareBuffer,
    InvalidNonShmBuffer,
    InvalidFormat,
    InvalidScale,
    InvalidScaleNegative,
    InvalidScaleTooLarge,
    InvalidOversizedOverMax,
    OversizedDownscaled786,
    OversizedDownscaled4096AndSourceKeying,
    OversizedPaddedMixedPremulAndStrided,
    OversizedMultiSelectionAndReplacement,
    InvalidTooManyBuffers,
    InvalidTotalBytesExceeded,
    NoBufferOnPrematureDestroy,
    NoBufferAfterSetIcon,
    NoBufferDuplicateSameBufRefcount,
    NoBufferReplaceOneOfTwoScales,
    ReplaceSameSizeAllowsOldDestroy,
    ReplaceBothScalesAllowsOldDestroy,
    NoBufferSharedAcrossTwoIcons,
    DestroyImmutableIconBeforeBufferAndCommit,
    ManagerDestroyLeavesLiveIcon,
    SharedIconTwoToplevels,
    SandboxVisibilityAndIcon,
    ClientDisconnectCleanup,
    ClientDisconnectWithActiveIcon,
    TruncatedShmPool,
    PerClientLiveIconCap,
    PendingByteCapAndFreezeClearsBuilder,
    DeadWatcherPrunedAndUnmappedDedup,
    RetainedUnmappedRgbaQuota,
}

impl IconProbeKind {
    pub const ALL: [Self; 34] = [
        Self::ImmutableSetName,
        Self::ImmutableAddBuffer,
        Self::ImmutableEmptyIconSetName,
        Self::InvalidNonSquareBuffer,
        Self::InvalidNonShmBuffer,
        Self::InvalidFormat,
        Self::InvalidScale,
        Self::InvalidScaleNegative,
        Self::InvalidScaleTooLarge,
        Self::InvalidOversizedOverMax,
        Self::OversizedDownscaled786,
        Self::OversizedDownscaled4096AndSourceKeying,
        Self::OversizedPaddedMixedPremulAndStrided,
        Self::OversizedMultiSelectionAndReplacement,
        Self::InvalidTooManyBuffers,
        Self::InvalidTotalBytesExceeded,
        Self::NoBufferOnPrematureDestroy,
        Self::NoBufferAfterSetIcon,
        Self::NoBufferDuplicateSameBufRefcount,
        Self::NoBufferReplaceOneOfTwoScales,
        Self::ReplaceSameSizeAllowsOldDestroy,
        Self::ReplaceBothScalesAllowsOldDestroy,
        Self::NoBufferSharedAcrossTwoIcons,
        Self::DestroyImmutableIconBeforeBufferAndCommit,
        Self::ManagerDestroyLeavesLiveIcon,
        Self::SharedIconTwoToplevels,
        Self::SandboxVisibilityAndIcon,
        Self::ClientDisconnectCleanup,
        Self::ClientDisconnectWithActiveIcon,
        Self::TruncatedShmPool,
        Self::PerClientLiveIconCap,
        Self::PendingByteCapAndFreezeClearsBuilder,
        Self::DeadWatcherPrunedAndUnmappedDedup,
        Self::RetainedUnmappedRgbaQuota,
    ];
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ToplevelIconAction {
    SetNamed {
        name: NamePreset,
    },
    SetNameOverride {
        first: NamePreset,
        second: NamePreset,
    },
    SetBuffer {
        buffer: BufferPreset,
    },
    SetMultiBuffer,
    SetPaddedBuffer,
    SetAndZeroMemfd,
    SetBoth {
        name: NamePreset,
        buffer: BufferPreset,
    },
    SetEmpty,
    Clear,
    Commit,
    DestroyIconAndBuffers,
    UnmapAndRemap,
    DestroySurfaceOnly,
    DestroyToplevel,
    EnsureToplevel,
    SetBeforeMap,
    Probe {
        kind: IconProbeKind,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExpectedIcon {
    pub icon_name: Option<String>,
    pub buffer_size: Option<u32>,
    pub rgba: Option<[u8; 4]>,
}

pub struct ToplevelIconApp {
    pub display: Display<KylverState>,
    pub state: KylverState,
    pub client: ConnectedIconClient,
    pub pending_icon: ExpectedIcon,
    pub committed_icon: ExpectedIcon,
    pub prev_cached_paths: Vec<std::path::PathBuf>,
    pub protocol_error: Option<String>,
    pub recorded_failure: Option<Failure>,
}

impl ToplevelIconApp {
    fn open() -> Result<Self, Failure> {
        let (mut display, state) =
            create_headless_display("tear-toplevel-icon", Size::new(1280, 720))?;
        let client = ConnectedIconClient::connect_pair(&mut display)?;
        let mut app = Self {
            display,
            state,
            client,
            pending_icon: ExpectedIcon::default(),
            committed_icon: ExpectedIcon::default(),
            prev_cached_paths: Vec::new(),
            protocol_error: None,
            recorded_failure: None,
        };
        app.pump_all();
        actions::ensure_toplevel(&mut app)?;
        Ok(app)
    }

    pub fn pump_all(&mut self) {
        for _ in 0..8 {
            let _ = self.client.conn.flush();
            pump_server_only(&mut self.display, &mut self.state);
            let err = pump_client_once(
                &self.client.conn,
                &mut self.client.queue,
                &mut self.client.data,
            );
            record_first_error(&mut self.protocol_error, err);
        }
    }

    pub fn track_current_cached_path(&mut self) {
        if let Some(win_id) = self.state.find_window_by_app_id(ICON_APP_ID)
            && let Some(path) = self.state.toplevel_icon.window_icon_path(win_id)
        {
            let pb = std::path::PathBuf::from(path);
            if !self.prev_cached_paths.contains(&pb) {
                self.prev_cached_paths.push(pb);
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToplevelIconSnap {
    pub has_toplevel: bool,
    pub icon_name: Option<String>,
    pub has_icon_path: bool,
}

struct ToplevelIconHost;

impl Host for ToplevelIconHost {
    type App = LocalBox<ToplevelIconApp>;
    type Action = ToplevelIconAction;
    type Reply = ();
    type Snap = ToplevelIconSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<Self::App, Failure> {
        LocalBox::new(ToplevelIconApp::open)
    }

    fn act(
        &self,
        app: &mut Self::App,
        action: ToplevelIconAction,
        _ctx: &HostCtx,
    ) -> Result<(), Failure> {
        app.exec(move |inner| actions::apply_action(inner, action))
    }

    fn observe(&self, app: &LocalBox<ToplevelIconApp>, _ctx: &HostCtx) -> Option<ToplevelIconSnap> {
        app.exec(|inner| {
            let win_id = inner.state.find_window_by_app_id(ICON_APP_ID);
            let (icon_name, icon_path) = win_id
                .map(|id| inner.state.toplevel_icon.window_icon_metadata(id))
                .unwrap_or((None, None));
            Some(ToplevelIconSnap {
                has_toplevel: win_id.is_some(),
                icon_name,
                has_icon_path: icon_path.is_some(),
            })
        })
    }
}

pub struct ToplevelIconTest;

impl Test for ToplevelIconTest {
    type State = ();
    type Action = ToplevelIconAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "wayland-toplevel-icon".to_owned(),
            description: Some(
                "xdg-toplevel-icon-v1 preferred sizes, double-buffered set_icon/commit, pixel decoding & buffer refcounting, name sanitization, sandbox visibility, disconnect cleanup, and protocol error probes"
                    .to_owned(),
            ),
            max_steps: Some(40),
            bug: None,
            services: None,
            hosts: vec!["toplevel_icon".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("toplevel_icon", ToplevelIconHost)
    }

    fn state(&self) {}

    fn choices(&self, w: &World<'_, ()>) -> Vec<Choice<ToplevelIconAction>> {
        let (has_tl, has_icon_obj) =
            w.app::<LocalBox<ToplevelIconApp>>("toplevel_icon")
                .exec(|app| {
                    (
                        app.client.toplevel.is_some(),
                        app.client.active_icon.is_some(),
                    )
                });
        let mut out = Vec::new();
        if !has_tl {
            out.push(Choice::exact(ToplevelIconAction::EnsureToplevel).weight(8));
            out.push(Choice::exact(ToplevelIconAction::SetBeforeMap).weight(4));
        } else {
            for name in NamePreset::ALL {
                out.push(Choice::exact(ToplevelIconAction::SetNamed { name }).weight(2));
            }
            out.push(
                Choice::exact(ToplevelIconAction::SetNameOverride {
                    first: NamePreset::Valid,
                    second: NamePreset::Trimmed,
                })
                .weight(2),
            );
            out.push(
                Choice::exact(ToplevelIconAction::SetNameOverride {
                    first: NamePreset::Valid,
                    second: NamePreset::Traversal,
                })
                .weight(2),
            );
            for buffer in BufferPreset::ALL {
                out.push(Choice::exact(ToplevelIconAction::SetBuffer { buffer }).weight(2));
            }
            out.push(Choice::exact(ToplevelIconAction::SetMultiBuffer).weight(3));
            out.push(Choice::exact(ToplevelIconAction::SetPaddedBuffer).weight(2));
            out.push(Choice::exact(ToplevelIconAction::SetAndZeroMemfd).weight(2));
            out.push(
                Choice::exact(ToplevelIconAction::SetBoth {
                    name: NamePreset::Valid,
                    buffer: BufferPreset::ArgbPremul32,
                })
                .weight(2),
            );
            out.push(
                Choice::exact(ToplevelIconAction::SetBoth {
                    name: NamePreset::Traversal,
                    buffer: BufferPreset::AbgrPremul32,
                })
                .weight(2),
            );
            out.push(Choice::exact(ToplevelIconAction::SetEmpty).weight(2));
            out.push(Choice::exact(ToplevelIconAction::Clear).weight(3));
            out.push(Choice::exact(ToplevelIconAction::Commit).weight(8));
            out.push(Choice::exact(ToplevelIconAction::UnmapAndRemap).weight(2));
            if has_icon_obj {
                out.push(Choice::exact(ToplevelIconAction::DestroyIconAndBuffers).weight(3));
            }
            out.push(Choice::exact(ToplevelIconAction::DestroySurfaceOnly));
            out.push(Choice::exact(ToplevelIconAction::DestroyToplevel));
        }
        for kind in IconProbeKind::ALL {
            out.push(Choice::exact(ToplevelIconAction::Probe { kind }));
        }
        out
    }

    fn act(&self, w: &mut World<'_, ()>, action: ToplevelIconAction) -> Result<(), Failure> {
        w.send("toplevel_icon", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        w.app::<LocalBox<ToplevelIconApp>>("toplevel_icon")
            .exec(invariants::check_invariants)
    }
}
