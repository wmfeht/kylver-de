use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;

use kylver_core::{
    BorderDashSpec, BorderGradientSpec, BorderLayerSpec, BorderPaint, BorderPlacement,
    BorderWidths, ColorRef, CompiledDecorationSet, CornerRadiusSpec, DecorationPatch,
    DecorationProvider, DecorationRule, DecorationSpec, DecorationStyle, DecorationTransitionSpec,
    GlowLayerSpec, GlowPlacement, GlowPulseSpec, GradientKind, GradientStopSpec, MAX_BLUR_PX,
    MAX_BORDER_WIDTH_PX, MAX_DECORATION_BORDERS, MAX_DECORATION_GLOWS,
    MAX_DECORATION_GRADIENT_STOPS, MAX_DECORATION_RULES, MAX_DECORATION_SHADOWS, MAX_OFFSET_PX,
    MAX_RADIUS_PX, MAX_SPREAD_PX, MIN_SPREAD_PX, RadiusKind, RulePredicate, ShadowLayerSpec,
    StringMatcher, TabEntrySpec, TabPosition, TabStripSpec, WindowDecorationContext, WindowId,
};
use kylver_luau::decoration::{
    DecorationPluginRegistry, LuauDecorationPlugin, MINIMAL_DECORATION_ID, NEON_DECORATION_ID,
};
use kylver_tokens::{DEFAULT_DECORATION_ID, Rgba};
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

fn verify_spec_sanitized(spec: &DecorationSpec) -> Result<(), (String, String)> {
    if spec.borders.len() > MAX_DECORATION_BORDERS {
        return Err((
            "cap-borders".to_owned(),
            format!(
                "borders len {} > {MAX_DECORATION_BORDERS}",
                spec.borders.len()
            ),
        ));
    }
    if spec.shadows.len() > MAX_DECORATION_SHADOWS {
        return Err((
            "cap-shadows".to_owned(),
            format!(
                "shadows len {} > {MAX_DECORATION_SHADOWS}",
                spec.shadows.len()
            ),
        ));
    }
    if spec.glows.len() > MAX_DECORATION_GLOWS {
        return Err((
            "cap-glows".to_owned(),
            format!("glows len {} > {MAX_DECORATION_GLOWS}", spec.glows.len()),
        ));
    }
    match spec.radius.kind {
        RadiusKind::Fixed(r) => {
            for v in r {
                if !v.is_finite() || !(0.0..=MAX_RADIUS_PX).contains(&v) {
                    return Err((
                        "radius-bounds".to_owned(),
                        format!("fixed radius {v} out of [0, {MAX_RADIUS_PX}]"),
                    ));
                }
            }
        }
        RadiusKind::TokenScaled { scale } => {
            if !scale.is_finite() || !(0.0..=16.0).contains(&scale) {
                return Err((
                    "radius-scale-bounds".to_owned(),
                    format!("token scale {scale} out of [0, 16]"),
                ));
            }
        }
    }
    for b in &spec.borders {
        for w in b.widths.as_trbl() {
            if !w.is_finite() || !(0.0..=MAX_BORDER_WIDTH_PX).contains(&w) {
                return Err((
                    "border-width-bounds".to_owned(),
                    format!("border width {w} out of [0, {MAX_BORDER_WIDTH_PX}]"),
                ));
            }
        }
        if !b.inset.is_finite() || !(-32.0..=32.0).contains(&b.inset) {
            return Err((
                "border-inset-bounds".to_owned(),
                format!("border inset {} out of bounds", b.inset),
            ));
        }
        if !b.opacity.is_finite() || !(0.0..=1.0).contains(&b.opacity) {
            return Err((
                "border-opacity-bounds".to_owned(),
                format!("border opacity {} out of [0,1]", b.opacity),
            ));
        }
        if let BorderPaint::Gradient(g) = &b.paint {
            if g.stops.len() < 2 || g.stops.len() > MAX_DECORATION_GRADIENT_STOPS {
                return Err((
                    "gradient-stop-count".to_owned(),
                    format!("gradient stops len {} invalid", g.stops.len()),
                ));
            }
            if !g.angle_deg.is_finite() || !(0.0..360.0).contains(&g.angle_deg) {
                return Err((
                    "gradient-angle-bounds".to_owned(),
                    format!("gradient angle_deg {} not in [0, 360)", g.angle_deg),
                ));
            }
            for win in g.stops.windows(2) {
                if win[0].pos > win[1].pos {
                    return Err((
                        "gradient-stops-sorted".to_owned(),
                        format!("gradient stops unsorted: {} > {}", win[0].pos, win[1].pos),
                    ));
                }
            }
        }
        if let Some(d) = b.dash
            && (!d.dash.is_finite()
                || !(1.0..=256.0).contains(&d.dash)
                || !d.gap.is_finite()
                || !(1.0..=256.0).contains(&d.gap)
                || !d.phase.is_finite()
                || !d.speed.is_finite()
                || !(-512.0..=512.0).contains(&d.speed))
        {
            return Err((
                "dash-bounds".to_owned(),
                format!("border dash invalid: {d:?}"),
            ));
        }
    }
    for s in &spec.shadows {
        if !s.x.is_finite()
            || !(-MAX_OFFSET_PX..=MAX_OFFSET_PX).contains(&s.x)
            || !s.y.is_finite()
            || !(-MAX_OFFSET_PX..=MAX_OFFSET_PX).contains(&s.y)
            || !s.blur.is_finite()
            || !(0.0..=MAX_BLUR_PX).contains(&s.blur)
            || !s.spread.is_finite()
            || !(MIN_SPREAD_PX..=MAX_SPREAD_PX).contains(&s.spread)
            || !s.opacity.is_finite()
            || !(0.0..=1.0).contains(&s.opacity)
        {
            return Err((
                "shadow-bounds".to_owned(),
                format!("shadow out of bounds: {s:?}"),
            ));
        }
    }
    for g in &spec.glows {
        if !g.x.is_finite()
            || !(-MAX_OFFSET_PX..=MAX_OFFSET_PX).contains(&g.x)
            || !g.y.is_finite()
            || !(-MAX_OFFSET_PX..=MAX_OFFSET_PX).contains(&g.y)
            || !g.blur.is_finite()
            || !(0.0..=MAX_BLUR_PX).contains(&g.blur)
            || !g.spread.is_finite()
            || !(MIN_SPREAD_PX..=MAX_SPREAD_PX).contains(&g.spread)
            || !g.opacity.is_finite()
            || !(0.0..=1.0).contains(&g.opacity)
        {
            return Err((
                "glow-bounds".to_owned(),
                format!("glow out of bounds: {g:?}"),
            ));
        }
        if let Some(p) = g.pulse
            && (!p.period_secs.is_finite()
                || !(0.2..=60.0).contains(&p.period_secs)
                || !p.min_opacity.is_finite()
                || !p.max_opacity.is_finite()
                || p.min_opacity < 0.0
                || p.max_opacity > 1.0
                || p.min_opacity > p.max_opacity)
        {
            return Err((
                "glow-pulse-bounds".to_owned(),
                format!("glow pulse invalid: {p:?}"),
            ));
        }
    }
    let resanitized = spec.clone().sanitized();
    if *spec != resanitized {
        return Err((
            "sanitize-idempotent".to_owned(),
            format!("spec != spec.sanitized():\n orig={spec:?}\n sani={resanitized:?}"),
        ));
    }
    Ok(())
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
                let count = if overflow_layers { 10 } else { 1 };
                let borders = (0..count)
                    .map(|_| BorderLayerSpec {
                        widths: BorderWidths::Uniform(border_width),
                        ..BorderLayerSpec::default()
                    })
                    .collect();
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
                    patch: DecorationPatch {
                        enabled: if disable { Some(false) } else { None },
                        borders: Some(borders),
                        ..DecorationPatch::default()
                    },
                };
                app.set.rules.push(rule);
            }

            DecoAction::SanitizeSet => {
                let once = app.set.clone().sanitized();
                let twice = once.clone().sanitized();
                if once != twice {
                    app.err = Some((
                        "compiled-set-sanitize-idempotent".to_owned(),
                        "CompiledDecorationSet::sanitized() is not idempotent".to_owned(),
                    ));
                    return Ok(());
                }
                if once.rules.len() > MAX_DECORATION_RULES {
                    app.err = Some((
                        "compiled-set-rule-cap".to_owned(),
                        format!("rules len {} > {MAX_DECORATION_RULES}", once.rules.len()),
                    ));
                    return Ok(());
                }
                app.set = once;
            }

            DecoAction::ResetSetToBuiltin => {
                app.set = CompiledDecorationSet::builtin_default();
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
                let strip = TabStripSpec {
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

                // Pure Rust evaluation
                let spec = app.set.evaluate(&ctx);
                if let Err(e) = verify_spec_sanitized(&spec) {
                    app.err = Some(e);
                    return Ok(());
                }

                // Rule evaluation determinism & agreement with manual fold
                let mut manual = app.set.base.clone();
                for r in &app.set.rules {
                    if r.when.matches(&ctx) {
                        manual.apply_patch(&r.patch);
                    }
                }
                if spec != manual.sanitized() {
                    app.err = Some((
                        "evaluate-matches-manual-cascade".to_owned(),
                        "CompiledDecorationSet::evaluate disagreed with sequential rule cascade"
                            .to_owned(),
                    ));
                    return Ok(());
                }

                // Luau registry evaluation
                let reg_spec = app.registry.resolve(&ctx, app.theme_revision);
                if let Err(e) = verify_spec_sanitized(&reg_spec) {
                    app.err = Some(e);
                    return Ok(());
                }
            }

            DecoAction::TestExtremeSanitize {
                use_nan,
                use_inf,
                angle_deg,
                stop_count,
                min_op,
                max_op,
            } => {
                let bad = if use_nan {
                    f32::NAN
                } else if use_inf {
                    f32::INFINITY
                } else {
                    -9999.0
                };
                let stops: Vec<GradientStopSpec> = (0..stop_count)
                    .map(|i| GradientStopSpec {
                        pos: if i % 2 == 0 {
                            1.0 - (i as f32 * 0.25)
                        } else {
                            bad
                        },
                        color: ColorRef::Token {
                            name: " border.accent ".to_owned(),
                            alpha: Some(bad),
                            lighten: bad,
                        },
                    })
                    .collect();
                let spec = DecorationSpec {
                    enabled: true,
                    radius: CornerRadiusSpec {
                        kind: RadiusKind::Fixed([bad, 1000.0, -50.0, 12.0]),
                        continuous: true,
                        scale_with_roundness: true,
                    },
                    borders: (0..8)
                        .map(|_| BorderLayerSpec {
                            enabled: true,
                            widths: BorderWidths::Sides {
                                top: bad,
                                right: 999.0,
                                bottom: -5.0,
                                left: 2.0,
                            },
                            placement: BorderPlacement::Center,
                            inset: bad,
                            paint: BorderPaint::Gradient(BorderGradientSpec {
                                kind: GradientKind::Conic,
                                angle_deg: if use_nan { f32::NAN } else { angle_deg },
                                speed_deg_per_sec: bad,
                                stops: stops.clone(),
                            }),
                            dash: Some(BorderDashSpec {
                                dash: bad,
                                gap: -10.0,
                                phase: bad,
                                speed: 9999.0,
                            }),
                            opacity: bad,
                        })
                        .collect(),
                    shadows: (0..8)
                        .map(|_| ShadowLayerSpec {
                            enabled: true,
                            x: bad,
                            y: 999.0,
                            blur: bad,
                            spread: -999.0,
                            color: ColorRef::Rgba(Rgba {
                                r: bad,
                                g: 2.0,
                                b: -1.0,
                                a: bad,
                            }),
                            opacity: bad,
                            punch_out: true,
                        })
                        .collect(),
                    glows: (0..8)
                        .map(|_| GlowLayerSpec {
                            enabled: true,
                            placement: GlowPlacement::Inner,
                            x: -999.0,
                            y: bad,
                            blur: 999.0,
                            spread: 999.0,
                            color: ColorRef::token("surface.accent"),
                            opacity: bad,
                            pulse: Some(GlowPulseSpec {
                                period_secs: bad,
                                min_opacity: min_op,
                                max_opacity: max_op,
                            }),
                        })
                        .collect(),
                    transition: DecorationTransitionSpec {
                        enabled: true,
                        stiffness: Some(bad),
                        damping: Some(bad),
                    },
                };
                let sanitized = spec.sanitized();
                if let Err(e) = verify_spec_sanitized(&sanitized) {
                    app.err = Some(e);
                }
            }

            DecoAction::TestStringMatcher { pattern, candidate } => {
                let m = StringMatcher::new(pattern.clone());
                let matched = m.matches(&candidate);
                // Exact (no wildcard) must equal eq_ignore_ascii_case
                if !pattern.contains('*') && matched != candidate.eq_ignore_ascii_case(&pattern) {
                    app.err = Some((
                        "string-matcher-exact".to_owned(),
                        format!("exact mismatch for pat={pattern:?}, cand={candidate:?}"),
                    ));
                    return Ok(());
                }
                // Collapsing consecutive '*' must give identical result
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
                if StringMatcher::new(collapsed.clone()).matches(&candidate) != matched {
                    app.err = Some((
                        "string-matcher-star-collapse".to_owned(),
                        format!(
                            "pattern {pattern:?} vs collapsed {collapsed:?} disagreed on {candidate:?}"
                        ),
                    ));
                    return Ok(());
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

            DecoAction::TestFingerprintSensitivity => {
                let base = WindowDecorationContext::default();
                let base_fp = base.state_fingerprint();
                if base_fp != base.state_fingerprint() {
                    app.err = Some((
                        "fingerprint-deterministic".to_owned(),
                        "state_fingerprint not deterministic".to_owned(),
                    ));
                    return Ok(());
                }
                let strip_a = TabStripSpec {
                    position: TabPosition::Top,
                    place_within_column: false,
                    tabs: vec![TabEntrySpec {
                        id: WindowId(1),
                        active: true,
                        urgent: false,
                    }],
                };
                let strip_b = TabStripSpec {
                    position: TabPosition::Bottom,
                    place_within_column: false,
                    tabs: vec![TabEntrySpec {
                        id: WindowId(1),
                        active: true,
                        urgent: false,
                    }],
                };
                let variants: Vec<(&str, WindowDecorationContext<'_>)> = vec![
                    (
                        "window_id",
                        WindowDecorationContext {
                            window_id: WindowId(9),
                            ..base.clone()
                        },
                    ),
                    (
                        "focused",
                        WindowDecorationContext {
                            focused: true,
                            ..base.clone()
                        },
                    ),
                    (
                        "grabbed",
                        WindowDecorationContext {
                            grabbed: true,
                            ..base.clone()
                        },
                    ),
                    (
                        "drop_target",
                        WindowDecorationContext {
                            drop_target: true,
                            ..base.clone()
                        },
                    ),
                    (
                        "floating",
                        WindowDecorationContext {
                            floating: true,
                            ..base.clone()
                        },
                    ),
                    (
                        "fullscreen",
                        WindowDecorationContext {
                            fullscreen: true,
                            ..base.clone()
                        },
                    ),
                    (
                        "urgent",
                        WindowDecorationContext {
                            urgent: true,
                            ..base.clone()
                        },
                    ),
                    (
                        "xwayland",
                        WindowDecorationContext {
                            xwayland: true,
                            ..base.clone()
                        },
                    ),
                    (
                        "is_light",
                        WindowDecorationContext {
                            is_light: true,
                            ..base.clone()
                        },
                    ),
                    (
                        "decoration_style",
                        WindowDecorationContext {
                            decoration_style: DecorationStyle::None,
                            ..base.clone()
                        },
                    ),
                    (
                        "layout_id",
                        WindowDecorationContext {
                            layout_id: "kylver.dwindle",
                            ..base.clone()
                        },
                    ),
                    (
                        "workspace",
                        WindowDecorationContext {
                            workspace: 2,
                            ..base.clone()
                        },
                    ),
                    (
                        "window_count",
                        WindowDecorationContext {
                            window_count: 3,
                            ..base.clone()
                        },
                    ),
                    (
                        "app_id",
                        WindowDecorationContext {
                            app_id: "foot",
                            ..base.clone()
                        },
                    ),
                    (
                        "title",
                        WindowDecorationContext {
                            title: "Shell",
                            ..base.clone()
                        },
                    ),
                    (
                        "in_overview",
                        WindowDecorationContext {
                            in_overview: true,
                            ..base.clone()
                        },
                    ),
                    (
                        "overview_selected",
                        WindowDecorationContext {
                            overview_selected: true,
                            ..base.clone()
                        },
                    ),
                    (
                        "overview_hovered",
                        WindowDecorationContext {
                            overview_hovered: true,
                            ..base.clone()
                        },
                    ),
                    (
                        "scale",
                        WindowDecorationContext {
                            scale: 0.5,
                            ..base.clone()
                        },
                    ),
                    (
                        "tab_strip_some",
                        WindowDecorationContext {
                            tab_strip: Some(&strip_a),
                            ..base.clone()
                        },
                    ),
                    (
                        "tab_strip_pos",
                        WindowDecorationContext {
                            tab_strip: Some(&strip_b),
                            ..base.clone()
                        },
                    ),
                ];
                let mut seen = BTreeSet::new();
                seen.insert(base_fp);
                for (label, ctx) in &variants {
                    let fp = ctx.state_fingerprint();
                    if fp == base_fp {
                        app.err = Some((
                            "fingerprint-mutation-collision".to_owned(),
                            format!("mutating {label} produced same fingerprint as default"),
                        ));
                        return Ok(());
                    }
                    seen.insert(fp);
                }
                if seen.len() != variants.len() + 1 {
                    app.err = Some((
                        "fingerprint-distinct-variants".to_owned(),
                        format!(
                            "fingerprint collision among {} variants (unique={})",
                            variants.len() + 1,
                            seen.len()
                        ),
                    ));
                }
            }

            DecoAction::SwitchPack(raw) => {
                let resolved = app.registry.resolve_id(&raw);
                match app.registry.set_active(&raw) {
                    Ok(canonical) => {
                        if app.registry.active_id() != canonical {
                            app.err = Some((
                                "registry-set-active-match".to_owned(),
                                format!(
                                    "set_active({raw:?}) returned {canonical:?} but active_id={:?}",
                                    app.registry.active_id()
                                ),
                            ));
                        }
                    }
                    Err(_) => {
                        if resolved.is_some()
                            && app
                                .registry
                                .ordered_decoration_ids()
                                .contains(resolved.as_ref().unwrap())
                        {
                            // Only fail if it was a valid loaded pack
                            app.err = Some((
                                "registry-set-active-loaded-failed".to_owned(),
                                format!("set_active({raw:?}) failed despite being loaded"),
                            ));
                        }
                    }
                }
            }

            DecoAction::SyncFromTheme(raw) => {
                let prev = app.registry.active_id().to_owned();
                let changed = app.registry.sync_from_theme(&raw);
                if changed && app.registry.active_id() == prev {
                    app.err = Some((
                        "sync-from-theme-changed-flag".to_owned(),
                        format!(
                            "sync_from_theme({raw:?}) returned true without changing active_id"
                        ),
                    ));
                }
            }

            DecoAction::WriteDynamicUserPack {
                pack_id,
                corrupt,
                width_base,
            } => {
                let dir = app.user_root.join(pack_id.replace('.', "_"));
                fs::create_dir_all(&dir)
                    .map_err(|e| Failure::assert("mkdir-pack", format!("{e}")))?;
                fs::write(
                    dir.join("manifest.toml"),
                    format!(
                        "id = \"{pack_id}\"\nname = \"{pack_id}\"\nkind = \"decoration\"\nentry = \"decoration.luau\"\n"
                    ),
                )
                .map_err(|e| Failure::assert("write-manifest", format!("{e}")))?;
                let script = if corrupt {
                    "return {{{ syntax error".to_owned()
                } else {
                    format!(
                        r##"
local calls = 0
return {{
    base = {{
        border = {{ width = {width_base}, color = "border.subtle" }},
        radius = {{ tl = 8, tr = 8, br = 8, bl = 8 }},
    }},
    rules = {{
        {{ when = {{ focused = true }}, border = {{ width = {width_base} + 1, color = "border.accent" }} }},
        {{ when = {{ fullscreen = true }}, enabled = false }},
    }},
    resolve = function(ctx)
        calls = calls + 1
        if ctx.urgent then
            return {{ border = {{ width = math.min(32, {width_base} + calls), color = "#ff0055" }} }}
        end
        return nil
    end,
}}
"##
                    )
                };
                fs::write(dir.join("decoration.luau"), script)
                    .map_err(|e| Failure::assert("write-script", format!("{e}")))?;
                if !corrupt && let Ok(p) = LuauDecorationPlugin::load_dir(&dir) {
                    app.dynamic_plugin = Some(p);
                }
            }

            DecoAction::RescanAndReload => {
                let prev_rev = app.registry.revision();
                app.registry.rescan_and_reload();
                if app.registry.revision() != prev_rev + 1 {
                    app.err = Some((
                        "registry-reload-rev-bump".to_owned(),
                        format!(
                            "expected revision {}, got {}",
                            prev_rev + 1,
                            app.registry.revision()
                        ),
                    ));
                }
            }

            DecoAction::BumpThemeRevision => {
                app.theme_revision = app.theme_revision.saturating_add(1);
            }

            DecoAction::TestDynamicMemoization => {
                if let Some(plugin) = app.dynamic_plugin.as_mut() {
                    let ctx = WindowDecorationContext {
                        window_id: WindowId(42),
                        urgent: true,
                        ..WindowDecorationContext::default()
                    };
                    let s1 = plugin.resolve(&ctx, app.theme_revision);
                    let s2 = plugin.resolve(&ctx, app.theme_revision);
                    if s1 != s2 {
                        app.err = Some((
                            "dynamic-resolve-memoized".to_owned(),
                            format!(
                                "consecutive calls with identical (ctx, rev) differed:\n s1={s1:?}\n s2={s2:?}"
                            ),
                        ));
                        return Ok(());
                    }
                    let s3 = plugin.resolve(&ctx, app.theme_revision + 1);
                    if let Err(e) = verify_spec_sanitized(&s3) {
                        app.err = Some(e);
                        return Ok(());
                    }
                    // Because `calls` increments on urgent windows, bumping theme_revision must re-run resolve()
                    // unless width already hit the cap of 32.
                    if s1.borders[0].widths.max_width() < 32.0 && s1 == s3 {
                        app.err = Some((
                            "dynamic-resolve-rev-invalidates".to_owned(),
                            format!(
                                "bumping theme_revision did not invalidate resolve cache: {s1:?}"
                            ),
                        ));
                    }
                }
            }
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

    fn state(&self) -> () {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<DecoAction>> {
        let mut out = Vec::new();
        out.push(Choice::exact(DecoAction::AddRule {
            focused: Some(true),
            floating: None,
            fullscreen: None,
            tiled: Some(true),
            solo: None,
            app_pattern: Some("*foot*".to_owned()),
            title_pattern: None,
            workspace: Some(1),
            disable: false,
            border_width: 4.0,
            overflow_layers: false,
        }));
        out.push(Choice::exact(DecoAction::AddRule {
            focused: None,
            floating: Some(true),
            fullscreen: None,
            tiled: None,
            solo: Some(true),
            app_pattern: None,
            title_pattern: Some("Settings*".to_owned()),
            workspace: None,
            disable: false,
            border_width: 999.0,
            overflow_layers: true,
        }));
        out.push(Choice::exact(DecoAction::AddRule {
            focused: None,
            floating: None,
            fullscreen: Some(true),
            tiled: None,
            solo: None,
            app_pattern: None,
            title_pattern: None,
            workspace: None,
            disable: true,
            border_width: -5.0,
            overflow_layers: false,
        }));
        out.push(Choice::exact(DecoAction::SanitizeSet).weight(2));
        out.push(Choice::exact(DecoAction::ResetSetToBuiltin));

        for (focused, floating, fullscreen, urgent, wc, app, title, tabs) in [
            (false, false, false, false, 1, "foot", "Terminal", false),
            (
                true,
                false,
                false,
                false,
                2,
                "org.mozilla.firefox",
                "GitHub",
                true,
            ),
            (
                true,
                true,
                false,
                true,
                1,
                "kylver-settings",
                "Settings - Appearance",
                false,
            ),
            (true, false, true, false, 3, "mpv", "Video", false),
        ] {
            out.push(Choice::exact(DecoAction::EvaluateContext {
                focused,
                grabbed: floating && urgent,
                drop_target: !focused && !floating,
                floating,
                fullscreen,
                urgent,
                xwayland: wc > 2,
                is_light: wc % 2 == 0,
                window_count: wc,
                workspace: 1,
                app_id: app.to_owned(),
                title: title.to_owned(),
                in_overview: wc == 2,
                scale_pct: if wc == 2 { 52 } else { 100 },
                with_tabs: tabs,
            }));
        }

        for (use_nan, use_inf, angle, stops, min_op, max_op) in [
            (true, false, 45.0, 0, 0.8, 0.2),
            (false, true, -725.0, 1, -0.5, 2.5),
            (false, false, 1080.5, 12, 0.9, 0.1),
            (false, false, -30.0, 3, 0.2, 0.6),
        ] {
            out.push(Choice::exact(DecoAction::TestExtremeSanitize {
                use_nan,
                use_inf,
                angle_deg: angle,
                stop_count: stops,
                min_op,
                max_op,
            }));
        }

        for (pat, cand) in [
            ("firefox", "Firefox"),
            ("org.kde.*", "org.kde.dolphin"),
            ("*ghostty*", "com.mitchellh.ghostty"),
            ("***a***b***", "xxAyyBzz"),
            ("*", ""),
            ("", ""),
            ("", "nonempty"),
            ("foo*bar", "foobar"),
            ("foo*bar", "foobaz"),
            ("*übung*", "Übung"),
        ] {
            out.push(Choice::exact(DecoAction::TestStringMatcher {
                pattern: pat.to_owned(),
                candidate: cand.to_owned(),
            }));
        }

        out.push(Choice::exact(DecoAction::TestFingerprintSensitivity).weight(2));

        for pack in [
            DEFAULT_DECORATION_ID,
            NEON_DECORATION_ID,
            MINIMAL_DECORATION_ID,
            "neon",
            "minimal",
            "default",
            "user.dyn",
            "nonexistent",
        ] {
            out.push(Choice::exact(DecoAction::SwitchPack(pack.to_owned())));
            out.push(Choice::exact(DecoAction::SyncFromTheme(pack.to_owned())));
        }

        out.push(Choice::exact(DecoAction::WriteDynamicUserPack {
            pack_id: "user.dyn".to_owned(),
            corrupt: false,
            width_base: 2,
        }));
        out.push(Choice::exact(DecoAction::WriteDynamicUserPack {
            pack_id: "user.dyn".to_owned(),
            corrupt: true,
            width_base: 2,
        }));
        out.push(Choice::exact(DecoAction::WriteDynamicUserPack {
            pack_id: DEFAULT_DECORATION_ID.to_owned(),
            corrupt: false,
            width_base: 5,
        }));
        out.push(Choice::exact(DecoAction::WriteDynamicUserPack {
            pack_id: DEFAULT_DECORATION_ID.to_owned(),
            corrupt: true,
            width_base: 5,
        }));
        out.push(Choice::exact(DecoAction::RescanAndReload).weight(2));
        out.push(Choice::exact(DecoAction::BumpThemeRevision));
        out.push(Choice::exact(DecoAction::TestDynamicMemoization).weight(2));

        out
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
