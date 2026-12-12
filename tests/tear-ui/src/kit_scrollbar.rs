use kylver_kit::panel_ui::normalize_slider_position;
use kylver_kit::{
    KylverLook, ScrollBar, ScrollBarLook, ScrollBarMode, scrollbar_offset_at, scrollbar_thumb,
    to_rune_color,
};
use kylver_tokens::{Rgba, SemanticTokens, kylver_light};
use rune::{Cx, El, Env, Runtime, ScrollPos, col};
use serde::{Deserialize, Serialize};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

use crate::local_box::LocalBox;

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

fn make_scroll_pos(w: f32, h: f32, offset: f32, max: f32, horizontal: bool) -> ScrollPos {
    let mut p = ScrollPos::default();
    if horizontal {
        p.offset = [offset, 0.0];
        p.max = [max, 0.0];
    } else {
        p.offset = [0.0, offset];
        p.max = [0.0, max];
    }
    p.viewport = [w, h];
    p.drawn = [w, h];
    p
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

            match action {
                ScrollAction::Follow {
                    offset,
                    max,
                    viewport_w,
                    viewport_h,
                } => {
                    let _ = app.rt.update_if(|s, _| {
                        let p =
                            make_scroll_pos(viewport_w, viewport_h, offset, max, s.look.horizontal);
                        s.bar.follow(p);
                        true
                    });
                    let _ = app.rt.frame(0.016);
                }
                ScrollAction::FollowQuiet {
                    offset,
                    max,
                    viewport_w,
                    viewport_h,
                } => {
                    let _ = app.rt.update_if(|s, _| {
                        let p =
                            make_scroll_pos(viewport_w, viewport_h, offset, max, s.look.horizontal);
                        s.bar.follow_quiet(p);
                        true
                    });
                    let _ = app.rt.frame(0.016);
                }
                ScrollAction::FollowAcross { offset, drawn } => {
                    let _ = app.rt.update_if(|s, _| {
                        let mut p = ScrollPos::default();
                        p.offset = [offset, offset];
                        p.drawn = [drawn, drawn];
                        p.viewport = [drawn, drawn];
                        s.bar.follow_across(p);
                        true
                    });
                }
                ScrollAction::SetMode(always) => {
                    let _ = app.rt.update_if(|s, _| {
                        s.bar.set_mode(if always {
                            ScrollBarMode::Always
                        } else {
                            ScrollBarMode::Overlay
                        });
                        true
                    });
                }
                ScrollAction::Restyle {
                    horizontal,
                    hover_width,
                    edge,
                    ends,
                    animations,
                } => {
                    let _ = app.rt.update_if(|s, _| {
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
                    let _ = app.rt.frame(0.016);
                }
                ScrollAction::PointerHover { x, y } => {
                    app.rt.pointer_move(x, y);
                    let _ = app.rt.frame(0.016);
                }
                ScrollAction::PointerDrag {
                    start_x,
                    start_y,
                    end_x,
                    end_y,
                } => {
                    app.rt.pointer_move(start_x, start_y);
                    app.rt.pointer_down(start_x, start_y);
                    let _ = app.rt.frame(0.016);
                    app.rt.pointer_move(end_x, end_y);
                    let _ = app.rt.frame(0.016);
                    app.rt.pointer_up(end_x, end_y);
                    let _ = app.rt.frame(0.016);
                    let still_dragging = app.rt.state.bar.is_dragging();
                    if still_dragging {
                        app.invariant_err = Some((
                            "drag-up-clears-dragging".to_owned(),
                            "ScrollBar still reports is_dragging() after pointer_up".to_owned(),
                        ));
                    }
                }
                ScrollAction::Release => {
                    let _ = app.rt.update_if(|s, _| {
                        s.bar.release();
                        true
                    });
                    if app.rt.state.bar.is_dragging() {
                        app.invariant_err = Some((
                            "release-clears-dragging".to_owned(),
                            "ScrollBar still dragging after release()".to_owned(),
                        ));
                    }
                }
                ScrollAction::StepRuntime(dt) => {
                    let _ = app.rt.frame(dt);
                }
                ScrollAction::CheckThumbMath {
                    offset,
                    max,
                    shown,
                    track,
                    min_len,
                } => {
                    let (start, len) = scrollbar_thumb(offset, max, shown, track, min_len);
                    if !start.is_finite() || !len.is_finite() || start < 0.0 || len < 0.0 {
                        app.invariant_err = Some((
                            "thumb-finite-nonneg".to_owned(),
                            format!(
                                "thumb({offset},{max},{shown},{track},{min_len}) = ({start},{len})"
                            ),
                        ));
                    } else if track.is_finite() && track >= 0.0 {
                        if len > track + 1e-4 {
                            app.invariant_err = Some((
                                "thumb-len-le-track".to_owned(),
                                format!("thumb len {len} > track {track}"),
                            ));
                        }
                        if start + len > track + 1e-3 {
                            app.invariant_err = Some((
                                "thumb-fits-in-track".to_owned(),
                                format!("thumb start({start}) + len({len}) > track({track})"),
                            ));
                        }
                    }

                    let off = scrollbar_offset_at(start, max, shown, track, min_len);
                    let safe_max = if max.is_finite() && max > 0.0 {
                        max
                    } else {
                        0.0
                    };
                    if !off.is_finite() || off < 0.0 || off > safe_max + 1e-3 {
                        app.invariant_err = Some((
                            "offset-at-clamped".to_owned(),
                            format!("offset_at({start}) = {off} outside [0, {safe_max}]"),
                        ));
                    }
                    // Round-trip when travel > 0 and offset in [0, max].
                    if track.is_finite()
                        && track > 0.0
                        && max.is_finite()
                        && max > 0.0
                        && shown.is_finite()
                        && shown > 0.0
                        && offset.is_finite()
                        && offset >= 0.0
                        && offset <= max
                        && (track - len) > 1e-3
                    {
                        let err = (off - offset).abs();
                        if err > (max * 1e-3).max(0.05) {
                            app.invariant_err = Some((
                                "thumb-offset-roundtrip".to_owned(),
                                format!(
                                    "roundtrip failed: offset={offset}, thumb=({start},{len}), back={off} (max={max}, shown={shown}, track={track}, min={min_len})"
                                ),
                            ));
                        }
                    }

                    // Monotonicity check.
                    if max.is_finite() && max > 0.0 && track.is_finite() && track > 0.0 {
                        let (s0, _) = scrollbar_thumb(0.0, max, shown, track, min_len);
                        let (sm, _) = scrollbar_thumb(max * 0.5, max, shown, track, min_len);
                        let (se, le) = scrollbar_thumb(max, max, shown, track, min_len);
                        if s0 > sm + 1e-4 || sm > se + 1e-4 {
                            app.invariant_err = Some((
                                "thumb-monotonic".to_owned(),
                                format!(
                                    "non-monotonic thumb starts: 0->{s0}, mid->{sm}, end->{se}"
                                ),
                            ));
                        }
                        if (se + le - track).abs() > 1e-3 {
                            app.invariant_err = Some((
                                "thumb-end-reaches-track-end".to_owned(),
                                format!("at max scroll se({se})+le({le}) != track({track})"),
                            ));
                        }
                    }
                }
                ScrollAction::CheckLookSanitization {
                    light,
                    focused,
                    roundness,
                    base_size,
                    surface_opacity,
                    frosted,
                    blur,
                    hover_width,
                } => {
                    let mut tokens = if light {
                        kylver_light()
                    } else {
                        SemanticTokens::dark_default()
                    };
                    tokens.roundness = roundness;
                    tokens.typography.base_size = base_size;
                    tokens.transparency.surface_opacity = surface_opacity;
                    tokens.transparency.frosted_glass = frosted;
                    tokens.transparency.backdrop_blur = blur;

                    let look = KylverLook::from_tokens_with_focus(&tokens, focused)
                        .with_scrollbar_hover_width(hover_width);
                    let bleed = look.effects.max_bleed_px();
                    let scale = look.font_scale();
                    let r = look.round(8.0);
                    let cr = look.concentric_round(8.0, 2.0);
                    let slider_p = normalize_slider_position(50.0, 100.0);
                    let _ = to_rune_color(Rgba {
                        r: roundness,
                        g: surface_opacity,
                        b: blur,
                        a: base_size,
                    });

                    if !bleed.is_finite() || !(0.0..=64.0).contains(&bleed) {
                        app.invariant_err = Some((
                            "look-bleed-clamped".to_owned(),
                            format!("max_bleed_px={bleed} invalid"),
                        ));
                    }
                    if !scale.is_finite() || !(0.5..=2.5).contains(&scale) {
                        app.invariant_err = Some((
                            "look-font-scale-clamped".to_owned(),
                            format!("font_scale={scale} invalid"),
                        ));
                    }
                    if !r.is_finite() || r < 0.0 || !cr.is_finite() || cr < 0.0 || cr > r + 1e-4 {
                        app.invariant_err = Some((
                            "look-concentric-round".to_owned(),
                            format!("round={r}, concentric_round={cr} invalid"),
                        ));
                    }
                    if !slider_p.is_finite() || !(0.0..=1.0).contains(&slider_p) {
                        app.invariant_err = Some((
                            "slider-pos-unit".to_owned(),
                            format!("normalize_slider_position={slider_p} invalid"),
                        ));
                    }
                }
            }

            // Check live ScrollBar overflows() matches geometry expectation.
            let s = &app.rt.state;
            let p = s.bar.pos();
            let a = if s.look.horizontal { 0 } else { 1 };
            let vp = if p.viewport[a].is_finite() && p.viewport[a] > 0.0 {
                p.viewport[a]
            } else {
                0.0
            };
            let max = if p.max[a].is_finite() && p.max[a] > 0.0 {
                p.max[a]
            } else {
                0.0
            };
            let ends = if s.look.ends.is_finite() && s.look.ends > 0.0 {
                s.look.ends
            } else {
                0.0
            };
            let start_gap = if s.look.start.is_finite() && s.look.start > 0.0 {
                s.look.start
            } else {
                0.0
            };
            let trough = (vp - start_gap).max(0.0);
            let track = (trough - 2.0 * ends).max(0.0);
            let expected_shows = max > 0.5 && track > 0.0 && track >= s.look.min_length.max(0.0);
            if s.bar.overflows() != expected_shows {
                app.invariant_err = Some((
                    "scrollbar-overflows-matches".to_owned(),
                    format!(
                        "bar.overflows()={} != expected {expected_shows} (max={max}, track={track}, min={})",
                        s.bar.overflows(),
                        s.look.min_length
                    ),
                ));
            }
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

    fn state(&self) -> () {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<ScrollAction>> {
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
