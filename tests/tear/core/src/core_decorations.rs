// SPDX-License-Identifier: MIT

mod choices;
mod extreme;
mod fingerprint;
mod packs;
mod review_probes;
mod sanitized;

use review_probes::{RadiusKind, RootOverrideSpec, TabStyleKind};
use sanitized::verify_spec_sanitized;
use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;

use kylver_core::{
    ChromeBackground, ChromeDivider, ChromeMode, ChromePatch, ChromeProvider, ChromeRule,
    CompiledChromeSet, MAX_CHROME_RULES, RulePredicate, StringMatcher, TabEntrySpec, TabPosition,
    TabStripPatch, TabStripSpec, TabStyle, TitlebarPatch, WindowDecorationContext, WindowId,
};
use kylver_luau::decoration::DecorationPluginRegistry;
use kylver_tokens::DEFAULT_DECORATION_ID;
use serde::{Deserialize, Serialize};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};
use tempfile::TempDir;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum DecoAction {
    AddRule {
        focused: Option<bool>,
        floating: Option<bool>,
        fullscreen: Option<bool>,
        tiled: Option<bool>,
        solo: Option<bool>,
        app_pattern: Option<String>,
        title_pattern: Option<String>,
        workspace: Option<u32>,
        disable_titlebar: bool,
        height: f32,
        overflow_buttons: bool,
    },
    SanitizeSet,
    ResetSetToBuiltin,
    EvaluateContext {
        focused: bool,
        grabbed: bool,
        drop_target: bool,
        floating: bool,
        fullscreen: bool,
        urgent: bool,
        xwayland: bool,
        is_light: bool,
        window_count: usize,
        workspace: u32,
        app_id: String,
        title: String,
        in_overview: bool,
        scale_pct: i32,
        with_tabs: bool,
    },
    TestExtremeSanitize {
        use_nan: bool,
        use_inf: bool,
        overflow_buttons: bool,
    },
    TestStringMatcher {
        pattern: String,
        candidate: String,
    },
    TestFingerprintSensitivity,
    SwitchPack(String),
    SyncFromTheme(String),
    WriteDynamicUserPack {
        pack_id: String,
        corrupt: bool,
        height: i32,
    },
    RescanAndReload,
    ProbeRootOverride(RootOverrideSpec),
    ProbeCompactAndActiveBg {
        style: TabStyleKind,
        compact_thickness: u32,
    },
    ProbeTokensAndRetiredPacks(RadiusKind),
}

pub struct DecoApp {
    pub _tmp: TempDir,
    pub user_root: PathBuf,
    pub set: CompiledChromeSet,
    pub registry: DecorationPluginRegistry,
    pub last_reg_revision: u64,
    pub err: Option<(String, String)>,
}

#[derive(Clone, Debug, Serialize)]
pub struct DecoSnap {
    pub rule_count: usize,
    pub active_pack: String,
    pub reg_revision: u64,
    pub plugin_loaded: bool,
}

pub struct DecoHost;

impl Host for DecoHost {
    type App = DecoApp;
    type Action = DecoAction;
    type Reply = ();
    type Snap = DecoSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<DecoApp, Failure> {
        let tmp = tempfile::tempdir()
            .map_err(|e| Failure::assert("tempdir", format!("tempdir failed: {e}")))?;
        let user_root = tmp.path().join("user_decorations");
        fs::create_dir_all(&user_root)
            .map_err(|e| Failure::assert("mkdir-user-deco", format!("{e}")))?;
        let bundled_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../decorations");
        let registry = DecorationPluginRegistry::discover(
            vec![bundled_root, user_root.clone()],
            Some(DEFAULT_DECORATION_ID),
        );
        let last_reg_revision = registry.revision();

        Ok(DecoApp {
            _tmp: tmp,
            user_root,
            set: CompiledChromeSet::builtin_default(),
            registry,
            last_reg_revision,
            err: None,
        })
    }

    fn act(&self, app: &mut DecoApp, action: DecoAction, _ctx: &HostCtx) -> Result<(), Failure> {
        app.err = None;
        match action {
            DecoAction::AddRule {
                focused,
                floating,
                fullscreen,
                tiled,
                solo,
                app_pattern,
                title_pattern,
                workspace,
                disable_titlebar,
                height,
                overflow_buttons,
            } => {
                let mut buttons = vec![kylver_core::TitlebarButton::Close];
                if overflow_buttons {
                    buttons = vec![kylver_core::TitlebarButton::Close; 12];
                }
                let rule = ChromeRule {
                    when: RulePredicate {
                        focused,
                        floating,
                        fullscreen,
                        tiled,
                        solo,
                        app_ids: app_pattern.map(|p| vec![StringMatcher::new(p)]),
                        titles: title_pattern.map(|p| vec![StringMatcher::new(p)]),
                        workspaces: workspace.map(|w| vec![w]),
                        ..RulePredicate::default()
                    },
                    patch: ChromePatch {
                        titlebar: Some(TitlebarPatch {
                            enabled: disable_titlebar.then_some(false),
                            height: Some(height),
                            buttons: Some(buttons),
                            background: Some(ChromeBackground::Raised),
                            divider: Some(ChromeDivider::Accent),
                            ..TitlebarPatch::default()
                        }),
                        tab_strip: Some(TabStripPatch {
                            style: Some(TabStyle::Folders),
                            ..TabStripPatch::default()
                        }),
                    },
                };
                app.set.rules.push(rule);
                app.set = app.set.clone().sanitized();
                if app.set.rules.len() > MAX_CHROME_RULES {
                    app.err = Some((
                        "max-rules-cap".to_owned(),
                        format!("rules exceeded cap: {}", app.set.rules.len()),
                    ));
                }
            }
            DecoAction::SanitizeSet => {
                app.set = app.set.clone().sanitized();
                let spec = app.set.evaluate(&WindowDecorationContext::default());
                app.err = verify_spec_sanitized(&spec).err();
            }
            DecoAction::ResetSetToBuiltin => {
                app.set = CompiledChromeSet::builtin_default();
            }
            DecoAction::EvaluateContext {
                focused,
                grabbed,
                drop_target,
                floating,
                fullscreen,
                urgent,
                xwayland,
                is_light,
                window_count,
                workspace,
                app_id,
                title,
                in_overview,
                scale_pct,
                with_tabs,
            } => {
                let tab_strip = with_tabs.then(|| TabStripSpec {
                    position: TabPosition::Top,
                    place_within_column: true,
                    tabs: vec![TabEntrySpec {
                        id: WindowId(1),
                        active: true,
                        urgent,
                    }],
                });
                let chrome_mode = if with_tabs {
                    ChromeMode::TabStrip
                } else if floating {
                    ChromeMode::Titlebar
                } else {
                    ChromeMode::None
                };
                let ctx = WindowDecorationContext {
                    window_id: WindowId(1),
                    focused,
                    grabbed,
                    drop_target,
                    floating,
                    fullscreen,
                    urgent,
                    xwayland,
                    is_light,
                    chrome_mode,
                    workspace,
                    window_count,
                    app_id: &app_id,
                    title: &title,
                    in_overview,
                    scale: (scale_pct as f32) / 100.0,
                    tab_strip: tab_strip.as_ref(),
                    ..WindowDecorationContext::default()
                };
                let spec = app.set.evaluate(&ctx);
                let reg_spec = app.registry.resolve(&ctx);
                app.err = verify_spec_sanitized(&spec)
                    .and_then(|()| verify_spec_sanitized(&reg_spec))
                    .err();
            }
            DecoAction::TestExtremeSanitize {
                use_nan,
                use_inf,
                overflow_buttons,
            } => {
                app.err = extreme::check(use_nan, use_inf, overflow_buttons).err();
            }
            DecoAction::TestStringMatcher { pattern, candidate } => {
                let matcher = StringMatcher::new(pattern.clone());
                let matched = matcher.matches(&candidate);
                if pattern == "*" && !matched {
                    app.err = Some((
                        "wildcard-star".to_owned(),
                        format!("'*' failed to match {candidate:?}"),
                    ));
                }
            }
            DecoAction::TestFingerprintSensitivity => {
                app.err = fingerprint::check().err();
            }
            DecoAction::SwitchPack(pack_id) => {
                app.err = packs::switch_pack(app, &pack_id).err();
            }
            DecoAction::SyncFromTheme(pack_id) => {
                let _ = app.registry.sync_from_theme(&pack_id);
                let spec = app.registry.resolve(&WindowDecorationContext::default());
                app.err = verify_spec_sanitized(&spec).err();
            }
            DecoAction::WriteDynamicUserPack {
                pack_id,
                corrupt,
                height,
            } => {
                app.err = packs::write_dynamic(app, &pack_id, corrupt, height).err();
            }
            DecoAction::RescanAndReload => {
                let before = app.registry.revision();
                app.registry.rescan_and_reload();
                if app.registry.revision() <= before {
                    app.err = Some((
                        "reload-rev".to_owned(),
                        "rescan_and_reload did not bump revision".to_owned(),
                    ));
                } else {
                    app.last_reg_revision = app.registry.revision();
                    let spec = app.registry.resolve(&WindowDecorationContext::default());
                    app.err = verify_spec_sanitized(&spec).err();
                }
            }
            DecoAction::ProbeRootOverride(spec) => {
                app.err = review_probes::probe_root_override(app, &spec).err();
            }
            DecoAction::ProbeCompactAndActiveBg {
                style,
                compact_thickness,
            } => {
                app.err =
                    review_probes::probe_compact_and_active_bg(style, compact_thickness).err();
            }
            DecoAction::ProbeTokensAndRetiredPacks(kind) => {
                app.err = review_probes::probe_tokens_and_retired_packs(app, kind).err();
            }
        }
        Ok(())
    }

    fn observe(&self, app: &DecoApp, _ctx: &HostCtx) -> Option<DecoSnap> {
        Some(DecoSnap {
            rule_count: app.set.rules.len(),
            active_pack: app.registry.active_id().to_owned(),
            reg_revision: app.registry.revision(),
            plugin_loaded: app.registry.is_plugin_loaded(),
        })
    }
}

pub struct CoreDecorationsTest;

impl Test for CoreDecorationsTest {
    type State = ();
    type Action = DecoAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "core_decorations".to_owned(),
            description: Some("kylver-core::decoration chrome IR/sanitization/rules/fingerprint and kylver-luau::decoration registry".to_owned()),
            max_steps: Some(20),
            bug: None,
            services: None,
            hosts: vec!["deco".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("deco", DecoHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<DecoAction>> {
        choices::all()
    }

    fn act(&self, w: &mut World<'_, ()>, action: DecoAction) -> Result<(), Failure> {
        w.send("deco", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        let app = w.app::<DecoApp>("deco");
        if let Some((ref name, ref msg)) = app.err {
            return Err(Failure::assert(name.clone(), msg.clone()));
        }
        if app.set.rules.len() > MAX_CHROME_RULES {
            return Err(Failure::assert(
                "rule-cap",
                format!("rule_count {} > {MAX_CHROME_RULES}", app.set.rules.len()),
            ));
        }
        if app.registry.revision() < app.last_reg_revision {
            return Err(Failure::assert(
                "registry-revision-monotonic",
                "registry revision went backwards",
            ));
        }
        let ids = app.registry.ordered_decoration_ids();
        let unique: BTreeSet<&str> = ids.iter().map(String::as_str).collect();
        if unique.len() != ids.len() {
            return Err(Failure::assert(
                "registry-ids-unique",
                format!("duplicate decoration IDs in {ids:?}"),
            ));
        }
        if ids.is_empty() {
            return Err(Failure::assert(
                "registry-ids-non-empty",
                "ordered_decoration_ids must never be empty",
            ));
        }
        Ok(())
    }
}
