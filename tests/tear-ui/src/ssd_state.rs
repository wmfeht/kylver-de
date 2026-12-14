use std::collections::HashSet;
use std::f32::consts::FRAC_PI_2;

use kylver_core::{
    Anchor, BorderDashSpec, BorderGradientSpec, BorderLayerSpec, BorderPaint, BorderWidths,
    ColorRef, CompiledDecorationSet, DecorationSpec, DecorationStyle, GlowLayerSpec, GlowPlacement,
    GlowPulseSpec, GradientKind, GradientStopSpec, Rect, ShadowLayerSpec, TabEntrySpec,
    TabPosition, TabStripSpec, WindowDecorationContext, WindowId, WindowPose,
};
use kylver_kit::KylverLook;
use kylver_ssd::{
    OVERVIEW_EMPTY_STATE_MAX_WIDTH, OVERVIEW_EMPTY_STATE_MIN_WIDTH, OVERVIEW_FILTER_BAR_MAX_WIDTH,
    OVERVIEW_FILTER_BAR_MIN_WIDTH, OverviewEmptyStateSpec, OverviewFilterBarSpec, RenderMode,
    SsdEngine, SsdHitZone, SsdMetrics, SsdNegotiationMode, SsdTabItem, SsdWindowSpec,
    SsdWindowState, compile_tab_indicator, compile_window_decoration, compute_tab_strip_layout,
    compute_titlebar_layout, hit_test_tab_segment, hit_test_window, hit_test_window_local,
    inverse_transform_point, negotiate_decoration_style, quantize_empty_state_width,
    quantize_filter_bar_width, resolve_spec,
};
use kylver_tokens::{SemanticTokens, kylver_light};
use serde::{Deserialize, Serialize};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

use crate::local_box::LocalBox;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum SsdAction {
    UpdateWindow {
        win_id: u64,
        focused: bool,
        urgent: bool,
        floating: bool,
        maximized: bool,
        fullscreen: bool,
    },
    SetCustomContinuous {
        win_id: u64,
        conic: bool,
        dashed: bool,
        pulse_glow: bool,
        punch_out: bool,
        enabled: bool,
    },
    Tick {
        dt: f32,
        animations_enabled: bool,
    },
    SyncTheme {
        light: bool,
        roundness: f32,
        animations_enabled: bool,
        bump_rev: bool,
    },
    PruneClosed {
        keep_ids: Vec<u64>,
    },
    CompileWindow {
        win_id: u64,
        w: u32,
        h: u32,
        animations_enabled: bool,
    },
    CheckTabIndicator {
        position: u8,
        within_column: bool,
        tab_count: usize,
        w: u32,
        h: u32,
    },
    CheckHitTest {
        style: u8,
        state: u8,
        floating: bool,
        maximized: bool,
        w: f32,
        h: f32,
        scale: f32,
        rotation_idx: u8,
        tab_count: usize,
    },
    CheckOverviewHud {
        query: String,
        matched: usize,
        total: usize,
        workspace: u32,
        max_width: u32,
    },
}

pub struct SsdApp {
    pub engine: SsdEngine,
    pub set: CompiledDecorationSet,
    pub tokens: SemanticTokens,
    pub theme_rev: u64,
    pub last_revision: u64,
    pub animations_enabled: bool,
    pub tracked: HashSet<u64>,
    pub invariant_err: Option<(String, String)>,
}

#[derive(Clone, Debug, Serialize)]
pub struct SsdSnap {
    pub revision: u64,
    pub theme_rev: u64,
    pub animating: bool,
    pub tracked_count: usize,
}

fn forward_transform(pose: &WindowPose, lx: f32, ly: f32) -> (f32, f32) {
    let ax = pose.rect.width * pose.anchor.x;
    let ay = pose.rect.height * pose.anchor.y;
    let ox = pose.rect.x + ax;
    let oy = pose.rect.y + ay;
    let sx = (lx - ax) * pose.scale;
    let sy = (ly - ay) * pose.scale;
    let (sin_r, cos_r) = pose.rotation.sin_cos();
    let rx = sx * cos_r - sy * sin_r;
    let ry = sx * sin_r + sy * cos_r;
    (ox + rx, oy + ry)
}

pub struct SsdHost;

impl Host for SsdHost {
    type App = LocalBox<SsdApp>;
    type Action = SsdAction;
    type Reply = ();
    type Snap = SsdSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<LocalBox<SsdApp>, Failure> {
        LocalBox::new(|| {
            let tokens = SemanticTokens::dark_default();
            let engine = SsdEngine::new(&tokens, 1);
            Ok(SsdApp {
                engine,
                set: CompiledDecorationSet::builtin_default(),
                tokens,
                theme_rev: 1,
                last_revision: 0,
                animations_enabled: true,
                tracked: HashSet::new(),
                invariant_err: None,
            })
        })
    }

    fn act(
        &self,
        app: &mut LocalBox<SsdApp>,
        action: SsdAction,
        _ctx: &HostCtx,
    ) -> Result<(), Failure> {
        app.exec(move |app| {
        app.invariant_err = None;
        let rev_before = app.engine.revision();

        match action {
            SsdAction::UpdateWindow {
                win_id,
                focused,
                urgent,
                floating,
                maximized,
                fullscreen,
            } => {
                let ctx = WindowDecorationContext {
                    window_id: WindowId(win_id),
                    focused,
                    urgent,
                    floating,
                    grabbed: maximized,
                    fullscreen,
                    ..WindowDecorationContext::default()
                };
                app.engine
                    .update_window(&mut app.set, &ctx, &app.tokens, app.theme_rev);
                app.tracked.insert(win_id);
            }
            SsdAction::SetCustomContinuous {
                win_id,
                conic,
                dashed,
                pulse_glow,
                punch_out,
                enabled,
            } => {
                let mut borders = Vec::new();
                if conic {
                    borders.push(BorderLayerSpec {
                        widths: BorderWidths::Uniform(3.0),
                        paint: BorderPaint::Gradient(BorderGradientSpec {
                            kind: GradientKind::Conic,
                            angle_deg: 45.0,
                            speed_deg_per_sec: 30.0,
                            stops: vec![
                                GradientStopSpec {
                                    pos: 0.0,
                                    color: ColorRef::token("border.accent"),
                                },
                                GradientStopSpec {
                                    pos: 0.5,
                                    color: ColorRef::token("border.danger"),
                                },
                                GradientStopSpec {
                                    pos: 1.0,
                                    color: ColorRef::token("border.accent"),
                                },
                            ],
                        }),
                        ..BorderLayerSpec::default()
                    });
                } else if dashed {
                    borders.push(BorderLayerSpec {
                        widths: BorderWidths::Uniform(2.0),
                        dash: Some(BorderDashSpec {
                            dash: 8.0,
                            gap: 4.0,
                            phase: 0.0,
                            speed: 15.0,
                        }),
                        ..BorderLayerSpec::default()
                    });
                }
                let shadows = vec![ShadowLayerSpec {
                    enabled: true,
                    x: 0.0,
                    y: 4.0,
                    blur: 16.0,
                    spread: 2.0,
                    opacity: 0.5,
                    punch_out,
                    ..ShadowLayerSpec::default()
                }];
                let glows = if pulse_glow {
                    vec![GlowLayerSpec {
                        enabled: true,
                        placement: GlowPlacement::Outer,
                        blur: 12.0,
                        opacity: 0.4,
                        pulse: Some(GlowPulseSpec {
                            min_opacity: 0.2,
                            max_opacity: 0.8,
                            period_secs: 2.0,
                        }),
                        ..GlowLayerSpec::default()
                    }]
                } else {
                    Vec::new()
                };
                let spec = DecorationSpec {
                    enabled,
                    borders,
                    shadows,
                    glows,
                    ..DecorationSpec::default()
                };
                let look = KylverLook::from_tokens(&app.tokens);
                let resolved = resolve_spec(&spec, &app.tokens, &look);
                // Also directly test compile_window_decoration on custom resolved spec.
                let comp = compile_window_decoration(&resolved, 640, 480, 0.5, true);
                if let Err(e) = check_compiled_decoration(&comp, 640, 480) {
                    app.invariant_err = Some(e);
                }
                // Test DecorationAnimator directly with custom continuous decoration!
                let mut anim = kylver_ssd::DecorationAnimator::new();
                let _ = anim.set_target(WindowId(win_id), resolved.clone(), true);
                if resolved.has_continuous_animation()
                    && anim.is_window_transitioning(WindowId(win_id), true)
                    && !anim.is_animating()
                {
                    app.invariant_err = Some((
                        "animator-is-animating-matches-continuous".to_owned(),
                        format!(
                            "set_target installed continuous decoration for win {win_id}: is_window_transitioning=true but is_animating=false"
                        ),
                    ));
                }
            }
            SsdAction::Tick {
                dt,
                animations_enabled,
            } => {
                app.animations_enabled = animations_enabled;
                let _ = app.engine.tick(dt, animations_enabled);
            }
            SsdAction::SyncTheme {
                light,
                roundness,
                animations_enabled,
                bump_rev,
            } => {
                let mut t = if light {
                    kylver_light()
                } else {
                    SemanticTokens::dark_default()
                };
                t.roundness = roundness;
                t.motion.animations_enabled = animations_enabled;
                app.tokens = t;
                app.animations_enabled = animations_enabled;
                if bump_rev {
                    app.theme_rev += 1;
                }
                app.engine.sync_theme(&app.tokens, app.theme_rev);
            }
            SsdAction::PruneClosed { keep_ids } => {
                let live: HashSet<WindowId> = keep_ids.iter().copied().map(WindowId).collect();
                app.engine.prune_closed(&live);
                app.tracked.retain(|id| keep_ids.contains(id));
            }
            SsdAction::CompileWindow {
                win_id,
                w,
                h,
                animations_enabled,
            } => {
                let comp = app
                    .engine
                    .compile_window(WindowId(win_id), w, h, animations_enabled);
                if let Err(e) = check_compiled_decoration(&comp, w, h) {
                    app.invariant_err = Some(e);
                }
            }
            SsdAction::CheckTabIndicator {
                position,
                within_column,
                tab_count,
                w,
                h,
            } => {
                let pos = match position % 4 {
                    0 => TabPosition::Left,
                    1 => TabPosition::Right,
                    2 => TabPosition::Top,
                    _ => TabPosition::Bottom,
                };
                let tabs: Vec<TabEntrySpec> = (0..tab_count)
                    .map(|i| TabEntrySpec {
                        id: WindowId(100 + i as u64),
                        active: i == 0,
                        urgent: i == 1,
                    })
                    .collect();
                let spec = TabStripSpec {
                    position: pos,
                    place_within_column: within_column,
                    tabs,
                };
                let look = KylverLook::from_tokens(&app.tokens);
                match compile_tab_indicator(&spec, w, h, &look, app.theme_rev) {
                    None => {
                        if tab_count > 0 && w > 0 && h > 0 {
                            app.invariant_err = Some((
                                "tab-indicator-nonempty".to_owned(),
                                format!(
                                    "compile_tab_indicator returned None for tab_count={tab_count}, w={w}, h={h}"
                                ),
                            ));
                        }
                    }
                    Some(compiled) => {
                        if compiled.segments.len() != tab_count
                            || compiled.instances.len() != tab_count
                        {
                            app.invariant_err = Some((
                                "tab-indicator-count-match".to_owned(),
                                format!(
                                    "expected {tab_count} segments/instances, got {}/{}",
                                    compiled.segments.len(),
                                    compiled.instances.len()
                                ),
                            ));
                        } else {
                            // Check pairwise disjointness & hit-test center of positive-area segments.
                            for (i, &(wid, r)) in compiled.segments.iter().enumerate() {
                                if !r.x.is_finite()
                                    || !r.y.is_finite()
                                    || !r.width.is_finite()
                                    || !r.height.is_finite()
                                    || r.width < 0.0
                                    || r.height < 0.0
                                {
                                    app.invariant_err = Some((
                                        "tab-segment-rect-finite".to_owned(),
                                        format!("invalid segment rect {r:?}"),
                                    ));
                                    break;
                                }
                                if r.width > 0.0 && r.height > 0.0 {
                                    let cx = r.x + r.width * 0.5;
                                    let cy = r.y + r.height * 0.5;
                                    let hit = hit_test_tab_segment(&compiled, cx, cy);
                                    if hit != Some(wid) {
                                        app.invariant_err = Some((
                                            "tab-segment-center-hits-self".to_owned(),
                                            format!(
                                                "pos={pos:?} within={within_column} w={w} h={h} tabs={tab_count} seg[{i}] rect={r:?} center=({cx},{cy}) hit={hit:?} != Some({wid:?})"
                                            ),
                                        ));
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
            }
            SsdAction::CheckHitTest {
                style,
                state,
                floating,
                maximized,
                w,
                h,
                scale,
                rotation_idx,
                tab_count,
            } => {
                let dec_style = match style % 4 {
                    0 => DecorationStyle::None,
                    1 => DecorationStyle::TilingBorder,
                    2 => DecorationStyle::TabStrip,
                    _ => DecorationStyle::FloatingTitlebar,
                };
                // Fullscreen negotiation invariant.
                for mode in [
                    SsdNegotiationMode::PreferSsd,
                    SsdNegotiationMode::ForceSsd,
                    SsdNegotiationMode::AllowCsd,
                ] {
                    if negotiate_decoration_style(mode, dec_style, true, true)
                        != DecorationStyle::None
                    {
                        app.invariant_err = Some((
                            "fullscreen-disables-ssd".to_owned(),
                            format!("fullscreen with {mode:?} did not return None"),
                        ));
                    }
                }
                let win_state = match state % 4 {
                    0 => SsdWindowState::Normal,
                    1 => SsdWindowState::Focused,
                    2 => SsdWindowState::Grabbed,
                    _ => SsdWindowState::DropTarget,
                };
                let rotation = match rotation_idx % 4 {
                    0 => 0.0,
                    1 => 0.3,
                    2 => -0.3,
                    _ => FRAC_PI_2,
                };
                let pose = WindowPose {
                    rect: Rect::new(100.0, 80.0, w, h),
                    scale,
                    anchor: Anchor { x: 0.5, y: 0.5 },
                    rotation,
                    opacity: 1.0,
                    decorations: dec_style,
                    ..WindowPose::default()
                };
                let tabs: Vec<SsdTabItem> = (0..tab_count)
                    .map(|i| SsdTabItem {
                        window_id: WindowId(200 + i as u64),
                        title: format!("Tab {i}"),
                        app_id: "foot".to_owned(),
                        active: i == 0,
                        focused: i == 0,
                    })
                    .collect();
                let spec = SsdWindowSpec {
                    window_id: WindowId(50),
                    title: "Test Window".to_owned(),
                    app_id: "foot".to_owned(),
                    style: dec_style,
                    state: win_state,
                    is_floating: floating,
                    is_maximized: maximized,
                    pose: pose.clone(),
                    tabs,
                    hovered_zone: None,
                };
                let metrics = SsdMetrics::from_tokens(&app.tokens);

                // Round-trip interior point.
                if w > 4.0 && h > 4.0 && scale > 0.01 {
                    let (wx, wy) = forward_transform(&pose, w * 0.5, h * 0.5);
                    if let Some((rx, ry)) = inverse_transform_point(&pose, wx, wy) {
                        if (rx - w * 0.5).abs() > 1e-2 || (ry - h * 0.5).abs() > 1e-2 {
                            app.invariant_err = Some((
                                "inverse-transform-roundtrip".to_owned(),
                                format!("roundtrip ({rx},{ry}) != ({},{})", w * 0.5, h * 0.5),
                            ));
                        }
                    } else {
                        app.invariant_err = Some((
                            "inverse-transform-center-some".to_owned(),
                            format!("center failed inverse_transform for pose {pose:?}"),
                        ));
                    }
                }

                // Titlebar button hit-test accuracy when FloatingTitlebar & tall enough for titlebar.
                let insets = metrics.insets(dec_style, win_state);
                if dec_style == DecorationStyle::FloatingTitlebar
                    && w >= 40.0
                    && h >= insets.top + insets.bottom + 20.0
                {
                    let layout = compute_titlebar_layout(w, win_state, &metrics);
                    for (btn_opt, expected) in [
                        (layout.close_button, SsdHitZone::ButtonClose),
                        (layout.maximize_button, SsdHitZone::ButtonMaximize),
                        (layout.float_button, SsdHitZone::ButtonFloat),
                    ] {
                        if let Some(btn) = btn_opt {
                            let cx = btn.x + btn.width * 0.5;
                            let cy = btn.y + btn.height * 0.5;
                            let local_hit = hit_test_window_local(&spec, &metrics, cx, cy);
                            if local_hit != Some(expected) {
                                app.invariant_err = Some((
                                    "titlebar-button-center-hits-button".to_owned(),
                                    format!(
                                        "w={w} h={h} state={win_state:?} floating={floating} max={maximized} btn={btn:?} center=({cx},{cy}) hit={local_hit:?} != Some({expected:?})"
                                    ),
                                ));
                                break;
                            }
                            let (wx, wy) = forward_transform(&pose, cx, cy);
                            let _ = hit_test_window(&spec, &app.tokens, wx, wy);
                        }
                    }
                }

                // TabStrip slot bounds & non-overlap.
                if dec_style == DecorationStyle::TabStrip {
                    let slots = compute_tab_strip_layout(w, win_state, tab_count, &metrics);
                    if slots.len() != tab_count {
                        app.invariant_err = Some((
                            "tab-strip-slot-count".to_owned(),
                            format!("expected {tab_count} slots, got {}", slots.len()),
                        ));
                    }
                    for pair in slots.windows(2) {
                        if pair[0].rect.x + pair[0].rect.width > pair[1].rect.x + 1e-3 {
                            app.invariant_err = Some((
                                "tab-strip-slots-disjoint".to_owned(),
                                format!("overlapping tab slots: {:?} and {:?}", pair[0], pair[1]),
                            ));
                        }
                    }
                }
            }
            SsdAction::CheckOverviewHud {
                query,
                matched,
                total,
                workspace,
                max_width,
            } => {
                let fw = quantize_filter_bar_width(max_width);
                if !(OVERVIEW_FILTER_BAR_MIN_WIDTH..=OVERVIEW_FILTER_BAR_MAX_WIDTH).contains(&fw)
                    || (max_width >= OVERVIEW_FILTER_BAR_MIN_WIDTH && fw > max_width)
                {
                    app.invariant_err = Some((
                        "filter-bar-width-bounds".to_owned(),
                        format!("quantize_filter_bar_width({max_width}) = {fw}"),
                    ));
                }
                let ew = quantize_empty_state_width(max_width);
                if !(OVERVIEW_EMPTY_STATE_MIN_WIDTH..=OVERVIEW_EMPTY_STATE_MAX_WIDTH).contains(&ew)
                    || (max_width >= OVERVIEW_EMPTY_STATE_MIN_WIDTH && ew > max_width)
                {
                    app.invariant_err = Some((
                        "empty-state-width-bounds".to_owned(),
                        format!("quantize_empty_state_width({max_width}) = {ew}"),
                    ));
                }
                let fb = app.engine.compile_overview_filter_bar(
                    &OverviewFilterBarSpec {
                        query: query.clone(),
                        matched_count: matched,
                        total_count: total,
                        ghost_count: 0,
                        workspace,
                        max_width,
                    },
                    &app.tokens,
                    app.theme_rev,
                );
                let es = app.engine.compile_overview_empty_state(
                    &OverviewEmptyStateSpec {
                        query,
                        workspace,
                        max_width,
                    },
                    &app.tokens,
                    app.theme_rev,
                );
                if fb.instances.is_empty() || es.instances.is_empty() {
                    app.invariant_err = Some((
                        "overview-hud-nonempty".to_owned(),
                        "overview HUD compiled zero instances".to_owned(),
                    ));
                }
            }
        }

        if app.engine.revision() < rev_before {
            app.invariant_err = Some((
                "revision-monotonic".to_owned(),
                format!(
                    "revision decreased: {rev_before} -> {}",
                    app.engine.revision()
                ),
            ));
        }
        app.last_revision = app.engine.revision();
        });
        Ok(())
    }

    fn observe(&self, app: &LocalBox<SsdApp>, _ctx: &HostCtx) -> Option<SsdSnap> {
        app.exec(|app| {
            Some(SsdSnap {
                revision: app.engine.revision(),
                theme_rev: app.theme_rev,
                animating: app.engine.is_animating(),
                tracked_count: app.tracked.len(),
            })
        })
    }
}

fn check_compiled_decoration(
    comp: &kylver_ssd::CompiledWindowDecoration,
    w: u32,
    h: u32,
) -> Result<(), (String, String)> {
    let half_min = (w.min(h) as f32) * 0.5;
    for r in comp.client_radii {
        if !r.is_finite() || r < 0.0 || (w > 0 && h > 0 && r > half_min + 1e-3) {
            return Err((
                "compiled-client-radii-bounds".to_owned(),
                format!("invalid client_radius {r} for {w}x{h}"),
            ));
        }
    }
    for pass in [comp.underlay.as_ref(), comp.overlay.as_ref()]
        .into_iter()
        .flatten()
    {
        if let RenderMode::NineSlice {
            patch_width,
            patch_height,
            slice_left,
            slice_top,
            slice_right,
            slice_bottom,
            ..
        } = pass.mode
            && (slice_left + slice_right > patch_width || slice_top + slice_bottom > patch_height)
        {
            return Err((
                "nine-slice-bounds".to_owned(),
                format!(
                    "slices ({slice_left}+{slice_right}, {slice_top}+{slice_bottom}) exceed patch ({patch_width}, {patch_height})"
                ),
            ));
        }
        for inst in &pass.instances {
            for f in inst
                .rect
                .iter()
                .chain(inst.radii.iter())
                .chain(inst.fill.iter())
                .chain(inst.border.iter())
            {
                if !f.is_finite() {
                    return Err((
                        "compiled-instance-finite".to_owned(),
                        format!("non-finite float {f} in compiled instance"),
                    ));
                }
            }
        }
    }
    Ok(())
}

pub struct SsdStateTest;

impl Test for SsdStateTest {
    type State = ();
    type Action = SsdAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "ssd-state".to_owned(),
            description: Some(
                "SsdEngine, DecorationAnimator, compiler, tab_strip, hit_test, policy, and overview HUDs"
                    .to_owned(),
            ),
            max_steps: Some(25),
            bug: None,
            services: None,
            hosts: vec!["ssd".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("ssd", SsdHost)
    }

    fn state(&self) -> () {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<SsdAction>> {
        vec![
            Choice::exact(SsdAction::UpdateWindow {
                win_id: 1,
                focused: true,
                urgent: false,
                floating: false,
                maximized: false,
                fullscreen: false,
            })
            .weight(2),
            Choice::exact(SsdAction::UpdateWindow {
                win_id: 1,
                focused: false,
                urgent: true,
                floating: true,
                maximized: false,
                fullscreen: false,
            })
            .weight(2),
            Choice::exact(SsdAction::UpdateWindow {
                win_id: 2,
                focused: true,
                urgent: false,
                floating: false,
                maximized: true,
                fullscreen: false,
            }),
            Choice::exact(SsdAction::UpdateWindow {
                win_id: 2,
                focused: false,
                urgent: false,
                floating: false,
                maximized: false,
                fullscreen: true,
            }),
            Choice::exact(SsdAction::SetCustomContinuous {
                win_id: 3,
                conic: true,
                dashed: false,
                pulse_glow: true,
                punch_out: true,
                enabled: true,
            }),
            Choice::exact(SsdAction::SetCustomContinuous {
                win_id: 3,
                conic: false,
                dashed: true,
                pulse_glow: false,
                punch_out: false,
                enabled: true,
            }),
            Choice::exact(SsdAction::SetCustomContinuous {
                win_id: 3,
                conic: false,
                dashed: false,
                pulse_glow: false,
                punch_out: true,
                enabled: false,
            }),
            Choice::exact(SsdAction::Tick {
                dt: 1.0 / 60.0,
                animations_enabled: true,
            })
            .weight(2),
            Choice::exact(SsdAction::Tick {
                dt: 0.0,
                animations_enabled: true,
            }),
            Choice::exact(SsdAction::Tick {
                dt: -1.0,
                animations_enabled: true,
            }),
            Choice::exact(SsdAction::Tick {
                dt: 10.0,
                animations_enabled: false,
            }),
            Choice::exact(SsdAction::SyncTheme {
                light: true,
                roundness: 0.0,
                animations_enabled: true,
                bump_rev: true,
            }),
            Choice::exact(SsdAction::SyncTheme {
                light: false,
                roundness: 2.0,
                animations_enabled: false,
                bump_rev: true,
            }),
            Choice::exact(SsdAction::SyncTheme {
                light: false,
                roundness: 1.0,
                animations_enabled: true,
                bump_rev: false,
            }),
            Choice::exact(SsdAction::PruneClosed { keep_ids: vec![1] }),
            Choice::exact(SsdAction::PruneClosed { keep_ids: vec![] }),
            Choice::exact(SsdAction::CompileWindow {
                win_id: 1,
                w: 800,
                h: 600,
                animations_enabled: true,
            }),
            Choice::exact(SsdAction::CompileWindow {
                win_id: 1,
                w: 0,
                h: 0,
                animations_enabled: true,
            }),
            Choice::exact(SsdAction::CompileWindow {
                win_id: 1,
                w: 20,
                h: 20,
                animations_enabled: true,
            }),
            Choice::exact(SsdAction::CheckTabIndicator {
                position: 0,
                within_column: false,
                tab_count: 3,
                w: 800,
                h: 600,
            }),
            Choice::exact(SsdAction::CheckTabIndicator {
                position: 1,
                within_column: true,
                tab_count: 8,
                w: 100,
                h: 40,
            })
            .weight(2),
            Choice::exact(SsdAction::CheckTabIndicator {
                position: 2,
                within_column: true,
                tab_count: 25,
                w: 16,
                h: 16,
            })
            .weight(2),
            Choice::exact(SsdAction::CheckTabIndicator {
                position: 3,
                within_column: false,
                tab_count: 0,
                w: 400,
                h: 300,
            }),
            Choice::exact(SsdAction::CheckHitTest {
                style: 3,
                state: 0,
                floating: true,
                maximized: false,
                w: 400.0,
                h: 300.0,
                scale: 1.25,
                rotation_idx: 1,
                tab_count: 0,
            })
            .weight(2),
            Choice::exact(SsdAction::CheckHitTest {
                style: 3,
                state: 0,
                floating: true,
                maximized: false,
                w: 48.0,
                h: 80.0,
                scale: 1.0,
                rotation_idx: 0,
                tab_count: 0,
            })
            .weight(2),
            Choice::exact(SsdAction::CheckHitTest {
                style: 2,
                state: 1,
                floating: false,
                maximized: false,
                w: 120.0,
                h: 200.0,
                scale: 0.85,
                rotation_idx: 3,
                tab_count: 6,
            }),
            Choice::exact(SsdAction::CheckHitTest {
                style: 1,
                state: 2,
                floating: false,
                maximized: true,
                w: 300.0,
                h: 200.0,
                scale: 1.0,
                rotation_idx: 2,
                tab_count: 0,
            }),
            Choice::exact(SsdAction::CheckOverviewHud {
                query: "firefox".to_owned(),
                matched: 1,
                total: 4,
                workspace: 2,
                max_width: 350,
            }),
            Choice::exact(SsdAction::CheckOverviewHud {
                query: "".to_owned(),
                matched: 0,
                total: 0,
                workspace: 1,
                max_width: 100,
            }),
        ]
    }

    fn act(&self, w: &mut World<'_, ()>, action: SsdAction) -> Result<(), Failure> {
        w.send("ssd", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        let err = w
            .app::<LocalBox<SsdApp>>("ssd")
            .exec(|app| app.invariant_err.clone());
        if let Some((name, msg)) = err {
            return Err(Failure::assert(name, msg));
        }
        Ok(())
    }
}
