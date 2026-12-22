// SPDX-License-Identifier: MIT

use kylver_protocol::automation::{NameStatus, write_frame};
use kylver_protocol::ipc::broker::panel::TREE_BYTES;
use kylver_shell_harness::{HarnessConfig, OfflinePanels};

#[test]
fn panel_inspection_redacts_both_bar_fields_before_serialization() {
    let mut panels = OfflinePanels::new(HarnessConfig {
        extensions_dir: Some(
            concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../tests/fixtures/panel-inspection"
            )
            .into(),
        ),
        embedded_fonts: true,
        ..HarnessConfig::default()
    })
    .expect("offline bar");
    let tree = panels
        .observe_bar_frame(7, 16, |meta, _, _| assert!(meta.instance_count > 0))
        .expect("observed frame");
    let elements = panels.bar.cpu_runtime().runtime().elements();
    for displayed in [
        "fixture-plain",
        &"•".repeat("fixture-secret".chars().count()),
    ] {
        assert!(
            elements
                .iter()
                .any(|el| el.text.as_deref() == Some(displayed)
                    && el.visible[2] > 0.
                    && el.visible[3] > 0.)
        );
    }
    let inputs: Vec<_> = tree
        .nodes
        .iter()
        .filter(|n| n.role == "textinput")
        .collect();
    assert_eq!(inputs.len(), 2);
    assert!(inputs.iter().all(|n| n.name_status == NameStatus::Redacted
        && n.name.is_none()
        && n.actions.is_empty()));
    assert!(tree.nodes.iter().any(|n| n.role == "button"
        && n.name.as_deref() == Some("Check panel")
        && n.actions.iter().any(|action| action == "click")));
    tree.validate_tree().expect("valid panel");
    let mut bytes = Vec::new();
    write_frame(&mut bytes, &tree, TREE_BYTES).expect("tree frame");
    let frame = String::from_utf8(bytes).expect("JSON");
    for private in [
        "fixture-plain",
        "fixture-secret",
        "•",
        "private-plain-label",
        "private-secret-label",
        "private-button-key",
        "private-plain-key",
        "private-secret-key",
    ] {
        assert!(!frame.contains(private));
    }
}
