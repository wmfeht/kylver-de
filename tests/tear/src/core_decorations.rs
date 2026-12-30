// SPDX-License-Identifier: MIT

mod choices;
mod extreme;
mod fingerprint;
mod packs;
mod sanitized;

use sanitized::verify_spec_sanitized;
use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;

use kylver_core::{
    BorderLayerSpec, BorderWidths, CompiledDecorationSet, DecorationPatch, DecorationProvider,
    DecorationRule, DecorationStyle, MAX_DECORATION_RULES, RulePredicate, StringMatcher,
    TabEntrySpec, TabPosition, TabStripSpec, WindowDecorationContext, WindowId,
};
use kylver_luau::decoration::{DecorationPluginRegistry, LuauDecorationPlugin};
use kylver_tokens::DEFAULT_DECORATION_ID;
use serde::{Deserialize, Serialize};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};
use tempfile::TempDir;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum DecoAction {
    // Pure Rust CompiledDecorationSet actions
    AddRule {
        focused: Option<bool>,
        floating: Option<bool>,
        fullscreen: Option<bool>,
        tiled: Option<bool>,
        solo: Option<bool>,
        app_pattern: Option<String>,
        title_pattern: Option<String>,
        workspace: Option<u32>,
        disable: bool,
        border_width: f32,
        overflow_layers: bool,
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
        angle_deg: f32,
        stop_count: usize,
        min_op: f32,
        max_op: f32,
    },
    TestStringMatcher {
        pattern: String,
        candidate: String,
    },
    TestFingerprintSensitivity,
    // Luau DecorationPluginRegistry actions
    SwitchPack(String),
    SyncFromTheme(String),
    WriteDynamicUserPack {
        pack_id: String,
        corrupt: bool,
        width_base: i32,
    },
    RescanAndReload,
    BumpThemeRevision,
    TestDynamicMemoization,
}

pub struct DecoApp {
    pub _tmp: TempDir,
    pub user_root: PathBuf,
    pub set: CompiledDecorationSet,
    pub registry: DecorationPluginRegistry,
    pub theme_revision: u64,
    pub last_reg_revision: u64,
    pub dynamic_plugin: Option<LuauDecorationPlugin>,
    pub err: Option<(String, String)>,
}

#[derive(Clone, Debug, Serialize)]
pub struct DecoSnap {
    pub rule_count: usize,
    pub active_pack: String,
    pub reg_revision: u64,
    pub theme_revision: u64,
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
        let bundled_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../decorations");
        let registry = DecorationPluginRegistry::discover(
            vec![bundled_root, user_root.clone()],
            Some(DEFAULT_DECORATION_ID),
        );
        let last_reg_revision = registry.revision();

        Ok(DecoApp {
            _tmp: tmp,
            user_root,
            set: CompiledDecorationSet::builtin_default(),
            registry,
            theme_revision: 1,
            last_reg_revision,
            dynamic_plugin: None,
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
                disable,
                border_width,
                overflow_layers,
            } => {
                let patch = border_patch(disable, border_width, overflow_layers);
                let rule = DecorationRule {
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
                    patch,
                };
                app.set.rules.push(rule);
            }
            DecoAction::SanitizeSet => sanitize_set(app),
            DecoAction::ResetSetToBuiltin => {
                app.set = CompiledDecorationSet::builtin_default();
            }

            context @ DecoAction::EvaluateContext { .. } => evaluate_context(app, context),
            DecoAction::TestExtremeSanitize {
                use_nan,
                use_inf,
                angle_deg,
                stop_count,
                min_op,
                max_op,
            } => {
                let bad = extreme_value(use_nan, use_inf);
                let angle = if use_nan { f32::NAN } else { angle_deg };
                app.err = extreme::check(bad, angle, stop_count, (min_op, max_op)).err();
            }
            DecoAction::TestStringMatcher { pattern, candidate } => {
                check_matcher(app, pattern, &candidate)
            }
            DecoAction::TestFingerprintSensitivity => fingerprint::check(app),
            DecoAction::SwitchPack(raw) => packs::switch(app, &raw),
            DecoAction::SyncFromTheme(raw) => packs::sync(app, &raw),
            DecoAction::WriteDynamicUserPack {
                pack_id,
                corrupt,
                width_base,
            } => packs::write(app, &pack_id, corrupt, width_base)?,
            DecoAction::RescanAndReload => packs::reload(app),
            DecoAction::BumpThemeRevision => {
                app.theme_revision = app.theme_revision.saturating_add(1);
            }
            DecoAction::TestDynamicMemoization => packs::check_memoization(app),
        }
        Ok(())
    }

    fn observe(&self, app: &DecoApp, _ctx: &HostCtx) -> Option<DecoSnap> {
        Some(DecoSnap {
            rule_count: app.set.rules.len(),
            active_pack: app.registry.active_id().to_owned(),
            reg_revision: app.registry.revision(),
            theme_revision: app.theme_revision,
            plugin_loaded: app.registry.is_plugin_loaded(),
        })
    }
}

fn border_patch(disable: bool, border_width: f32, overflow_layers: bool) -> DecorationPatch {
    let count = if overflow_layers { 10 } else { 1 };
    let borders = (0..count)
        .map(|_| BorderLayerSpec {
            widths: BorderWidths::Uniform(border_width),
            ..BorderLayerSpec::default()
        })
        .collect();
    DecorationPatch {
        enabled: if disable { Some(false) } else { None },
        borders: Some(borders),
        ..DecorationPatch::default()
    }
}

fn extreme_value(use_nan: bool, use_inf: bool) -> f32 {
    if use_nan {
        f32::NAN
    } else if use_inf {
        f32::INFINITY
    } else {
        -9999.0
    }
}

fn sanitize_set(app: &mut DecoApp) {
    let once = app.set.clone().sanitized();
    let twice = once.clone().sanitized();
    if once != twice {
        app.err = Some((
            "compiled-set-sanitize-idempotent".to_owned(),
            "CompiledDecorationSet::sanitized() is not idempotent".to_owned(),
        ));
        return;
    }
    if once.rules.len() > MAX_DECORATION_RULES {
        app.err = Some((
            "compiled-set-rule-cap".to_owned(),
            format!("rules len {} > {MAX_DECORATION_RULES}", once.rules.len()),
        ));
        return;
    }
    app.set = once;
}

fn tab_strip(focused: bool, urgent: bool) -> TabStripSpec {
    TabStripSpec {
        position: TabPosition::Top,
        place_within_column: true,
        tabs: vec![
            TabEntrySpec {
                id: WindowId(1),
                active: focused,
                urgent,
            },
            TabEntrySpec {
                id: WindowId(2),
                active: !focused,
                urgent: false,
            },
        ],
    }
}

fn evaluate_context(app: &mut DecoApp, action: DecoAction) {
    let DecoAction::EvaluateContext {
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
    } = action
    else {
        unreachable!("expected EvaluateContext")
    };
    let strip = tab_strip(focused, urgent);
    let ctx = WindowDecorationContext {
        window_id: WindowId(1),
        focused,
        grabbed,
        moving: false,
        drop_target,
        floating,
        fullscreen,
        urgent,
        xwayland,
        is_light,
        decoration_style: if with_tabs {
            DecorationStyle::TabStrip
        } else {
            DecorationStyle::TilingBorder
        },
        layout_id: "kylver.scroll",
        workspace,
        window_count,
        app_id: &app_id,
        title: &title,
        in_overview,
        overview_selected: in_overview && focused,
        overview_hovered: false,
        scale: scale_pct as f32 / 100.0,
        tab_strip: with_tabs.then_some(&strip),
    };
    app.err = check_evaluation(app, &ctx).err();
}

fn check_evaluation(
    app: &mut DecoApp,
    ctx: &WindowDecorationContext<'_>,
) -> Result<(), (String, String)> {
    // Pure Rust evaluation
    let spec = app.set.evaluate(ctx);
    verify_spec_sanitized(&spec)?;
    // Rule evaluation determinism & agreement with manual fold
    let mut manual = app.set.base.clone();
    for r in &app.set.rules {
        if r.when.matches(ctx) {
            manual.apply_patch(&r.patch);
        }
    }
    if spec != manual.sanitized() {
        return Err((
            "evaluate-matches-manual-cascade".to_owned(),
            "CompiledDecorationSet::evaluate disagreed with sequential rule cascade".to_owned(),
        ));
    }

    // Luau registry evaluation
    let reg_spec = app.registry.resolve(ctx, app.theme_revision);
    verify_spec_sanitized(&reg_spec)
}

fn collapse_stars(pattern: &str) -> String {
    let mut collapsed = String::new();
    let mut prev_star = false;
    for ch in pattern.chars() {
        if ch == '*' {
            if !prev_star {
                collapsed.push('*');
            }
            prev_star = true;
        } else {
            collapsed.push(ch);
            prev_star = false;
        }
    }
    collapsed
}

fn check_matcher(app: &mut DecoApp, pattern: String, candidate: &str) {
    let m = StringMatcher::new(pattern.clone());
    let matched = m.matches(candidate);
    // Exact (no wildcard) must equal eq_ignore_ascii_case
    if !pattern.contains('*') && matched != candidate.eq_ignore_ascii_case(&pattern) {
        app.err = Some((
            "string-matcher-exact".to_owned(),
            format!("exact mismatch for pat={pattern:?}, cand={candidate:?}"),
        ));
        return;
    }
    // Collapsing consecutive '*' must give identical result
    let collapsed = collapse_stars(&pattern);
    if StringMatcher::new(collapsed.clone()).matches(candidate) != matched {
        app.err = Some((
            "string-matcher-star-collapse".to_owned(),
            format!("pattern {pattern:?} vs collapsed {collapsed:?} disagreed on {candidate:?}"),
        ));
        return;
    }
    // Case-insensitivity on ASCII uppercase/lowercase
    if m.matches(&candidate.to_ascii_uppercase()) != matched
        || m.matches(&candidate.to_ascii_lowercase()) != matched
    {
        app.err = Some((
            "string-matcher-ascii-icase".to_owned(),
            format!("case sensitivity bug for pat={pattern:?}, cand={candidate:?}"),
        ));
    }
}

pub struct CoreDecorationsTest;

impl Test for CoreDecorationsTest {
    type State = ();
    type Action = DecoAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "core_decorations".to_owned(),
            description: Some("kylver-core::decoration IR/sanitization/rules/fingerprint and kylver-luau::decoration registry & dynamic resolve".to_owned()),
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
