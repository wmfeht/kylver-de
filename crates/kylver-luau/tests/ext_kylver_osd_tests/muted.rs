// SPDX-License-Identifier: MIT

use super::*;

#[track_caller]
pub(super) fn assert_muted_card(
    tree: &ViewNode,
    (expected_icon, expected_label): (&str, &str),
    expected_saved: &str,
    expected_fraction: f32,
) {
    let Some(pill) = find_node_by_key(tree, "osd-pill") else {
        panic!("expected osd-pill node in tree: {tree:?}");
    };
    let ViewNode::Col { props, .. } = pill else {
        panic!("expected Col for muted osd-pill, got {pill:?}");
    };
    assert_eq!(props.style.border_color.as_deref(), Some("border.base"));
    assert_eq!(props.style.border_width, Some(1.0));

    let Some(ViewNode::Icon { source, color, .. }) = find_node_by_key(tree, "osd-icon") else {
        panic!("expected Icon node for muted osd-icon in tree: {tree:?}");
    };
    assert!(
        matches!(source, IconSource::Named(name) if name == expected_icon),
        "expected named icon `{expected_icon}`, got {source:?}"
    );
    assert_eq!(color.as_deref(), Some("text.strong"));

    let Some(ViewNode::Text {
        text: label,
        props: label_props,
        ..
    }) = find_node_by_key(tree, "osd-label")
    else {
        panic!("expected Text node for osd-label in tree: {tree:?}");
    };
    assert_eq!(label, expected_label);
    assert_eq!(label_props.style.color.as_deref(), Some("text.strong"));

    let Some(ViewNode::Text {
        text: saved,
        props: saved_props,
        ..
    }) = find_node_by_key(tree, "osd-percent")
    else {
        panic!("expected Text node for osd-percent in tree: {tree:?}");
    };
    assert_eq!(saved, expected_saved);
    assert_eq!(saved_props.style.color.as_deref(), Some("text.base"));

    let Some(ViewNode::Progress {
        fraction,
        striped,
        color,
        track_color,
        ..
    }) = find_node_by_key(tree, "osd-progress")
    else {
        panic!("expected Progress bar for muted `{expected_label}`");
    };
    assert!(*striped, "muted progress bar must be striped");
    assert_eq!(color.as_deref(), Some("text.base"));
    assert_eq!(track_color.as_deref(), Some("border.base"));
    assert!(
        (fraction - expected_fraction).abs() < 1e-4,
        "unexpected muted fraction: {fraction} vs {expected_fraction}"
    );
}

#[test]
fn osd_volume_distinguishes_audible_zero_and_muted_retained_levels() {
    let mut mgr = load_manager(Startup::Seeded);
    let ctx = default_overlay_ctx();

    assert_updates(
        &mut mgr,
        "pipewire.changed",
        sample_pipewire(0, false, 75, false),
    );
    let Some(zero_tree) = mgr.render_hud("kylver.osd", &ctx) else {
        panic!("expected 0% unmuted volume pill");
    };
    assert_pill_parts(
        &zero_tree,
        ("󰕿", "Volume"),
        "accent",
        Some(("0%", "accent")),
    );
    assert_auto_dismisses(&mut mgr, &ctx);

    assert_updates(
        &mut mgr,
        "pipewire.changed",
        sample_pipewire(65, true, 75, false),
    );
    let Some(muted_tree) = mgr.render_hud("kylver.osd", &ctx) else {
        panic!("expected muted 65% volume card");
    };
    assert_muted_card(&muted_tree, ("volume-x", "Muted"), "Saved: 65%", 0.65);
    assert_auto_dismisses(&mut mgr, &ctx);

    assert_updates(
        &mut mgr,
        "pipewire.changed",
        sample_pipewire(65, false, 75, false),
    );
    let Some(restored_tree) = mgr.render_hud("kylver.osd", &ctx) else {
        panic!("expected restored 65% audible volume pill");
    };
    assert_pill_parts(
        &restored_tree,
        ("󰖀", "Volume"),
        "accent",
        Some(("65%", "accent")),
    );
    assert_auto_dismisses(&mut mgr, &ctx);

    assert_updates(
        &mut mgr,
        "pipewire.changed",
        sample_pipewire(0, true, 75, false),
    );
    let Some(muted_zero_tree) = mgr.render_hud("kylver.osd", &ctx) else {
        panic!("expected muted 0% volume card");
    };
    assert_muted_card(&muted_zero_tree, ("volume-x", "Muted"), "Saved: 0%", 0.0);
    assert_auto_dismisses(&mut mgr, &ctx);

    assert_updates(
        &mut mgr,
        "osd.volume",
        json!({ "percent": 65, "muted": true, "label": "Volume" }),
    );
    let Some(event_tree) = mgr.render_hud("kylver.osd", &ctx) else {
        panic!("expected muted volume card from osd.volume");
    };
    assert_muted_card(&event_tree, ("volume-x", "Muted"), "Saved: 65%", 0.65);
    assert_auto_dismisses(&mut mgr, &ctx);

    assert_osd_healthy(&mgr);
}
