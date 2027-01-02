// SPDX-License-Identifier: MIT

mod actions;
mod client;
mod invariants;

use kylver_compositor::state::KylverState;
use kylver_core::{OutputId, Size};
use serde::{Deserialize, Serialize};
use smithay::reexports::wayland_server::{Display, backend::ClientId};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};
use tempfile::TempDir;

use self::client::ConnectedLayerClient;
use crate::shell_protocol::client::ConnectedShellClient;
use kylver_tear_support::LocalBox;
use kylver_tear_support::wayland::{
    create_headless_display, pump_client_once, pump_server_only, record_first_error,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum LayerLevelChoice {
    Background,
    Bottom,
    Top,
    Overlay,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AnchorPreset {
    None,
    Top,
    Bottom,
    Left,
    Right,
    TopStrip,
    BottomStrip,
    LeftStrip,
    StretchH,
    StretchV,
    TopLeft,
    All,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExclusiveEdgeChoice {
    Unset,
    Top,
    Bottom,
    Left,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MarginsChoice {
    Zero,
    Uniform8,
    Asymmetric,
    NegativeTop,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum KbdModeChoice {
    None,
    OnDemand,
    Exclusive,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum OutputTarget {
    Primary,
    Secondary,
    Focused,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProbeErrorKind {
    ZeroWidthWithoutOppositeAnchors,
    InvalidAnchorBitmask,
    InvalidExclusiveEdgeNotInAnchor,
    BufferBeforeInitialConfigure,
    V3OnDemandKeyboard,
    InvalidLayerOnSetLayer,
    DuplicateRole,
    UnknownAckConfigureSerial,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum LayerShellAction {
    ConnectPrimaryClient,
    DisconnectPrimaryClient,
    ConnectSecondaryClient,
    DisconnectSecondaryClient,
    CreateLayerSurface {
        secondary: bool,
        layer: LayerLevelChoice,
        anchor: AnchorPreset,
        desired_w: u32,
        desired_h: u32,
        exclusive_zone: i32,
        exclusive_edge: ExclusiveEdgeChoice,
        margin: MarginsChoice,
        keyboard_mode: KbdModeChoice,
        output_target: OutputTarget,
    },
    InitialCommit {
        secondary: bool,
        idx: usize,
    },
    AckAndAttachBuffer {
        secondary: bool,
        idx: usize,
    },
    UnmapLayerSurface {
        secondary: bool,
        idx: usize,
    },
    MutateLayerSurface {
        secondary: bool,
        idx: usize,
        layer: LayerLevelChoice,
        anchor: AnchorPreset,
        desired_w: u32,
        desired_h: u32,
        exclusive_zone: i32,
        exclusive_edge: ExclusiveEdgeChoice,
        margin: MarginsChoice,
        keyboard_mode: KbdModeChoice,
    },
    CreateLayerPopup {
        secondary: bool,
        idx: usize,
    },
    DestroyLayerPopup {
        secondary: bool,
        idx: usize,
    },
    DestroyLayerSurface {
        secondary: bool,
        idx: usize,
        wl_surface_first: bool,
    },
    ToggleShellClient,
    CreateShellPanel {
        protected: bool,
        exclusive_kbd: bool,
        top_exclusive: bool,
    },
    ToggleShellPanelVisible {
        idx: usize,
    },
    DestroyShellPanel {
        idx: usize,
    },
    MapAppWindow,
    ToggleAppFullscreen,
    DestroyAppWindow,
    ToggleSecondOutput,
    ResizePrimaryOutput {
        width: i32,
        height: i32,
    },
    ClickMappedLayer {
        secondary: bool,
        idx: usize,
    },
    ClickEmptySpace,
    ToggleOverview,
    ReloadShellConfig {
        shell_toml_enabled: Option<bool>,
        kylver_toml_enabled: Option<bool>,
    },
    ProbeProtocolError {
        kind: ProbeErrorKind,
    },
}

pub struct LayerShellApp {
    pub display: Display<KylverState>,
    pub state: KylverState,
    pub primary: Option<ConnectedLayerClient>,
    pub secondary: Option<ConnectedLayerClient>,
    pub primary_client_id: Option<ClientId>,
    pub secondary_client_id: Option<ClientId>,
    pub shell: Option<ConnectedShellClient>,
    pub second_output: Option<OutputId>,
    pub removed_outputs: Vec<OutputId>,
    pub config_dir: TempDir,
    pub shell_toml_enabled: Option<bool>,
    pub kylver_toml_enabled: Option<bool>,
    pub next_namespace_tag: u32,
    pub time_ms: u32,
    pub protocol_error: Option<String>,
    pub recorded_failure: Option<Failure>,
}

impl LayerShellApp {
    fn open() -> Result<Self, Failure> {
        let (display, mut state) =
            create_headless_display("tear-layer-shell", Size::new(1280, 720))?;
        state.default_top_inset = 32;
        state.sync_output_exclusive_insets();
        let config_dir = TempDir::new()
            .map_err(|e| Failure::assert("tempdir", format!("TempDir::new failed: {e}")))?;
        let mut app = Self {
            display,
            state,
            primary: None,
            secondary: None,
            primary_client_id: None,
            secondary_client_id: None,
            shell: None,
            second_output: None,
            removed_outputs: Vec::new(),
            config_dir,
            shell_toml_enabled: None,
            kylver_toml_enabled: None,
            next_namespace_tag: 1,
            time_ms: 100,
            protocol_error: None,
            recorded_failure: None,
        };
        let primary = ConnectedLayerClient::connect(&mut app.display, 5)?;
        app.primary_client_id = Some(primary.base._server_client.id());
        app.primary = Some(primary);
        app.pump_all();
        Ok(app)
    }

    pub fn alloc_namespace_tag(&mut self) -> u32 {
        let tag = self.next_namespace_tag;
        self.next_namespace_tag = self.next_namespace_tag.saturating_add(1);
        tag
    }

    pub fn next_time_ms(&mut self) -> u32 {
        let t = self.time_ms;
        self.time_ms = self.time_ms.saturating_add(16);
        t
    }

    fn flush_clients(&self) {
        if let Some(ref cli) = self.primary {
            let _ = cli.base.conn.flush();
        }
        if let Some(ref cli) = self.secondary {
            let _ = cli.base.conn.flush();
        }
        if let Some(ref shell) = self.shell {
            let _ = shell.base.conn.flush();
        }
    }

    fn dispatch_clients_once(&mut self) {
        if let Some(ref mut cli) = self.primary {
            let b = &mut cli.base;
            let err = pump_client_once(&b.conn, &mut b.queue, &mut b.data);
            record_first_error(&mut self.protocol_error, err);
        }
        if let Some(ref mut cli) = self.secondary {
            let b = &mut cli.base;
            let err = pump_client_once(&b.conn, &mut b.queue, &mut b.data);
            record_first_error(&mut self.protocol_error, err);
        }
        if let Some(ref mut shell) = self.shell {
            let b = &mut shell.base;
            let err = pump_client_once(&b.conn, &mut b.queue, &mut b.data);
            record_first_error(&mut self.protocol_error, err);
        }
    }

    pub fn pump_all(&mut self) {
        if let Some(ref cli) = self.primary {
            self.primary_client_id = Some(cli.base._server_client.id());
        }
        if let Some(ref cli) = self.secondary {
            self.secondary_client_id = Some(cli.base._server_client.id());
        }
        for _ in 0..6 {
            self.flush_clients();
            pump_server_only(&mut self.display, &mut self.state);
            self.dispatch_clients_once();
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct LayerShellSnap {
    pub layer_surface_count: usize,
    pub mapped_count: usize,
    pub shell_connected: bool,
    pub shell_mode: String,
    pub primary_top_inset: i32,
    pub primary_bottom_inset: i32,
    pub overview_active: bool,
    pub has_fullscreen: bool,
}

pub struct LayerShellHost;

impl Host for LayerShellHost {
    type App = LocalBox<LayerShellApp>;
    type Action = LayerShellAction;
    type Reply = ();
    type Snap = LayerShellSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<LocalBox<LayerShellApp>, Failure> {
        LocalBox::new(LayerShellApp::open)
    }

    fn act(
        &self,
        app: &mut LocalBox<LayerShellApp>,
        action: LayerShellAction,
        _ctx: &HostCtx,
    ) -> Result<(), Failure> {
        app.exec(move |inner| actions::execute_action(inner, action))
    }

    fn observe(&self, app: &LocalBox<LayerShellApp>, _ctx: &HostCtx) -> Option<LayerShellSnap> {
        app.exec(|inner| {
            let primary = inner.state.primary_output().map(|o| o.id);
            let insets = primary
                .and_then(|id| inner.state.core.output(id))
                .map(|o| o.insets)
                .unwrap_or_default();
            let has_fullscreen =
                primary.is_some_and(|id| inner.state.core.has_fullscreen_on_output(id));
            Some(LayerShellSnap {
                layer_surface_count: inner.state.layer_shell.len(),
                mapped_count: inner.state.layer_shell.all_mapped_records().count(),
                shell_connected: inner.state.shell.is_connected(),
                shell_mode: format!("{:?}", inner.state.shell_ownership_mode),
                primary_top_inset: insets.top,
                primary_bottom_inset: insets.bottom,
                overview_active: inner.state.core.is_overview_active(),
                has_fullscreen,
            })
        })
    }
}

pub struct LayerShellTest;

impl Test for LayerShellTest {
    type State = ();
    type Action = LayerShellAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "wayland-layer-shell".to_owned(),
            description: Some(
                "zwlr_layer_shell_v1 (v1-v5) lifecycle, arrangement, exclusive zones, fullscreen suppression, focus arbitration, popups, multi-output removal, protocol errors, and configurable shell disabling"
                    .to_owned(),
            ),
            max_steps: Some(40),
            bug: None,
            services: None,
            hosts: vec!["layer".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("layer", LayerShellHost)
    }

    fn state(&self) {}

    fn choices(&self, w: &World<'_, ()>) -> Vec<Choice<LayerShellAction>> {
        let snap = w.app::<LocalBox<LayerShellApp>>("layer").exec(|app| {
            (
                app.primary.is_some(),
                app.primary.as_ref().map_or(0, |c| c.surfaces.len()),
                app.primary
                    .as_ref()
                    .map(|c| {
                        c.surfaces
                            .iter()
                            .map(|s| (s.initial_commit_sent, s.mapped, s.popup.is_some()))
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default(),
                app.primary.as_ref().is_some_and(|c| c.app_window.is_some()),
                app.secondary.is_some(),
                app.secondary.as_ref().map_or(0, |c| c.surfaces.len()),
                app.secondary
                    .as_ref()
                    .map(|c| {
                        c.surfaces
                            .iter()
                            .map(|s| (s.initial_commit_sent, s.mapped, s.popup.is_some()))
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default(),
                app.shell.is_some(),
                app.shell.as_ref().map_or(0, |s| s.panels.len()),
                app.second_output.is_some(),
                app.state.shell_ownership_mode != kylver_compositor::ShellOwnershipMode::Disabled,
            )
        });
        let (
            has_primary,
            n_primary,
            primary_flags,
            has_app,
            has_secondary,
            n_secondary,
            secondary_flags,
            has_shell,
            n_panels,
            has_second_output,
            shell_enabled,
        ) = snap;

        let mut out = Vec::new();
        if !has_primary {
            out.push(Choice::exact(LayerShellAction::ConnectPrimaryClient).weight(6));
        } else {
            out.push(Choice::exact(LayerShellAction::DisconnectPrimaryClient).weight(2));
            push_layer_creation_choices(&mut out, false, n_primary, has_second_output);
            push_layer_lifecycle_choices(&mut out, false, &primary_flags);
            if !has_app {
                out.push(Choice::exact(LayerShellAction::MapAppWindow).weight(4));
            } else {
                out.push(Choice::exact(LayerShellAction::ToggleAppFullscreen).weight(4));
                out.push(Choice::exact(LayerShellAction::DestroyAppWindow));
            }
        }
        if !has_secondary {
            out.push(Choice::exact(LayerShellAction::ConnectSecondaryClient).weight(2));
        } else {
            out.push(Choice::exact(LayerShellAction::DisconnectSecondaryClient).weight(2));
            push_layer_creation_choices(&mut out, true, n_secondary, has_second_output);
            push_layer_lifecycle_choices(&mut out, true, &secondary_flags);
        }
        if shell_enabled || has_shell {
            out.push(Choice::exact(LayerShellAction::ToggleShellClient).weight(2));
        }
        if has_shell {
            push_shell_panel_choices(&mut out, n_panels);
        }
        out.push(Choice::exact(LayerShellAction::ToggleSecondOutput).weight(2));
        out.push(Choice::exact(LayerShellAction::ResizePrimaryOutput {
            width: 1024,
            height: 600,
        }));
        out.push(Choice::exact(LayerShellAction::ResizePrimaryOutput {
            width: 1920,
            height: 1080,
        }));
        out.push(Choice::exact(LayerShellAction::ClickEmptySpace).weight(2));
        out.push(Choice::exact(LayerShellAction::ToggleOverview).weight(2));
        push_config_reload_choices(&mut out);
        push_probe_error_choices(&mut out);
        out
    }

    fn act(&self, w: &mut World<'_, ()>, action: LayerShellAction) -> Result<(), Failure> {
        w.send("layer", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        w.app::<LocalBox<LayerShellApp>>("layer")
            .exec(|app| invariants::check_invariants(app))
    }
}

fn push_layer_creation_choices(
    out: &mut Vec<Choice<LayerShellAction>>,
    secondary: bool,
    count: usize,
    has_second_output: bool,
) {
    if count >= 4 {
        return;
    }
    let presets = [
        (
            LayerLevelChoice::Top,
            AnchorPreset::TopStrip,
            0,
            36,
            36,
            ExclusiveEdgeChoice::Top,
            MarginsChoice::Zero,
            KbdModeChoice::None,
            OutputTarget::Primary,
        ),
        (
            LayerLevelChoice::Top,
            AnchorPreset::BottomStrip,
            0,
            48,
            48,
            ExclusiveEdgeChoice::Bottom,
            MarginsChoice::Uniform8,
            KbdModeChoice::OnDemand,
            OutputTarget::Focused,
        ),
        (
            LayerLevelChoice::Overlay,
            AnchorPreset::None,
            320,
            200,
            0,
            ExclusiveEdgeChoice::Unset,
            MarginsChoice::Zero,
            KbdModeChoice::Exclusive,
            OutputTarget::Focused,
        ),
        (
            LayerLevelChoice::Background,
            AnchorPreset::All,
            0,
            0,
            -1,
            ExclusiveEdgeChoice::Unset,
            MarginsChoice::Zero,
            KbdModeChoice::None,
            if has_second_output {
                OutputTarget::Secondary
            } else {
                OutputTarget::Primary
            },
        ),
        (
            LayerLevelChoice::Bottom,
            AnchorPreset::LeftStrip,
            64,
            0,
            64,
            ExclusiveEdgeChoice::Left,
            MarginsChoice::Asymmetric,
            KbdModeChoice::OnDemand,
            OutputTarget::Primary,
        ),
        (
            LayerLevelChoice::Top,
            AnchorPreset::Right,
            120,
            240,
            120,
            ExclusiveEdgeChoice::Right,
            MarginsChoice::NegativeTop,
            KbdModeChoice::Exclusive,
            if has_second_output {
                OutputTarget::Secondary
            } else {
                OutputTarget::Focused
            },
        ),
        (
            LayerLevelChoice::Overlay,
            AnchorPreset::TopLeft,
            240,
            80,
            40,
            ExclusiveEdgeChoice::Top,
            MarginsChoice::Asymmetric,
            KbdModeChoice::OnDemand,
            OutputTarget::Primary,
        ),
        (
            LayerLevelChoice::Bottom,
            AnchorPreset::StretchH,
            0,
            60,
            0,
            ExclusiveEdgeChoice::Unset,
            MarginsChoice::Zero,
            KbdModeChoice::None,
            OutputTarget::Primary,
        ),
        (
            LayerLevelChoice::Top,
            AnchorPreset::StretchV,
            80,
            0,
            0,
            ExclusiveEdgeChoice::Unset,
            MarginsChoice::Zero,
            KbdModeChoice::None,
            OutputTarget::Primary,
        ),
        (
            LayerLevelChoice::Background,
            AnchorPreset::All,
            0,
            0,
            -2,
            ExclusiveEdgeChoice::Unset,
            MarginsChoice::Zero,
            KbdModeChoice::None,
            OutputTarget::Primary,
        ),
        (
            LayerLevelChoice::Top,
            AnchorPreset::TopStrip,
            0,
            80,
            2000,
            ExclusiveEdgeChoice::Top,
            MarginsChoice::Zero,
            KbdModeChoice::None,
            OutputTarget::Primary,
        ),
    ];
    for (
        layer,
        anchor,
        desired_w,
        desired_h,
        exclusive_zone,
        exclusive_edge,
        margin,
        keyboard_mode,
        output_target,
    ) in presets
    {
        out.push(
            Choice::exact(LayerShellAction::CreateLayerSurface {
                secondary,
                layer,
                anchor,
                desired_w,
                desired_h,
                exclusive_zone,
                exclusive_edge,
                margin,
                keyboard_mode,
                output_target,
            })
            .weight(3),
        );
    }
}

fn push_layer_lifecycle_choices(
    out: &mut Vec<Choice<LayerShellAction>>,
    secondary: bool,
    flags: &[(bool, bool, bool)],
) {
    for (idx, &(initial_sent, mapped, has_popup)) in flags.iter().enumerate().take(3) {
        if !initial_sent {
            out.push(Choice::exact(LayerShellAction::InitialCommit { secondary, idx }).weight(7));
        } else if !mapped {
            out.push(
                Choice::exact(LayerShellAction::AckAndAttachBuffer { secondary, idx }).weight(7),
            );
        } else {
            out.push(
                Choice::exact(LayerShellAction::UnmapLayerSurface { secondary, idx }).weight(2),
            );
            out.push(
                Choice::exact(LayerShellAction::ClickMappedLayer { secondary, idx }).weight(3),
            );
            if !has_popup {
                out.push(
                    Choice::exact(LayerShellAction::CreateLayerPopup { secondary, idx }).weight(2),
                );
            } else {
                out.push(
                    Choice::exact(LayerShellAction::DestroyLayerPopup { secondary, idx }).weight(2),
                );
            }
        }
        out.push(
            Choice::exact(LayerShellAction::MutateLayerSurface {
                secondary,
                idx,
                layer: LayerLevelChoice::Overlay,
                anchor: AnchorPreset::Top,
                desired_w: 300,
                desired_h: 48,
                exclusive_zone: 48,
                exclusive_edge: ExclusiveEdgeChoice::Top,
                margin: MarginsChoice::Uniform8,
                keyboard_mode: KbdModeChoice::Exclusive,
            })
            .weight(2),
        );
        out.push(
            Choice::exact(LayerShellAction::MutateLayerSurface {
                secondary,
                idx,
                layer: LayerLevelChoice::Bottom,
                anchor: AnchorPreset::BottomStrip,
                desired_w: 0,
                desired_h: 36,
                exclusive_zone: 0,
                exclusive_edge: ExclusiveEdgeChoice::Unset,
                margin: MarginsChoice::Zero,
                keyboard_mode: KbdModeChoice::OnDemand,
            })
            .weight(2),
        );
        out.push(Choice::exact(LayerShellAction::MutateLayerSurface {
            secondary,
            idx,
            layer: LayerLevelChoice::Top,
            anchor: AnchorPreset::TopStrip,
            desired_w: 0,
            desired_h: 40,
            exclusive_zone: 40,
            exclusive_edge: ExclusiveEdgeChoice::Top,
            margin: MarginsChoice::NegativeTop,
            keyboard_mode: KbdModeChoice::None,
        }));
        out.push(
            Choice::exact(LayerShellAction::DestroyLayerSurface {
                secondary,
                idx,
                wl_surface_first: false,
            })
            .weight(2),
        );
        out.push(Choice::exact(LayerShellAction::DestroyLayerSurface {
            secondary,
            idx,
            wl_surface_first: true,
        }));
    }
}

fn push_shell_panel_choices(out: &mut Vec<Choice<LayerShellAction>>, n_panels: usize) {
    if n_panels < 3 {
        out.push(
            Choice::exact(LayerShellAction::CreateShellPanel {
                protected: false,
                exclusive_kbd: false,
                top_exclusive: true,
            })
            .weight(2),
        );
        out.push(
            Choice::exact(LayerShellAction::CreateShellPanel {
                protected: true,
                exclusive_kbd: true,
                top_exclusive: false,
            })
            .weight(2),
        );
        out.push(
            Choice::exact(LayerShellAction::CreateShellPanel {
                protected: false,
                exclusive_kbd: true,
                top_exclusive: false,
            })
            .weight(2),
        );
    }
    for idx in 0..n_panels.min(2) {
        out.push(Choice::exact(LayerShellAction::ToggleShellPanelVisible { idx }).weight(2));
        out.push(Choice::exact(LayerShellAction::DestroyShellPanel { idx }));
    }
}

fn push_config_reload_choices(out: &mut Vec<Choice<LayerShellAction>>) {
    for (shell_toml, kylver_toml) in [
        (Some(false), None),
        (Some(false), Some(true)),
        (Some(true), Some(false)),
        (None, Some(true)),
        (None, None),
    ] {
        out.push(Choice::exact(LayerShellAction::ReloadShellConfig {
            shell_toml_enabled: shell_toml,
            kylver_toml_enabled: kylver_toml,
        }));
    }
}

fn push_probe_error_choices(out: &mut Vec<Choice<LayerShellAction>>) {
    for kind in [
        ProbeErrorKind::ZeroWidthWithoutOppositeAnchors,
        ProbeErrorKind::InvalidAnchorBitmask,
        ProbeErrorKind::InvalidExclusiveEdgeNotInAnchor,
        ProbeErrorKind::BufferBeforeInitialConfigure,
        ProbeErrorKind::V3OnDemandKeyboard,
        ProbeErrorKind::InvalidLayerOnSetLayer,
        ProbeErrorKind::DuplicateRole,
        ProbeErrorKind::UnknownAckConfigureSerial,
    ] {
        out.push(Choice::exact(LayerShellAction::ProbeProtocolError { kind }));
    }
}
