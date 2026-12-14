use super::*;

#[test]
fn overview_preserves_window_sizes_with_zero_reflow_and_aligned_labels() {
    let mut state = CompositorState::new(Size::new(1920, 1080));
    let _ = reduce(&mut state, Action::SetTopInset(36));
    let w1 = state.allocate_window_id();
    let w2 = state.allocate_window_id();
    let w3 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
    let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
    let _ = reduce(&mut state, Action::WindowAdded { id: w3 });

    let before_sizes: BTreeMap<WindowId, (f32, f32)> = [w1, w2, w3]
        .into_iter()
        .map(|id| {
            let r = state.window(id).expect("win").desired_pose.rect;
            (id, (r.width, r.height))
        })
        .collect();

    // Enter overview: zero ConfigureWindow effects and exact rect widths/heights preserved.
    let open_fx = reduce(&mut state, Action::OpenOverview);
    assert!(state.is_overview_active());
    assert!(
        !open_fx
            .iter()
            .any(|e| matches!(e, Effect::ConfigureWindow { .. })),
        "entering overview must emit zero ConfigureWindow events"
    );
    assert_eq!(state.overview().selected, Some(w3));
    assert_eq!(state.overview().cards.len(), 3);

    for (&id, &(w, h)) in &before_sizes {
        let pose = &state.window(id).expect("win").desired_pose;
        assert_eq!(pose.rect.width, w);
        assert_eq!(pose.rect.height, h);
        assert!(!pose.hidden);
        assert!(pose.scale < 1.0);
    }

    // All cards on the same row share uniform square `cell_rect` height/top and identical `label_rect.y`.
    let cards = &state.overview().cards;
    let cell_side = cards[0].cell_rect.width;
    let label_y = cards[0].label_rect.y;
    for card in cards {
        assert!((card.cell_rect.width - cell_side).abs() < 1e-3);
        assert!((card.cell_rect.height - cell_side).abs() < 1e-3);
        assert!((card.label_rect.y - label_y).abs() < 1e-3);
    }

    // Selected card has elevated z-index, full opacity, and scale lift relative to unselected
    // of matching dimensions.
    let sel_pose = &state.window(w3).expect("w3").desired_pose;
    let unsel_pose = &state.window(w2).expect("w2").desired_pose;
    assert_eq!(sel_pose.z_index, 50);
    assert_eq!(sel_pose.opacity, 1.0);
    assert!((unsel_pose.opacity - 0.92).abs() < 1e-4);
    assert!((sel_pose.scale / unsel_pose.scale - 1.04).abs() < 1e-3);

    // Hit-testing hits both card square/visual rect and label pill rect (at scrolled screen coords).
    let c1 = &cards[0];
    let sx = state.overview().camera_x;
    let sy = state.overview().camera_y;
    assert_eq!(
        state
            .overview()
            .hit_test_card_or_label(c1.visual_rect.x + 5.0 - sx, c1.visual_rect.y + 5.0 - sy),
        c1.window_id()
    );
    assert_eq!(
        state
            .overview()
            .hit_test_card_or_label(c1.label_rect.x + 5.0 - sx, c1.label_rect.y + 5.0 - sy),
        c1.window_id()
    );

    // Wrap selection forward (+1 wraps from w3 -> w1), hover, pan: still zero ConfigureWindow.
    let nav_fx = reduce(&mut state, Action::OverviewSelectDelta(1));
    assert_eq!(state.overview().selected, Some(w1));
    assert!(
        !nav_fx
            .iter()
            .any(|e| matches!(e, Effect::ConfigureWindow { .. }))
    );
    let hover_fx = reduce(&mut state, Action::OverviewHoverWindow(Some(w2)));
    assert_eq!(state.overview().hovered, Some(w2));
    assert!(
        !hover_fx
            .iter()
            .any(|e| matches!(e, Effect::ConfigureWindow { .. }))
    );
    // Unfiltered mode ignores horizontal pan (`OverviewPanCamera`) without dirtying
    // `manual_pan`, while `OverviewScrollY` sets `manual_scroll` with zero ConfigureWindow.
    let pan_unfiltered_fx = reduce(&mut state, Action::OverviewPanCamera(120.0));
    assert!(!state.overview().manual_pan);
    assert!(pan_unfiltered_fx.is_empty());
    let scroll_fx = reduce(&mut state, Action::OverviewScrollY(80.0));
    assert!(state.overview().manual_scroll);
    assert!(
        !scroll_fx
            .iter()
            .any(|e| matches!(e, Effect::ConfigureWindow { .. }))
    );

    // Wrap backward (-1 from w1 -> w3) then close via ToggleOverview (Overview v2 cancels back
    // to origin window w3 in place without rearranging slot 0 or emitting ConfigureWindow).
    let _ = reduce(&mut state, Action::OverviewSelectDelta(-1));
    assert_eq!(state.overview().selected, Some(w3));
    let close_fx = reduce(&mut state, Action::ToggleOverview);
    assert!(!state.is_overview_active());
    assert_eq!(state.focused_window(), Some(w3));
    assert_eq!(state.window(w3).expect("w3").desired_pose.scale, 1.0);
    assert_eq!(state.active_workspace_window_order(), vec![w1, w2, w3]);
    assert_eq!(
        (
            state.window(w3).expect("w3").desired_pose.rect.width,
            state.window(w3).expect("w3").desired_pose.rect.height,
        ),
        before_sizes[&w3]
    );
    assert!(
        !close_fx
            .iter()
            .any(|e| matches!(e, Effect::ConfigureWindow { .. }))
    );

    // Re-opening and confirming w3 in place emits zero ConfigureWindow events on enter & exit.
    let reopen_fx = reduce(&mut state, Action::OpenOverview);
    assert!(
        !reopen_fx
            .iter()
            .any(|e| matches!(e, Effect::ConfigureWindow { .. }))
    );
    let confirm_in_place_fx = reduce(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::Confirm,
        },
    );
    assert!(!state.is_overview_active());
    assert_eq!(state.focused_window(), Some(w3));
    assert_eq!(state.active_workspace_window_order(), vec![w1, w2, w3]);
    assert!(
        !confirm_in_place_fx
            .iter()
            .any(|e| matches!(e, Effect::ConfigureWindow { .. }))
    );
}

#[test]
fn overview_cancel_restores_origin_and_window_removal_auto_exits_when_empty() {
    let mut state = CompositorState::new(Size::new(1280, 720));
    let w1 = state.allocate_window_id();
    let w2 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
    let _ = reduce(&mut state, Action::SwitchWorkspace(2));
    let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
    let _ = reduce(&mut state, Action::SwitchWorkspace(1));
    assert_eq!(state.active_workspace(), 1);
    assert_eq!(state.focused_window(), Some(w1));

    // Open overview on ws 1, preview ws 2, then cancel -> restores ws 1 & w1.
    let _ = reduce(&mut state, Action::OpenOverview);
    let _ = reduce(&mut state, Action::OverviewSwitchWorkspaceDelta(1));
    assert_eq!(state.overview().workspace, 2);
    assert_eq!(state.overview().selected, Some(w2));

    let _ = reduce(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::Cancel,
        },
    );
    assert!(!state.is_overview_active());
    assert_eq!(state.active_workspace(), 1);
    assert_eq!(state.focused_window(), Some(w1));

    // Re-open on ws 1 and remove both windows -> overview stays open cleanly with 0 items.
    let _ = reduce(&mut state, Action::OpenOverview);
    assert!(state.is_overview_active());
    assert_eq!(state.overview().items, vec![w1, w2]);
    let _ = reduce(&mut state, Action::WindowRemoved { id: w1 });
    assert!(state.is_overview_active());
    assert_eq!(state.overview().items, vec![w2]);
    assert_eq!(state.overview().selected, Some(w2));
    let _ = reduce(&mut state, Action::WindowRemoved { id: w2 });
    assert!(state.is_overview_active());
    assert!(state.overview().items.is_empty());
    assert_eq!(state.overview().selected, None);
}

#[test]
fn switching_workspace_during_overview_keeps_overview_synchronized_without_cycling_layout() {
    let mut state = CompositorState::new(Size::new(1280, 720));
    let _ = reduce(
        &mut state,
        Action::SetAvailableLayouts {
            layouts: vec!["kylver.master".to_owned(), "kylver.scroll".to_owned()],
            default_layout: "kylver.master".to_owned(),
        },
    );
    let w1 = state.allocate_window_id();
    let w2 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
    let _ = reduce(&mut state, Action::SwitchWorkspace(2));
    let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
    let _ = reduce(&mut state, Action::SwitchWorkspace(1));

    let _ = reduce(&mut state, Action::OpenOverview);
    assert_eq!(state.overview().workspace, 1);
    assert_eq!(state.overview().items, vec![w1, w2]);
    assert_eq!(state.overview().selected, Some(w1));

    // Pressing SwitchWorkspace(1) while already on ws 1 in overview must NOT cycle layout.
    let _ = reduce(&mut state, Action::SwitchWorkspace(1));
    assert_eq!(state.active_layout_id(), "kylver.master");

    // Direct SwitchWorkspace(2) while overview is active keeps all workspaces visible and
    // focuses ws 2's window in selection!
    let _ = reduce(&mut state, Action::SwitchWorkspace(2));
    assert!(state.is_overview_active());
    assert_eq!(state.active_workspace(), 2);
    assert_eq!(state.overview().workspace, 2);
    assert_eq!(state.overview().items, vec![w1, w2]);
    assert_eq!(state.overview().selected, Some(w2));

    // FocusWorkspacePrevious while overview is active returns overview selection to ws 1!
    let _ = reduce(&mut state, Action::FocusWorkspacePrevious);
    assert!(state.is_overview_active());
    assert_eq!(state.active_workspace(), 1);
    assert_eq!(state.overview().workspace, 1);
    assert_eq!(state.overview().items, vec![w1, w2]);
    assert_eq!(state.overview().selected, Some(w1));
}

#[test]
fn overview_filter_actions_sanitize_edit_and_never_emit_configure_window() {
    let mut state = CompositorState::new(Size::new(1600, 900));
    let w1 = state.allocate_window_id();
    let w2 = state.allocate_window_id();
    let w3 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
    let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
    let _ = reduce(&mut state, Action::WindowAdded { id: w3 });
    let _ = reduce(
        &mut state,
        Action::WindowMetadataChanged {
            id: w1,
            app_id: "foot".to_owned(),
            title: "Terminal".to_owned(),
        },
    );
    let _ = reduce(
        &mut state,
        Action::WindowMetadataChanged {
            id: w2,
            app_id: "org.mozilla.firefox".to_owned(),
            title: "GitHub PRs".to_owned(),
        },
    );
    let _ = reduce(
        &mut state,
        Action::WindowMetadataChanged {
            id: w3,
            app_id: "code-oss".to_owned(),
            title: "overview.rs".to_owned(),
        },
    );

    let orig_sizes: BTreeMap<WindowId, (f32, f32)> = [w1, w2, w3]
        .into_iter()
        .map(|id| {
            let r = state.window(id).expect("win").desired_pose.rect;
            (id, (r.width, r.height))
        })
        .collect();

    let _ = reduce(&mut state, Action::OpenOverview);
    assert_eq!(state.overview().all_items, vec![w1, w2, w3]);
    assert_eq!(state.overview().items, vec![w1, w2, w3]);
    assert!(state.overview().filter_query.is_empty());

    // Unfiltered OverviewPanCamera is ignored; OverviewScrollY sets manual_scroll, which
    // filter mutations must clear.
    let _ = reduce(&mut state, Action::OverviewPanCamera(120.0));
    assert!(!state.overview().manual_pan);
    let _ = reduce(&mut state, Action::OverviewScrollY(60.0));
    assert!(state.overview().manual_scroll);

    // Leading whitespace when empty is ignored.
    let fx = reduce(&mut state, Action::OverviewFilterAppend("   ".to_owned()));
    assert!(fx.is_empty());
    assert!(state.overview().filter_query.is_empty());

    let prev_w1_scale = state.window(w1).expect("w1").desired_pose.scale;
    // Leading whitespace + control chars stripped; filters down to code-oss only.
    let fx = reduce(
        &mut state,
        Action::OverviewFilterAppend("  \x07code\n".to_owned()),
    );
    assert!(
        !fx.iter()
            .any(|e| matches!(e, Effect::ConfigureWindow { .. })),
        "overview filtering must never emit ConfigureWindow"
    );
    assert_eq!(state.overview().filter_query, "code");
    assert!(!state.overview().manual_scroll);
    assert!(!state.overview().manual_pan);
    // Horizontal pan works while filtered and is reset by subsequent filter edits.
    let _ = reduce(&mut state, Action::OverviewPanCamera(120.0));
    assert!(state.overview().manual_pan);
    assert_eq!(state.overview().all_items, vec![w1, w2, w3]);
    assert_eq!(state.overview().items, vec![w3]);
    assert_eq!(state.overview().selected, Some(w3));

    // Filtered-out windows get dismissed fade pose preserving exact (w, h).
    let w1_pose = &state.window(w1).expect("w1").desired_pose;
    assert_eq!(w1_pose.opacity, 0.0);
    assert_eq!(w1_pose.z_index, -10);
    assert!(!w1_pose.hidden);
    assert!(!w1_pose.hover_focusable);
    assert!(w1_pose.tab_strip.is_none());
    assert!(
        (w1_pose.scale - (prev_w1_scale * 0.88).max(0.20)).abs() < 1e-4,
        "dismissed scale {} should match (prev * 0.88).max(0.20)",
        w1_pose.scale
    );
    for (&id, &(ow, oh)) in &orig_sizes {
        let r = state.window(id).expect("win").desired_pose.rect;
        assert_eq!((r.width, r.height), (ow, oh));
    }

    // Appending second token matches delimiter-normalized app_id "code-oss".
    let fx = reduce(&mut state, Action::OverviewFilterAppend(" oss".to_owned()));
    assert!(
        !fx.iter()
            .any(|e| matches!(e, Effect::ConfigureWindow { .. }))
    );
    assert_eq!(state.overview().filter_query, "code oss");
    assert_eq!(state.overview().items, vec![w3]);

    // Pop single char, then pop word twice back to empty.
    let _ = reduce(&mut state, Action::OverviewFilterPop);
    assert_eq!(state.overview().filter_query, "code os");
    let _ = reduce(&mut state, Action::OverviewFilterPopWord);
    assert_eq!(state.overview().filter_query, "code ");
    let _ = reduce(&mut state, Action::OverviewFilterPopWord);
    assert_eq!(state.overview().filter_query, "");
    assert_eq!(state.overview().items, vec![w1, w2, w3]);

    // OverviewSetFilter strips leading whitespace & control chars, so whitespace-only IPC
    // queries normalize to "" without activating the filter HUD.
    let _ = reduce(&mut state, Action::OverviewSetFilter("   \t ".to_owned()));
    assert_eq!(state.overview().filter_query, "");
    assert_eq!(state.overview().items, vec![w1, w2, w3]);

    let _ = reduce(&mut state, Action::OverviewSetFilter("   code".to_owned()));
    assert_eq!(state.overview().filter_query, "code");
    assert_eq!(state.overview().items, vec![w3]);

    // OverviewSetFilter strips control chars and caps Unicode scalar count at MAX_OVERVIEW_FILTER_CHARS.
    let long_unicode = format!("\t{}\n", "é".repeat(MAX_OVERVIEW_FILTER_CHARS + 20));
    let fx = reduce(&mut state, Action::OverviewSetFilter(long_unicode));
    assert!(
        !fx.iter()
            .any(|e| matches!(e, Effect::ConfigureWindow { .. }))
    );
    assert_eq!(
        state.overview().filter_query.chars().count(),
        MAX_OVERVIEW_FILTER_CHARS
    );
    assert!(state.overview().items.is_empty());
    assert_eq!(state.overview().selected, None);
    assert_eq!(state.overview().hovered, None);

    // Clear restores all items.
    let _ = reduce(&mut state, Action::OverviewFilterClear);
    assert!(state.overview().filter_query.is_empty());
    assert_eq!(state.overview().items, vec![w1, w2, w3]);

    // Workspace switch in overview clears filter_query (locked decision #1).
    let _ = reduce(&mut state, Action::OverviewSetFilter("code".to_owned()));
    assert_eq!(state.overview().filter_query, "code");
    let fx = reduce(&mut state, Action::OverviewSwitchWorkspaceDelta(1));
    assert!(
        !fx.iter()
            .any(|e| matches!(e, Effect::ConfigureWindow { .. }))
    );
    assert!(state.is_overview_active());
    assert_eq!(state.overview().workspace, 2);
    assert!(state.overview().filter_query.is_empty());

    // Close clears filter_query as well.
    let _ = reduce(&mut state, Action::OverviewSetFilter("abc".to_owned()));
    let _ = reduce(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::Cancel,
        },
    );
    assert!(!state.is_overview_active());
    assert!(state.overview().filter_query.is_empty());
}

#[test]
fn overview_window_removed_auto_closes_only_when_all_items_empty_and_metadata_refilters() {
    let mut state = CompositorState::new(Size::new(1600, 900));
    let w1 = state.allocate_window_id();
    let w2 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
    let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
    let _ = reduce(
        &mut state,
        Action::WindowMetadataChanged {
            id: w1,
            app_id: "foot".to_owned(),
            title: "Terminal".to_owned(),
        },
    );
    let _ = reduce(
        &mut state,
        Action::WindowMetadataChanged {
            id: w2,
            app_id: "org.mozilla.firefox".to_owned(),
            title: "Firefox".to_owned(),
        },
    );

    let _ = reduce(&mut state, Action::OpenOverview);
    let _ = reduce(&mut state, Action::OverviewSetFilter("fire".to_owned()));
    assert_eq!(state.overview().all_items, vec![w1, w2]);
    assert_eq!(state.overview().items, vec![w2]);
    assert_eq!(state.overview().selected, Some(w2));

    // Removing the ONLY matching window while `all_items` still has `w1` keeps overview open!
    let fx = reduce(&mut state, Action::WindowRemoved { id: w2 });
    assert!(
        !fx.iter()
            .any(|e| matches!(e, Effect::ConfigureWindow { .. }))
    );
    assert!(state.is_overview_active());
    assert_eq!(state.overview().all_items, vec![w1]);
    assert!(state.overview().items.is_empty());
    assert_eq!(state.overview().selected, None);

    // Updating `w1`'s metadata while overview is filtered re-runs filtering automatically.
    let fx = reduce(
        &mut state,
        Action::WindowMetadataChanged {
            id: w1,
            app_id: "firefox".to_owned(),
            title: "Firefox Dev".to_owned(),
        },
    );
    assert!(
        !fx.iter()
            .any(|e| matches!(e, Effect::ConfigureWindow { .. }))
    );
    assert_eq!(state.overview().items, vec![w1]);
    assert_eq!(state.overview().selected, Some(w1));

    // Adding a non-matching window updates `all_items` without breaking filtered `items`.
    let w3 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w3 });
    assert_eq!(state.overview().all_items, vec![w1, w3]);
    assert_eq!(state.overview().items, vec![w1]);
    assert_eq!(state.overview().selected, Some(w1));

    // Removing all remaining windows empties `all_items` while keeping overview open cleanly.
    let _ = reduce(&mut state, Action::WindowRemoved { id: w1 });
    assert!(state.is_overview_active());
    let _ = reduce(&mut state, Action::WindowRemoved { id: w3 });
    assert!(state.is_overview_active());
    assert!(state.overview().all_items.is_empty());
    assert!(state.overview().items.is_empty());
    assert_eq!(state.overview().selected, None);
    // Closing overview clears the filter query cleanly.
    let _ = reduce(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::Cancel,
        },
    );
    assert!(!state.is_overview_active());
    assert!(state.overview().filter_query.is_empty());
}

#[test]
fn overview_compute_overview_contract_sanitizes_and_falls_back_cleanly() {
    enum Mode {
        MaliciousCustom,
        NonFiniteCoords,
        NonFiniteScale,
        OmitMatched,
        RuntimeError,
    }

    struct CustomOverviewLayout {
        mode: Mode,
        seen_item_ids: Vec<WindowId>,
        seen_top_hud_inset: f32,
        rogue_id: WindowId,
    }

    impl LayoutEngine for CustomOverviewLayout {
        fn compute(&mut self, input: &LayoutInput) -> Result<LayoutOutput, String> {
            MasterFallbackLayout.compute(input)
        }

        fn compute_overview(
            &mut self,
            _workspace: u32,
            input: &OverviewLayoutInput,
        ) -> Result<Option<OverviewLayout>, String> {
            self.seen_item_ids = input.items.iter().map(|w| w.id).collect();
            self.seen_top_hud_inset = input.top_hud_inset;
            match self.mode {
                Mode::MaliciousCustom => {
                    let mut poses = BTreeMap::new();
                    for (idx, w) in input.items.iter().enumerate() {
                        poses.insert(
                            w.id,
                            WindowPose {
                                // Maliciously tries to alter width/height, over-scale, hide,
                                // set hover_focusable=true, and attach a tab_strip!
                                rect: Rect::new(100.0 + idx as f32 * 400.0, 200.0, 42.0, 42.0),
                                scale: 3.5,
                                anchor: Anchor { x: 0.5, y: 0.5 },
                                rotation: 0.0,
                                z_index: 20,
                                opacity: 2.5,
                                decorations: DecorationStyle::TilingBorder,
                                hidden: true,
                                hover_focusable: true,
                                tab_strip: Some(TabStripSpec {
                                    position: TabPosition::Top,
                                    place_within_column: false,
                                    tabs: vec![TabEntrySpec {
                                        id: w.id,
                                        active: true,
                                        urgent: false,
                                    }],
                                }),
                            },
                        );
                    }
                    // Also sneaks in a filtered-out window ID!
                    poses.insert(
                        self.rogue_id,
                        WindowPose {
                            rect: Rect::new(0.0, 0.0, 300.0, 300.0),
                            scale: 0.5,
                            opacity: 1.0,
                            ..WindowPose::default()
                        },
                    );
                    Ok(Some(OverviewLayout {
                        poses,
                        cards: Vec::new(),
                        camera_x: 77.0,
                    }))
                }
                Mode::NonFiniteCoords => {
                    let mut poses = BTreeMap::new();
                    for w in &input.items {
                        poses.insert(
                            w.id,
                            WindowPose {
                                rect: Rect::new(f32::NAN, f32::INFINITY, w.width, w.height),
                                scale: 0.5,
                                ..WindowPose::default()
                            },
                        );
                    }
                    Ok(Some(OverviewLayout {
                        poses,
                        cards: Vec::new(),
                        camera_x: 888.0,
                    }))
                }
                Mode::NonFiniteScale => {
                    let mut poses = BTreeMap::new();
                    for w in &input.items {
                        poses.insert(
                            w.id,
                            WindowPose {
                                rect: Rect::new(100.0, 100.0, w.width, w.height),
                                scale: f32::INFINITY,
                                ..WindowPose::default()
                            },
                        );
                    }
                    Ok(Some(OverviewLayout {
                        poses,
                        cards: Vec::new(),
                        camera_x: 889.0,
                    }))
                }
                Mode::OmitMatched => Ok(Some(OverviewLayout {
                    poses: BTreeMap::new(),
                    cards: Vec::new(),
                    camera_x: 999.0,
                })),
                Mode::RuntimeError => Err("simulated plugin boom".to_owned()),
            }
        }
    }

    let mut state = CompositorState::new(Size::new(1600, 900));
    let w1 = state.allocate_window_id();
    let w2 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
    let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
    let _ = reduce(
        &mut state,
        Action::WindowMetadataChanged {
            id: w1,
            app_id: "foot".to_owned(),
            title: "Terminal".to_owned(),
        },
    );
    let _ = reduce(
        &mut state,
        Action::WindowMetadataChanged {
            id: w2,
            app_id: "firefox".to_owned(),
            title: "Browser".to_owned(),
        },
    );
    let w1_orig = state.window(w1).expect("w1").desired_pose.rect;
    let w2_orig = state.window(w2).expect("w2").desired_pose.rect;

    let mut engine = CustomOverviewLayout {
        mode: Mode::MaliciousCustom,
        seen_item_ids: Vec::new(),
        seen_top_hud_inset: -1.0,
        rogue_id: w1,
    };

    let _ = reduce_with_layout(&mut state, Action::OpenOverview, Some(&mut engine));
    // Global overview uses native uniform-square grid (superseding plugin `compute_overview`).
    assert!(engine.seen_item_ids.is_empty());
    assert_eq!(state.overview().cards.len(), 2);

    // Filter to `w2`: only `w2` remains visible while `w1` gets dismissed fade-out pose with
    // exact preserved logical dimensions (zero reflow).
    let _ = reduce_with_layout(
        &mut state,
        Action::OverviewSetFilter("firefox".to_owned()),
        Some(&mut engine),
    );
    assert_eq!(state.overview().cards.len(), 1);
    assert_eq!(state.overview().cards[0].window_id(), Some(w2));
    assert!(state.overview().sections.is_empty());

    let p2 = &state.window(w2).expect("w2").desired_pose;
    assert_eq!(p2.rect.width, w2_orig.width);
    assert_eq!(p2.rect.height, w2_orig.height);
    assert!(p2.scale > 0.0 && p2.scale <= 1.0);
    assert_eq!(p2.opacity, 1.0);
    assert!(!p2.hidden);
    assert!(!p2.hover_focusable);
    assert!(p2.tab_strip.is_none());

    let p1 = &state.window(w1).expect("w1").desired_pose;
    assert_eq!(p1.rect.width, w1_orig.width);
    assert_eq!(p1.rect.height, w1_orig.height);
    assert_eq!(p1.opacity, 0.0);
    assert_eq!(p1.z_index, -10);

    // Relayout under any plugin mode stays finite and consistent.
    for mode in [
        Mode::NonFiniteCoords,
        Mode::NonFiniteScale,
        Mode::OmitMatched,
        Mode::RuntimeError,
    ] {
        engine.mode = mode;
        let _ = reduce_with_layout(&mut state, Action::Relayout, Some(&mut engine));
        assert_eq!(state.overview().cards.len(), 1);
        assert!(
            state
                .window(w2)
                .expect("w2")
                .desired_pose
                .rect
                .x
                .is_finite()
        );
        assert!(state.window(w2).expect("w2").desired_pose.scale < 0.7);
    }
}

#[test]
fn removing_sole_remaining_output_does_not_panic_and_closes_overview() {
    let mut state = CompositorState::new(Size::new(1280, 720));
    let w1 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
    let _ = reduce(&mut state, Action::OpenOverview);
    assert!(state.is_overview_active());

    let _ = reduce(&mut state, Action::OutputRemoved { id: OutputId(1) });
    assert!(state.outputs().is_empty());
    assert!(!state.is_overview_active());

    // Subsequent actions with zero outputs remain safe and panic-free.
    let _ = reduce(&mut state, Action::Relayout);
    let _ = reduce(&mut state, Action::SwitchWorkspace(2));
    assert_eq!(state.active_workspace(), 2);

    // Plugging in a fresh output cleanly adopts focus and restores focused window.
    let out2 = make_output(2, "DP-1", Rect::new(0.0, 0.0, 1920.0, 1080.0), 1);
    let add_fx = reduce(&mut state, Action::OutputAdded(out2));
    assert!(add_fx.contains(&Effect::OutputFocusChanged {
        output: OutputId(2)
    }));
    assert_eq!(state.focused_output(), OutputId(2));
    assert_eq!(state.focused_window(), Some(w1));
}
