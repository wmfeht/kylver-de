// SPDX-License-Identifier: MIT

mod checks;
use kylver_kit::{KylverLook, ScrollBar, ScrollBarLook, ScrollBarMode};
use rune::{Cx, El, Env, Runtime, ScrollPos, col};
use serde::{Deserialize, Serialize};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

use kylver_tear_support::LocalBox;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum ScrollAction {
    Follow {
        offset: f32,
        max: f32,
        viewport_w: f32,
        viewport_h: f32,
    },
    FollowQuiet {
        offset: f32,
        max: f32,
        viewport_w: f32,
        viewport_h: f32,
    },
    FollowAcross {
        offset: f32,
        drawn: f32,
    },
    SetMode(bool),
    Restyle {
        horizontal: bool,
        hover_width: Option<f32>,
        edge: f32,
        ends: f32,
        animations: bool,
    },
    PointerHover {
        x: f32,
        y: f32,
    },
    PointerDrag {
        start_x: f32,
        start_y: f32,
        end_x: f32,
        end_y: f32,
    },
    Release,
    StepRuntime(f64),
    CheckThumbMath {
        offset: f32,
        max: f32,
        shown: f32,
        track: f32,
        min_len: f32,
    },
    CheckLookSanitization {
        light: bool,
        focused: bool,
        roundness: f32,
        base_size: f32,
        surface_opacity: f32,
        frosted: bool,
        blur: f32,
        hover_width: Option<f32>,
    },
}

pub struct BarState {
    bar: ScrollBar,
    look: ScrollBarLook,
}

fn bar_view(s: &BarState, _cx: &mut Cx<BarState>) -> El {
    let el = s.bar.build::<BarState>("sb", "vp", s.look);
    col().w_full().h_full().child(el)
}

pub struct ScrollApp {
    pub rt: Runtime<BarState>,
    pub invariant_err: Option<(String, String)>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ScrollSnap {
    pub overflows: bool,
    pub dragging: bool,
    pub offset_y: f32,
    pub max_y: f32,
}

fn make_scroll_pos(viewport: [f32; 2], offset: f32, max: f32, horizontal: bool) -> ScrollPos {
    let mut p = ScrollPos::default();
    if horizontal {
        p.offset = [offset, 0.0];
        p.max = [max, 0.0];
    } else {
        p.offset = [0.0, offset];
        p.max = [0.0, max];
    }
    p.viewport = viewport;
    p.drawn = viewport;
    p
}

struct BarStyle {
    horizontal: bool,
    hover_width: Option<f32>,
    edge: f32,
    ends: f32,
    animations: bool,
}

impl ScrollApp {
    fn follow(
        &mut self,
        viewport: [f32; 2],
        (offset, max): (f32, f32),
        update: fn(&ScrollBar, ScrollPos),
    ) {
        let _ = self.rt.update_if(|s, _| {
            update(
                &s.bar,
                make_scroll_pos(viewport, offset, max, s.look.horizontal),
            );
            true
        });
        let _ = self.rt.frame(0.016);
    }

    fn drag(&mut self, [start_x, start_y]: [f32; 2], [end_x, end_y]: [f32; 2]) {
        self.rt.pointer_move(start_x, start_y);
        self.rt.pointer_down(start_x, start_y);
        let _ = self.rt.frame(0.016);
        self.rt.pointer_move(end_x, end_y);
        let _ = self.rt.frame(0.016);
        self.rt.pointer_up(end_x, end_y);
        let _ = self.rt.frame(0.016);
        let still_dragging = self.rt.state.bar.is_dragging();
        if still_dragging {
            self.invariant_err = Some((
                "drag-up-clears-dragging".to_owned(),
                "ScrollBar still reports is_dragging() after pointer_up".to_owned(),
            ));
        }
    }

    fn release(&mut self) {
        let _ = self.rt.update_if(|s, _| {
            s.bar.release();
            true
        });
        if self.rt.state.bar.is_dragging() {
            self.invariant_err = Some((
                "release-clears-dragging".to_owned(),
                "ScrollBar still dragging after release()".to_owned(),
            ));
        }
    }

    fn follow_across(&mut self, offset: f32, drawn: f32) {
        let _ = self.rt.update_if(|s, _| {
            let mut p = ScrollPos::default();
            p.offset = [offset, offset];
            p.drawn = [drawn, drawn];
            p.viewport = [drawn, drawn];
            s.bar.follow_across(p);
            true
        });
    }

    fn set_mode(&mut self, always: bool) {
        let _ = self.rt.update_if(|s, _| {
            s.bar.set_mode(if always {
                ScrollBarMode::Always
            } else {
                ScrollBarMode::Overlay
            });
            true
        });
    }

    fn restyle(&mut self, style: BarStyle) {
        let BarStyle {
            horizontal,
            hover_width,
            edge,
            ends,
            animations,
        } = style;
        let _ = self.rt.update_if(|s, _| {
            let look = KylverLook::default().with_scrollbar_hover_width(hover_width);
            let mut bar_look = ScrollBarLook::from_look(&look)
                .with_insets(edge, ends)
                .with_animations(animations);
            if horizontal {
                bar_look = bar_look.horizontal();
            }
            s.look = bar_look;
            true
        });
        let _ = self.rt.frame(0.016);
    }

    fn apply(&mut self, action: ScrollAction) {
        use ScrollAction::*;
        match action {
            Follow {
                offset,
                max,
                viewport_w,
                viewport_h,
            } => self.follow([viewport_w, viewport_h], (offset, max), ScrollBar::follow),
            FollowQuiet {
                offset,
                max,
                viewport_w,
                viewport_h,
            } => self.follow(
                [viewport_w, viewport_h],
                (offset, max),
                ScrollBar::follow_quiet,
            ),
            FollowAcross { offset, drawn } => self.follow_across(offset, drawn),
            SetMode(always) => self.set_mode(always),
            Restyle {
                horizontal,
                hover_width,
                edge,
                ends,
                animations,
            } => self.restyle(BarStyle {
                horizontal,
                hover_width,
                edge,
                ends,
                animations,
            }),
            PointerHover { x, y } => {
                self.rt.pointer_move(x, y);
                let _ = self.rt.frame(0.016);
            }
            PointerDrag {
                start_x,
                start_y,
                end_x,
                end_y,
            } => self.drag([start_x, start_y], [end_x, end_y]),
            Release => self.release(),
            StepRuntime(dt) => {
                let _ = self.rt.frame(dt);
            }
            CheckThumbMath { .. } | CheckLookSanitization { .. } => self.check_case(action),
        }
    }
}

pub struct ScrollHost;

impl Host for ScrollHost {
    type App = LocalBox<ScrollApp>;
    type Action = ScrollAction;
    type Reply = ();
    type Snap = ScrollSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<LocalBox<ScrollApp>, Failure> {
        LocalBox::new(|| {
            let look = KylverLook::default();
            let bar_look = ScrollBarLook::from_look(&look).with_animations(false);
            let state = BarState {
                bar: ScrollBar::always(),
                look: bar_look,
            };
            let mut rt = Runtime::new(state, bar_view, (320.0, 240.0), Env::new(true, 1.0));
            let _ = rt.frame(0.016);
            Ok(ScrollApp {
                rt,
                invariant_err: None,
            })
        })
    }

    fn act(
        &self,
        app: &mut LocalBox<ScrollApp>,
        action: ScrollAction,
        _ctx: &HostCtx,
    ) -> Result<(), Failure> {
        app.exec(move |app| {
            app.invariant_err = None;

            app.apply(action);
            app.check_overflow();
        });

        Ok(())
    }

    fn observe(&self, app: &LocalBox<ScrollApp>, _ctx: &HostCtx) -> Option<ScrollSnap> {
        app.exec(|app| {
            let s = &app.rt.state;
            let p = s.bar.pos();
            Some(ScrollSnap {
                overflows: s.bar.overflows(),
                dragging: s.bar.is_dragging(),
                offset_y: p.offset[1],
                max_y: p.max[1],
            })
        })
    }
}

pub struct KitScrollbarTest;

fn follow_choices() -> Vec<Choice<ScrollAction>> {
    vec![
        Choice::exact(ScrollAction::Follow {
            offset: 0.0,
            max: 600.0,
            viewport_w: 320.0,
            viewport_h: 240.0,
        })
        .weight(2),
        Choice::exact(ScrollAction::Follow {
            offset: 300.0,
            max: 600.0,
            viewport_w: 320.0,
            viewport_h: 240.0,
        })
        .weight(2),
        Choice::exact(ScrollAction::Follow {
            offset: 600.0,
            max: 600.0,
            viewport_w: 320.0,
            viewport_h: 240.0,
        }),
        Choice::exact(ScrollAction::Follow {
            offset: 0.0,
            max: 0.0,
            viewport_w: 320.0,
            viewport_h: 240.0,
        }),
        Choice::exact(ScrollAction::Follow {
            offset: 50.0,
            max: 500.0,
            viewport_w: 20.0,
            viewport_h: 20.0,
        }),
        Choice::exact(ScrollAction::FollowQuiet {
            offset: 120.0,
            max: 800.0,
            viewport_w: 320.0,
            viewport_h: 240.0,
        }),
        Choice::exact(ScrollAction::FollowAcross {
            offset: 20.0,
            drawn: 200.0,
        }),
    ]
}

fn interaction_choices() -> Vec<Choice<ScrollAction>> {
    vec![
        Choice::exact(ScrollAction::SetMode(true)),
        Choice::exact(ScrollAction::SetMode(false)),
        Choice::exact(ScrollAction::Restyle {
            horizontal: false,
            hover_width: Some(8.0),
            edge: 2.0,
            ends: 4.0,
            animations: false,
        }),
        Choice::exact(ScrollAction::Restyle {
            horizontal: true,
            hover_width: Some(12.0),
            edge: 0.0,
            ends: 0.0,
            animations: true,
        }),
        Choice::exact(ScrollAction::Restyle {
            horizontal: false,
            hover_width: None,
            edge: -4.0,
            ends: 200.0,
            animations: false,
        }),
        Choice::exact(ScrollAction::PointerHover { x: 316.0, y: 40.0 }),
        Choice::exact(ScrollAction::PointerHover { x: 10.0, y: 10.0 }),
        Choice::exact(ScrollAction::PointerDrag {
            start_x: 316.0,
            start_y: 20.0,
            end_x: 316.0,
            end_y: 160.0,
        })
        .weight(2),
        Choice::exact(ScrollAction::PointerDrag {
            start_x: 316.0,
            start_y: 180.0,
            end_x: 316.0,
            end_y: 10.0,
        }),
        Choice::exact(ScrollAction::Release),
        Choice::exact(ScrollAction::StepRuntime(0.016)),
    ]
}

fn geometry_and_look_choices() -> Vec<Choice<ScrollAction>> {
    vec![
        Choice::exact(ScrollAction::CheckThumbMath {
            offset: 300.0,
            max: 600.0,
            shown: 200.0,
            track: 200.0,
            min_len: 32.0,
        })
        .weight(2),
        Choice::exact(ScrollAction::CheckThumbMath {
            offset: 100.0,
            max: 500.0,
            shown: 50.0,
            track: 40.0,
            min_len: 32.0,
        }),
        Choice::exact(ScrollAction::CheckThumbMath {
            offset: 0.0,
            max: 10_000.0,
            shown: 100.0,
            track: 20.0,
            min_len: 32.0,
        }),
        Choice::exact(ScrollAction::CheckThumbMath {
            offset: -50.0,
            max: 100.0,
            shown: 0.0,
            track: 100.0,
            min_len: 0.0,
        }),
        Choice::exact(ScrollAction::CheckLookSanitization {
            light: true,
            focused: false,
            roundness: 2.0,
            base_size: 16.0,
            surface_opacity: 0.85,
            frosted: true,
            blur: 24.0,
            hover_width: Some(10.0),
        }),
        Choice::exact(ScrollAction::CheckLookSanitization {
            light: false,
            focused: true,
            roundness: -5.0,
            base_size: 0.0,
            surface_opacity: -2.0,
            frosted: true,
            blur: 999.0,
            hover_width: Some(-4.0),
        }),
    ]
}
impl Test for KitScrollbarTest {
    type State = ();
    type Action = ScrollAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "kit-scrollbar".to_owned(),
            description: Some(
                "ScrollBar thumb/offset geometry, drag/hover/mode transitions, and KylverLook sanitization"
                    .to_owned(),
            ),
            max_steps: Some(25),
            bug: None,
            services: None,
            hosts: vec!["kit".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("kit", ScrollHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<ScrollAction>> {
        let mut choices = follow_choices();
        choices.extend(interaction_choices());
        choices.extend(geometry_and_look_choices());
        choices
    }

    fn act(&self, w: &mut World<'_, ()>, action: ScrollAction) -> Result<(), Failure> {
        w.send("kit", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        let err = w
            .app::<LocalBox<ScrollApp>>("kit")
            .exec(|app| app.invariant_err.clone());
        if let Some((name, msg)) = err {
            return Err(Failure::assert(name, msg));
        }
        Ok(())
    }
}
