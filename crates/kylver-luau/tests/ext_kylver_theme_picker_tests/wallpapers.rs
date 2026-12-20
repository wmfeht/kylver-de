// SPDX-License-Identifier: MIT

use super::*;

fn collect_image_sources<'a>(node: &'a ViewNode, out: &mut Vec<&'a str>) {
    match node {
        ViewNode::Image { source, .. } => out.push(source.as_str()),
        ViewNode::Row { children, .. }
        | ViewNode::Col { children, .. }
        | ViewNode::Stack { children, .. }
        | ViewNode::Scroll { children, .. }
        | ViewNode::Grid { children, .. }
        | ViewNode::Box { children, .. } => {
            for child in children {
                collect_image_sources(child, out);
            }
        }
        _ => {}
    }
}

fn wallpaper_themes() -> Vec<Value> {
    vec![
        json!({
            "slug": "solar-light",
            "name": "Solar Light",
            "dir": "/home/tester/.config/kylver/themes/solar-light",
            "is_user": true,
            "is_stock": false,
            "deletable": true,
            "is_active": false,
            "is_light": true,
            "preview_path": null,
            "preview_file_size": null,
            "thumbnail_path": null,
            "background_count": 0,
            "palette": sample_palette("#fdf6e3", "#eee8d5", "#268bd2")
        }),
        json!({
            "slug": "valid-dotdot-name",
            "name": "Valid DotDot Name",
            "dir": "/home/tester/.config/kylver/themes/valid-dotdot-name",
            "is_user": true,
            "is_stock": false,
            "deletable": true,
            "is_active": false,
            "is_light": false,
            "preview_path": "/home/user/.cache/kylver/thumbs/foo..bar.png",
            "preview_file_size": 250_000,
            "thumbnail_path": "/home/user/.cache/kylver/thumbs/foo..bar.png",
            "background_count": 1,
            "palette": sample_palette("#1a1b26", "#24283b", "#7aa2f7")
        }),
        rejected_wallpaper(
            "Traversal",
            ["/home/tester/../../etc/passwd", "../secret.png"],
            "#ff0000",
        ),
        tokyo_night(),
        rejected_wallpaper(
            "Remote",
            ["https://evil.example/payload.png", "file:///etc/shadow"],
            "#00ff00",
        ),
        rejected_wallpaper(
            "Control",
            ["/tmp/bad\npath.png", "//remote-host/share/img.png"],
            "#0000ff",
        ),
        rejected_wallpaper(
            "Backslash",
            ["/tmp/bad\\path.png", "/tmp/bad\\path.png"],
            "#ff00ff",
        ),
    ]
}

fn rejected_wallpaper(case: &str, [preview, thumbnail]: [&str; 2], accent: &str) -> Value {
    json!({
        "slug": format!("evil-{}", case.to_ascii_lowercase()),
        "name": format!("Evil {case}"),
        "dir": "",
        "is_user": true,
        "is_stock": false,
        "deletable": true,
        "is_active": false,
        "is_light": false,
        "preview_path": preview,
        "preview_file_size": 1000,
        "thumbnail_path": thumbnail,
        "background_count": 1,
        "palette": sample_palette("#111111", "#222222", accent)
    })
}

#[test]
fn card_wallpaper_preview_palette_poster_badges_swatches_and_path_traversal_rejection() {
    let bridge = Arc::new(ThemeMockBridge::new(wallpaper_themes()));
    let mut mgr = load_manager(Arc::clone(&bridge));
    let ctx = default_modal_ctx();

    open_theme_picker(&mut mgr, &ctx);
    let tree = render_theme_modal(&mut mgr, &ctx);

    // 1. Wallpaper preview card uses sanitized thumbnail_path, active badge, and 7 swatches
    match find_node_by_key(&tree, "theme-img:tokyo-night") {
        Some(ViewNode::Image { source, .. }) => {
            assert_eq!(source, "/cache/thumbs/tokyo-night.jpg");
        }
        other => panic!("expected sanitized Image for tokyo-night, got {other:?}"),
    }
    assert!(find_node_by_key(&tree, "theme-active-badge:tokyo-night").is_some());
    for idx in 1..=7 {
        let swatch_key = format!("theme-swatch:tokyo-night:{idx}");
        assert!(
            find_node_by_key(&tree, &swatch_key).is_some(),
            "missing swatch '{swatch_key}'"
        );
    }

    // 1b. Valid filename containing `..` inside a path segment MUST be accepted
    match find_node_by_key(&tree, "theme-img:valid-dotdot-name") {
        Some(ViewNode::Image { source, .. }) => {
            assert_eq!(source, "/home/user/.cache/kylver/thumbs/foo..bar.png");
        }
        other => panic!("expected sanitized Image for valid-dotdot-name, got {other:?}"),
    }

    // 2. Theme without wallpaper renders procedural mini-desktop palette poster + Light & Custom tags
    assert!(find_node_by_key(&tree, "theme-img:solar-light").is_none());
    for key in [
        "theme-poster:solar-light",
        "theme-poster-bar-chrome:solar-light",
        "theme-poster-window:solar-light",
        "theme-poster-monogram:solar-light",
        "theme-poster-bars:solar-light",
        "theme-tag-light:solar-light",
        "theme-tag-custom:solar-light",
    ] {
        assert!(find_node_by_key(&tree, key).is_some(), "missing {key}");
    }

    assert_safe_images(&tree);
    assert_safe_prefetch(&bridge);
}

fn assert_safe_images(tree: &ViewNode) {
    // 3. Malicious paths (traversal, remote scheme, file://, control bytes, UNC //, backslashes)
    //    NEVER reach ui.image
    for evil_slug in [
        "evil-traversal",
        "evil-remote",
        "evil-control",
        "evil-backslash",
    ] {
        let img_key = format!("theme-img:{evil_slug}");
        let poster_key = format!("theme-poster:{evil_slug}");
        assert!(
            find_node_by_key(tree, &img_key).is_none(),
            "malicious path for '{evil_slug}' must never produce ui.image"
        );
        assert!(
            find_node_by_key(tree, &poster_key).is_some(),
            "rejected path for '{evil_slug}' must fall back to mini-desktop palette poster"
        );
    }

    let mut all_images = Vec::new();
    collect_image_sources(tree, &mut all_images);
    assert_eq!(
        all_images,
        vec![
            "/home/user/.cache/kylver/thumbs/foo..bar.png",
            "/cache/thumbs/tokyo-night.jpg",
        ]
    );
}

fn assert_safe_prefetch(bridge: &ThemeMockBridge) {
    let prefetch_calls = bridge.theme_calls("prefetch_thumbnails");
    assert!(!prefetch_calls.is_empty());
    let serialized_prefetch = serde_json::to_string(&prefetch_calls).unwrap_or_default();
    assert!(serialized_prefetch.contains("/usr/share/kylver/themes/tokyo-night/bg.png"));
    assert!(serialized_prefetch.contains("/home/user/.cache/kylver/thumbs/foo..bar.png"));
    for rejected in ["etc/passwd", "evil.example", "bad\\npath", "bad\\\\path"] {
        assert!(
            !serialized_prefetch.contains(rejected),
            "prefetched {rejected}"
        );
    }
}

#[test]
fn large_image_fallback_timer_monotonic_guard_and_cleanup_on_close_and_destroy() {
    let bridge = Arc::new(ThemeMockBridge::new(default_themes()));
    let mut mgr = load_manager(Arc::clone(&bridge));
    let ctx = default_modal_ctx();

    // Open and step to custom-sunset (4.5 MiB preview_path, no thumbnail yet) -> schedules 600ms timer
    open_theme_picker(&mut mgr, &ctx);
    let scheduled = bridge.scheduled_timers();
    assert_eq!(
        scheduled.len(),
        1,
        "large image within prefetch radius must schedule 600ms fallback timer"
    );
    let (first_timer_id, first_spec) = scheduled[0].clone();
    assert!(matches!(
        first_spec,
        TimerSpec::AfterMs { delay_ms: 600, .. }
    ));

    // Before fallback fires, large image renders palette poster (not ui.image)
    press(&mut mgr, "End");
    let before_tree = render_theme_modal(&mut mgr, &ctx);
    assert!(find_node_by_key(&before_tree, "theme-img:custom-sunset").is_none());
    assert!(find_node_by_key(&before_tree, "theme-poster:custom-sunset").is_some());

    // Closing modal MUST cancel active fallback timer
    mgr.on_modal_close("kylver.theme-picker", "outside_click");
    assert!(
        bridge.cancelled_timers().contains(&first_timer_id),
        "on_close must cancel active fallback timer"
    );

    // Re-open -> schedules second timer; stale timer event from first_timer_id MUST be ignored!
    open_theme_picker(&mut mgr, &ctx);
    press(&mut mgr, "End");
    let second_scheduled = bridge.scheduled_timers();
    let second_timer_id = match second_scheduled.last() {
        Some((tid, _)) => tid.clone(),
        None => panic!("expected second scheduled timer"),
    };
    assert_ne!(first_timer_id, second_timer_id);

    let _ = mgr.deliver_event(
        "theme_picker.thumb_fallback",
        json!({ "timer_id": first_timer_id }),
    );
    let after_stale = render_theme_modal(&mut mgr, &ctx);
    assert!(
        find_node_by_key(&after_stale, "theme-img:custom-sunset").is_none(),
        "stale timer_id must be ignored by monotonic timer guard"
    );

    // Valid timer_id enables direct fallback image rendering
    let _ = mgr.deliver_event(
        "theme_picker.thumb_fallback",
        json!({ "timer_id": second_timer_id }),
    );
    let after_valid = render_theme_modal(&mut mgr, &ctx);
    match find_node_by_key(&after_valid, "theme-img:custom-sunset") {
        Some(ViewNode::Image { source, .. }) => {
            assert_eq!(
                source,
                "/home/tester/.config/kylver/themes/custom-sunset/large.png"
            );
        }
        other => panic!("expected direct fallback Image after timer fired, got {other:?}"),
    }

    destroy_with_pending_preview(&mut mgr, &ctx, &bridge);
}

fn destroy_with_pending_preview(
    mgr: &mut ExtensionManager,
    ctx: &ModalCtx,
    bridge: &ThemeMockBridge,
) {
    open_theme_picker(mgr, ctx);
    press(mgr, "ArrowRight");
    let third_scheduled = bridge.scheduled_timers();
    let third_timer_id = match third_scheduled.last() {
        Some((tid, _)) => tid.clone(),
        None => panic!("expected third scheduled timer"),
    };
    bridge.clear_records();

    if let Err(err) = mgr.set_enabled("kylver.theme-picker", false) {
        panic!("set_enabled(false) failed: {err}");
    }
    assert!(
        bridge.cancelled_timers().contains(&third_timer_id),
        "destroy must cancel any active fallback timer"
    );
    assert_eq!(
        bridge.theme_calls("preview_colors"),
        vec![Value::Null],
        "destroy must revert active preview colors"
    );
}
