// SPDX-License-Identifier: MIT

use kylver_tokens::SemanticTokens;
use rune::{Cx, Env, Runtime, ScrollPos, el};

use super::*;

fn scroll_pos(w: f32, offset: f32, max: f32, h: f32) -> ScrollPos {
    let mut p = ScrollPos::default();
    p.offset = [0.0, offset];
    p.max = [0.0, max];
    p.viewport = [w, h];
    p.drawn = [w, h];
    p
}

#[test]
fn thumb_and_offset_math_round_trip_and_handle_edge_cases() {
    // 200px viewport, 600px max scroll (800px total), 200px track -> 50px thumb.
    let (start_0, len) = thumb(0.0, 600.0, 200.0, 200.0, 32.0);
    assert!((start_0 - 0.0).abs() < 1e-4);
    assert!((len - 50.0).abs() < 1e-4);

    let (start_mid, _) = thumb(300.0, 600.0, 200.0, 200.0, 32.0);
    assert!((start_mid - 75.0).abs() < 1e-4);

    let (start_end, _) = thumb(600.0, 600.0, 200.0, 200.0, 32.0);
    assert!((start_end - 150.0).abs() < 1e-4);

    let back_mid = offset_at(start_mid, 600.0, 200.0, 200.0, 32.0);
    assert!((back_mid - 300.0).abs() < 1e-3);

    // Minimum thumb length clamp
    let (_, min_len) = thumb(0.0, 10_000.0, 100.0, 200.0, 32.0);
    assert!((min_len - 32.0).abs() < 1e-4);

    // Non-finite / degenerate inputs stay safe
    assert_eq!(thumb(f32::NAN, 100.0, 100.0, 0.0, 32.0), (0.0, 0.0));
    assert_eq!(offset_at(f32::NAN, 100.0, 100.0, 200.0, 32.0), 0.0);
    assert_eq!(offset_at(-50.0, 100.0, 100.0, 200.0, 32.0), 0.0);
    assert_eq!(offset_at(500.0, 100.0, 100.0, 200.0, 32.0), 100.0);

    // Edge cases: max == 0.0 (content fits) and shown == 0.0
    let (fit_start, fit_len) = thumb(0.0, 0.0, 200.0, 200.0, 32.0);
    assert_eq!(fit_start, 0.0);
    assert!((fit_len - 200.0).abs() < 1e-4);
    assert_eq!(offset_at(50.0, 0.0, 200.0, 200.0, 32.0), 0.0);

    let (zero_shown_start, zero_shown_len) = thumb(50.0, 100.0, 0.0, 200.0, 32.0);
    assert!((zero_shown_len - 32.0).abs() < 1e-4);
    assert!((zero_shown_start - 84.0).abs() < 1e-4);

    // Sub-unit fractional `shown + max < 1.0` preserves exact ratio rather than distorting by denom.max(1.0)
    let (_, sub_unit_len) = thumb(0.0, 0.25, 0.25, 200.0, 10.0);
    assert!((sub_unit_len - 100.0).abs() < 1e-4);

    // Negative or non-finite `ends` never inflates or poisons `track()`.
    let mut bad_look = ScrollBarLook::from_look(&KylverLook::default());
    bad_look.ends = -10.0;
    assert_eq!(bad_look.track(100.0), 100.0);
    bad_look.ends = f32::NAN;
    assert_eq!(bad_look.track(100.0), 100.0);
}

#[test]
fn scrollbar_look_derives_from_kylver_look_and_lays_out_in_rune() {
    let mut tokens = SemanticTokens::dark_default();
    tokens.roundness = 1.5;
    let look = KylverLook::from_tokens(&tokens);
    let bar_look = ScrollBarLook::from_look(&look)
        .with_insets(2.0, 4.0)
        .with_animations(false);
    assert_eq!(bar_look.thickness, 4.0);
    assert_eq!(bar_look.hover_thickness, Some(8.0));
    assert!((bar_look.thumb_radius - 3.0).abs() < 1e-4);
    assert_eq!(bar_look.active_widths(false), (4.0, 4.0));
    assert_eq!(bar_look.active_widths(true), (8.0, 8.0));

    struct Harness {
        bar: ScrollBar,
        look: ScrollBarLook,
    }

    fn view(s: &Harness, _cx: &mut Cx<Harness>) -> El {
        let mut list = col()
            .key("list-vp")
            .w(200.0)
            .h(120.0)
            .scroll(rune::ScrollSpec::default());
        for i in 0..20 {
            list = list.child(el().key(format!("row-{i}")).w_full().h(24.0));
        }
        let bar = s.bar.clone();
        let list = list.on_scroll_offset(move |p| bar.follow(p));
        bounded_scroll_with_bar::<Harness>(list, &s.bar, "list-bar", "list-vp", s.look)
    }

    let bar = ScrollBar::always();
    let mut rt = Runtime::new(
        Harness {
            bar: bar.clone(),
            look: bar_look,
        },
        view,
        (200.0, 120.0),
        Env::new(false, 1.0),
    );
    rt.frame(1.0 / 60.0);
    bar.follow(scroll_pos(200.0, 60.0, 360.0, 120.0));
    rt.frame(1.0 / 60.0);

    assert!(bar.overflows());
    assert!(
        rt.elements()
            .into_iter()
            .any(|e| e.key.as_deref() == Some("list-bar"))
    );
}
