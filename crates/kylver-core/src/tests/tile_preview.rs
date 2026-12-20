// SPDX-License-Identifier: MIT

use super::*;

struct LivePreview {
    state: CompositorState,
    windows: [WindowId; 3],
    slots: [Rect; 3],
    boundary: (f32, f32),
}

fn preview_at_master_boundary() -> LivePreview {
    let (mut state, windows @ [w1, w2, w3]) = desktop(Size::new(1920, 1080));
    // Widen master to 0.65 so master vs stack slots have starkly different widths
    // (classic boundary-oscillation test case if hit-testing weren't frozen!).
    let _ = reduce(&mut state, Action::ResizeMaster { delta: 0.10 });

    let r1_orig = state.window(w1).expect("w1").desired_pose.rect;
    let r2_orig = state.window(w2).expect("w2").desired_pose.rect;
    let r3_orig = state.window(w3).expect("w3").desired_pose.rect;
    assert!(
        r1_orig.width > r2_orig.width + 200.0,
        "master slot must be significantly wider than stack slot"
    );

    // 1. Begin dragging stack window `w2` (currently unfocused -> focuses w2, zero ConfigureWindow).
    let start_pt = (r2_orig.x + 80.0, r2_orig.y + 80.0);
    let begin_fx = reduce(
        &mut state,
        Action::BeginMove {
            window: w2,
            pointer: start_pt,
        },
    );
    assert_no_configure(&begin_fx);
    assert_eq!(state.drop_preview(), None);

    // 2. Drag `w2` into the right edge of `w1`'s original master slot (inside w1's pre-drag
    //    master slot, strictly outside w1's post-swap stack slot!).
    let boundary_pt = (r1_orig.x + r1_orig.width - 30.0, r1_orig.y + 200.0);
    let update_fx = reduce(
        &mut state,
        Action::UpdateGrab {
            pointer: boundary_pt,
        },
    );
    assert_no_configure(&update_fx);
    assert_eq!(
        state.drop_preview(),
        None,
        "same-output live layout-shift preview must suppress drop_preview overlay"
    );
    assert_eq!(state.active_drop_target(), Some(w1));
    LivePreview {
        state,
        windows,
        slots: [r1_orig, r2_orig, r3_orig],
        boundary: boundary_pt,
    }
}

#[test]
fn preview_shifts_tiles_without_changing_order_or_oscillating_at_boundary() {
    let LivePreview {
        mut state,
        windows: [w1, w2, w3],
        slots: [_, r2_orig, r3_orig],
        boundary: boundary_pt,
    } = preview_at_master_boundary();
    let start_pt = (r2_orig.x + 80.0, r2_orig.y + 80.0);
    assert_eq!(
        state.window_order(),
        &[w1, w2, w3],
        "real persistent order must stay untouched until EndGrab"
    );
    // Surrounding window `w1` immediately previews `w2`'s stack slot while `w2` tracks pointer 1:1.
    assert_eq!(
        state.window(w1).expect("w1").desired_pose.rect,
        r2_orig,
        "w1 must shift into w2's stack slot during live preview"
    );
    assert_eq!(state.window(w3).expect("w3").desired_pose.rect, r3_orig);
    let w2_drag_pose = &state.window(w2).expect("w2").desired_pose;
    assert_eq!(
        w2_drag_pose.rect,
        Rect::new(
            r2_orig.x + (boundary_pt.0 - start_pt.0),
            r2_orig.y + (boundary_pt.1 - start_pt.1),
            r2_orig.width,
            r2_orig.height,
        )
    );
    assert_eq!(w2_drag_pose.z_index, DRAG_ACTIVE_Z);

    // 3. Nudge pointer by 1px at the exact master/stack overlap zone: frozen pre-drag snapshot
    //    guarantees zero oscillation!
    let nudge_fx = reduce(
        &mut state,
        Action::UpdateGrab {
            pointer: (boundary_pt.0 - 1.0, boundary_pt.1),
        },
    );
    assert_no_configure(&nudge_fx);
    assert_eq!(
        state.active_drop_target(),
        Some(w1),
        "hit-test against frozen pre-drag snapshot must not oscillate"
    );
    assert_eq!(state.window(w1).expect("w1").desired_pose.rect, r2_orig);
}

#[test]
fn returning_to_original_slot_reverts_preview_before_committing_swap() {
    let LivePreview {
        mut state,
        windows: [w1, w2, w3],
        slots: [r1_orig, r2_orig, _],
        boundary: boundary_pt,
    } = preview_at_master_boundary();
    // 4. Dragging back onto w2's own original slot clears hovered_target and shifts w1 back.
    let revert_fx = reduce(
        &mut state,
        Action::UpdateGrab {
            pointer: (r2_orig.x + 120.0, r2_orig.y + 120.0),
        },
    );
    assert_no_configure(&revert_fx);
    assert_eq!(state.active_drop_target(), None);
    assert_eq!(state.window(w1).expect("w1").desired_pose.rect, r1_orig);

    // 5. Drag onto w1 again and commit with EndGrab -> order swaps and ConfigureWindow emits once.
    let _ = reduce(
        &mut state,
        Action::UpdateGrab {
            pointer: boundary_pt,
        },
    );
    let end_fx = reduce(&mut state, Action::EndGrab);
    assert_eq!(state.window_order(), &[w2, w1, w3]);
    for (window, slot) in [(w2, r1_orig), (w1, r2_orig)] {
        assert_eq!(
            state.window(window).expect("swapped").desired_pose.rect,
            slot
        );
        assert!(
            end_fx.iter().any(|e| matches!(
                e,
                Effect::ConfigureWindow { id, size, .. }
                    if *id == window && *size == Size::new(slot.width as i32, slot.height as i32)
            )),
            "EndGrab must emit ConfigureWindow for swapped window: {end_fx:?}"
        );
    }
}

#[test]
fn cancelling_a_second_drag_restores_committed_order_and_sizes() {
    let LivePreview {
        mut state,
        windows: [w1, w2, w3],
        slots: [r1_orig, r2_orig, r3_orig],
        ..
    } = preview_at_master_boundary();
    let _ = reduce(&mut state, Action::EndGrab);
    let _ = reduce(
        &mut state,
        Action::BeginMove {
            window: w3,
            pointer: (r3_orig.x + 50.0, r3_orig.y + 50.0),
        },
    );
    let _ = reduce(
        &mut state,
        Action::UpdateGrab {
            pointer: (r1_orig.x + 100.0, r1_orig.y + 100.0),
        },
    );
    assert_eq!(state.window(w2).expect("w2").desired_pose.rect, r3_orig);
    let cancel_fx = reduce(&mut state, Action::CancelGrab);
    assert!(state.active_grab().is_none());
    assert_eq!(state.drop_preview(), None);
    assert_eq!(state.window_order(), &[w2, w1, w3]);
    for (window, slot) in [(w2, r1_orig), (w1, r2_orig), (w3, r3_orig)] {
        assert_eq!(
            state.window(window).expect("restored").desired_pose.rect,
            slot
        );
    }
    assert!(
        !cancel_fx.iter().any(|e| matches!(
            e,
            Effect::ConfigureWindow { id, size, .. }
                if *id == w2 && *size != Size::new(r1_orig.width as i32, r1_orig.height as i32)
        )),
        "CancelGrab must never configure transient preview dimensions"
    );
}
