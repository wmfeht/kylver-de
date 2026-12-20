// SPDX-License-Identifier: MIT

use super::*;
use kylver_core::{TabEntrySpec, TabPosition, TabStripSpec};

#[test]
fn tab_indicator_compiles_all_positions_and_hit_tests_segments_accurately() {
    let tokens = SemanticTokens::dark_default();
    let engine = SsdEngine::new(&tokens, 1);

    let tabs = vec![
        TabEntrySpec {
            id: WindowId(101),
            active: true,
            urgent: false,
        },
        TabEntrySpec {
            id: WindowId(102),
            active: false,
            urgent: true,
        },
        TabEntrySpec {
            id: WindowId(103),
            active: false,
            urgent: false,
        },
    ];

    assert_empty_strips(&engine, &tokens, &tabs);
    let win_w = 800_u32;
    let win_h = 600_u32;

    for position in [
        TabPosition::Left,
        TabPosition::Right,
        TabPosition::Top,
        TabPosition::Bottom,
    ] {
        for place_within_column in [false, true] {
            let spec = TabStripSpec {
                position,
                place_within_column,
                tabs: tabs.clone(),
            };
            let compiled = engine
                .compile_tab_indicator(&spec, win_w, win_h, &tokens, 1)
                .expect("non-empty tab strip must compile");

            assert_segments(&compiled);
            assert_placement(&compiled, &spec, (win_w, win_h));
            assert_hits(&compiled, &spec);
        }
    }
}

fn assert_empty_strips(engine: &SsdEngine, tokens: &SemanticTokens, tabs: &[TabEntrySpec]) {
    // Empty tab list or zero window dimensions return None.
    let empty_spec = TabStripSpec {
        position: TabPosition::Left,
        place_within_column: false,
        tabs: Vec::new(),
    };
    assert!(
        engine
            .compile_tab_indicator(&empty_spec, 800, 600, tokens, 1)
            .is_none()
    );
    assert!(
        engine
            .compile_tab_indicator(
                &TabStripSpec {
                    position: TabPosition::Left,
                    place_within_column: false,
                    tabs: tabs.to_vec(),
                },
                0,
                600,
                tokens,
                1,
            )
            .is_none()
    );
}

fn assert_segments(compiled: &CompiledTabIndicator) {
    assert_eq!(compiled.instances.len(), 3);
    assert_eq!(compiled.segments.len(), 3);
    for inst in &compiled.instances {
        assert_eq!(inst.params[1], KIND_RECT);
    }

    // Active, urgent, and inactive segments must use distinct fill colors.
    assert_ne!(compiled.instances[0].fill, compiled.instances[1].fill);
    assert_ne!(compiled.instances[0].fill, compiled.instances[2].fill);
    assert_ne!(compiled.instances[1].fill, compiled.instances[2].fill);
}

fn assert_placement(
    compiled: &CompiledTabIndicator,
    spec: &TabStripSpec,
    (win_w, win_h): (u32, u32),
) {
    // Verify placement relative to window bounds.
    let first_rect = compiled.segments[0].1;
    match (spec.position, spec.place_within_column) {
        (TabPosition::Left, false) => {
            assert!(first_rect.x + first_rect.width <= 0.0);
        }
        (TabPosition::Left, true) => {
            assert!(first_rect.x >= 0.0 && first_rect.x < 20.0);
        }
        (TabPosition::Right, false) => {
            assert!(first_rect.x >= win_w as f32);
        }
        (TabPosition::Right, true) => {
            assert!(first_rect.x + first_rect.width <= win_w as f32);
            assert!(first_rect.x > (win_w - 20) as f32);
        }
        (TabPosition::Top, false) => {
            assert!(first_rect.y + first_rect.height <= 0.0);
        }
        (TabPosition::Top, true) => {
            assert!(first_rect.y >= 0.0 && first_rect.y < 20.0);
        }
        (TabPosition::Bottom, false) => {
            assert!(first_rect.y >= win_h as f32);
        }
        (TabPosition::Bottom, true) => {
            assert!(first_rect.y + first_rect.height <= win_h as f32);
            assert!(first_rect.y > (win_h - 20) as f32);
        }
    }
}

fn assert_hits(compiled: &CompiledTabIndicator, spec: &TabStripSpec) {
    let position = spec.position;
    let place_within_column = spec.place_within_column;
    // Hit-test every segment's center accurately.
    for &(expected_id, rect) in &compiled.segments {
        let cx = rect.x + rect.width * 0.5;
        let cy = rect.y + rect.height * 0.5;
        assert_eq!(
            hit_test_tab_segment(compiled, cx, cy),
            Some(expected_id),
            "center hit-test failed for {position:?} inside={place_within_column}"
        );
    }

    // Gap between segment 0 and segment 1 must miss.
    let r0 = compiled.segments[0].1;
    let r1 = compiled.segments[1].1;
    let (gx, gy) = if matches!(position, TabPosition::Left | TabPosition::Right) {
        (r0.x + r0.width * 0.5, (r0.y + r0.height + r1.y) * 0.5)
    } else {
        ((r0.x + r0.width + r1.x) * 0.5, r0.y + r0.height * 0.5)
    };
    assert_eq!(
        hit_test_tab_segment(compiled, gx, gy),
        None,
        "inter-segment gap must not hit any tab"
    );
    assert_eq!(hit_test_tab_segment(compiled, -9999.0, -9999.0), None);
}

#[test]
fn tab_indicator_clamps_single_and_crowded_tiny_edges_and_invalidates_cache_key() {
    let tokens = SemanticTokens::dark_default();
    let engine = SsdEngine::new(&tokens, 1);

    // 1. Single-tab column compiles cleanly and hit-tests its center.
    let single_spec = TabStripSpec {
        position: TabPosition::Left,
        place_within_column: true,
        tabs: vec![TabEntrySpec {
            id: WindowId(42),
            active: true,
            urgent: false,
        }],
    };
    let single = engine
        .compile_tab_indicator(&single_spec, 400, 300, &tokens, 1)
        .expect("single tab must compile");
    assert_eq!(single.instances.len(), 1);
    assert_eq!(single.segments.len(), 1);
    let r = single.segments[0].1;
    assert_eq!(
        hit_test_tab_segment(&single, r.x + r.width * 0.5, r.y + r.height * 0.5),
        Some(WindowId(42))
    );

    assert_crowded_edges(&engine, &tokens);
    assert_tab_cache(&engine, &tokens);
}

fn assert_crowded_edges(engine: &SsdEngine, tokens: &SemanticTokens) {
    // 2. Crowded tiny edges must keep EVERY capsule strictly inside [1, surface_main - 1]
    //    with non-overlapping monotonic coordinates and zero surface overflow.
    for &(tab_count, win_w, win_h, position) in &[
        (10_usize, 120_u32, 24_u32, TabPosition::Left),
        (20_usize, 120_u32, 12_u32, TabPosition::Right),
        (12_usize, 20_u32, 100_u32, TabPosition::Top),
        (16_usize, 10_u32, 100_u32, TabPosition::Bottom),
    ] {
        let tabs = (0..tab_count)
            .map(|i| TabEntrySpec {
                id: WindowId(i as u64 + 1),
                active: i == 0,
                urgent: i == 1,
            })
            .collect();
        let spec = TabStripSpec {
            position,
            place_within_column: false,
            tabs,
        };
        let compiled = engine
            .compile_tab_indicator(&spec, win_w, win_h, tokens, 1)
            .expect("crowded tiny edge must compile");
        assert_eq!(compiled.instances.len(), tab_count);
        assert_eq!(compiled.segments.len(), tab_count);

        let is_vert = matches!(position, TabPosition::Left | TabPosition::Right);
        let main_limit = if is_vert {
            compiled.height as f32 - 1.0
        } else {
            compiled.width as f32 - 1.0
        };
        let cross_limit = if is_vert {
            compiled.width as f32 - 1.0
        } else {
            compiled.height as f32 - 1.0
        };
        let mut prev_end = 1.0_f32;
        for inst in &compiled.instances {
            let (m_start, m_len, c_start, c_len) = if is_vert {
                (inst.rect[1], inst.rect[3], inst.rect[0], inst.rect[2])
            } else {
                (inst.rect[0], inst.rect[2], inst.rect[1], inst.rect[3])
            };
            assert!(
                m_start >= prev_end - 1e-4,
                "segments must not overlap: m_start={m_start} prev_end={prev_end}"
            );
            assert!(m_len > 0.0, "segment main length must be positive");
            assert!(
                m_start + m_len <= main_limit + 1e-4,
                "segment overflowed main surface interior: {} > {}",
                m_start + m_len,
                main_limit
            );
            assert!(c_start >= 1.0 - 1e-4 && c_start + c_len <= cross_limit + 1e-4);
            prev_end = m_start + m_len;
        }
    }
}

fn assert_tab_cache(engine: &SsdEngine, tokens: &SemanticTokens) {
    // 3. Cache key determinism and invalidation across every visual dimension.
    let base_tabs = vec![
        TabEntrySpec {
            id: WindowId(1),
            active: true,
            urgent: false,
        },
        TabEntrySpec {
            id: WindowId(2),
            active: false,
            urgent: false,
        },
    ];
    let base_spec = TabStripSpec {
        position: TabPosition::Left,
        place_within_column: false,
        tabs: base_tabs,
    };
    let k_base = engine
        .compile_tab_indicator(&base_spec, 800, 600, tokens, 1)
        .expect("base")
        .cache_key;
    let k_same = engine
        .compile_tab_indicator(&base_spec, 800, 600, tokens, 1)
        .expect("same")
        .cache_key;
    assert_eq!(k_base, k_same);

    let mut switched_active = base_spec.clone();
    switched_active.tabs[0].active = false;
    switched_active.tabs[1].active = true;
    assert_ne!(
        k_base,
        engine
            .compile_tab_indicator(&switched_active, 800, 600, tokens, 1)
            .expect("active")
            .cache_key
    );

    let mut urgent_tab = base_spec.clone();
    urgent_tab.tabs[1].urgent = true;
    assert_ne!(
        k_base,
        engine
            .compile_tab_indicator(&urgent_tab, 800, 600, tokens, 1)
            .expect("urgent")
            .cache_key
    );

    let mut pos_right = base_spec.clone();
    pos_right.position = TabPosition::Right;
    assert_ne!(
        k_base,
        engine
            .compile_tab_indicator(&pos_right, 800, 600, tokens, 1)
            .expect("pos")
            .cache_key
    );

    let mut inside = base_spec.clone();
    inside.place_within_column = true;
    assert_ne!(
        k_base,
        engine
            .compile_tab_indicator(&inside, 800, 600, tokens, 1)
            .expect("inside")
            .cache_key
    );

    assert_resize_and_revision(engine, tokens, &base_spec, k_base);
}

fn assert_resize_and_revision(
    engine: &SsdEngine,
    tokens: &SemanticTokens,
    base_spec: &TabStripSpec,
    k_base: u64,
) {
    assert_ne!(
        k_base,
        engine
            .compile_tab_indicator(base_spec, 800, 900, tokens, 1)
            .expect("resized")
            .cache_key
    );
    assert_ne!(
        k_base,
        engine
            .compile_tab_indicator(base_spec, 800, 600, tokens, 2)
            .expect("rev2")
            .cache_key
    );
}
