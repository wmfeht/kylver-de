// SPDX-License-Identifier: MIT

use super::*;

pub(super) fn schema() -> Vec<SettingFieldSchema> {
    vec![
        SettingFieldSchema {
            key: "enabled".to_owned(),
            label: "Enabled".to_owned(),
            description: None,
            section: None,
            kind: SettingFieldKind::Bool,
        },
        SettingFieldSchema {
            key: "font_size".to_owned(),
            label: "Font Size".to_owned(),
            description: None,
            section: None,
            kind: SettingFieldKind::Int {
                min: Some(8),
                max: Some(32),
                step: Some(1),
                unit: Some("pt".to_owned()),
            },
        },
        SettingFieldSchema {
            key: "opacity".to_owned(),
            label: "Opacity".to_owned(),
            description: None,
            section: None,
            kind: SettingFieldKind::Float {
                min: Some(0.1),
                max: Some(1.0),
                step: Some(0.05),
                unit: None,
            },
        },
        SettingFieldSchema {
            key: "style".to_owned(),
            label: "Style".to_owned(),
            description: None,
            section: None,
            kind: SettingFieldKind::Enum {
                options: vec![
                    EnumOption {
                        value: "semantic".to_owned(),
                        label: "Semantic".to_owned(),
                        description: None,
                    },
                    EnumOption {
                        value: "muted".to_owned(),
                        label: "Muted".to_owned(),
                        description: None,
                    },
                ],
            },
        },
        SettingFieldSchema {
            key: "tags".to_owned(),
            label: "Tags".to_owned(),
            description: None,
            section: None,
            kind: SettingFieldKind::StringList,
        },
        rules_field(),
    ]
}

fn rules_field() -> SettingFieldSchema {
    SettingFieldSchema {
        key: "rules".to_owned(),
        label: "Rules".to_owned(),
        description: None,
        section: None,
        kind: SettingFieldKind::ObjectList {
            item_fields: vec![
                SettingFieldSchema {
                    key: "name".to_owned(),
                    label: "Name".to_owned(),
                    description: None,
                    section: None,
                    kind: SettingFieldKind::String {
                        placeholder: None,
                        secret: false,
                    },
                },
                SettingFieldSchema {
                    key: "weight".to_owned(),
                    label: "Weight".to_owned(),
                    description: None,
                    section: None,
                    kind: SettingFieldKind::Int {
                        min: Some(1),
                        max: Some(10),
                        step: Some(1),
                        unit: None,
                    },
                },
            ],
        },
    }
}

pub(super) fn assert_scalar_overrides(resolved: &Map<String, serde_json::Value>) {
    assert_eq!(resolved["enabled"], json!(true));
    assert_eq!(resolved["font_size"], json!(32));
    assert_eq!(resolved["opacity"], json!(0.1));
    assert_eq!(resolved["style"], json!("semantic"));
}

pub(super) fn assert_lists(resolved: &Map<String, serde_json::Value>) {
    assert_eq!(resolved["tags"], json!(["a", "b"]));
    assert_eq!(
        resolved["rules"],
        json!([{ "name": "primary", "weight": 10 }])
    );
}

pub(super) fn reject_deep_schema() {
    // [EDGE-CASE-1] Deeply nested object_list exceeding MAX_SCHEMA_DEPTH is rejected.
    let mut nested = vec![SettingFieldSchema {
        key: "leaf".to_owned(),
        label: "Leaf".to_owned(),
        description: None,
        section: None,
        kind: SettingFieldKind::Bool,
    }];
    for i in 0..=MAX_SCHEMA_DEPTH {
        nested = vec![SettingFieldSchema {
            key: format!("level_{i}"),
            label: format!("Level {i}"),
            description: None,
            section: None,
            kind: SettingFieldKind::ObjectList {
                item_fields: nested,
            },
        }];
    }
    assert!(matches!(
        validate_settings_schema("test.deep", &nested),
        Err(LuauError::ManifestValidation { .. })
    ));
}

pub(super) fn reject_invalid_keys() {
    // Leading/trailing whitespace or NUL in key rejected.
    for bad_key in [" leading", "trailing ", "has\0nul"] {
        let schema = vec![SettingFieldSchema {
            key: bad_key.to_owned(),
            label: "Bad".to_owned(),
            description: None,
            section: None,
            kind: SettingFieldKind::Bool,
        }];
        assert!(
            validate_settings_schema("test.key", &schema).is_err(),
            "key `{bad_key}` must be rejected"
        );
    }
}

pub(super) fn reject_empty_labels() {
    // Empty enum option label rejected.
    let empty_label_enum = vec![SettingFieldSchema {
        key: "mode".to_owned(),
        label: "Mode".to_owned(),
        description: None,
        section: None,
        kind: SettingFieldKind::Enum {
            options: vec![EnumOption {
                value: "fast".to_owned(),
                label: "   ".to_owned(),
                description: None,
            }],
        },
    }];
    assert!(validate_settings_schema("test.enum", &empty_label_enum).is_err());
}
