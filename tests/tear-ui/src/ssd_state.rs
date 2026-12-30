// SPDX-License-Identifier: MIT

mod choices;
mod decoration;
mod hit_test;
mod indicator;
mod overview;

use decoration::check_compiled_decoration;
use kylver_core::{CompiledDecorationSet, WindowDecorationContext, WindowId};
use kylver_ssd::SsdEngine;
use kylver_tokens::{SemanticTokens, kylver_light};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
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
        ghost_count: usize,
        stash_count: usize,
        stash_only: bool,
        stash_hovered: bool,
        selected_action: Option<u8>,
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
                    .update_window(&mut self.set, &ctx, &self.tokens, self.theme_rev);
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
