use super::*;

#[test]
fn single_window_tiles_full_usable_area() {
    let mut state = CompositorState::new(Size::new(1000, 600));
    let id = state.allocate_window_id();

    let effects = reduce(&mut state, Action::WindowAdded { id });

    assert_eq!(state.focused_window(), Some(id));
    assert!(effects.contains(&Effect::SetKeyboardFocus { id: Some(id) }));
    assert!(effects.contains(&Effect::ConfigureWindow {
        id,
        size: Size::new(976, 576),
        activated: true,
        tiled: true,
        fullscreen: false,
        maximized: false,
        suspended: false,
    }));
}

#[test]
fn two_windows_split_master_stack_and_reexpand_on_close() {
    let mut state = CompositorState::new(Size::new(1000, 600));
    let w1 = state.allocate_window_id();
    let w2 = state.allocate_window_id();

    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
    let effects = reduce(&mut state, Action::WindowAdded { id: w2 });

    // usable_w = 976, inner = 10 -> avail_w = 966. At default 0.55: master = 531, stack = 435.
    assert_eq!(state.focused_window(), Some(w2));
    assert!(effects.contains(&Effect::ConfigureWindow {
        id: w1,
        size: Size::new(531, 576),
        activated: false,
        tiled: true,
        fullscreen: false,
        maximized: false,
        suspended: false,
    }));
    assert!(effects.contains(&Effect::ConfigureWindow {
        id: w2,
        size: Size::new(435, 576),
        activated: true,
        tiled: true,
        fullscreen: false,
        maximized: false,
        suspended: false,
    }));

    let close_effects = reduce(&mut state, Action::WindowRemoved { id: w2 });
    assert_eq!(state.focused_window(), Some(w1));
    assert!(close_effects.contains(&Effect::ConfigureWindow {
        id: w1,
        size: Size::new(976, 576),
        activated: true,
        tiled: true,
        fullscreen: false,
        maximized: false,
        suspended: false,
    }));
}

#[test]
fn key_chord_parses_mod_aliases_and_normalizes_keys() {
    let enter = KeyChord::parse("Mod+Enter").expect("parse Mod+Enter");
    assert!(enter.modifiers.mod_key);
    assert!(!enter.modifiers.shift);
    assert_eq!(enter.key, "return");

    let close = KeyChord::parse("Mod+W").expect("parse Mod+W");
    assert!(close.modifiers.mod_key);
    assert_eq!(close.key, "w");

    let resize = KeyChord::parse("Mod+Shift+Left").expect("parse Mod+Shift+Left");
    assert!(resize.modifiers.mod_key && resize.modifiers.shift);
    assert_eq!(resize.key, "left");
}

#[test]
fn window_pose_hit_test_inverts_scale_around_anchor() {
    let pose = WindowPose {
        rect: Rect::new(100.0, 100.0, 200.0, 100.0),
        scale: 0.5,
        anchor: Anchor { x: 0.5, y: 0.5 },
        ..WindowPose::default()
    };
    assert_eq!(pose.hit_test_local(200.0, 150.0), Some((100.0, 50.0)));
    assert_eq!(pose.hit_test_local(150.0, 125.0), Some((0.0, 0.0)));
    assert_eq!(pose.hit_test_local(149.0, 150.0), None);
}

#[test]
fn set_floating_rect_floats_and_positions_window() {
    let mut state = CompositorState::new(Size::new(1280, 720));
    let w1 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
    let dialog = Rect::new(340.0, 180.0, 600.0, 360.0);
    let _ = reduce(
        &mut state,
        Action::SetFloatingRect {
            id: w1,
            rect: dialog,
        },
    );
    let win = state.window(w1).expect("window exists");
    assert!(win.floating);
    assert_eq!(win.floating_rect, Some(dialog));
    assert_eq!(win.desired_pose.rect, dialog);
}

#[test]
fn hidden_window_pose_blocks_hit_testing() {
    let mut pose = WindowPose {
        rect: Rect::new(0.0, 0.0, 400.0, 300.0),
        hidden: false,
        hover_focusable: false,
        ..WindowPose::default()
    };
    assert_eq!(pose.hit_test_local(100.0, 100.0), Some((100.0, 100.0)));
    assert!(!pose.hover_focusable);

    pose.hidden = true;
    assert_eq!(pose.hit_test_local(100.0, 100.0), None);
}

#[test]
fn key_chord_normalizes_xf86_hardware_keysyms_and_aliases() {
    let cases = [
        ("XF86AudioRaiseVolume", "xf86audioraisevolume"),
        ("VolumeUp", "xf86audioraisevolume"),
        ("volumeup", "xf86audioraisevolume"),
        ("XF86AudioLowerVolume", "xf86audiolowervolume"),
        ("VolumeDown", "xf86audiolowervolume"),
        ("XF86AudioMute", "xf86audiomute"),
        ("Mute", "xf86audiomute"),
        ("XF86AudioMicMute", "xf86audiomicmute"),
        ("MicMute", "xf86audiomicmute"),
        ("XF86AudioPlay", "xf86audioplay"),
        ("XF86AudioPause", "xf86audiopause"),
        ("XF86AudioNext", "xf86audionext"),
        ("XF86AudioPrev", "xf86audioprev"),
        ("XF86AudioStop", "xf86audiostop"),
        ("XF86MonBrightnessUp", "xf86monbrightnessup"),
        ("XF86MonBrightnessDown", "xf86monbrightnessdown"),
        ("XF86KbdBrightnessUp", "xf86kbdbrightnessup"),
        ("XF86KbdBrightnessDown", "xf86kbdbrightnessdown"),
        ("XF86ScreenSaver", "xf86screensaver"),
        ("XF86Sleep", "xf86sleep"),
        ("XF86PowerOff", "xf86poweroff"),
    ];

    for (raw, expected) in cases {
        let parsed =
            KeyChord::parse(raw).unwrap_or_else(|err| panic!("failed to parse `{raw}`: {err}"));
        assert_eq!(parsed.key, expected, "unexpected canonical key for `{raw}`");
        assert_eq!(parsed.modifiers, KeyModifiers::default());
    }

    // Alias chords must compare equal to their canonical XKB names.
    assert_eq!(
        KeyChord::parse("VolumeUp"),
        KeyChord::parse("XF86AudioRaiseVolume")
    );
    assert_eq!(
        KeyChord::parse("VolumeDown"),
        KeyChord::parse("XF86AudioLowerVolume")
    );
    assert_eq!(KeyChord::parse("Mute"), KeyChord::parse("XF86AudioMute"));
    assert_eq!(
        KeyChord::parse("MicMute"),
        KeyChord::parse("XF86AudioMicMute")
    );
    // Pause key remains distinct from XF86AudioPause.
    assert_eq!(KeyChord::parse("Pause").expect("Pause").key, "pause");
}

#[test]
fn hardware_and_shell_actions_emit_effects_and_respect_lock_policy() {
    let mut state = CompositorState::new(Size::new(1920, 1080));

    // Unlocked session emits all hardware and shell utility effects.
    assert_eq!(
        reduce(
            &mut state,
            Action::Audio(AudioAction::VolumeStep { delta_pct: 5 })
        ),
        vec![Effect::Audio(AudioAction::VolumeStep { delta_pct: 5 })]
    );
    assert_eq!(
        reduce(&mut state, Action::Audio(AudioAction::ToggleMute)),
        vec![Effect::Audio(AudioAction::ToggleMute)]
    );
    assert_eq!(
        reduce(&mut state, Action::Audio(AudioAction::ToggleMicMute)),
        vec![Effect::Audio(AudioAction::ToggleMicMute)]
    );
    assert_eq!(
        reduce(&mut state, Action::Media(MediaAction::PlayPause)),
        vec![Effect::Media(MediaAction::PlayPause)]
    );
    assert_eq!(
        reduce(
            &mut state,
            Action::Brightness(BrightnessAction::Step {
                target: BrightnessTarget::Display,
                delta_pct: 5,
            })
        ),
        vec![Effect::Brightness(BrightnessAction::Step {
            target: BrightnessTarget::Display,
            delta_pct: 5,
        })]
    );
    assert_eq!(
        reduce(
            &mut state,
            Action::Brightness(BrightnessAction::Step {
                target: BrightnessTarget::Keyboard,
                delta_pct: -10,
            })
        ),
        vec![Effect::Brightness(BrightnessAction::Step {
            target: BrightnessTarget::Keyboard,
            delta_pct: -10,
        })]
    );
    assert_eq!(
        reduce(
            &mut state,
            Action::Notifications(NotificationAction::ToggleDnd)
        ),
        vec![Effect::Notifications(NotificationAction::ToggleDnd)]
    );
    assert_eq!(
        reduce(&mut state, Action::ToggleBar),
        vec![Effect::ToggleBar]
    );
    assert_eq!(
        reduce(&mut state, Action::OpenPowerMenu),
        vec![Effect::OpenPowerMenu]
    );
    assert_eq!(
        reduce(
            &mut state,
            Action::OpenShellModal {
                modal_id: "kylver.clipboard".to_owned(),
                args_json: Some(r#"{"mode":"history"}"#.to_owned()),
            }
        ),
        vec![Effect::OpenShellModal {
            modal_id: "kylver.clipboard".to_owned(),
            args_json: Some(r#"{"mode":"history"}"#.to_owned()),
        }]
    );

    // Engage session lock.
    let _ = reduce(&mut state, Action::LockSession);
    let _ = reduce(&mut state, Action::SessionLockConfirmed);
    assert!(state.is_locked());

    // Shell modals, bar toggle, power menu, and notifications are strictly blocked while locked.
    assert!(reduce(&mut state, Action::ToggleBar).is_empty());
    assert!(reduce(&mut state, Action::OpenPowerMenu).is_empty());
    assert!(
        reduce(
            &mut state,
            Action::OpenShellModal {
                modal_id: "kylver.clipboard".to_owned(),
                args_json: None,
            }
        )
        .is_empty()
    );
    assert!(
        reduce(
            &mut state,
            Action::Notifications(NotificationAction::ToggleDnd)
        )
        .is_empty()
    );
    assert!(
        reduce(
            &mut state,
            Action::Notifications(NotificationAction::DismissLatest)
        )
        .is_empty()
    );

    // Hardware audio/media/brightness actions remain permitted by the pure reducer
    // (compositor-level [lockscreen] policy gates them in WP-07-1).
    assert_eq!(
        reduce(&mut state, Action::Audio(AudioAction::ToggleMute)),
        vec![Effect::Audio(AudioAction::ToggleMute)]
    );
    assert_eq!(
        reduce(&mut state, Action::Media(MediaAction::Next)),
        vec![Effect::Media(MediaAction::Next)]
    );
    assert_eq!(
        reduce(
            &mut state,
            Action::Brightness(BrightnessAction::Step {
                target: BrightnessTarget::Display,
                delta_pct: -5,
            })
        ),
        vec![Effect::Brightness(BrightnessAction::Step {
            target: BrightnessTarget::Display,
            delta_pct: -5,
        })]
    );
}

#[test]
fn swap_master_skips_plugin_ordered_and_floating_layouts_but_works_on_master_and_dwindle() {
    // 1. Plugin-ordered layout: SwapMaster leaves state.order untouched and emits no ConfigureWindow.
    let mut state = CompositorState::new(Size::new(1280, 720));
    let mut engine = MockStatefulLayout::default();
    let w1 = state.allocate_window_id();
    let w2 = state.allocate_window_id();
    let w3 = state.allocate_window_id();
    for id in [w1, w2, w3] {
        let _ = reduce_with_layout(&mut state, Action::WindowAdded { id }, Some(&mut engine));
    }
    engine.custom_overview_order = Some(vec![w2, w3, w1]);
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusWindow { id: w3 },
        Some(&mut engine),
    );
    let fx = reduce_with_layout(&mut state, Action::SwapMaster, Some(&mut engine));
    assert_eq!(state.active_workspace_window_order(), vec![w1, w2, w3]);
    assert!(
        !fx.iter()
            .any(|e| matches!(e, Effect::ConfigureWindow { .. })),
        "SwapMaster no-op on plugin-ordered layout must not trigger relayout"
    );

    // 2. Floating layout: SwapMaster leaves state.order untouched.
    let mut float_state = CompositorState::new(Size::new(1280, 720));
    let _ = reduce(
        &mut float_state,
        Action::SetAvailableLayouts {
            layouts: vec![FLOATING_LAYOUT_ID.to_owned()],
            default_layout: FLOATING_LAYOUT_ID.to_owned(),
        },
    );
    let f1 = float_state.allocate_window_id();
    let f2 = float_state.allocate_window_id();
    let _ = reduce(&mut float_state, Action::WindowAdded { id: f1 });
    let _ = reduce(&mut float_state, Action::WindowAdded { id: f2 });
    let _ = reduce(&mut float_state, Action::SwapMaster);
    assert_eq!(float_state.active_workspace_window_order(), vec![f1, f2]);

    // 3. Master and dwindle layouts: SwapMaster swaps focused tiled window with primary slot.
    for layout_id in [DEFAULT_LAYOUT_ID, DWINDLE_LAYOUT_ID] {
        let mut tiled_state = CompositorState::new(Size::new(1280, 720));
        let _ = reduce(
            &mut tiled_state,
            Action::SetAvailableLayouts {
                layouts: vec![DEFAULT_LAYOUT_ID.to_owned(), DWINDLE_LAYOUT_ID.to_owned()],
                default_layout: layout_id.to_owned(),
            },
        );
        let a = tiled_state.allocate_window_id();
        let b = tiled_state.allocate_window_id();
        let c = tiled_state.allocate_window_id();
        for id in [a, b, c] {
            let _ = reduce(&mut tiled_state, Action::WindowAdded { id });
        }
        // Focused is `c`; SwapMaster swaps `c` with `a`.
        let _ = reduce(&mut tiled_state, Action::SwapMaster);
        assert_eq!(
            tiled_state.active_workspace_window_order(),
            vec![c, b, a],
            "{layout_id}: SwapMaster from stack window must swap with primary slot"
        );
        // Focused is still `c` (now at tiled[0]); SwapMaster swaps tiled[0] with tiled[1].
        let _ = reduce(&mut tiled_state, Action::SwapMaster);
        assert_eq!(
            tiled_state.active_workspace_window_order(),
            vec![b, c, a],
            "{layout_id}: SwapMaster from primary slot must swap with first stack window"
        );
    }
}

#[test]
fn live_move_preview_shifts_tiles_freezes_hit_test_suppresses_configure_and_reverts_cleanly() {
    let mut state = CompositorState::new(Size::new(1920, 1080));
    let w1 = state.allocate_window_id();
    let w2 = state.allocate_window_id();
    let w3 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
    let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
    let _ = reduce(&mut state, Action::WindowAdded { id: w3 });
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
    assert!(
        !begin_fx
            .iter()
            .any(|e| matches!(e, Effect::ConfigureWindow { .. })),
        "BeginMove must emit zero ConfigureWindow effects: {begin_fx:?}"
    );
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
    assert!(
        !update_fx
            .iter()
            .any(|e| matches!(e, Effect::ConfigureWindow { .. })),
        "UpdateGrab during ActiveGrab::Move must emit zero ConfigureWindow effects"
    );
    assert_eq!(
        state.drop_preview(),
        None,
        "same-output live layout-shift preview must suppress drop_preview overlay"
    );
    assert_eq!(state.active_drop_target(), Some(w1));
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
    assert!(
        !nudge_fx
            .iter()
            .any(|e| matches!(e, Effect::ConfigureWindow { .. })),
        "nudging pointer during ActiveGrab::Move must emit zero ConfigureWindow effects"
    );
    assert_eq!(
        state.active_drop_target(),
        Some(w1),
        "hit-test against frozen pre-drag snapshot must not oscillate"
    );
    assert_eq!(state.window(w1).expect("w1").desired_pose.rect, r2_orig);

    // 4. Dragging back onto w2's own original slot clears hovered_target and shifts w1 back.
    let revert_fx = reduce(
        &mut state,
        Action::UpdateGrab {
            pointer: (r2_orig.x + 120.0, r2_orig.y + 120.0),
        },
    );
    assert!(
        !revert_fx
            .iter()
            .any(|e| matches!(e, Effect::ConfigureWindow { .. }))
    );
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
    assert_eq!(state.window(w2).expect("w2").desired_pose.rect, r1_orig);
    assert_eq!(state.window(w1).expect("w1").desired_pose.rect, r2_orig);
    assert!(
        end_fx.iter().any(|e| matches!(
            e,
            Effect::ConfigureWindow { id, size, .. }
                if *id == w2 && *size == Size::new(r1_orig.width as i32, r1_orig.height as i32)
        )),
        "EndGrab must emit ConfigureWindow for swapped w2: {end_fx:?}"
    );
    assert!(
        end_fx.iter().any(|e| matches!(
            e,
            Effect::ConfigureWindow { id, size, .. }
                if *id == w1 && *size == Size::new(r2_orig.width as i32, r2_orig.height as i32)
        )),
        "EndGrab must emit ConfigureWindow for swapped w1: {end_fx:?}"
    );

    // 6. CancelGrab mid-drag cleanly reverts live preview without mutating order or sizes.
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
    assert_eq!(state.window(w2).expect("w2").desired_pose.rect, r1_orig);
    assert_eq!(state.window(w1).expect("w1").desired_pose.rect, r2_orig);
    assert_eq!(state.window(w3).expect("w3").desired_pose.rect, r3_orig);
    assert!(
        !cancel_fx.iter().any(|e| matches!(
            e,
            Effect::ConfigureWindow { id, size, .. }
                if *id == w2 && *size != Size::new(r1_orig.width as i32, r1_orig.height as i32)
        )),
        "CancelGrab must never configure transient preview dimensions"
    );
}

#[test]
fn set_window_gaps_clamps_bounds_supports_gapless_and_emits_configure() {
    let mut state = CompositorState::new(Size::new(1000, 800));
    assert_eq!(state.inner_gap(), DEFAULT_INNER_GAP);
    assert_eq!(state.outer_gap(), DEFAULT_OUTER_GAP);

    let w1 = WindowId(1);
    let w2 = WindowId(2);
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
    let _ = reduce(&mut state, Action::WindowAdded { id: w2 });

    // Default gaps: outer=12, inner=10 -> usable_w = 976, avail_w = 966.
    let r1_default = state.window(w1).expect("w1").desired_pose.rect;
    let r2_default = state.window(w2).expect("w2").desired_pose.rect;
    assert_eq!(r1_default.x, 12.0);
    assert_eq!(r1_default.y, 12.0);
    assert_eq!(r1_default.height, 776.0);
    assert_eq!(r2_default.x, r1_default.x + r1_default.width + 10.0);
    assert_eq!(r2_default.x + r2_default.width, 988.0);

    // Out-of-bounds clamping: -5 -> 0, 100 -> 64.
    let fx_clamped = reduce(
        &mut state,
        Action::SetWindowGaps {
            inner_gap: -5,
            outer_gap: 100,
        },
    );
    assert_eq!(state.inner_gap(), 0);
    assert_eq!(state.outer_gap(), MAX_WINDOW_GAP);
    let configured_ids: Vec<WindowId> = fx_clamped
        .iter()
        .filter_map(|fx| match fx {
            Effect::ConfigureWindow { id, .. } => Some(*id),
            _ => None,
        })
        .collect();
    assert!(configured_ids.contains(&w1));
    assert!(configured_ids.contains(&w2));
    let r1_clamped = state.window(w1).expect("w1").desired_pose.rect;
    let r2_clamped = state.window(w2).expect("w2").desired_pose.rect;
    assert_eq!(r1_clamped.x, 64.0);
    assert_eq!(r1_clamped.y, 64.0);
    assert_eq!(r1_clamped.height, 800.0 - 128.0);
    assert_eq!(r2_clamped.x, r1_clamped.x + r1_clamped.width);
    assert_eq!(r2_clamped.x + r2_clamped.width, 1000.0 - 64.0);

    // Gapless 0 px tiling fills viewport edge-to-edge with zero spacing.
    let fx_zero = reduce(
        &mut state,
        Action::SetWindowGaps {
            inner_gap: 0,
            outer_gap: 0,
        },
    );
    assert_eq!(state.inner_gap(), 0);
    assert_eq!(state.outer_gap(), 0);
    assert!(
        fx_zero
            .iter()
            .any(|fx| matches!(fx, Effect::ConfigureWindow { id, .. } if *id == w1))
    );
    assert!(
        fx_zero
            .iter()
            .any(|fx| matches!(fx, Effect::ConfigureWindow { id, .. } if *id == w2))
    );
    let r1_zero = state.window(w1).expect("w1").desired_pose.rect;
    let r2_zero = state.window(w2).expect("w2").desired_pose.rect;
    assert_eq!(r1_zero.x, 0.0);
    assert_eq!(r1_zero.y, 0.0);
    assert_eq!(r1_zero.height, 800.0);
    assert_eq!(r2_zero.x, r1_zero.width);
    assert_eq!(r2_zero.y, 0.0);
    assert_eq!(r1_zero.width + r2_zero.width, 1000.0);
    assert_eq!(r2_zero.height, 800.0);

    // Idempotent update emits no spurious ConfigureWindow.
    let fx_noop = reduce(
        &mut state,
        Action::SetWindowGaps {
            inner_gap: 0,
            outer_gap: 0,
        },
    );
    assert!(
        !fx_noop
            .iter()
            .any(|fx| matches!(fx, Effect::ConfigureWindow { .. }))
    );

    // 3 tiled windows at 0 px gaps stack vertically with zero inter-window gap.
    let w3 = WindowId(3);
    let _ = reduce(&mut state, Action::WindowAdded { id: w3 });
    let r2_stack = state.window(w2).expect("w2").desired_pose.rect;
    let r3_stack = state.window(w3).expect("w3").desired_pose.rect;
    assert_eq!(r2_stack.y, 0.0);
    assert_eq!(r3_stack.y, r2_stack.height);
    assert_eq!(r2_stack.height + r3_stack.height, 800.0);

    // Tiny output with maximum 64 px gaps never underflows or produces zero dimensions.
    let mut tiny = CompositorState::new(Size::new(60, 60));
    let _ = reduce(&mut tiny, Action::WindowAdded { id: WindowId(10) });
    let _ = reduce(&mut tiny, Action::WindowAdded { id: WindowId(11) });
    let _ = reduce(
        &mut tiny,
        Action::SetWindowGaps {
            inner_gap: 64,
            outer_gap: 64,
        },
    );
    for id in [WindowId(10), WindowId(11)] {
        let rect = tiny.window(id).expect("tiny win").desired_pose.rect;
        assert!(rect.width >= 1.0 && rect.height >= 1.0);
    }
}
