use super::*;

const CARD: &str = "luau-modal-card:kylver.emojis";

fn picker(size: (f32, f32), args: serde_json::Value) -> ModalLayoutHarness {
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
    let hub = ServiceHub::offline();
    let mut snap = hub.snapshot();
    snap.theme.tokens.motion.animations_enabled = false;
    hub.stop();
    let ctx = SurfaceContext::new(
        LUAU_MODAL_SURFACE_ID,
        Arc::new(snap),
        Some(kylver_shell_core::OutputInfo::new(
            1, "DP-1", size.0, size.1, 1.0, 60_000,
        )),
        size,
        1.0,
        true,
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
    let mut harness = picker((1440.0, 900.0), json!({}));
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

#[test]
fn compact_grid_keeps_selection_and_footer_in_centered_card() {
    let emojis: Vec<_> = ('😀'..='🙏')
        .map(|glyph| json!({"glyph": glyph, "name": "cat"}))
        .collect();
    let mut harness = picker((1024.0, 600.0), json!({"emojis": emojis}));
    press(&mut harness, Key::Text("cat".into()), false);
    let page_size = harness
        .runtime
        .runtime()
        .elements()
        .iter()
        .filter_map(|el| el.key.as_deref())
        .filter(|key| key.starts_with("luau:kylver.emojis:emoji-cell:"))
        .count();
    assert!((8..56).contains(&page_size), "compact page: {page_size}");
    press(&mut harness, Key::PageDown, false);
    let preview = text_in(&harness, "footer-glyph");
    assert_eq!(preview, emojis[page_size]["glyph"]);
    press(&mut harness, Key::End, false);
    let card = harness.element_rect(CARD);
    for key in ["cell:80", "footer-preview", "footer-hint"] {
        assert_inside(&harness, key, card);
    }
    for key in ["search-bar", "category-tabs", "grid", "footer"] {
        let [x, _, w, _] = rect(&harness, key);
        let left = x - card[0];
        let right = card[0] + card[2] - x - w;
        assert!((left - right).abs() <= 1.0, "{key}: {left} vs {right}");
    }
}

// Luau keys the wrapper, while Rune exposes the actual string on its text child.
fn text_in(harness: &ModalLayoutHarness, key: &str) -> String {
    let [x, y, w, h] = rect(harness, key);
    harness
        .runtime
        .runtime()
        .elements()
        .into_iter()
        .filter(|el| !el.exiting)
        .find_map(|el| {
            let [left, top, width, height] = el.rect;
            let inside = (x..x + w).contains(&(left + width / 2.0))
                && (y..y + h).contains(&(top + height / 2.0));
            el.text.filter(|_| inside)
        })
        .unwrap_or_else(|| panic!("missing text in {key}"))
}

#[test]
fn search_bounds_unmatched_text_and_advertises_only_available_actions() {
    let mut harness = picker((1440.0, 900.0), json!({}));
    press(&mut harness, Key::Text("w".repeat(60)), false);
    assert_inside(&harness, "search-query", rect(&harness, "search-bar"));
    assert_inside(&harness, "empty-label", rect(&harness, "empty"));
    let hint = text_in(&harness, "footer-hint");
    assert!(hint.contains("Esc clear"));
    assert!(!hint.contains("Enter"));
    press(&mut harness, Key::Escape, false);
    assert!(text_in(&harness, "footer-hint").contains("Esc close"));
    press(&mut harness, Key::Text("cat".into()), false);
    let hint = text_in(&harness, "footer-hint");
    assert!(hint.contains("Enter copy"));
    assert!(hint.contains("Esc clear"));
}
