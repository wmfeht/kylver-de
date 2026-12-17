// SPDX-License-Identifier: MIT

use super::*;

pub(super) fn valid_plan(manifest: &SyncManifest) {
    // Valid plan passes.
    let valid_plan = SyncPlan {
        ops: vec![
            SyncOp::Write {
                path: "$XDG_CONFIG_HOME//./demo/theme.conf".to_owned(),
                content: "ok".to_owned(),
                mode: Some(0o644),
            },
            SyncOp::Symlink {
                path: "$XDG_CONFIG_HOME/demo/current".to_owned(),
                target: "theme.conf".to_owned(),
            },
            SyncOp::GSettings {
                schema: "org.gnome.desktop.interface".to_owned(),
                key: "color-scheme".to_owned(),
                value: SyncScalar::String("prefer-dark".to_owned()),
            },
        ],
        reload: vec![
            ReloadAction::Signal {
                process: "demo".to_owned(),
                signal: SyncSignalKind::Usr1,
            },
            ReloadAction::Command {
                program: "xrdb".to_owned(),
                args: vec!["-merge".to_owned(), "/tmp/x".to_owned()],
            },
        ],
    };
    valid_plan
        .validate_against(manifest)
        .expect("declared ops and reloads must pass");
}

pub(super) fn symlink_targets(manifest: &SyncManifest) {
    // [BLOCKER-2] Symlink lock-down: reject raw `/`, `..`, sibling app dirs, and sibling $HOME dotfiles.
    for (link_path, bad_target) in [
        ("$XDG_CONFIG_HOME/demo/current", "/etc/passwd"),
        (
            "$XDG_CONFIG_HOME/demo/current",
            "/home/tester/.config/demo/theme.conf",
        ),
        ("$XDG_CONFIG_HOME/demo/current", "../secret"),
        ("$XDG_CONFIG_HOME/demo/current", "$HOME/.ssh/id_rsa"),
        (
            "$XDG_CONFIG_HOME/demo/current",
            "$XDG_CONFIG_HOME/other-app/theme.conf",
        ),
        ("$HOME/.demo_link", ".other_undeclared_dotfile"),
    ] {
        let bad_symlink = SyncPlan {
            ops: vec![SyncOp::Symlink {
                path: link_path.to_owned(),
                target: bad_target.to_owned(),
            }],
            reload: Vec::new(),
        };
        assert!(
            matches!(
                bad_symlink.validate_against(manifest),
                Err(LuauError::InvalidOutput { .. })
            ),
            "symlink `{link_path}` -> `{bad_target}` must be rejected"
        );
    }
}

pub(super) fn file_modes(manifest: &SyncManifest) {
    // [BUG-2] Restricted file modes on Write.
    for safe_mode in [0o600, 0o640, 0o644] {
        let p = SyncPlan {
            ops: vec![SyncOp::Write {
                path: "$XDG_CONFIG_HOME/demo/theme.conf".to_owned(),
                content: "ok".to_owned(),
                mode: Some(safe_mode),
            }],
            reload: Vec::new(),
        };
        p.validate_against(manifest)
            .expect("safe config mode must pass");
    }
    for bad_mode in [0o755, 0o700, 0o666, 0o664, 0o444, 0o4755, 0o2644] {
        let p = SyncPlan {
            ops: vec![SyncOp::Write {
                path: "$XDG_CONFIG_HOME/demo/theme.conf".to_owned(),
                content: "nope".to_owned(),
                mode: Some(bad_mode),
            }],
            reload: Vec::new(),
        };
        assert!(
            matches!(
                p.validate_against(manifest),
                Err(LuauError::InvalidOutput { .. })
            ),
            "mode `0o{bad_mode:o}` must be rejected"
        );
    }
}

pub(super) fn ini_injections(manifest: &SyncManifest) {
    // [BUG-4] MergeIni injection guards.
    let bad_ini_cases = [
        (
            "Sec]ion",
            "key",
            SyncScalar::String("ok".to_owned()),
            "bracket in section",
        ),
        (
            "Settings\n[Evil]",
            "key",
            SyncScalar::String("ok".to_owned()),
            "newline in section",
        ),
        (
            "Settings",
            "bad=key",
            SyncScalar::String("ok".to_owned()),
            "equals in key",
        ),
        (
            "Settings",
            "key",
            SyncScalar::String("val\n[Evil]\nx=1".to_owned()),
            "newline in value",
        ),
        (
            "Settings",
            "key",
            SyncScalar::String("val\0nul".to_owned()),
            "NUL in value",
        ),
    ];
    for (sec, key, val, label) in bad_ini_cases {
        let mut sections = BTreeMap::new();
        let mut entries = BTreeMap::new();
        entries.insert(key.to_owned(), val);
        sections.insert(sec.to_owned(), entries);
        let p = SyncPlan {
            ops: vec![SyncOp::MergeIni {
                path: "$XDG_CONFIG_HOME/demo/settings.ini".to_owned(),
                sections,
                create_if_missing: true,
            }],
            reload: Vec::new(),
        };
        assert!(
            matches!(
                p.validate_against(manifest),
                Err(LuauError::InvalidOutput { .. })
            ),
            "MergeIni case `{label}` must be rejected"
        );
    }
}

pub(super) fn managed_blocks(manifest: &SyncManifest) {
    // [BUG-4] ManagedBlock marker spoofing & NUL rejection.
    for bad_content in [
        "line1\n# END KYLVER SYNC other\nline2",
        "# begin kylver sync fake",
        "ok\0nul",
    ] {
        let p = SyncPlan {
            ops: vec![SyncOp::ManagedBlock {
                path: "$XDG_CONFIG_HOME/demo/app.conf".to_owned(),
                marker: "kylver.test".to_owned(),
                comment: "#".to_owned(),
                content: bad_content.to_owned(),
                create_if_missing: true,
                placement: ManagedBlockPlacement::Bottom,
            }],
            reload: Vec::new(),
        };
        assert!(
            matches!(
                p.validate_against(manifest),
                Err(LuauError::InvalidOutput { .. })
            ),
            "ManagedBlock content `{bad_content}` must be rejected"
        );
    }
}

pub(super) fn gsettings(manifest: &SyncManifest) {
    // [BUG-4] GSettings key regex & NUL value rejection.
    for (bad_key, bad_val) in [
        ("-leading-dash", SyncScalar::String("ok".to_owned())),
        ("UpperCase", SyncScalar::String("ok".to_owned())),
        ("has_underscore", SyncScalar::String("ok".to_owned())),
        (
            "color-scheme",
            SyncScalar::String("prefer-dark\0".to_owned()),
        ),
    ] {
        let p = SyncPlan {
            ops: vec![SyncOp::GSettings {
                schema: "org.gnome.desktop.interface".to_owned(),
                key: bad_key.to_owned(),
                value: bad_val,
            }],
            reload: Vec::new(),
        };
        assert!(
            matches!(
                p.validate_against(manifest),
                Err(LuauError::InvalidOutput { .. })
            ),
            "GSettings key `{bad_key}` must be rejected"
        );
    }
}

pub(super) fn command_prefix(manifest: &SyncManifest) {
    // [BLOCKER-6] SyncCommandRule prefix enforcement.
    let bad_prefix_cmd = SyncPlan {
        ops: Vec::new(),
        reload: vec![ReloadAction::Command {
            program: "xrdb".to_owned(),
            args: vec!["-load".to_owned(), "/tmp/x".to_owned()],
        }],
    };
    assert!(matches!(
        bad_prefix_cmd.validate_against(manifest),
        Err(LuauError::InvalidOutput { .. })
    ));
}

pub(super) fn plan_limits(manifest: &SyncManifest) {
    // [BLOCKER-3] Plan resource limits enforced inside validate_against.
    let too_many_ops = SyncPlan {
        ops: (0..=MAX_SYNC_OPS)
            .map(|_| SyncOp::Remove {
                path: "$XDG_CONFIG_HOME/demo/theme.conf".to_owned(),
            })
            .collect(),
        reload: Vec::new(),
    };
    assert!(matches!(
        too_many_ops.validate_against(manifest),
        Err(LuauError::InvalidOutput { .. })
    ));

    let too_many_reloads = SyncPlan {
        ops: Vec::new(),
        reload: (0..=MAX_RELOAD_ACTIONS)
            .map(|_| ReloadAction::Signal {
                process: "demo".to_owned(),
                signal: SyncSignalKind::Usr1,
            })
            .collect(),
    };
    assert!(matches!(
        too_many_reloads.validate_against(manifest),
        Err(LuauError::InvalidOutput { .. })
    ));

    let oversized_write = SyncPlan {
        ops: vec![SyncOp::Write {
            path: "$XDG_CONFIG_HOME/demo/theme.conf".to_owned(),
            content: "x".repeat(MAX_CONTENT_BYTES + 1),
            mode: None,
        }],
        reload: Vec::new(),
    };
    assert!(matches!(
        oversized_write.validate_against(manifest),
        Err(LuauError::InvalidOutput { .. })
    ));
}

pub(super) fn entry_limits(manifest: &SyncManifest) {
    let mut huge_ini = BTreeMap::new();
    let mut entries = BTreeMap::new();
    for i in 0..=MAX_INI_ENTRIES {
        entries.insert(format!("k{i}"), SyncScalar::Int(i as i64));
    }
    huge_ini.insert("Settings".to_owned(), entries);
    let too_many_ini = SyncPlan {
        ops: vec![SyncOp::MergeIni {
            path: "$XDG_CONFIG_HOME/demo/settings.ini".to_owned(),
            sections: huge_ini,
            create_if_missing: true,
        }],
        reload: Vec::new(),
    };
    assert!(matches!(
        too_many_ini.validate_against(manifest),
        Err(LuauError::InvalidOutput { .. })
    ));

    let mut too_many_args = vec!["-merge".to_owned()];
    too_many_args.extend((0..MAX_COMMAND_ARGS).map(|i| format!("arg{i}")));
    let cmd_too_many_args = SyncPlan {
        ops: Vec::new(),
        reload: vec![ReloadAction::Command {
            program: "xrdb".to_owned(),
            args: too_many_args,
        }],
    };
    assert!(matches!(
        cmd_too_many_args.validate_against(manifest),
        Err(LuauError::InvalidOutput { .. })
    ));
}

pub(super) fn unvalidated_permissions() {
    // [EDGE-CASE-9] Hand-constructed unvalidated manifest with bad signal/schema is still rejected
    // inside validate_against.
    let unvalidated_manifest = SyncManifest {
        id: "kylver.raw".to_owned(),
        name: "Raw".to_owned(),
        version: "0.1.0".to_owned(),
        kind: PluginKind::Sync,
        entry: "sync.luau".to_owned(),
        category: SyncCategory::Desktop,
        description: String::new(),
        default_mode: SyncDefaultMode::Auto,
        templates: Vec::new(),
        detect: Default::default(),
        permissions: SyncPermissions {
            writes: Vec::new(),
            reads: Vec::new(),
            gsettings_schemas: vec!["not-a-valid-schema".to_owned()],
            signals: vec![SyncSignalRule {
                process: "/bin/evil".to_owned(),
                signal: SyncSignalKind::Usr1,
            }],
            commands: Vec::new(),
            dbus: vec![SyncDbusRule {
                destination: "org.freedesktop.systemd1".to_owned(),
                path: "/org/freedesktop/systemd1".to_owned(),
                interface: "org.freedesktop.systemd1.Manager".to_owned(),
                method: "StartUnit".to_owned(),
            }],
        },
        defaults: Map::new(),
        settings_schema: Vec::new(),
    };
    assert!(
        SyncPlan {
            ops: vec![SyncOp::GSettings {
                schema: "not-a-valid-schema".to_owned(),
                key: "color-scheme".to_owned(),
                value: SyncScalar::String("prefer-dark".to_owned()),
            }],
            reload: Vec::new(),
        }
        .validate_against(&unvalidated_manifest)
        .is_err()
    );
    assert!(
        SyncPlan {
            ops: Vec::new(),
            reload: vec![ReloadAction::Signal {
                process: "/bin/evil".to_owned(),
                signal: SyncSignalKind::Usr1,
            }],
        }
        .validate_against(&unvalidated_manifest)
        .is_err()
    );
    assert!(
        SyncPlan {
            ops: Vec::new(),
            reload: vec![ReloadAction::Dbus {
                destination: "org.freedesktop.systemd1".to_owned(),
                path: "/org/freedesktop/systemd1".to_owned(),
                interface: "org.freedesktop.systemd1.Manager".to_owned(),
                method: "StartUnit".to_owned(),
                args: Vec::new(),
            }],
        }
        .validate_against(&unvalidated_manifest)
        .is_err()
    );
}

pub(super) fn append_arrays() {
    // 2. MergeToml.append_arrays validation (valid, empty, NUL, newline, trailing dot, > MAX_APPEND_ARRAYS).
    let manifest = SyncManifest::from_toml_str(
        r#"
id = "kylver.tomltest"
name = "Toml Test"
kind = "sync"
[permissions]
writes = ["$XDG_CONFIG_HOME/alacritty/alacritty.toml"]
"#,
        Path::new("manifest.toml"),
    )
    .expect("valid manifest");

    let valid_toml = SyncPlan {
        ops: vec![SyncOp::MergeToml {
            path: "$XDG_CONFIG_HOME/alacritty/alacritty.toml".to_owned(),
            patch: Map::new(),
            create_if_missing: false,
            append_arrays: vec!["general.import".to_owned()],
        }],
        reload: Vec::new(),
    };
    valid_toml
        .validate_against(&manifest)
        .expect("valid append_arrays must pass");

    for bad_entry in [
        "",
        "   ",
        "general..import",
        ".import",
        "general.",
        "a\nb",
        "a\0b",
    ] {
        let p = SyncPlan {
            ops: vec![SyncOp::MergeToml {
                path: "$XDG_CONFIG_HOME/alacritty/alacritty.toml".to_owned(),
                patch: Map::new(),
                create_if_missing: false,
                append_arrays: vec![bad_entry.to_owned()],
            }],
            reload: Vec::new(),
        };
        assert!(
            matches!(
                p.validate_against(&manifest),
                Err(LuauError::InvalidOutput { .. })
            ),
            "append_arrays entry `{bad_entry}` must be rejected"
        );
    }

    let too_many = SyncPlan {
        ops: vec![SyncOp::MergeToml {
            path: "$XDG_CONFIG_HOME/alacritty/alacritty.toml".to_owned(),
            patch: Map::new(),
            create_if_missing: false,
            append_arrays: (0..=MAX_APPEND_ARRAYS).map(|i| format!("a.k{i}")).collect(),
        }],
        reload: Vec::new(),
    };
    assert!(matches!(
        too_many.validate_against(&manifest),
        Err(LuauError::InvalidOutput { .. })
    ));
}
