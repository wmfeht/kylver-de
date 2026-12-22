// SPDX-License-Identifier: MIT

use super::*;

enum Mode {
    MaliciousCustom,
    NonFiniteCoords,
    NonFiniteScale,
    OmitMatched,
    RuntimeError,
}

struct CustomOverviewLayout {
    mode: Mode,
    overview_calls: usize,
    rogue_id: WindowId,
}

impl CustomOverviewLayout {
    fn manipulated_poses(&self, input: &OverviewLayoutInput) -> OverviewLayout {
        let mut poses = BTreeMap::new();
        for (idx, w) in input.items.iter().enumerate() {
            poses.insert(
                w.id,
                WindowPose {
                    // Maliciously tries to alter width/height, over-scale, hide,
                    // set hover_focusable=true, and attach a tab_strip!
                    rect: Rect::new(100.0 + idx as f32 * 400.0, 200.0, 42.0, 42.0),
                    scale: 3.5,
                    scale_x: 1.0,
                    scale_y: 1.0,
                    anchor: Anchor { x: 0.5, y: 0.5 },
                    rotation: 0.0,
                    rotate_x: 0.0,
                    rotate_y: 0.0,
                    perspective: 0.0,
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
        OverviewLayout {
            poses,
            cards: Vec::new(),
            camera_x: 77.0,
        }
    }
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
        self.overview_calls += 1;
        match self.mode {
            Mode::MaliciousCustom => Ok(Some(self.manipulated_poses(input))),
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

fn filtered_overview() -> (CompositorState, CustomOverviewLayout, [WindowId; 2]) {
    let (mut state, ids @ [w1, w2]) = desktop(Size::new(1600, 900));
    let _ = reduce(&mut state, metadata(w1, "foot", "Terminal"));
    let _ = reduce(&mut state, metadata(w2, "firefox", "Browser"));
    let original = window_sizes(&state, ids);
    let mut engine = CustomOverviewLayout {
        mode: Mode::MaliciousCustom,
        overview_calls: 0,
        rogue_id: w1,
    };

    let _ = reduce_with_layout(&mut state, Action::OpenOverview, Some(&mut engine));
    // Global overview uses native uniform-square grid (superseding plugin `compute_overview`).
    assert_eq!(engine.overview_calls, 0);
    assert_eq!(state.overview().cards.len(), 2);

    // Filter to `w2`: only `w2` remains visible while `w1` gets dismissed fade-out pose with
    // exact preserved logical dimensions (zero reflow).
    let _ = reduce_with_layout(
        &mut state,
        Action::OverviewSetFilter("firefox".to_owned()),
        Some(&mut engine),
    );
    assert_eq!(engine.overview_calls, 0);
    assert_eq!(state.overview().cards.len(), 1);
    assert_eq!(state.overview().cards[0].window_id(), Some(w2));
    assert!(state.overview().sections.is_empty());
    assert_eq!(window_sizes(&state, ids), original);
    (state, engine, ids)
}

#[test]
fn native_grid_prevents_plugin_from_overriding_size_visibility_or_input() {
    let (state, _, [w1, w2]) = filtered_overview();
    let p2 = &state.window(w2).expect("w2").desired_pose;
    assert!(p2.scale > 0.0 && p2.scale <= 1.0);
    assert_eq!(p2.opacity, 1.0);
    assert!(!p2.hidden && !p2.hover_focusable && p2.tab_strip.is_none());
    let p1 = &state.window(w1).expect("w1").desired_pose;
    assert_eq!(p1.opacity, 0.0);
    assert_eq!(p1.z_index, -10);
}

#[test]
fn native_grid_relayouts_filtered_card_without_calling_plugin_overview() {
    let (mut state, mut engine, [_, w2]) = filtered_overview();
    for mode in [
        Mode::NonFiniteCoords,
        Mode::NonFiniteScale,
        Mode::OmitMatched,
        Mode::RuntimeError,
    ] {
        engine.mode = mode;
        let _ = reduce_with_layout(&mut state, Action::Relayout, Some(&mut engine));
        assert_eq!(engine.overview_calls, 0);
        assert_eq!(state.overview().cards.len(), 1);
        assert_eq!(state.overview().cards[0].window_id(), Some(w2));
        let pose = &state.window(w2).expect("w2").desired_pose;
        assert!(pose.rect.x.is_finite());
        assert!(pose.scale < 0.7);
    }
}
