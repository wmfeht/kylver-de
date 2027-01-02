// SPDX-License-Identifier: MIT

mod actions;
mod client;
mod invariants;
mod probes;
mod region_ref;

use std::fs;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;

use kylver_compositor::security_context::SecurityContextHost;
use kylver_compositor::state::KylverState;
use kylver_core::Size;
use kylver_tokens::ThemeStore;
use serde::{Deserialize, Serialize};
use smithay::reexports::wayland_server::Display;
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};
use tempfile::TempDir;
use wayland_protocols::ext::background_effect::v1::client::ext_background_effect_manager_v1::Capability;

use self::client::ConnectedBgClient;
use self::region_ref::RegionPreset;
use kylver_tear_support::LocalBox;
use kylver_tear_support::wayland::{
    create_headless_display, pump_client_once, pump_server_only, record_first_error,
};

pub const BLUR_APP_ID: &str = "bg-blur-app";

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
    BlurTrue,
    BlurFalse,
    BlurUnsetNative,
    BlurTrueFullscreenExempt,
}

impl RuleMode {
    pub const ALL: [Self; 5] = [
        Self::None,
        Self::BlurTrue,
        Self::BlurFalse,
        Self::BlurUnsetNative,
        Self::BlurTrueFullscreenExempt,
    ];
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BgProbeKind {
    BackgroundEffectExists,
    BackgroundEffectExistsCrossManager,
    SurfaceDestroyedWithRegion,
    SurfaceDestroyedWithNone,
    InertDestroyAfterSurfaceDestroy,
    ManagerDestroyKeepsEffectAlive,
    RawRegionOpsCappedAndArcCached,
    SubtractSplitTailAndClientCapCoalesce,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemeChoice {
    pub enabled: bool,
    pub frosted_glass: bool,
    pub blur_tenths: i32,
}

impl ThemeChoice {
    pub fn blur_px_f32(self) -> f32 {
        (self.blur_tenths as f32) / 10.0
    }

    pub fn expected_client_blur_px(self) -> u32 {
        let blur = self.blur_px_f32();
        if !self.frosted_glass || !blur.is_finite() || blur <= 0.0 {
            return 0;
        }
        blur.round().clamp(1.0, 64.0) as u32
    }

    pub fn expected_capability(self) -> Capability {
        if self.expected_client_blur_px() > 0 {
            Capability::Blur
        } else {
            Capability::empty()
        }
    }

    pub fn expected_compositor_blur_px(self) -> u32 {
        let blur = self.blur_px_f32();
        if !self.enabled || !blur.is_finite() || blur <= 0.0 {
            return 0;
        }
        blur.round().clamp(1.0, 64.0) as u32
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum BgEffectAction {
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
    ReloadTheme {
        theme: ThemeChoice,
    },
    SetBlurRule {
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
    EnsureSyncSub,
    DestroySyncSub,
    EnsureBare,
    DestroyBare,
    GetEffect {
        target: SurfaceTarget,
        use_extra_mgr: bool,
    },
    SetBlurRegion {
        target: SurfaceTarget,
        preset: RegionPreset,
    },
    CommitSurface {
        target: SurfaceTarget,
    },
    DestroyEffect {
        target: SurfaceTarget,
    },
    DestroyAndRecreateEffect {
        target: SurfaceTarget,
        preset: RegionPreset,
    },
    Probe {
        kind: BgProbeKind,
    },
}

pub struct BackgroundEffectApp {
    pub tmp: TempDir,
    pub theme_path: PathBuf,
    pub rules_dir: PathBuf,
    pub display: Display<KylverState>,
    pub state: KylverState,
    pub sec_host: SecurityContextHost,
    pub sandbox_listener: Option<(PathBuf, UnixStream)>,
    pub next_listener_seq: u32,
    pub regular: Option<ConnectedBgClient>,
    pub sandboxed: Option<ConnectedBgClient>,
    pub theme: ThemeChoice,
    pub rule_mode: RuleMode,
    pub regular_toplevel_fullscreen: bool,
    pub regular_toplevel_focused: bool,
    pub expect_regular_window_count: usize,
    pub expect_sandboxed_window_count: usize,
    pub expect_layer_count: usize,
    pub protocol_error: Option<String>,
    pub recorded_failure: Option<Failure>,
}

impl BackgroundEffectApp {
    fn open() -> Result<Self, Failure> {
        let tmp = tempfile::tempdir()
            .map_err(|e| Failure::assert("tempdir", format!("tempdir failed: {e}")))?;
        let theme_path = tmp.path().join("theme.toml");
        let rules_dir = tmp.path().join("rules");
        fs::create_dir_all(&rules_dir)
            .map_err(|e| Failure::assert("mkdir-rules", format!("mkdir rules: {e}")))?;
        let initial_theme = ThemeChoice {
            enabled: true,
            frosted_glass: true,
            blur_tenths: 160,
        };
        write_theme_file(&theme_path, initial_theme)?;

        let (display, mut state) =
            create_headless_display("tear-background-effect", Size::new(1280, 720))?;
        state.theme_store = ThemeStore::load_from_paths(None, Some(theme_path.clone()));
        let _ = state.reload_theme();
        state.reload_rules_from_dirs(vec![rules_dir.clone()], None);

        let sec_host = SecurityContextHost::new()
            .map_err(|e| Failure::assert("sec-host", format!("SecurityContextHost::new: {e}")))?;

        let mut app = Self {
            tmp,
            theme_path,
            rules_dir,
            display,
            state,
            sec_host,
            sandbox_listener: None,
            next_listener_seq: 1,
            regular: None,
            sandboxed: None,
            theme: initial_theme,
            rule_mode: RuleMode::None,
            regular_toplevel_fullscreen: false,
            regular_toplevel_focused: false,
            expect_regular_window_count: 0,
            expect_sandboxed_window_count: 0,
            expect_layer_count: 0,
            protocol_error: None,
            recorded_failure: None,
        };

        let regular =
            ConnectedBgClient::connect_pair(&mut app.display, initial_theme.expected_capability())?;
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

pub fn write_theme_file(path: &PathBuf, theme: ThemeChoice) -> Result<(), Failure> {
    let body = format!(
        "[transparency]\nenabled = {}\nfrosted_glass = {}\nbackdrop_blur = {:.1}\n",
        theme.enabled,
        theme.frosted_glass,
        theme.blur_px_f32()
    );
    fs::write(path, body)
        .map_err(|e| Failure::assert("write-theme", format!("write theme.toml failed: {e}")))
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BgEffectSnap {
    pub regular_connected: bool,
    pub sandboxed_connected: bool,
    pub client_blur_px: u32,
    pub rule_mode: RuleMode,
    pub regular_windows: usize,
    pub sandboxed_windows: usize,
    pub layer_surfaces: usize,
}

struct BackgroundEffectHost;

impl Host for BackgroundEffectHost {
    type App = LocalBox<BackgroundEffectApp>;
    type Action = BgEffectAction;
    type Reply = ();
    type Snap = BgEffectSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<Self::App, Failure> {
        LocalBox::new(BackgroundEffectApp::open)
    }

    fn act(
        &self,
        app: &mut Self::App,
        action: BgEffectAction,
        _ctx: &HostCtx,
    ) -> Result<(), Failure> {
        app.exec(move |inner| actions::apply_action(inner, action))
    }

    fn observe(&self, app: &LocalBox<BackgroundEffectApp>, _ctx: &HostCtx) -> Option<BgEffectSnap> {
        app.exec(|inner| {
            Some(BgEffectSnap {
                regular_connected: inner.regular.is_some(),
                sandboxed_connected: inner.sandboxed.is_some(),
                client_blur_px: inner.state.client_backdrop_blur_px(),
                rule_mode: inner.rule_mode,
                regular_windows: usize::from(
                    inner.state.find_window_by_app_id(BLUR_APP_ID).is_some(),
                ),
                sandboxed_windows: usize::from(
                    inner.state.find_window_by_app_id("sbx-blur-app").is_some(),
                ),
                layer_surfaces: inner.state.layer_shell.len(),
            })
        })
    }
}

pub struct BackgroundEffectTest;

impl Test for BackgroundEffectTest {
    type State = ();
    type Action = BgEffectAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "wayland-background-effect".to_owned(),
            description: Some(
                "ext-background-effect-v1 wire protocol, sandbox visibility, capability reload broadcast, region math, double-buffered commits, compositor rule precedence, and scanout gating"
                    .to_owned(),
            ),
            max_steps: Some(40),
            bug: None,
            services: None,
            hosts: vec!["bg_effect".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("bg_effect", BackgroundEffectHost)
    }

    fn state(&self) {}

    fn choices(&self, w: &World<'_, ()>) -> Vec<Choice<BgEffectAction>> {
        let snap = w
            .app::<LocalBox<BackgroundEffectApp>>("bg_effect")
            .exec(|app| {
                let reg_flags = app.regular.as_ref().map(|c| RegularSurfaceFlags {
                    has_extra: !c.extra_mgrs.is_empty(),
                    tl: c.toplevel.as_ref().map(|t| t.model.has_effect),
                    popup: c.popup.as_ref().map(|p| p.model.has_effect),
                    layer: c.layer.as_ref().map(|l| l.model.has_effect),
                    sub: c.subsurface.as_ref().map(|s| s.model.has_effect),
                    bare: c.bare.as_ref().map(|b| b.model.has_effect),
                });
                let sbx_flags = app.sandboxed.as_ref().map(|c| {
                    (
                        !c.extra_mgrs.is_empty(),
                        c.toplevel.as_ref().map(|t| t.model.has_effect),
                    )
                });
                (reg_flags, sbx_flags)
            });
        let (reg_flags, sbx_flags) = snap;
        let mut out = Vec::new();
        push_client_and_theme_choices(&mut out, reg_flags, sbx_flags);
        if let Some(flags) = reg_flags {
            push_regular_surface_choices(&mut out, flags);
        }
        if let Some((has_extra, tl)) = sbx_flags {
            push_sandboxed_surface_choices(&mut out, has_extra, tl);
        }
        push_rule_and_probe_choices(&mut out);
        out
    }

    fn act(&self, w: &mut World<'_, ()>, action: BgEffectAction) -> Result<(), Failure> {
        w.send("bg_effect", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        w.app::<LocalBox<BackgroundEffectApp>>("bg_effect")
            .exec(invariants::check_invariants)
    }
}

#[derive(Clone, Copy)]
struct RegularSurfaceFlags {
    has_extra: bool,
    tl: Option<bool>,
    popup: Option<bool>,
    layer: Option<bool>,
    sub: Option<bool>,
    bare: Option<bool>,
}

fn push_client_and_theme_choices(
    out: &mut Vec<Choice<BgEffectAction>>,
    reg_flags: Option<RegularSurfaceFlags>,
    sbx_flags: Option<(bool, Option<bool>)>,
) {
    if reg_flags.is_none() {
        out.push(Choice::exact(BgEffectAction::ConnectRegular).weight(6));
    } else {
        out.push(Choice::exact(BgEffectAction::DisconnectRegular));
        if reg_flags.is_some_and(|r| !r.has_extra) {
            out.push(
                Choice::exact(BgEffectAction::BindExtraManager { sandboxed: false }).weight(2),
            );
        } else {
            out.push(Choice::exact(BgEffectAction::DestroyExtraManager {
                sandboxed: false,
            }));
        }
    }
    if sbx_flags.is_none() {
        out.push(Choice::exact(BgEffectAction::ConnectSandboxed).weight(3));
    } else {
        out.push(Choice::exact(BgEffectAction::DisconnectSandboxed));
        if sbx_flags.is_some_and(|s| !s.0) {
            out.push(Choice::exact(BgEffectAction::BindExtraManager {
                sandboxed: true,
            }));
        } else {
            out.push(Choice::exact(BgEffectAction::DestroyExtraManager {
                sandboxed: true,
            }));
        }
    }
    for theme in [
        ThemeChoice {
            enabled: true,
            frosted_glass: true,
            blur_tenths: 160,
        },
        ThemeChoice {
            enabled: true,
            frosted_glass: true,
            blur_tenths: 80,
        },
        ThemeChoice {
            enabled: false,
            frosted_glass: true,
            blur_tenths: 160,
        },
        ThemeChoice {
            enabled: true,
            frosted_glass: true,
            blur_tenths: 4,
        },
        ThemeChoice {
            enabled: true,
            frosted_glass: false,
            blur_tenths: 160,
        },
        ThemeChoice {
            enabled: true,
            frosted_glass: true,
            blur_tenths: 0,
        },
        ThemeChoice {
            enabled: true,
            frosted_glass: true,
            blur_tenths: -40,
        },
    ] {
        out.push(Choice::exact(BgEffectAction::ReloadTheme { theme }).weight(2));
    }
}

fn push_target_ops(
    out: &mut Vec<Choice<BgEffectAction>>,
    target: SurfaceTarget,
    has_effect: bool,
    has_extra_mgr: bool,
) {
    if !has_effect {
        out.push(
            Choice::exact(BgEffectAction::GetEffect {
                target,
                use_extra_mgr: false,
            })
            .weight(5),
        );
        if has_extra_mgr {
            out.push(
                Choice::exact(BgEffectAction::GetEffect {
                    target,
                    use_extra_mgr: true,
                })
                .weight(2),
            );
        }
    } else {
        for preset in RegionPreset::ALL {
            out.push(Choice::exact(BgEffectAction::SetBlurRegion { target, preset }).weight(2));
        }
        out.push(Choice::exact(BgEffectAction::DestroyEffect { target }).weight(2));
        out.push(
            Choice::exact(BgEffectAction::DestroyAndRecreateEffect {
                target,
                preset: RegionPreset::SingleRect,
            })
            .weight(2),
        );
        out.push(Choice::exact(BgEffectAction::DestroyAndRecreateEffect {
            target,
            preset: RegionPreset::None,
        }));
    }
    out.push(Choice::exact(BgEffectAction::CommitSurface { target }).weight(5));
}

fn push_regular_surface_choices(out: &mut Vec<Choice<BgEffectAction>>, flags: RegularSurfaceFlags) {
    if let Some(has_fx) = flags.tl {
        push_target_ops(out, SurfaceTarget::RegularToplevel, has_fx, flags.has_extra);
        out.push(Choice::exact(BgEffectAction::ToggleToplevelFullscreen).weight(2));
        out.push(Choice::exact(BgEffectAction::ToggleToplevelFocus).weight(2));
        out.push(Choice::exact(BgEffectAction::DestroyToplevel {
            sandboxed: false,
        }));
        if let Some(p_fx) = flags.popup {
            push_target_ops(out, SurfaceTarget::RegularPopup, p_fx, flags.has_extra);
            out.push(Choice::exact(BgEffectAction::DestroyPopup));
        } else {
            out.push(Choice::exact(BgEffectAction::EnsurePopup).weight(3));
        }
        if let Some(s_fx) = flags.sub {
            push_target_ops(out, SurfaceTarget::RegularSyncSub, s_fx, flags.has_extra);
            out.push(Choice::exact(BgEffectAction::DestroySyncSub));
        } else {
            out.push(Choice::exact(BgEffectAction::EnsureSyncSub).weight(3));
        }
    } else {
        out.push(Choice::exact(BgEffectAction::EnsureToplevel { sandboxed: false }).weight(6));
    }
    if let Some(l_fx) = flags.layer {
        push_target_ops(out, SurfaceTarget::RegularLayer, l_fx, flags.has_extra);
        out.push(Choice::exact(BgEffectAction::DestroyLayer));
    } else {
        out.push(Choice::exact(BgEffectAction::EnsureLayer { overlay: false }).weight(2));
        out.push(Choice::exact(BgEffectAction::EnsureLayer { overlay: true }).weight(2));
    }
    if let Some(b_fx) = flags.bare {
        push_target_ops(out, SurfaceTarget::RegularBare, b_fx, flags.has_extra);
        out.push(Choice::exact(BgEffectAction::DestroyBare));
    } else {
        out.push(Choice::exact(BgEffectAction::EnsureBare).weight(3));
    }
}

fn push_sandboxed_surface_choices(
    out: &mut Vec<Choice<BgEffectAction>>,
    has_extra: bool,
    tl: Option<bool>,
) {
    if let Some(has_fx) = tl {
        push_target_ops(out, SurfaceTarget::SandboxedToplevel, has_fx, has_extra);
        out.push(Choice::exact(BgEffectAction::DestroyToplevel {
            sandboxed: true,
        }));
    } else {
        out.push(Choice::exact(BgEffectAction::EnsureToplevel { sandboxed: true }).weight(3));
    }
}

fn push_rule_and_probe_choices(out: &mut Vec<Choice<BgEffectAction>>) {
    for mode in RuleMode::ALL {
        out.push(Choice::exact(BgEffectAction::SetBlurRule { mode }).weight(2));
    }
    for kind in [
        BgProbeKind::BackgroundEffectExists,
        BgProbeKind::BackgroundEffectExistsCrossManager,
        BgProbeKind::SurfaceDestroyedWithRegion,
        BgProbeKind::SurfaceDestroyedWithNone,
        BgProbeKind::InertDestroyAfterSurfaceDestroy,
        BgProbeKind::ManagerDestroyKeepsEffectAlive,
        BgProbeKind::RawRegionOpsCappedAndArcCached,
        BgProbeKind::SubtractSplitTailAndClientCapCoalesce,
    ] {
        out.push(Choice::exact(BgEffectAction::Probe { kind }));
    }
}
