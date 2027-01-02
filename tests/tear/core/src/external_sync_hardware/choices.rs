// SPDX-License-Identifier: MIT

use tear_host::Choice;

use super::EshAction;

pub(super) fn all() -> Vec<Choice<EshAction>> {
    let mut out = Vec::new();
    sync_patch_choices(&mut out);
    sync_state_choices(&mut out);
    monitor_choices(&mut out);
    misc_choices(&mut out);
    out
}

fn sync_patch_choices(out: &mut Vec<Choice<EshAction>>) {
    for (existing, theme, font_size) in [
        (None, "everfjord", 12),
        (
            Some(
                "# header\r\n[General] # inline comment\r\nkeep=yes\r\ntheme = old\r\ntheme = dup\r\n",
            ),
            "nord",
            14,
        ),
    ] {
        out.push(Choice::exact(EshAction::SyncPatchIni {
            existing: existing.map(str::to_owned),
            theme: theme.to_owned(),
            font_size,
        }));
    }
    for (existing, accent, drop_legacy) in [
        (None, "#7fbbb3", false),
        (
            Some("\u{feff}{\n  // comment\n  \"legacy\": 1,\n  \"keep\": true,\n}\n"),
            "#ff55aa",
            true,
        ),
        (Some("[1, 2, 3]"), "#112233", false),
    ] {
        out.push(Choice::exact(EshAction::SyncPatchJson {
            existing: existing.map(str::to_owned),
            accent: accent.to_owned(),
            drop_legacy,
        }));
    }
    for (existing, theme, append_item) in [
        (None, "nord", "kylver.toml"),
        (
            Some("# user\nimports = [\"base.toml\"]\ntheme = \"old\"\nmeta = { a = 1 }\n"),
            "tokyo-night",
            "kylver.toml",
        ),
    ] {
        out.push(Choice::exact(EshAction::SyncPatchToml {
            existing: existing.map(str::to_owned),
            theme: theme.to_owned(),
            append_item: append_item.to_owned(),
        }));
    }
}

fn sync_state_choices(out: &mut Vec<Choice<EshAction>>) {
    for (existing, marker, comment, content, top) in [
        ("user_line = 1\n", "theme", "#", "color = \"blue\"", false),
        ("user_line = 1\n", "theme", "/*", "color: blue;", true),
        ("", "theme", "//", "x = 2", false),
    ] {
        out.push(Choice::exact(EshAction::SyncManagedBlock {
            existing: existing.to_owned(),
            marker: marker.to_owned(),
            comment: comment.to_owned(),
            content: content.to_owned(),
            top,
        }));
    }
    for which in 0..4 {
        out.push(Choice::exact(EshAction::SyncMalformedBlock(which)));
    }
    for (target_id, pending_global) in [("kitty", false), ("zed", true)] {
        out.push(Choice::exact(EshAction::SyncLedgerRoundtrip {
            target_id: target_id.to_owned(),
            pending_global,
        }));
    }
    for (target_id, escape, forbidden) in [
        ("myapp", true, false),
        ("../evil", false, true),
        ("..", true, true),
    ] {
        out.push(Choice::exact(EshAction::SyncBackupAndSandbox {
            target_id: target_id.to_owned(),
            symlink_escape: escape,
            forbidden_target: forbidden,
        }));
    }
}

fn monitor_choices(out: &mut Vec<Choice<EshAction>>) {
    for variant in 0..3 {
        out.push(Choice::exact(EshAction::MonParseDdc { variant }));
    }
    for (bus, pct, err) in [(3, 0, false), (3, 150, false), (5, 65, true)] {
        out.push(Choice::exact(EshAction::MonInMemoryDdc {
            bus,
            percent: pct,
            force_err: err,
        }));
    }
    for (output, pct, adv, take) in [
        ("DP-1", 40, 0, false),
        ("DP-1", 0, 10, false),
        ("DP-1", 120, 60, true),
        ("HDMI-1", 75, 20, false),
    ] {
        out.push(Choice::exact(EshAction::MonDebouncerStep {
            output: output.to_owned(),
            percent: pct,
            advance_ms: adv,
            take_pending: take,
        }));
    }
    for (op, pct, adv) in [
        (0, 0, 5),
        (0, 50, 5),
        (0, 150, 10),
        (1, 0, 0),
        (1, 0, 40),
        (2, 0, 10),
    ] {
        out.push(Choice::exact(EshAction::MonWriteQueueStep {
            op,
            percent: pct,
            advance_ms: adv,
        }));
    }
    for (is_kbd, set_pct, delta) in [
        (false, Some(0), 0),
        (false, Some(150), 0),
        (false, None, -25),
        (false, None, 20),
        (true, Some(0), 0),
        (true, Some(100), 0),
        (true, None, 10),
        (true, None, -10),
    ] {
        out.push(Choice::exact(EshAction::MonSysfsBacklight {
            is_kbd,
            set_pct,
            delta,
        }));
    }
}

fn misc_choices(out: &mut Vec<Choice<EshAction>>) {
    for (op, id, name, exec, enabled) in [
        (0, "valid-app", "", "", true),
        (0, "../escape", "", "", true),
        (0, "foo.desktop", "", "", true),
        (1, "", "My App", "/usr/bin/env true", true),
        (1, "", "Bad\nName", "/usr/bin/true", true),
        (2, "sys-tool", "", "", false),
        (2, "sys-tool", "", "", true),
        (3, "sys-tool", "", "", false),
        (3, "my-app", "", "", false),
    ] {
        out.push(Choice::exact(EshAction::AutostartOp {
            op,
            id: id.to_owned(),
            name: name.to_owned(),
            exec: exec.to_owned(),
            enabled,
        }));
    }
    for (uri, code, sni_key) in [
        ("file:///tmp/my%20file.icc", 0, ":1.42/StatusNotifierItem"),
        ("file:///tmp/bad%00.icc", 0, "/StatusNotifierItem"),
        ("https://example.com/a", 1, "org.app.Tray"),
        ("file://localhost/tmp/a.cube", 2, ""),
        ("file:///tmp/ok.icc", 9, ":1.9/org/ayatana/Item"),
    ] {
        out.push(Choice::exact(EshAction::FileChooserAndTray {
            uri: uri.to_owned(),
            code,
            sni_key: sni_key.to_owned(),
        }));
    }
    for (corrupt, escape, hdr) in [
        (false, false, false),
        (false, false, true),
        (true, false, false),
        (false, true, false),
    ] {
        out.push(Choice::exact(EshAction::ColorProfileOp {
            corrupt,
            symlink_escape: escape,
            hdr,
        }));
    }
}
