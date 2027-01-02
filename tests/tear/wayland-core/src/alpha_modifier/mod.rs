// SPDX-License-Identifier: MIT

mod actions;
mod client;
mod invariants;
mod probes;

use std::fs;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;

use kylver_compositor::security_context::SecurityContextHost;
use kylver_compositor::state::KylverState;
use kylver_core::Size;
use serde::{Deserialize, Serialize};
use smithay::reexports::wayland_server::Display;
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};
use tempfile::TempDir;

use self::client::{ConnectedAlphaClient, FactorPreset};
use kylver_tear_support::LocalBox;
use kylver_tear_support::wayland::{
    create_headless_display, pump_client_once, pump_server_only, record_first_error,
};

pub const ALPHA_APP_ID: &str = "alpha-mod-app";
pub const SBX_ALPHA_APP_ID: &str = "sbx-alpha-app";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SurfaceTarget {
    RegularToplevel,
    RegularPopup,
    RegularLayer,
    RegularSyncSub,
    RegularBare,
    SandboxedToplevel,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RuleMode {
    None,
    CompositorOpaque,
    CompositorTranslucent,
    Native,
    CompositorOpaqueFullscreenExempt,
    CompositorTranslucentFullscreenExempt,
}

impl RuleMode {
    pub const ALL: [Self; 6] = [
        Self::None,
        Self::CompositorOpaque,
        Self::CompositorTranslucent,
        Self::Native,
        Self::CompositorOpaqueFullscreenExempt,
        Self::CompositorTranslucentFullscreenExempt,
    ];
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AlphaProbeKind {
    AlreadyConstructed,
    AlreadyConstructedCrossManager,
    NoSurfaceOnSetMultiplier,
    InertDestroyAfterSurfaceDestroy,
    ManagerDestroyKeepsObjectAlive,
    DestroyResetAndRecreateWithoutSet,
    DestroyAndRecreateStaleSafety,
    SilentDestroyOnDisconnectAfterSurfaceDestroy,
    LayerTreeBlockerOpacityIgnoresUnmappedSubsurface,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum AlphaModifierAction {
    ConnectRegular,
    DisconnectRegular,
    ConnectSandboxed,
    DisconnectSandboxed,
    BindExtraManager {
        sandboxed: bool,
    },
    DestroyExtraManager {
        sandboxed: bool,
    },
    SetOpacityRule {
        mode: RuleMode,
    },
    EnsureToplevel {
        sandboxed: bool,
    },
    DestroyToplevel {
        sandboxed: bool,
    },
    ToggleToplevelFullscreen,
    ToggleToplevelFocus,
    EnsurePopup,
    DestroyPopup,
    EnsureLayer {
        overlay: bool,
    },
    DestroyLayer,
    EnsureSyncSub {
        mapped: bool,
    },
    DestroySyncSub,
    ToggleSubsurfaceSync,
    SetSubsurfaceMapped {
        mapped: bool,
    },
    EnsureBare,
    DestroyBare,
    GetAlphaSurface {
        target: SurfaceTarget,
        use_extra_mgr: bool,
    },
    SetMultiplier {
        target: SurfaceTarget,
        preset: FactorPreset,
    },
    CommitSurface {
        target: SurfaceTarget,
    },
    DestroyAlpha {
        target: SurfaceTarget,
    },
    DestroyAndRecreateAlpha {
        target: SurfaceTarget,
        preset: FactorPreset,
    },
    Probe {
        kind: AlphaProbeKind,
    },
}

pub struct AlphaModifierApp {
    pub tmp: TempDir,
    pub rules_dir: PathBuf,
    pub display: Display<KylverState>,
    pub state: KylverState,
    pub sec_host: SecurityContextHost,
    pub sandbox_listener: Option<(PathBuf, UnixStream)>,
    pub next_listener_seq: u32,
    pub regular: Option<ConnectedAlphaClient>,
    pub sandboxed: Option<ConnectedAlphaClient>,
    pub rule_mode: RuleMode,
    pub regular_toplevel_fullscreen: bool,
    pub regular_toplevel_focused: bool,
    pub expect_regular_window_count: usize,
    pub expect_sandboxed_window_count: usize,
    pub expect_layer_count: usize,
    pub protocol_error: Option<String>,
    pub recorded_failure: Option<Failure>,
}

impl AlphaModifierApp {
    fn open() -> Result<Self, Failure> {
        let tmp = tempfile::tempdir()
            .map_err(|e| Failure::assert("tempdir", format!("tempdir failed: {e}")))?;
        let rules_dir = tmp.path().join("rules");
        fs::create_dir_all(&rules_dir)
            .map_err(|e| Failure::assert("mkdir-rules", format!("mkdir rules: {e}")))?;

        let (display, mut state) =
            create_headless_display("tear-alpha-modifier", Size::new(1280, 720))?;
        state.reload_rules_from_dirs(vec![rules_dir.clone()], None);

        let sec_host = SecurityContextHost::new()
            .map_err(|e| Failure::assert("sec-host", format!("SecurityContextHost::new: {e}")))?;

        let mut app = Self {
            tmp,
            rules_dir,
            display,
            state,
            sec_host,
            sandbox_listener: None,
            next_listener_seq: 1,
            regular: None,
            sandboxed: None,
            rule_mode: RuleMode::None,
            regular_toplevel_fullscreen: false,
            regular_toplevel_focused: false,
            expect_regular_window_count: 0,
            expect_sandboxed_window_count: 0,
            expect_layer_count: 0,
            protocol_error: None,
            recorded_failure: None,
        };

        let regular = ConnectedAlphaClient::connect_pair(&mut app.display)?;
        app.regular = Some(regular);
        app.pump_all();
        Ok(app)
    }

    pub fn pump_all(&mut self) {
        let dh = self.display.handle();
        for _ in 0..8 {
            if let Some(ref cli) = self.regular {
                let _ = cli.conn.flush();
            }
            if let Some(ref cli) = self.sandboxed {
                let _ = cli.conn.flush();
            }
            self.sec_host.poll(&mut self.state, &dh);
            pump_server_only(&mut self.display, &mut self.state);
            self.sec_host.poll(&mut self.state, &dh);
            if let Some(ref mut cli) = self.regular {
                let err = pump_client_once(&cli.conn, &mut cli.queue, &mut cli.data);
                record_first_error(&mut self.protocol_error, err);
            }
            if let Some(ref mut cli) = self.sandboxed {
                let err = pump_client_once(&cli.conn, &mut cli.queue, &mut cli.data);
                record_first_error(&mut self.protocol_error, err);
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AlphaModifierSnap {
    pub regular_connected: bool,
    pub sandboxed_connected: bool,
    pub rule_mode: RuleMode,
    pub regular_windows: usize,
    pub sandboxed_windows: usize,
    pub layer_surfaces: usize,
}

struct AlphaModifierHost;

impl Host for AlphaModifierHost {
    type App = LocalBox<AlphaModifierApp>;
    type Action = AlphaModifierAction;
    type Reply = ();
    type Snap = AlphaModifierSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<Self::App, Failure> {
        LocalBox::new(AlphaModifierApp::open)
    }

    fn act(
        &self,
        app: &mut Self::App,
        action: AlphaModifierAction,
        _ctx: &HostCtx,
    ) -> Result<(), Failure> {
        app.exec(move |inner| actions::apply_action(inner, action))
    }

    fn observe(
        &self,
        app: &LocalBox<AlphaModifierApp>,
        _ctx: &HostCtx,
    ) -> Option<AlphaModifierSnap> {
        app.exec(|inner| {
            Some(AlphaModifierSnap {
                regular_connected: inner.regular.is_some(),
                sandboxed_connected: inner.sandboxed.is_some(),
                rule_mode: inner.rule_mode,
                regular_windows: usize::from(
                    inner.state.find_window_by_app_id(ALPHA_APP_ID).is_some(),
                ),
                sandboxed_windows: usize::from(
                    inner
                        .state
                        .find_window_by_app_id(SBX_ALPHA_APP_ID)
                        .is_some(),
                ),
                layer_surfaces: inner.state.layer_shell.len(),
            })
        })
    }
}

pub struct AlphaModifierTest;

impl Test for AlphaModifierTest {
    type State = ();
    type Action = AlphaModifierAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "wayland-alpha-modifier".to_owned(),
            description: Some(
                "wp-alpha-modifier-v1 wire protocol, sandbox visibility, protocol error probes, double-buffered commits, synchronized subsurfaces, compositor opacity rule precedence, and direct-scanout gating"
                    .to_owned(),
            ),
            max_steps: Some(40),
            bug: None,
            services: None,
            hosts: vec!["alpha_mod".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("alpha_mod", AlphaModifierHost)
    }

    fn state(&self) {}

    fn choices(&self, w: &World<'_, ()>) -> Vec<Choice<AlphaModifierAction>> {
        let (reg_flags, sbx_flags) = w
            .app::<LocalBox<AlphaModifierApp>>("alpha_mod")
            .exec(|app| {
                let reg_flags = app.regular.as_ref().map(|c| RegularSurfaceFlags {
                    has_extra: !c.extra_mgrs.is_empty(),
                    tl: c.toplevel.as_ref().map(|t| t.model.has_modifier),
                    popup: c.popup.as_ref().map(|p| p.model.has_modifier),
                    layer: c.layer.as_ref().map(|l| l.model.has_modifier),
                    sub: c.subsurface.as_ref().map(|s| SubFlags {
                        has_modifier: s.model.has_modifier,
                        clean: s.model.queued_commits.is_empty(),
                        pending_mapped: s.model.pending_mapped,
                    }),
                    bare: c.bare.as_ref().map(|b| b.model.has_modifier),
                });
                let sbx_flags = app.sandboxed.as_ref().map(|c| {
                    (
                        !c.extra_mgrs.is_empty(),
                        c.toplevel.as_ref().map(|t| t.model.has_modifier),
                    )
                });
                (reg_flags, sbx_flags)
            });
        let mut out = Vec::new();
        push_client_choices(&mut out, reg_flags, sbx_flags);
        if let Some(flags) = reg_flags {
            push_regular_surface_choices(&mut out, flags);
        }
        if let Some((has_extra, tl)) = sbx_flags {
            push_sandboxed_surface_choices(&mut out, has_extra, tl);
        }
        push_rule_and_probe_choices(&mut out);
        out
    }

    fn act(&self, w: &mut World<'_, ()>, action: AlphaModifierAction) -> Result<(), Failure> {
        w.send("alpha_mod", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        w.app::<LocalBox<AlphaModifierApp>>("alpha_mod")
            .exec(invariants::check_invariants)
    }
}

#[derive(Clone, Copy)]
struct SubFlags {
    has_modifier: bool,
    clean: bool,
    pending_mapped: bool,
}

#[derive(Clone, Copy)]
struct RegularSurfaceFlags {
    has_extra: bool,
    tl: Option<bool>,
    popup: Option<bool>,
    layer: Option<bool>,
    sub: Option<SubFlags>,
    bare: Option<bool>,
}

fn push_client_choices(
    out: &mut Vec<Choice<AlphaModifierAction>>,
    reg_flags: Option<RegularSurfaceFlags>,
    sbx_flags: Option<(bool, Option<bool>)>,
) {
    if reg_flags.is_none() {
        out.push(Choice::exact(AlphaModifierAction::ConnectRegular).weight(6));
    } else {
        out.push(Choice::exact(AlphaModifierAction::DisconnectRegular));
        if reg_flags.is_some_and(|r| !r.has_extra) {
            out.push(
                Choice::exact(AlphaModifierAction::BindExtraManager { sandboxed: false }).weight(2),
            );
        } else {
            out.push(Choice::exact(AlphaModifierAction::DestroyExtraManager {
                sandboxed: false,
            }));
        }
    }
    if sbx_flags.is_none() {
        out.push(Choice::exact(AlphaModifierAction::ConnectSandboxed).weight(3));
    } else {
        out.push(Choice::exact(AlphaModifierAction::DisconnectSandboxed));
        if sbx_flags.is_some_and(|s| !s.0) {
            out.push(Choice::exact(AlphaModifierAction::BindExtraManager {
                sandboxed: true,
            }));
        } else {
            out.push(Choice::exact(AlphaModifierAction::DestroyExtraManager {
                sandboxed: true,
            }));
        }
    }
}

fn push_target_ops(
    out: &mut Vec<Choice<AlphaModifierAction>>,
    target: SurfaceTarget,
    has_modifier: bool,
    has_extra_mgr: bool,
) {
    if !has_modifier {
        out.push(
            Choice::exact(AlphaModifierAction::GetAlphaSurface {
                target,
                use_extra_mgr: false,
            })
            .weight(5),
        );
        if has_extra_mgr {
            out.push(
                Choice::exact(AlphaModifierAction::GetAlphaSurface {
                    target,
                    use_extra_mgr: true,
                })
                .weight(2),
            );
        }
    } else {
        for preset in FactorPreset::SETTABLE {
            out.push(
                Choice::exact(AlphaModifierAction::SetMultiplier { target, preset }).weight(2),
            );
        }
        out.push(Choice::exact(AlphaModifierAction::DestroyAlpha { target }).weight(2));
        out.push(
            Choice::exact(AlphaModifierAction::DestroyAndRecreateAlpha {
                target,
                preset: FactorPreset::Quarter,
            })
            .weight(2),
        );
        out.push(Choice::exact(
            AlphaModifierAction::DestroyAndRecreateAlpha {
                target,
                preset: FactorPreset::Unset,
            },
        ));
    }
    out.push(Choice::exact(AlphaModifierAction::CommitSurface { target }).weight(5));
}

fn push_regular_surface_choices(
    out: &mut Vec<Choice<AlphaModifierAction>>,
    flags: RegularSurfaceFlags,
) {
    if let Some(has_mod) = flags.tl {
        push_target_ops(
            out,
            SurfaceTarget::RegularToplevel,
            has_mod,
            flags.has_extra,
        );
        out.push(Choice::exact(AlphaModifierAction::ToggleToplevelFullscreen).weight(2));
        out.push(Choice::exact(AlphaModifierAction::ToggleToplevelFocus).weight(2));
        out.push(Choice::exact(AlphaModifierAction::DestroyToplevel {
            sandboxed: false,
        }));
        if let Some(p_mod) = flags.popup {
            push_target_ops(out, SurfaceTarget::RegularPopup, p_mod, flags.has_extra);
            out.push(Choice::exact(AlphaModifierAction::DestroyPopup));
        } else {
            out.push(Choice::exact(AlphaModifierAction::EnsurePopup).weight(3));
        }
        if let Some(s) = flags.sub {
            push_target_ops(
                out,
                SurfaceTarget::RegularSyncSub,
                s.has_modifier,
                flags.has_extra,
            );
            if s.clean {
                out.push(Choice::exact(AlphaModifierAction::ToggleSubsurfaceSync).weight(2));
            }
            out.push(
                Choice::exact(AlphaModifierAction::SetSubsurfaceMapped {
                    mapped: !s.pending_mapped,
                })
                .weight(2),
            );
            out.push(Choice::exact(AlphaModifierAction::DestroySyncSub));
        } else {
            out.push(Choice::exact(AlphaModifierAction::EnsureSyncSub { mapped: true }).weight(3));
            out.push(Choice::exact(AlphaModifierAction::EnsureSyncSub { mapped: false }).weight(2));
        }
    } else {
        out.push(Choice::exact(AlphaModifierAction::EnsureToplevel { sandboxed: false }).weight(6));
    }
    if let Some(l_mod) = flags.layer {
        push_target_ops(out, SurfaceTarget::RegularLayer, l_mod, flags.has_extra);
        out.push(Choice::exact(AlphaModifierAction::DestroyLayer));
    } else {
        out.push(Choice::exact(AlphaModifierAction::EnsureLayer { overlay: false }).weight(2));
        out.push(Choice::exact(AlphaModifierAction::EnsureLayer { overlay: true }).weight(2));
    }
    if let Some(b_mod) = flags.bare {
        push_target_ops(out, SurfaceTarget::RegularBare, b_mod, flags.has_extra);
        out.push(Choice::exact(AlphaModifierAction::DestroyBare));
    } else {
        out.push(Choice::exact(AlphaModifierAction::EnsureBare).weight(3));
    }
}

fn push_sandboxed_surface_choices(
    out: &mut Vec<Choice<AlphaModifierAction>>,
    has_extra: bool,
    tl: Option<bool>,
) {
    if let Some(has_mod) = tl {
        push_target_ops(out, SurfaceTarget::SandboxedToplevel, has_mod, has_extra);
        out.push(Choice::exact(AlphaModifierAction::DestroyToplevel {
            sandboxed: true,
        }));
    } else {
        out.push(Choice::exact(AlphaModifierAction::EnsureToplevel { sandboxed: true }).weight(3));
    }
}

fn push_rule_and_probe_choices(out: &mut Vec<Choice<AlphaModifierAction>>) {
    for mode in RuleMode::ALL {
        out.push(Choice::exact(AlphaModifierAction::SetOpacityRule { mode }).weight(2));
    }
    for kind in [
        AlphaProbeKind::AlreadyConstructed,
        AlphaProbeKind::AlreadyConstructedCrossManager,
        AlphaProbeKind::NoSurfaceOnSetMultiplier,
        AlphaProbeKind::InertDestroyAfterSurfaceDestroy,
        AlphaProbeKind::ManagerDestroyKeepsObjectAlive,
        AlphaProbeKind::DestroyResetAndRecreateWithoutSet,
        AlphaProbeKind::DestroyAndRecreateStaleSafety,
        AlphaProbeKind::SilentDestroyOnDisconnectAfterSurfaceDestroy,
        AlphaProbeKind::LayerTreeBlockerOpacityIgnoresUnmappedSubsurface,
    ] {
        out.push(Choice::exact(AlphaModifierAction::Probe { kind }));
    }
}
