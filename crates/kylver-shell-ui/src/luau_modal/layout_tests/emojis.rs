// SPDX-License-Identifier: MIT

use super::*;

const CARD: &str = "luau-modal-card:kylver.emojis";

fn viewport(size: (f32, f32), font_scale: f32) -> SurfaceContext {
    let hub = ServiceHub::offline();
    let mut snap = hub.snapshot();
    snap.theme.tokens.motion.animations_enabled = false;
    snap.theme.tokens.typography.base_size = 12.0 * font_scale;
    hub.stop();
    SurfaceContext::new(
        LUAU_MODAL_SURFACE_ID,
        Arc::new(snap),
        Some(kylver_shell_core::OutputInfo::new(
            1, "DP-1", size.0, size.1, 1.0, 60_000,
        )),
        size,
        1.0,
        true,
    )
}

fn picker(ctx: SurfaceContext, args: serde_json::Value) -> ModalLayoutHarness {
    let bridge = Arc::new(PickerMockBridge::default());
    let mut mgr = ExtensionManager::with_dirs(bridge, Some(bundled_extensions_dir()), None);
    assert!(mgr.discover_and_load().is_empty());
    let (tx, _rx) = mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);
    let surface = LuauModalSurface::new(
        Arc::new(Mutex::new(mgr)),
        ActiveModalState::new(),
        dispatcher.clone(),
    );
    let mut harness = ModalLayoutHarness::new(surface, ctx, dispatcher);
    harness.open_modal(&["kylver.emojis".to_owned(), args.to_string()]);
    harness.settle_and_step();
    harness
}

fn press(harness: &mut ModalLayoutHarness, key: Key, shift: bool) {
    let event = KeyEvent {
        key,
        mods: rune::Mods {
            shift,
            ..Default::default()
        },
    };
    let _ = harness.runtime.update_state(|host, tx| {
        host.component
            .on_key(&host.ctx, &event, tx, &host.dispatcher)
    });
    harness.settle_and_step();
}

fn rect(harness: &ModalLayoutHarness, key: &str) -> [f32; 4] {
    harness.element_rect(&format!("luau:kylver.emojis:emoji-{key}"))
}

fn assert_inside(harness: &ModalLayoutHarness, key: &str, bounds: [f32; 4]) {
    let [left, top, width, height] = bounds;
    let [x, y, w, h] = rect(harness, key);
    assert!(
        x >= left && y >= top && x + w <= left + width && y + h <= top + height,
        "{key} at [{x}, {y}, {w}, {h}] escaped {bounds:?}"
    );
}

#[test]
fn tab_and_shift_tab_reveal_categories_through_both_wraps() {
    let mut harness = picker(viewport((1440.0, 900.0), 1.0), json!({}));
    for (shift, key) in [
        (false, "tab:3:Smileys & Emotion"),
        (false, "tab:4:People & Body"),
        (false, "tab:5:Animals & Nature"),
        (false, "tab:6:Food & Drink"),
        (false, "tab:7:Travel & Places"),
        (false, "tab:8:Activities"),
        (false, "tab:9:Objects"),
        (false, "tab:10:Symbols & Flags"),
        (false, "tab:1:Recent"),
        (true, "tab:10:Symbols & Flags"),
        (true, "tab:9:Objects"),
        (true, "tab:8:Activities"),
        (true, "tab:7:Travel & Places"),
    ] {
        press(&mut harness, Key::Tab, shift);
        assert_inside(&harness, key, rect(&harness, "category-tabs"));
    }
}

fn page_size_after_resize(harness: &mut ModalLayoutHarness, height: f32) -> usize {
    harness.set_viewport_and_context(viewport((1024.0, height), 1.0));
    harness.settle_and_step();
    harness
        .runtime
        .runtime()
        .elements()
        .iter()
        .filter(|el| !el.exiting)
        .filter_map(|el| el.key.as_deref())
        .filter(|key| key.starts_with("luau:kylver.emojis:emoji-cell:"))
        .count()
}

#[test]
fn compact_grid_keeps_selection_and_footer_in_centered_card() {
    let emojis: Vec<_> = ('😀'..='🙏')
        .map(|glyph| json!({"glyph": glyph, "name": "cat"}))
        .collect();
    let mut harness = picker(viewport((1440.0, 900.0), 1.0), json!({"emojis": emojis}));
    press(&mut harness, Key::Text("cat".into()), false);
    let page_size = page_size_after_resize(&mut harness, 600.0);
    assert!((10..=50).contains(&page_size), "compact page: {page_size}");
    press(&mut harness, Key::PageDown, false);
    let preview = text_in(&harness, "footer-glyph");
    assert_eq!(preview, emojis[page_size]["glyph"]);
    press(&mut harness, Key::End, false);
    let card = harness.element_rect(CARD);
    for key in ["cell:80", "footer-preview", "footer-hint", "footer-copy"] {
        assert_inside(&harness, key, card);
    }
    for key in ["search-bar", "category-tabs", "grid", "footer"] {
        let [x, _, w, _] = rect(&harness, key);
        let left = x - card[0];
        let right = card[0] + card[2] - x - w;
        assert!((left - right).abs() <= 1.0, "{key}: {left} vs {right}");
    }
    let smaller_page = page_size_after_resize(&mut harness, 480.0);
    assert!((10..page_size).contains(&smaller_page));
    press(&mut harness, Key::PageUp, false);
    let preview = text_in(&harness, "footer-glyph");
    assert_eq!(preview, emojis[emojis.len() - 1 - smaller_page]["glyph"]);
}

#[test]
fn narrow_card_keeps_scaled_glyphs_and_shortcuts_in_bounds() {
    let harness = picker(viewport((320.0, 600.0), 2.0), json!({}));
    let card = harness.element_rect(CARD);
    for index in [1, 2, 10, 11] {
        let cell = rect(&harness, &format!("cell:{index}"));
        assert_inside(&harness, &format!("glyph:{index}"), cell);
    }
    for key in [
        "footer-preview",
        "footer-glyph",
        "footer-hint",
        "footer-copy",
    ] {
        assert_inside(&harness, key, card);
    }
    let [_, y, _, h] = rect(&harness, "footer-preview");
    assert!(rect(&harness, "footer-hint")[1] >= y + h);
    assert!(texts_in(&harness, "footer-hint").contains("Close"));
    assert!(texts_in(&harness, "footer-copy").contains("Copy"));
}

#[test]
fn short_landscape_card_fits_scaled_selection_preview_and_empty_search() {
    let mut harness = picker(viewport((600.0, 320.0), 2.0), json!({}));
    press(&mut harness, Key::Down, false);
    let card = harness.element_rect(CARD);
    for key in [
        "cell:11",
        "footer-glyph",
        "footer-name",
        "footer-hint",
        "footer-copy",
    ] {
        assert_inside(&harness, key, card);
    }
    assert_eq!(
        text_in(&harness, "footer-glyph"),
        text_in(&harness, "glyph:11")
    );
    assert!(texts_in(&harness, "footer-copy").contains("Copy"));

    press(&mut harness, Key::Text("wwww".into()), false);
    let card = harness.element_rect(CARD);
    for key in ["empty", "footer-preview", "footer-hint"] {
        assert_inside(&harness, key, card);
    }
    assert_inside(&harness, "empty-label", rect(&harness, "empty"));
    assert!(texts_in(&harness, "footer-hint").contains("Clear"));
    assert!(
        harness
            .runtime
            .runtime()
            .elements()
            .iter()
            .all(|el| el.exiting
                || el.key.as_deref() != Some("luau:kylver.emojis:emoji-footer-copy"))
    );
}

fn text_items_in(harness: &ModalLayoutHarness, key: &str) -> Vec<String> {
    let [x, y, w, h] = rect(harness, key);
    harness
        .runtime
        .runtime()
        .elements()
        .into_iter()
        .filter(|el| !el.exiting)
        .filter_map(|el| {
            let [left, top, width, height] = el.rect;
            let inside = (x..x + w).contains(&(left + width / 2.0))
                && (y..y + h).contains(&(top + height / 2.0));
            el.text.filter(|_| inside)
        })
        .collect()
}

// Luau keys the wrapper, while Rune exposes the actual string on its text child.
fn text_in(harness: &ModalLayoutHarness, key: &str) -> String {
    text_items_in(harness, key)
        .into_iter()
        .next()
        .unwrap_or_else(|| panic!("missing text in {key}"))
}

fn texts_in(harness: &ModalLayoutHarness, key: &str) -> String {
    text_items_in(harness, key).join(" ")
}

#[test]
fn search_bounds_unmatched_text_and_advertises_only_available_actions() {
    let mut harness = picker(viewport((1440.0, 900.0), 1.0), json!({}));
    press(&mut harness, Key::Text("w".repeat(60)), false);
    assert_inside(&harness, "search-query", rect(&harness, "search-bar"));
    assert_inside(&harness, "empty-label", rect(&harness, "empty"));
    let query = harness
        .runtime
        .runtime()
        .elements()
        .into_iter()
        .find(|el| el.text.as_deref().is_some_and(|s| s.starts_with("www")))
        .expect("rendered query text");
    let [x, _, w, _] = rect(&harness, "search-query");
    assert!(query.rect[0] >= x && query.rect[0] + query.rect[2] <= x + w);
    let hint = texts_in(&harness, "footer-hint");
    assert!(hint.contains("Clear"));
    assert!(!texts_in(&harness, "footer").contains("Enter"));
    press(&mut harness, Key::Escape, false);
    assert!(texts_in(&harness, "footer-hint").contains("Close"));
    press(&mut harness, Key::Text("cat".into()), false);
    assert!(texts_in(&harness, "footer-copy").contains("Copy"));
    assert!(texts_in(&harness, "footer-copy").contains("Enter"));
    assert!(texts_in(&harness, "footer-hint").contains("Clear"));
}

#[test]
fn emoji_picker_transports_color_glyphs_into_shm_image_atlas() {
    use kylver_protocol::shm_ring::ShmRingReader;

    let bridge = Arc::new(PickerMockBridge::default());
    let mut mgr = ExtensionManager::with_dirs(bridge, Some(bundled_extensions_dir()), None);
    assert!(mgr.discover_and_load().is_empty());
    let (tx, _rx) = mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);
    let surface = LuauModalSurface::new(
        Arc::new(Mutex::new(mgr)),
        ActiveModalState::new(),
        dispatcher.clone(),
    );
    let mut harness = ModalLayoutHarness::new(surface, viewport((1440.0, 900.0), 1.0), dispatcher);
    harness.open_modal(&["kylver.emojis".to_owned(), "{}".to_owned()]);
    let meta = harness
        .runtime
        .step_frame(0.0, Default::default())
        .expect("step emoji picker frame")
        .expect("emoji picker commit");

    if !kylver_kit::fonts::has_emoji_font() {
        let has_footer_glyph = harness
            .runtime
            .runtime()
            .elements()
            .iter()
            .any(|el| el.key.as_deref() == Some("luau:kylver.emojis:emoji-footer-glyph"));
        assert!(!has_footer_glyph);
        let label = text_in(&harness, "glyph:1");
        assert!(
            !label.is_empty() && label != "😀",
            "expected readable fallback, got {label:?}"
        );
        return;
    }

    if !kylver_kit::fonts::has_color_emoji_font() {
        let has_footer_glyph = harness
            .runtime
            .runtime()
            .elements()
            .iter()
            .any(|el| el.key.as_deref() == Some("luau:kylver.emojis:emoji-footer-glyph"));
        assert!(has_footer_glyph);
        assert_eq!(text_in(&harness, "glyph:1"), "😀");
        return;
    }

    assert!(
        harness.runtime.ring_layout().image_region_bytes() > 0,
        "color emoji glyphs must upgrade modal shm ring to v2 image atlas"
    );
    let reader = ShmRingReader::from_fd(
        harness.runtime.try_clone_ring_fd().expect("clone ring fd"),
        harness.runtime.ring_layout().total_byte_size(),
    )
    .expect("open v2 shm reader");
    let delta = reader
        .read_slot_image_delta(meta.slot_idx as usize)
        .expect("read emoji image delta")
        .expect("image delta present");
    let (distinct, has_colorful_px) = summarize_rgba_updates(&delta);
    assert!(
        distinct >= 16 && has_colorful_px,
        "expected colorful RGBA emoji pixels in shm image atlas, got distinct={distinct} colorful={has_colorful_px}"
    );
}

fn summarize_rgba_updates(delta: &kylver_protocol::shm_ring::ImageAtlasDelta) -> (usize, bool) {
    use std::collections::HashSet;

    let mut distinct = HashSet::new();
    let mut has_colorful_px = false;
    let opaque = delta
        .updates
        .iter()
        .flat_map(|u| u.rgba.as_chunks::<4>().0)
        .filter(|px| px[3] >= 200);
    for px in opaque {
        distinct.insert(*px);
        if px[0].max(px[1]).max(px[2]) - px[0].min(px[1]).min(px[2]) >= 40 {
            has_colorful_px = true;
        }
    }
    (distinct.len(), has_colorful_px)
}
