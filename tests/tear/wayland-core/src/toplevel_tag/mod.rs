// SPDX-License-Identifier: MIT

mod actions;
mod client;
mod invariants;
mod probes;

use std::collections::HashMap;
use std::fs;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};

use kylver_compositor::security_context::SecurityContextHost;
use kylver_compositor::state::KylverState;
use kylver_core::rules::PlacementSource;
use kylver_core::{Size, WindowId};
use serde::{Deserialize, Serialize};
use smithay::reexports::wayland_server::Display;
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};
use tempfile::TempDir;

use self::client::{
    APP_GLOB, APP_PLAIN, APP_SETTINGS, APP_TAG, ConnectedTagClient, DescPreset, TagPreset,
    ToplevelHandle,
};
use kylver_tear_support::LocalBox;
use kylver_tear_support::wayland::{
    create_headless_display, pump_client_once, pump_server_only, record_first_error,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ClientKind {
    Regular,
    External,
    Sandboxed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum WindowSlot {
    Main,
    Peer,
    TagApp,
    GlobApp,
    Settings,
    External,
    Sandboxed,
}

impl WindowSlot {
    pub const ALL: [Self; 7] = [
        Self::Main,
        Self::Peer,
        Self::TagApp,
        Self::GlobApp,
        Self::Settings,
        Self::External,
        Self::Sandboxed,
    ];

    pub const fn client(self) -> ClientKind {
        match self {
            Self::External => ClientKind::External,
            Self::Sandboxed => ClientKind::Sandboxed,
            _ => ClientKind::Regular,
        }
    }

    pub const fn app_id(self) -> &'static str {
        match self {
            Self::Main | Self::Peer | Self::External | Self::Sandboxed => APP_PLAIN,
            Self::TagApp => APP_TAG,
            Self::GlobApp => APP_GLOB,
            Self::Settings => APP_SETTINGS,
        }
    }

    pub const fn title(self) -> &'static str {
        match self {
            Self::Main => "Tear Main",
            Self::Peer => "Tear Peer",
            Self::TagApp => "Tear TagApp",
            Self::GlobApp => "Tear GlobApp",
            Self::Settings => "Tear Settings",
            Self::External => "Tear External",
            Self::Sandboxed => "Tear Sandboxed",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TagProbeKind {
    PreCommitAndPostMapTagDescIndependence,
    ManagerDestroyPreservesMetadataAndRebindWorks,
    PreCommitInitialConfigureRules,
    PostMapFloatingTransitionsAndInitialSize,
    DescriptionOnlyIsPlacementNoop,
    NoOpTrimmedTagDoesNotChurn,
    ModalDialogGuarded,
    UserOverrideAndSessionRestoreGuards,
    StashedFullscreenMaximizedGuards,
    SetTagOnDestroyedSurfaceIgnored,
    RapidRequestBurstBeforeAndAfterCommit,
    SetTagThenImmediateDestroyInSameFlush,
    SandboxedSecurityContextEndToEnd,
    SharedTagMultiClientIsolationAndDisconnect,
    InitialMaximizeReconcileOnPendingTag,
    LockOverviewGrabGuards,
    EndGrabDetachAndFloatingLayoutOverride,
    RuleKeyingAndFloatCenteredUpdate,
    RawSanitizationRejectsBeforeTrimAndBidi,
    EmptyPlacementDoesNotShadowRule,
    PendingFloatToTiledInitialMaximizeReconcile,
    RuleIdNoneForSessionRestoreAndModal,
}

impl TagProbeKind {
    pub const ALL: [Self; 22] = [
        Self::PreCommitAndPostMapTagDescIndependence,
        Self::ManagerDestroyPreservesMetadataAndRebindWorks,
        Self::PreCommitInitialConfigureRules,
        Self::PostMapFloatingTransitionsAndInitialSize,
        Self::DescriptionOnlyIsPlacementNoop,
        Self::NoOpTrimmedTagDoesNotChurn,
        Self::ModalDialogGuarded,
        Self::UserOverrideAndSessionRestoreGuards,
        Self::StashedFullscreenMaximizedGuards,
        Self::SetTagOnDestroyedSurfaceIgnored,
        Self::RapidRequestBurstBeforeAndAfterCommit,
        Self::SetTagThenImmediateDestroyInSameFlush,
        Self::SandboxedSecurityContextEndToEnd,
        Self::SharedTagMultiClientIsolationAndDisconnect,
        Self::InitialMaximizeReconcileOnPendingTag,
        Self::LockOverviewGrabGuards,
        Self::EndGrabDetachAndFloatingLayoutOverride,
        Self::RuleKeyingAndFloatCenteredUpdate,
        Self::RawSanitizationRejectsBeforeTrimAndBidi,
        Self::EmptyPlacementDoesNotShadowRule,
        Self::PendingFloatToTiledInitialMaximizeReconcile,
        Self::RuleIdNoneForSessionRestoreAndModal,
    ];
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ToplevelTagAction {
    ConnectClient {
        client: ClientKind,
    },
    DisconnectClient {
        client: ClientKind,
    },
    DestroyAndRebindManager {
        client: ClientKind,
    },
    CreatePreCommit {
        slot: WindowSlot,
        tag: Option<TagPreset>,
        desc: Option<DescPreset>,
        map_now: bool,
    },
    MapPending {
        slot: WindowSlot,
    },
    SetTag {
        slot: WindowSlot,
        tag: TagPreset,
    },
    SetDescription {
        slot: WindowSlot,
        desc: DescPreset,
    },
    ToggleFloating {
        slot: WindowSlot,
    },
    BeginMove {
        slot: WindowSlot,
    },
    BeginResize {
        slot: WindowSlot,
    },
    SetSessionRestore {
        slot: WindowSlot,
    },
    ToggleFullscreen {
        slot: WindowSlot,
    },
    ToggleMaximized {
        slot: WindowSlot,
    },
    ToggleStashed {
        slot: WindowSlot,
    },
    ToggleModal {
        slot: WindowSlot,
    },
    UnmapAndRemap {
        slot: WindowSlot,
        new_tag: Option<TagPreset>,
    },
    DestroyToplevel {
        slot: WindowSlot,
    },
    Probe {
        kind: TagProbeKind,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExpectedRuleOutcome {
    pub floating: bool,
    pub centered: bool,
    pub initial_size: Option<(u32, u32)>,
    pub source: PlacementSource,
    pub rule_id: Option<&'static str>,
    pub opacity_x100: Option<u32>,
}

pub struct SlotEntry {
    pub handle: ToplevelHandle,
    pub win_id: Option<WindowId>,
    pub expected_tag: Option<String>,
    pub expected_desc: Option<String>,
    pub mapped: bool,
    pub floating: bool,
    pub fullscreen: bool,
    pub maximized: bool,
    pub stashed: bool,
    pub modal: bool,
    pub source: PlacementSource,
    pub active_rule_id: Option<&'static str>,
    pub user_moved_or_resized: bool,
    pub expected_rule_size: Option<(u32, u32)>,
    pub expected_centered: Option<bool>,
}

pub struct ToplevelTagApp {
    pub tmp: TempDir,
    pub display: Display<KylverState>,
    pub state: KylverState,
    pub sec_host: SecurityContextHost,
    pub sandbox_listener: Option<(PathBuf, UnixStream)>,
    pub next_listener_seq: u32,
    pub regular: Option<ConnectedTagClient>,
    pub external: Option<ConnectedTagClient>,
    pub sandboxed: Option<ConnectedTagClient>,
    pub slots: HashMap<WindowSlot, SlotEntry>,
    pub retired_window_ids: Vec<WindowId>,
    pub protocol_error: Option<String>,
    pub recorded_failure: Option<Failure>,
}

fn repo_rules_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../rules")
}

fn write_user_rules(dir: &Path) -> Result<(), Failure> {
    let files: [(&str, &str); 9] = [
        (
            "default-tag-app.toml",
            r#"
[rule]
id = "default-tag-app"
priority = -100

[match]
app_id = { mode = "exact", value = "org.tear.TagApp" }

[placement]
floating = true
centered = true
initial_size = [640, 420]
"#,
        ),
        (
            "tag-glob-any.toml",
            r#"
[rule]
id = "tag-glob-any"
priority = 0

[match]
app_id = { mode = "exact", value = "org.tear.GlobApp" }
tag = { mode = "glob", value = "*" }

[placement]
floating = true
centered = true
initial_size = [480, 320]
"#,
        ),
        (
            "tag-pip.toml",
            r#"
[rule]
id = "tag-pip"
priority = 0

[match]
tag = { mode = "exact", value = "pip" }

[placement]
floating = true
centered = true
initial_size = [420, 260]

[transparency]
mode = "compositor"
opacity = 0.75
"#,
        ),
        (
            "tag-panel.toml",
            r#"
[rule]
id = "tag-panel"
priority = 0

[match]
tag = { mode = "exact", value = "panel" }

[placement]
floating = true
centered = false
initial_size = [360, 240]

[transparency]
mode = "compositor"
opacity = 0.85
"#,
        ),
        (
            "tag-float-nosize.toml",
            r#"
[rule]
id = "tag-float-nosize"
priority = 0

[match]
tag = { mode = "exact", value = "float-nosize" }

[placement]
floating = true
centered = true
"#,
        ),
        (
            "tag-tiled.toml",
            r#"
[rule]
id = "tag-tiled"
priority = 0

[match]
tag = { mode = "exact", value = "tiled" }

[placement]
floating = false

[transparency]
mode = "compositor"
opacity = 0.90
"#,
        ),
        (
            "tag-app-pip.toml",
            r#"
[rule]
id = "tag-app-pip"
priority = 0

[match]
app_id = { mode = "exact", value = "org.tear.TagApp" }
tag = { mode = "exact", value = "pip" }

[placement]
floating = true
centered = false
initial_size = [520, 300]

[transparency]
mode = "compositor"
opacity = 0.65
"#,
        ),
        (
            "tag-settings-inline.toml",
            r#"
[rule]
id = "tag-settings-inline"
priority = -200

[match]
app_id = { mode = "exact", value = "org.kylver.Settings" }
tag = { mode = "exact", value = "inline" }

[placement]
floating = false
"#,
        ),
        (
            "tag-tool-glob.toml",
            r#"
[rule]
id = "tag-tool-glob"
priority = 0

[match]
tag = { mode = "glob", value = "tool-*" }

[placement]
floating = true
centered = true
initial_size = [300, 220]
"#,
        ),
    ];
    for (name, body) in files {
        fs::write(dir.join(name), body.trim_start())
            .map_err(|e| Failure::assert("write-rule", format!("write {name}: {e}")))?;
    }
    Ok(())
}

pub fn expected_rule_for(app_id: &str, tag: Option<&str>) -> ExpectedRuleOutcome {
    let t = tag.unwrap_or("");
    if app_id == APP_TAG && t == "pip" {
        return ExpectedRuleOutcome {
            floating: true,
            centered: false,
            initial_size: Some((520, 300)),
            source: PlacementSource::TagRule,
            rule_id: Some("tag-app-pip"),
            opacity_x100: Some(65),
        };
    }
    if app_id == APP_SETTINGS && t == "inline" {
        return ExpectedRuleOutcome {
            floating: false,
            centered: false,
            initial_size: None,
            source: PlacementSource::TagRule,
            rule_id: Some("tag-settings-inline"),
            opacity_x100: None,
        };
    }
    match t {
        "pip" => ExpectedRuleOutcome {
            floating: true,
            centered: true,
            initial_size: Some((420, 260)),
            source: PlacementSource::TagRule,
            rule_id: Some("tag-pip"),
            opacity_x100: Some(75),
        },
        "panel" => ExpectedRuleOutcome {
            floating: true,
            centered: false,
            initial_size: Some((360, 240)),
            source: PlacementSource::TagRule,
            rule_id: Some("tag-panel"),
            opacity_x100: Some(85),
        },
        "float-nosize" => ExpectedRuleOutcome {
            floating: true,
            centered: true,
            initial_size: None,
            source: PlacementSource::TagRule,
            rule_id: Some("tag-float-nosize"),
            opacity_x100: None,
        },
        "tiled" => ExpectedRuleOutcome {
            floating: false,
            centered: false,
            initial_size: None,
            source: PlacementSource::TagRule,
            rule_id: Some("tag-tiled"),
            opacity_x100: Some(90),
        },
        _ if app_id == APP_GLOB && !t.is_empty() => ExpectedRuleOutcome {
            floating: true,
            centered: true,
            initial_size: Some((480, 320)),
            source: PlacementSource::TagRule,
            rule_id: Some("tag-glob-any"),
            opacity_x100: None,
        },
        _ if t.starts_with("tool-") => ExpectedRuleOutcome {
            floating: true,
            centered: true,
            initial_size: Some((300, 220)),
            source: PlacementSource::TagRule,
            rule_id: Some("tag-tool-glob"),
            opacity_x100: None,
        },
        _ if app_id == APP_TAG => ExpectedRuleOutcome {
            floating: true,
            centered: true,
            initial_size: Some((640, 420)),
            source: PlacementSource::Rule,
            rule_id: Some("default-tag-app"),
            opacity_x100: None,
        },
        _ if app_id == APP_SETTINGS => ExpectedRuleOutcome {
            floating: true,
            centered: true,
            initial_size: Some((1200, 760)),
            source: PlacementSource::Rule,
            rule_id: Some("kylver-settings"),
            opacity_x100: None,
        },
        _ => ExpectedRuleOutcome {
            floating: false,
            centered: false,
            initial_size: None,
            source: PlacementSource::Default,
            rule_id: None,
            opacity_x100: None,
        },
    }
}

pub fn expected_opacity_for(app_id: &str, tag: Option<&str>) -> Option<u32> {
    match (app_id, tag.unwrap_or("")) {
        (APP_TAG, "pip") => Some(65),
        (_, "pip") => Some(75),
        (_, "panel") => Some(85),
        (_, "tiled") => Some(90),
        _ => None,
    }
}

impl ToplevelTagApp {
    fn open() -> Result<Self, Failure> {
        let tmp = TempDir::new()
            .map_err(|e| Failure::assert("tempdir", format!("TempDir::new failed: {e}")))?;
        let rules_dir = tmp.path().join("rules");
        fs::create_dir_all(&rules_dir)
            .map_err(|e| Failure::assert("rules-mkdir", format!("create_dir_all: {e}")))?;
        write_user_rules(&rules_dir)?;

        let (mut display, mut state) =
            create_headless_display("tear-toplevel-tag", Size::new(1600, 900))?;
        state.reload_rules_from_dirs(
            vec![repo_rules_dir(), rules_dir.clone()],
            Some(rules_dir.clone()),
        );
        if !state.rules_store.last_errors().is_empty() {
            return Err(Failure::assert(
                "rules-load-errors",
                format!(
                    "unexpected rule load errors: {:?}",
                    state.rules_store.last_errors()
                ),
            ));
        }

        let sec_host = SecurityContextHost::new()
            .map_err(|e| Failure::assert("sec-host", format!("SecurityContextHost::new: {e}")))?;
        let regular = ConnectedTagClient::connect_pair(&mut display)?;

        let mut app = Self {
            tmp,
            display,
            state,
            sec_host,
            sandbox_listener: None,
            next_listener_seq: 0,
            regular: Some(regular),
            external: None,
            sandboxed: None,
            slots: HashMap::new(),
            retired_window_ids: Vec::new(),
            protocol_error: None,
            recorded_failure: None,
        };
        app.pump_all();
        Ok(app)
    }

    pub fn client_mut(&mut self, kind: ClientKind) -> Option<&mut ConnectedTagClient> {
        match kind {
            ClientKind::Regular => self.regular.as_mut(),
            ClientKind::External => self.external.as_mut(),
            ClientKind::Sandboxed => self.sandboxed.as_mut(),
        }
    }

    pub fn client_connected(&self, kind: ClientKind) -> bool {
        match kind {
            ClientKind::Regular => self.regular.is_some(),
            ClientKind::External => self.external.is_some(),
            ClientKind::Sandboxed => self.sandboxed.is_some(),
        }
    }

    pub fn pump_all(&mut self) {
        let dh = self.display.handle();
        for _ in 0..8 {
            for cli in [
                self.regular.as_ref(),
                self.external.as_ref(),
                self.sandboxed.as_ref(),
            ]
            .into_iter()
            .flatten()
            {
                let _ = cli.conn.flush();
            }
            self.sec_host.poll(&mut self.state, &dh);
            pump_server_only(&mut self.display, &mut self.state);
            self.sec_host.poll(&mut self.state, &dh);
            for cli in [
                self.regular.as_mut(),
                self.external.as_mut(),
                self.sandboxed.as_mut(),
            ]
            .into_iter()
            .flatten()
            {
                let err = pump_client_once(&cli.conn, &mut cli.queue, &mut cli.data);
                record_first_error(&mut self.protocol_error, err);
            }
        }
    }
}

impl Drop for ToplevelTagApp {
    fn drop(&mut self) {
        let slots: Vec<WindowSlot> = self.slots.keys().copied().collect();
        for slot in slots {
            if let Some(entry) = self.slots.remove(&slot)
                && let Some(cli) = self.client_mut(slot.client())
            {
                entry.handle.destroy_all(&mut cli.data);
            }
        }
        self.pump_all();
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToplevelTagSnap {
    pub window_count: usize,
    pub regular_connected: bool,
    pub external_connected: bool,
    pub sandboxed_connected: bool,
    pub tagged_windows: usize,
}

struct ToplevelTagHost;

impl Host for ToplevelTagHost {
    type App = LocalBox<ToplevelTagApp>;
    type Action = ToplevelTagAction;
    type Reply = ();
    type Snap = ToplevelTagSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<Self::App, Failure> {
        LocalBox::new(ToplevelTagApp::open)
    }

    fn act(
        &self,
        app: &mut Self::App,
        action: ToplevelTagAction,
        _ctx: &HostCtx,
    ) -> Result<(), Failure> {
        app.exec(move |inner| actions::apply_action(inner, action))
    }

    fn observe(&self, app: &LocalBox<ToplevelTagApp>, _ctx: &HostCtx) -> Option<ToplevelTagSnap> {
        app.exec(|inner| {
            let order = inner.state.core.window_order();
            let tagged_windows = order
                .iter()
                .filter(|&&id| !inner.state.toplevel_tag.window_tag(id).is_empty())
                .count();
            Some(ToplevelTagSnap {
                window_count: order.len(),
                regular_connected: inner.regular.is_some(),
                external_connected: inner.external.is_some(),
                sandboxed_connected: inner.sandboxed.is_some(),
                tagged_windows,
            })
        })
    }
}

pub struct ToplevelTagTest;

impl Test for ToplevelTagTest {
    type State = ();
    type Action = ToplevelTagAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "wayland-toplevel-tag".to_owned(),
            description: Some(
                "xdg-toplevel-tag-v1 global visibility, tag/description independence, sanitization, rule specificity & dynamic re-evaluation, UserOverride/SessionRestore/mode guards, lifecycle cleanup, IPC WindowSummary JSON, and wire probes"
                    .to_owned(),
            ),
            max_steps: Some(60),
            bug: None,
            services: None,
            hosts: vec!["toplevel_tag".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("toplevel_tag", ToplevelTagHost)
    }

    fn state(&self) {}

    fn choices(&self, w: &World<'_, ()>) -> Vec<Choice<ToplevelTagAction>> {
        let (reg, ext, sbx, slot_states) =
            w.app::<LocalBox<ToplevelTagApp>>("toplevel_tag")
                .exec(|app| {
                    let states: Vec<(WindowSlot, bool)> =
                        app.slots.iter().map(|(&s, e)| (s, e.mapped)).collect();
                    (
                        app.regular.is_some(),
                        app.external.is_some(),
                        app.sandboxed.is_some(),
                        states,
                    )
                });
        let mut out = Vec::new();
        if !reg {
            out.push(
                Choice::exact(ToplevelTagAction::ConnectClient {
                    client: ClientKind::Regular,
                })
                .weight(6),
            );
        }
        if !ext {
            out.push(
                Choice::exact(ToplevelTagAction::ConnectClient {
                    client: ClientKind::External,
                })
                .weight(3),
            );
        }
        if reg && !sbx {
            out.push(
                Choice::exact(ToplevelTagAction::ConnectClient {
                    client: ClientKind::Sandboxed,
                })
                .weight(3),
            );
        }
        if ext {
            out.push(
                Choice::exact(ToplevelTagAction::DisconnectClient {
                    client: ClientKind::External,
                })
                .weight(1),
            );
        }
        if sbx {
            out.push(
                Choice::exact(ToplevelTagAction::DisconnectClient {
                    client: ClientKind::Sandboxed,
                })
                .weight(1),
            );
        }
        if reg {
            out.push(
                Choice::exact(ToplevelTagAction::DestroyAndRebindManager {
                    client: ClientKind::Regular,
                })
                .weight(2),
            );
        }
        if sbx {
            out.push(
                Choice::exact(ToplevelTagAction::DestroyAndRebindManager {
                    client: ClientKind::Sandboxed,
                })
                .weight(1),
            );
        }

        for slot in WindowSlot::ALL {
            let connected = match slot.client() {
                ClientKind::Regular => reg,
                ClientKind::External => ext,
                ClientKind::Sandboxed => sbx,
            };
            if !connected {
                continue;
            }
            if let Some((_, mapped)) = slot_states.iter().copied().find(|(s, _)| *s == slot) {
                if !mapped {
                    out.push(Choice::exact(ToplevelTagAction::MapPending { slot }).weight(6));
                }
                for tag in TagPreset::ALL {
                    out.push(Choice::exact(ToplevelTagAction::SetTag { slot, tag }).weight(2));
                }
                for desc in DescPreset::ALL {
                    out.push(
                        Choice::exact(ToplevelTagAction::SetDescription { slot, desc }).weight(1),
                    );
                }
                if mapped {
                    out.push(Choice::exact(ToplevelTagAction::ToggleFloating { slot }).weight(2));
                    out.push(Choice::exact(ToplevelTagAction::BeginMove { slot }).weight(2));
                    out.push(Choice::exact(ToplevelTagAction::BeginResize { slot }).weight(2));
                    out.push(
                        Choice::exact(ToplevelTagAction::SetSessionRestore { slot }).weight(1),
                    );
                    out.push(Choice::exact(ToplevelTagAction::ToggleFullscreen { slot }).weight(1));
                    out.push(Choice::exact(ToplevelTagAction::ToggleMaximized { slot }).weight(1));
                    out.push(Choice::exact(ToplevelTagAction::ToggleStashed { slot }).weight(1));
                    out.push(Choice::exact(ToplevelTagAction::ToggleModal { slot }).weight(1));
                    out.push(
                        Choice::exact(ToplevelTagAction::UnmapAndRemap {
                            slot,
                            new_tag: None,
                        })
                        .weight(1),
                    );
                    out.push(
                        Choice::exact(ToplevelTagAction::UnmapAndRemap {
                            slot,
                            new_tag: Some(TagPreset::Panel),
                        })
                        .weight(1),
                    );
                }
                out.push(Choice::exact(ToplevelTagAction::DestroyToplevel { slot }).weight(1));
            } else {
                for (tag, desc, map_now) in [
                    (None, None, true),
                    (Some(TagPreset::Pip), Some(DescPreset::Simple), true),
                    (Some(TagPreset::Panel), None, false),
                    (Some(TagPreset::SettingsInline), None, true),
                    (Some(TagPreset::ToolGlob), Some(DescPreset::Unicode), true),
                ] {
                    out.push(
                        Choice::exact(ToplevelTagAction::CreatePreCommit {
                            slot,
                            tag,
                            desc,
                            map_now,
                        })
                        .weight(3),
                    );
                }
            }
        }

        for kind in TagProbeKind::ALL {
            out.push(Choice::exact(ToplevelTagAction::Probe { kind }).weight(2));
        }
        out
    }

    fn act(&self, w: &mut World<'_, ()>, action: ToplevelTagAction) -> Result<(), Failure> {
        w.send("toplevel_tag", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        w.app::<LocalBox<ToplevelTagApp>>("toplevel_tag")
            .exec(invariants::check_invariants)
    }
}
