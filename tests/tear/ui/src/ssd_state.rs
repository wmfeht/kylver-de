// SPDX-License-Identifier: MIT

mod choices;
mod chrome_review;
mod decoration;
mod hit_test;
mod indicator;
mod overview;

use decoration::check_compiled_decoration;
use kylver_core::{WindowDecorationContext, WindowId};
use kylver_ssd::{SsdEngine, SsdSceneBuilder};
use kylver_tokens::{SemanticTokens, kylver_light};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

use kylver_tear_support::LocalBox;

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
        ghost_count: usize,
        stash_count: usize,
        stash_only: bool,
        stash_hovered: bool,
        selected_action: Option<u8>,
        workspace: u32,
        max_width: u32,
    },
    CheckNarrowButtons {
        left_side: bool,
        width: f32,
        include_close: bool,
        close_outermost: bool,
        with_icon: bool,
    },
    CheckLeftEmptyTitlebar {
        padding_x: f32,
        draw_border: bool,
        aligned_center: bool,
        collapsed_buttons: bool,
    },
    CheckBorderlessCompactButtons {
        button_side_left: bool,
        padding_x: f32,
        include_icon: bool,
        floating: bool,
    },
    CheckActiveChromeSpec {
        titlebar_height: f32,
        tab_style: u8,
        compact_thickness: u32,
        indicator_height: f32,
    },
    CheckTabActiveBackground {
        style: u8,
        explicit_bg: bool,
        active_first: bool,
    },
}

pub struct SsdApp {
    pub engine: SsdEngine,
    pub builder: SsdSceneBuilder,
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

impl SsdApp {
    fn sync_theme(&mut self, tokens: SemanticTokens, bump_rev: bool) {
        self.tokens = tokens;
        self.animations_enabled = self.tokens.motion.animations_enabled;
        if bump_rev {
            self.theme_rev += 1;
        }
        self.engine.sync_theme(&self.tokens, self.theme_rev);
    }

    fn apply(&mut self, action: SsdAction) {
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
                self.engine
                    .update_window(&ctx, &self.tokens, self.theme_rev);
                self.tracked.insert(win_id);
            }
            SsdAction::SetCustomContinuous { .. } => self.check_custom(action),
            SsdAction::Tick {
                dt,
                animations_enabled,
            } => {
                self.animations_enabled = animations_enabled;
                let _ = self.engine.tick(dt, animations_enabled);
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
                self.sync_theme(t, bump_rev);
            }
            SsdAction::PruneClosed { keep_ids } => {
                let live: HashSet<WindowId> = keep_ids.iter().copied().map(WindowId).collect();
                self.engine.prune_closed(&live);
                self.tracked.retain(|id| keep_ids.contains(id));
            }
            SsdAction::CompileWindow {
                win_id,
                w,
                h,
                animations_enabled,
            } => {
                let comp = self
                    .engine
                    .compile_window(WindowId(win_id), w, h, animations_enabled);
                if let Err(e) = check_compiled_decoration(&comp, w, h) {
                    self.invariant_err = Some(e);
                }
            }
            SsdAction::CheckTabIndicator { .. } => self.check_indicator(action),
            SsdAction::CheckHitTest { .. } => self.check_hit_test(action),
            SsdAction::CheckOverviewHud { .. } => self.check_overview(action),
            SsdAction::CheckNarrowButtons {
                left_side,
                width,
                include_close,
                close_outermost,
                with_icon,
            } => self.check_narrow_buttons(
                left_side,
                width,
                include_close,
                close_outermost,
                with_icon,
            ),
            SsdAction::CheckLeftEmptyTitlebar {
                padding_x,
                draw_border,
                aligned_center,
                collapsed_buttons,
            } => self.check_left_empty_titlebar(
                padding_x,
                draw_border,
                aligned_center,
                collapsed_buttons,
            ),
            SsdAction::CheckBorderlessCompactButtons {
                button_side_left,
                padding_x,
                include_icon,
                floating,
            } => self.check_borderless_compact_buttons(
                button_side_left,
                padding_x,
                include_icon,
                floating,
            ),
            SsdAction::CheckActiveChromeSpec {
                titlebar_height,
                tab_style,
                compact_thickness,
                indicator_height,
            } => self.check_active_chrome_spec(
                titlebar_height,
                tab_style,
                compact_thickness,
                indicator_height,
            ),
            SsdAction::CheckTabActiveBackground {
                style,
                explicit_bg,
                active_first,
            } => self.check_tab_active_background(style, explicit_bg, active_first),
        }
    }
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
                builder: SsdSceneBuilder::new(),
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

            app.apply(action);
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

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<SsdAction>> {
        let mut choices = Vec::new();
        choices.extend(choices::windows());
        choices.extend(choices::continuous());
        choices.extend(choices::engine());
        choices.extend(choices::tab_indicators());
        choices.extend(choices::hit_tests());
        choices.extend(choices::overview());
        choices.extend(choices::chrome_reviews());
        choices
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
