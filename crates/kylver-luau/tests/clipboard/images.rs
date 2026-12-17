// SPDX-License-Identifier: MIT

use super::*;

fn png_entry(id: &str, path: &str, (width, height): (u32, u32), size_bytes: u64) -> Value {
    json!({
        "id": id,
        "type": "image",
        "path": path,
        "mime": "image/png",
        "width": width,
        "height": height,
        "size_bytes": size_bytes,
        "capturedAt": "Sunday 10:05",
        "pinned": false
    })
}

fn invalid_path_entry(id: &str, path: &str) -> Value {
    png_entry(id, path, (100, 100), 1024)
}

fn collect_images<'a>(node: &'a ViewNode, out: &mut Vec<&'a ViewNode>) {
    if matches!(node, ViewNode::Image { .. }) {
        out.push(node);
    }
    match node {
        ViewNode::Row { children, .. }
        | ViewNode::Col { children, .. }
        | ViewNode::Stack { children, .. }
        | ViewNode::Scroll { children, .. }
        | ViewNode::Grid { children, .. }
        | ViewNode::Box { children, .. } => {
            for child in children {
                collect_images(child, out);
            }
        }
        _ => {}
    }
}

#[test]
fn image_thumbnail_window_gating_and_right_pane_metadata_preview() {
    let mut entries = Vec::with_capacity(75);
    for i in 1..=75_u32 {
        entries.push(png_entry(
            &format!("img-{i}"),
            &format!("/tmp/clipboard-images/shot-{i}.png"),
            (1920, 1080),
            1_572_864,
        ));
    }

    let bridge = Arc::new(ClipboardMockBridge::new(entries));
    let mut mgr = load_manager(Arc::clone(&bridge));
    if let Err(err) = mgr.on_config_changed(
        "kylver.clipboard",
        json!({ "max_visible": 80, "decode_max_px": 384 }),
    ) {
        panic!("on_config_changed failed: {err}");
    }

    let ctx = open_modal(&mut mgr);
    let tree = render_modal(&mut mgr, &ctx);

    check_initial_thumbnail_window(&tree);

    // Move selection to index 38 (middle of 75 items): ±28 radius yields 57 thumbnails (< 64 pool cap).
    for _ in 0..37 {
        assert!(mgr.on_modal_key("kylver.clipboard", json!({ "key": "Down" })));
    }
    let mid_tree = render_modal(&mut mgr, &ctx);
    check_middle_thumbnail_window(&mid_tree);

    check_preview_metadata(&mid_tree);
}

fn check_initial_thumbnail_window(tree: &ViewNode) {
    // At selection = 1, only items 1..=29 (distance <= 28) decode thumbnails; 30..=75 are placeholders.
    let Some(list_scroll) = find_node_by_key(tree, "clipboard-list-scroll") else {
        panic!("clipboard-list-scroll must exist");
    };
    let mut list_images = Vec::new();
    collect_images(list_scroll, &mut list_images);
    assert_eq!(
        list_images.len(),
        29,
        "at selected=1, thumbnail window [1..=29] must emit exactly 29 decoded images"
    );
    for img in &list_images {
        match img {
            ViewNode::Image {
                width,
                height,
                decode_width,
                decode_height,
                ..
            } => {
                assert_eq!(*width, Some(44.0));
                assert_eq!(*height, Some(44.0));
                assert_eq!(*decode_width, Some(64.0));
                assert_eq!(*decode_height, Some(64.0));
            }
            _ => panic!("expected ViewNode::Image"),
        }
    }
    assert!(
        find_node_by_key(list_scroll, "clipboard-thumb:img-29").is_some(),
        "item at distance 28 must render thumbnail"
    );
    assert!(
        find_node_by_key(list_scroll, "clipboard-thumb:img-30").is_none(),
        "item at distance 29 must NOT decode thumbnail"
    );
    assert!(
        find_node_by_key(list_scroll, "clipboard-thumb-placeholder:img-30").is_some(),
        "item beyond ±28 radius must render placeholder box"
    );
}

fn check_middle_thumbnail_window(mid_tree: &ViewNode) {
    let Some(mid_list) = find_node_by_key(mid_tree, "clipboard-list-scroll") else {
        panic!("clipboard-list-scroll must exist");
    };
    let mut mid_images = Vec::new();
    collect_images(mid_list, &mut mid_images);
    assert_eq!(
        mid_images.len(),
        57,
        "middle selection ±28 window must cap decoded list thumbnails to 57 (inside 64-entry pool)"
    );
    assert!(find_node_by_key(mid_list, "clipboard-thumb:img-10").is_some());
    assert!(find_node_by_key(mid_list, "clipboard-thumb:img-66").is_some());
    assert!(find_node_by_key(mid_list, "clipboard-thumb-placeholder:img-9").is_some());
    assert!(find_node_by_key(mid_list, "clipboard-thumb-placeholder:img-67").is_some());
}

fn check_preview_metadata(mid_tree: &ViewNode) {
    // Right preview pane: decode_max_px (384), WxH dimensions, MB size, and MIME type.
    let Some(preview_img) = find_node_by_key(mid_tree, "clipboard-preview-image:img-38") else {
        panic!("right detail preview image for selected img-38 must render");
    };
    match preview_img {
        ViewNode::Image {
            decode_width,
            decode_height,
            source,
            ..
        } => {
            assert_eq!(*decode_width, Some(384.0));
            assert_eq!(*decode_height, Some(384.0));
            assert_eq!(source, "/tmp/clipboard-images/shot-38.png");
        }
        _ => panic!("expected ViewNode::Image"),
    }
    let Some(img_meta) = text_at_key(mid_tree, "clipboard-preview-img-meta") else {
        panic!("right detail image metadata must render");
    };
    assert!(
        img_meta.contains("1920×1080"),
        "expected WxH dimensions in '{img_meta}'"
    );
    assert!(
        img_meta.contains("1.5 MB"),
        "expected formatted MB size in '{img_meta}'"
    );
    assert!(
        img_meta.contains("image/png"),
        "expected MIME type in '{img_meta}'"
    );
}

#[test]
fn tampered_image_paths_are_rejected_and_never_emit_view_node_image() {
    let tampered = vec![
        invalid_path_entry("trav1", "/tmp/../etc/passwd"),
        invalid_path_entry("trav2", "/.."),
        invalid_path_entry("trav3", "/tmp/dir/.."),
        invalid_path_entry("rel", "relative/shot.png"),
        invalid_path_entry("icon", "image-missing"),
        invalid_path_entry("http", "http://evil.example/a.png"),
        invalid_path_entry("https", "https://evil.example/a.png"),
        invalid_path_entry("file", "file:///tmp/a.png"),
        invalid_path_entry("data", "data:image/png;base64,iVBORw0KGgo="),
        invalid_path_entry("nul", "/tmp/bad\0shot.png"),
        invalid_path_entry("ctrl", "/tmp/bad\nshot.png"),
        invalid_path_entry("bslash", "/tmp/bad\\shot.png"),
        invalid_path_entry("blank", "   "),
        // Valid absolute POSIX path with double-dot in filename and surrounding whitespace.
        png_entry("valid", "  /tmp/shot..1.png  ", (800, 600), 2048),
    ];
    let bridge = Arc::new(ClipboardMockBridge::new(tampered));
    let mut mgr = load_manager(Arc::clone(&bridge));
    let ctx = open_modal(&mut mgr);

    let tree = render_modal(&mut mgr, &ctx);
    assert_eq!(
        rendered_row_ids(&tree),
        vec!["valid"],
        "only the valid sanitized local image path may survive normalization"
    );

    let mut images = Vec::new();
    collect_images(&tree, &mut images);
    assert_eq!(
        images.len(),
        2,
        "expected exactly 1 list thumbnail and 1 right-pane preview for the single valid image"
    );
    for img in images {
        match img {
            ViewNode::Image { source, .. } => {
                assert_eq!(
                    source, "/tmp/shot..1.png",
                    "every emitted ViewNode::Image must use the sanitized trimmed absolute path"
                );
            }
            _ => panic!("expected ViewNode::Image"),
        }
    }

    // Live clipboard.changed event containing ONLY tampered paths must emit zero ViewNode::Image.
    let _ = mgr.deliver_event(
        "clipboard.changed",
        json!({
            "entries": [
                png_entry("ev1", "/tmp/../secret.png", (10, 10), 64),
                png_entry("ev2", "https://attacker.invalid/x.png", (10, 10), 64),
                png_entry("ev3", "file:///etc/hosts", (10, 10), 64)
            ]
        }),
    );
    let empty_tree = render_modal(&mut mgr, &ctx);
    let mut post_images = Vec::new();
    collect_images(&empty_tree, &mut post_images);
    assert!(
        post_images.is_empty(),
        "tampered image paths must never emit ViewNode::Image, got {post_images:?}"
    );
}
