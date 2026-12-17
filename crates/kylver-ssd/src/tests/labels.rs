// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn window_label_compiles_populates_atlas_buckets_width_and_invalidates_cache_key() {
    let tokens = SemanticTokens::dark_default();
    let mut engine = SsdEngine::new(&tokens, 1);

    let base_spec = WindowLabelSpec {
        window_id: WindowId(11),
        title: "kylver-de — crates/kylver-ssd/src/label.rs".to_owned(),
        app_id: "com.mitchellh.ghostty".to_owned(),
        badge: Some("Tab 2/3".to_owned()),
        origin_badge: None,
        stash_status: None,
        max_width: 263,
        height: DEFAULT_LABEL_HEIGHT,
        selected: false,
        hovered: false,
    };

    let first = engine.compile_window_label(&base_spec, &tokens, 1);
    assert!(
        !first.instances.is_empty(),
        "compiled label must emit Rune instances"
    );
    assert_label_dimensions(&first);
    assert!(
        engine.glyph_atlas().rasterized() > 0 && !engine.glyph_atlas().data.is_empty(),
        "compiling a label must rasterize glyphs/icons into the CPU glyph atlas"
    );

    // Identical inputs and minor width jitter within the same 16px bucket stay cache-stable.
    let mut jittered = base_spec.clone();
    jittered.max_width = 259; // still quantizes to 248
    let second = engine.compile_window_label(&jittered, &tokens, 1);
    assert_eq!(second.width, first.width);
    assert_eq!(second.cache_key, first.cache_key);
    assert_eq!(second.instances.len(), first.instances.len());

    // Selection change invalidates cache_key.
    let mut selected = base_spec.clone();
    selected.selected = true;
    let sel_compiled = engine.compile_window_label(&selected, &tokens, 1);
    assert_ne!(sel_compiled.cache_key, first.cache_key);

    // Hover change invalidates cache_key.
    let mut hovered = base_spec.clone();
    hovered.hovered = true;
    let hov_compiled = engine.compile_window_label(&hovered, &tokens, 1);
    assert_ne!(hov_compiled.cache_key, first.cache_key);
    assert_ne!(hov_compiled.cache_key, sel_compiled.cache_key);

    // Title change invalidates cache_key.
    let mut renamed = base_spec.clone();
    renamed.title = "Firefox — Documentation".to_owned();
    let renamed_compiled = engine.compile_window_label(&renamed, &tokens, 1);
    assert_ne!(renamed_compiled.cache_key, first.cache_key);

    // Theme revision bump invalidates cache_key.
    let rev2 = engine.compile_window_label(&base_spec, &tokens, 2);
    assert_ne!(rev2.cache_key, first.cache_key);

    assert_label_bounds();
}

fn assert_label_dimensions(first: &CompiledWindowLabel) {
    assert_eq!(first.width, quantize_label_width(263));
    assert_eq!(first.width, 248);
    assert_eq!(first.height, DEFAULT_LABEL_HEIGHT);
}

fn assert_label_bounds() {
    // Width clamp bounds.
    assert_eq!(quantize_label_width(40), MIN_LABEL_WIDTH);
    assert!(quantize_label_width(999) <= MAX_LABEL_WIDTH);
    assert_eq!(normalize_label_height(0), DEFAULT_LABEL_HEIGHT);
}

#[test]
fn window_label_handles_empty_fallbacks_long_title_truncation_and_cache_eviction() {
    let tokens = SemanticTokens::dark_default();
    let mut engine = SsdEngine::new(&tokens, 1);

    // 1. Both title and app_id empty -> falls back cleanly to "Window" + AppWindow icon.
    let both_empty = engine.compile_window_label(
        &WindowLabelSpec {
            window_id: WindowId(1),
            title: String::new(),
            app_id: String::new(),
            badge: None,
            origin_badge: None,
            stash_status: None,
            max_width: 240,
            height: DEFAULT_LABEL_HEIGHT,
            selected: false,
            hovered: false,
        },
        &tokens,
        1,
    );
    assert!(
        !both_empty.instances.is_empty(),
        "empty title+app_id must still render fallback Window label"
    );

    assert_subtitles(&mut engine, &tokens);

    // 3. Long title truncation stays strictly within the quantized pill width.
    let long_label = engine.compile_window_label(
            &WindowLabelSpec {
                window_id: WindowId(5),
                title: "Very Long Window Title That Should Ellipsize Cleanly Inside Compact Overview Pill Without Overflowing Right Edge".to_owned(),
                app_id: "org.mozilla.firefox.developer.edition.extra.long.identifier".to_owned(),
                badge: Some("Tab 3/5".to_owned()),
                origin_badge: None,
                stash_status: None,
                max_width: 168,
                height: DEFAULT_LABEL_HEIGHT,
                selected: true,
                hovered: false,
            },
            &tokens,
            1,
        );
    assert_eq!(long_label.width, quantize_label_width(168));
    assert_clipped(
        &long_label.instances,
        (long_label.width, long_label.height),
        "truncated label instance",
    );
    assert_eviction(&mut engine, &tokens);
}

fn assert_subtitles(engine: &mut SsdEngine, tokens: &SemanticTokens) {
    let mut foot = |window_id, title: &str| {
        engine.compile_window_label(
            &WindowLabelSpec {
                window_id,
                title: title.to_owned(),
                app_id: "foot".to_owned(),
                badge: None,
                origin_badge: None,
                stash_status: None,
                max_width: 240,
                height: DEFAULT_LABEL_HEIGHT,
                selected: false,
                hovered: false,
            },
            tokens,
            1,
        )
    };
    let empty_title_app = foot(WindowId(2), "");
    let distinct_two_line = foot(WindowId(3), "bash — ~/projects/kylver");
    let matching_case_app = foot(WindowId(4), "Foot");
    assert!(
        empty_title_app.instances.len() < distinct_two_line.instances.len(),
        "empty title + app_id ({}) should emit fewer instances than 2-line title+app_id ({})",
        empty_title_app.instances.len(),
        distinct_two_line.instances.len()
    );
    assert_eq!(
        empty_title_app.instances.len(),
        matching_case_app.instances.len(),
        "case-insensitive duplicate title/app_id must suppress redundant subtitle line"
    );
}

fn assert_eviction(engine: &mut SsdEngine, tokens: &SemanticTokens) {
    // 4. Bounded CPU cache eviction (> 128 distinct labels).
    let mut first_key = 0_u64;
    for i in 0..145_u32 {
        let compiled = engine.compile_window_label(
            &WindowLabelSpec {
                window_id: WindowId(u64::from(i) + 100),
                title: format!("Window #{i}"),
                app_id: "com.example.app".to_owned(),
                badge: None,
                origin_badge: None,
                stash_status: None,
                max_width: 240,
                height: DEFAULT_LABEL_HEIGHT,
                selected: false,
                hovered: false,
            },
            tokens,
            1,
        );
        if i == 0 {
            first_key = compiled.cache_key;
        }
        assert!(
            engine.label_compiler.cache_len() <= 128,
            "label cache must stay bounded at <= 128 entries, got {}",
            engine.label_compiler.cache_len()
        );
    }
    // Re-compiling an evicted entry still produces the exact same cache_key and non-empty instances.
    let recompiled = engine.compile_window_label(
        &WindowLabelSpec {
            window_id: WindowId(100),
            title: "Window #0".to_owned(),
            app_id: "com.example.app".to_owned(),
            badge: None,
            origin_badge: None,
            stash_status: None,
            max_width: 240,
            height: DEFAULT_LABEL_HEIGHT,
            selected: false,
            hovered: false,
        },
        tokens,
        1,
    );
    assert_eq!(recompiled.cache_key, first_key);
    assert!(!recompiled.instances.is_empty());
}
