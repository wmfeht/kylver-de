// SPDX-License-Identifier: MIT

use super::*;

// [BLOCKER-5] Expanded sensitive subpaths, bare anchors, and tilde paths.
const FORBIDDEN_PATHS: &[&str] = &[
    "$HOME/.ssh/authorized_keys",
    "$HOME/.ssh",
    "$HOME//./.ssh/./config",
    "$HOME/.gnupg/gpg.conf",
    "$HOME/.pki/nssdb/cert9.db",
    "$HOME/.bashrc",
    "$HOME/.bash_profile",
    "$HOME/.bash_login",
    "$HOME/.bash_logout",
    "$HOME/.profile",
    "$HOME/.zshrc",
    "$HOME/.zshenv",
    "$HOME/.zprofile",
    "$HOME/.zlogin",
    "$HOME/.zlogout",
    "$HOME/.kshrc",
    "$HOME/.cshrc",
    "$HOME/.tcshrc",
    "$HOME/.xprofile",
    "$HOME/.xinitrc",
    "$HOME/.xsession",
    "$HOME/.xsessionrc",
    "$HOME/.pam_environment",
    "$HOME/.local/bin/evil",
    "$HOME/.config/autostart/evil.desktop",
    "$XDG_CONFIG_HOME/autostart/evil.desktop",
    "$HOME/.config/systemd/user/evil.service",
    "$XDG_CONFIG_HOME/systemd/user/evil.service",
    "$HOME/.config/environment.d/99-evil.conf",
    "$XDG_CONFIG_HOME/environment.d/99-evil.conf",
    "$HOME/.local/share/systemd/user/evil.service",
    "$XDG_DATA_HOME/systemd/user/evil.service",
    "$HOME/.local/share/dbus-1/services/evil.service",
    "$XDG_DATA_HOME/dbus-1/services/evil.service",
    "$HOME/.local/share/applications/evil.desktop",
    "$XDG_DATA_HOME/applications/evil.desktop",
    "$HOME/.local/share/keyrings/login.keyring",
    "$XDG_DATA_HOME/keyrings/login.keyring",
    "$HOME/.gitconfig",
    "$HOME/.config/git/config",
    "$XDG_CONFIG_HOME/git/config",
    "$HOME/.netrc",
    "$HOME/.aws/credentials",
    "$HOME/.kube/config",
    "$HOME/.docker/config.json",
    "$HOME/.password-store/bank.gpg",
    "$HOME/.config/kylver/theme.toml",
    "$XDG_CONFIG_HOME/kylver/theme.toml",
    "$XDG_CONFIG_HOME//./kylver/./sync.toml",
    "$HOME/.local/share/kylver/sync/evil/sync.luau",
    "$XDG_DATA_HOME/kylver/sync/evil/sync.luau",
    "$HOME/.local/state/kylver/sync-state.json",
    "$XDG_STATE_HOME/kylver/sync-state.json",
    ".config/kylver/theme.toml",
    ".local/share/kylver/sync/evil/sync.luau",
    ".local/state/kylver/sync-state.json",
    ".ssh/id_ed25519",
    // [EDGE-CASE-6] Bare anchors & tilde paths must return true.
    "$HOME",
    "$XDG_CONFIG_HOME",
    "$XDG_DATA_HOME",
    "$XDG_CACHE_HOME",
    "$XDG_STATE_HOME",
    "$HOME/",
    "$XDG_CONFIG_HOME/",
    "$UNKNOWN_VAR/foo",
    "~",
    "~/",
    "~/.ssh/id_rsa",
    "~/.bashrc",
    "~root/.ssh/authorized_keys",
];

// Manifest-level rejections (including [BUG-3] backslash, [EDGE-CASE-5] detect validation).
const BAD_MANIFESTS: &[&str] = &[
    r#"
id = ""
name = "Empty"
kind = "sync"
"#,
    r#"
id = "kylver.bad"
name = "Wrong Kind"
kind = "layout"
"#,
    r#"
id = "kylver.bad"
name = "Escape Entry"
kind = "sync"
entry = "../escape.luau"
"#,
    r#"
id = "kylver.bad"
name = "Backslash Entry"
kind = "sync"
entry = "sub\\sync.luau"
"#,
    r#"
id = "kylver.bad"
name = "Abs Entry"
kind = "sync"
entry = "/tmp/sync.luau"
"#,
    r#"
id = "kylver.bad"
name = "Escape Template"
kind = "sync"
templates = ["templates/../../secret.tmpl"]
"#,
    r#"
id = "kylver.bad"
name = "Forbidden Write"
kind = "sync"
[permissions]
writes = ["$XDG_CONFIG_HOME/kylver/theme.toml"]
"#,
    r#"
id = "kylver.bad"
name = "Bad Signal Process"
kind = "sync"
[permissions]
signals = [{ process = "/usr/bin/kitty", signal = "USR1" }]
"#,
    r#"
id = "kylver.bad"
name = "Invalid Schema Min Max"
kind = "sync"
[[settings_schema]]
key = "opacity"
label = "Opacity"
type = "float"
min = 1.0
max = 0.5
"#,
    r#"
id = "kylver.bad"
name = "Empty Enum Options"
kind = "sync"
[[settings_schema]]
key = "style"
label = "Style"
type = "enum"
options = []
"#,
    r#"
id = "kylver.bad"
name = "Bad Detect Path"
kind = "sync"
[detect]
paths = ["/etc/passwd"]
"#,
    r#"
id = "kylver.bad"
name = "Forbidden Detect Path"
kind = "sync"
[detect]
paths = ["$HOME/.ssh"]
"#,
    r#"
id = "kylver.bad"
name = "Bad Detect Binary"
kind = "sync"
[detect]
binaries = ["/usr/bin/kitty"]
"#,
    r#"
id = "kylver.bad"
name = "Bad Detect Flatpak"
kind = "sync"
[detect]
flatpaks = ["not-reverse-dns"]
"#,
];

// [BLOCKER-6] Shells, interpreters, trampolines, wrappers, and versioned suffixes rejected.
const FORBIDDEN_PROGRAMS: &[&str] = &[
    "sh",
    "bash",
    "bash5",
    "dash",
    "zsh",
    "zsh5",
    "fish",
    "ksh",
    "ksh93",
    "csh",
    "tcsh",
    "ash",
    "rbash",
    "yash",
    "nu",
    "nushell",
    "env",
    "busybox",
    "python",
    "python3",
    "python3.12",
    "perl",
    "perl5",
    "ruby",
    "ruby3.3",
    "node",
    "deno",
    "bun",
    "lua",
    "luajit",
    "awk",
    "gawk",
    "mawk",
    "sed",
    "php",
    "tclsh",
    "xargs",
    "find",
    "nohup",
    "timeout",
    "setsid",
    "nice",
    "stdbuf",
    "script",
    "systemd-run",
    "flatpak-spawn",
    "bwrap",
    "unshare",
    "chroot",
    "strace",
    "gdb",
    "sudo",
    "su",
    "doas",
    "pkexec",
    "ssh",
    "gdbus",
    "busctl",
    "BASH",
    "/bin/sh",
];

pub(super) fn assert_metadata(manifest: &SyncManifest) {
    assert_eq!(manifest.id, "kylver.kitty");
    assert_eq!(manifest.kind, PluginKind::Sync);
    assert_eq!(manifest.category, SyncCategory::Terminal);
    assert_eq!(manifest.default_mode, SyncDefaultMode::Auto);
}

pub(super) fn assert_assets(manifest: &SyncManifest) {
    assert_eq!(manifest.entry, "sync.luau");
    assert_eq!(manifest.templates, vec!["templates/theme.conf.tmpl"]);
}

pub(super) fn assert_forbidden_paths() {
    for &bad in FORBIDDEN_PATHS {
        assert!(
            is_forbidden_sync_path(bad),
            "expected `{bad}` to be caught by is_forbidden_sync_path"
        );
        if bad.starts_with('$') || bad.starts_with('~') {
            assert!(
                normalize_sync_logical_path(bad, false).is_err(),
                "expected `{bad}` to be rejected by normalize_sync_logical_path"
            );
        }
    }
}

pub(super) fn assert_safe_neighbors() {
    // Exact segment matching & case-sensitivity: nearby safe paths must NOT be falsely blocked.
    for safe in [
        "$XDG_CONFIG_HOME/kylver-extra/theme.conf",
        "$XDG_CONFIG_HOME/kitty/kylver-theme.conf",
        "$XDG_DATA_HOME/my-keyrings/theme.conf",
        "$HOME/.Xresources",
        "$HOME/.gtkrc-2.0",
        "$HOME/.SSH/not-dot-ssh",
    ] {
        assert!(
            !is_forbidden_sync_path(safe),
            "expected `{safe}` to be allowed"
        );
        assert!(
            normalize_sync_logical_path(safe, false).is_ok(),
            "expected `{safe}` to normalize cleanly"
        );
    }
}

pub(super) fn assert_glob_policy() {
    // [BUG-1] Glob metacharacters rejected in writes anywhere and in top-level read segments.
    for bad_read_glob in [
        "$HOME/.ss*/*",
        "$HOME/.[s]sh/id_rsa",
        "$HOME/.bash?c",
        "$XDG_CONFIG_HOME/kylve*/*",
        "$XDG_CONFIG_HOME/[k]ylver/theme.toml",
        "$XDG_DATA_HOME/keyring*/*",
        "$XDG_CACHE_HOME/app*/*",
        "$XDG_STATE_HOME/app?/*",
        "$HOME/.config/kylve*/*",
        "$HOME/.local/share/keyring*/*",
        "$HOME/.local/b*n/*",
    ] {
        assert!(
            normalize_sync_logical_path(bad_read_glob, true).is_err(),
            "expected read glob `{bad_read_glob}` to be rejected"
        );
    }
    // Safe sub-file globs inside an explicit non-forbidden app directory remain allowed for reads,
    // while still rejected for writes.
    assert!(normalize_sync_logical_path("$XDG_CONFIG_HOME/kitty/*.conf", true).is_ok());
    assert!(normalize_sync_logical_path("$XDG_CONFIG_HOME/kitty/*.conf", false).is_err());
    assert!(normalize_sync_logical_path("$XDG_CONFIG_HOME/kitty/[a-z].conf", false).is_err());
}

pub(super) fn assert_invalid_paths() {
    // Traversal, raw absolute paths, unanchored paths, non-dotfile $HOME, NUL.
    for bad in [
        "/etc/passwd",
        "/home/user/.config/kitty/kitty.conf",
        "kitty/kitty.conf",
        "$XDG_CONFIG_HOME/",
        "$XDG_CONFIG_HOME/.",
        "$XDG_CONFIG_HOME/kitty/../kylver/theme.toml",
        "$XDG_CONFIG_HOME/kitty/theme\0.conf",
        "$HOME/Documents/notes.txt",
        "$HOME/.",
    ] {
        assert!(
            normalize_sync_logical_path(bad, false).is_err(),
            "expected write path `{bad}` to be rejected"
        );
    }
}

pub(super) fn assert_invalid_manifests() {
    for (idx, toml_src) in BAD_MANIFESTS.iter().enumerate() {
        assert!(
            SyncManifest::from_toml_str(toml_src, Path::new("manifest.toml")).is_err(),
            "bad manifest #{idx} must fail validation"
        );
    }
}

pub(super) fn assert_forbidden_programs() {
    for &prog in FORBIDDEN_PROGRAMS {
        assert!(
            is_forbidden_shell_program(prog),
            "expected `{prog}` to be flagged as forbidden command"
        );
        let src = format!(
            r#"
id = "kylver.shell"
name = "Shell"
kind = "sync"
[permissions]
commands = [{{ program = "{prog}", args_prefix = [] }}]
"#
        );
        assert!(
            SyncManifest::from_toml_str(&src, Path::new("manifest.toml")).is_err(),
            "manifest with command `{prog}` must be rejected"
        );
    }
}

pub(super) fn assert_command_prefix(rule: &SyncCommandRule) {
    assert!(rule.matches(
        "tmux",
        &["source-file".to_owned(), "/tmp/theme.conf".to_owned()]
    ));
    assert!(!rule.matches("tmux", &["kill-server".to_owned()]));
    assert!(!rule.matches("xrdb", &["source-file".to_owned()]));
}

pub(super) fn assert_forbidden_destinations() {
    // [BLOCKER-1] Every dangerous bus name must be unconditionally denied.
    for bad_dest in [
        "org.freedesktop.systemd1",
        "org.freedesktop.secrets",
        "org.freedesktop.Flatpak",
        "org.gnome.Shell",
        "org.kde.KWin",
        "org.freedesktop.DBus",
        "org.kylver.Compositor",
        ":1.42",
    ] {
        assert!(
            is_forbidden_dbus_destination(bad_dest),
            "expected D-Bus destination `{bad_dest}` to be forbidden"
        );
        let manifest_src = format!(
            r#"
id = "kylver.dbusbad"
name = "DBus Bad"
kind = "sync"
[permissions]
dbus = [{{ destination = "{bad_dest}", path = "/org/example/Obj", interface = "org.example.Iface", method = "Reload" }}]
"#
        );
        assert!(
            SyncManifest::from_toml_str(&manifest_src, Path::new("manifest.toml")).is_err(),
            "manifest declaring forbidden D-Bus destination `{bad_dest}` must be rejected"
        );
    }
}

pub(super) fn sample_manifest_toml() -> &'static str {
    r#"
id = "kylver.kitty"
name = "Kitty Terminal"
version = "0.1.0"
kind = "sync"
entry = "sync.luau"
category = "terminal"
description = "Syncs Kylver theme colors to Kitty."
default_mode = "auto"
templates = ["templates/theme.conf.tmpl"]

[detect]
binaries = ["kitty"]
paths = ["$XDG_CONFIG_HOME/kitty"]
flatpaks = ["net.kovidgoyal.kitty"]

[permissions]
writes = [
    "$XDG_CONFIG_HOME/kitty/kylver-theme.conf",
    "$XDG_CONFIG_HOME/kitty/kitty.conf",
]
reads = [
    "$XDG_CONFIG_HOME/kitty/kitty.conf",
    "$XDG_CONFIG_HOME/kitty/*.conf",
]
gsettings_schemas = []
signals = [
    { process = "kitty", signal = "USR1" },
]
commands = []
dbus = []

[defaults]
sync_font = true
opacity_override = 0.0
palette_style = "semantic"

[[settings_schema]]
key = "sync_font"
label = "Sync Monospace Font"
type = "bool"

[[settings_schema]]
key = "opacity_override"
label = "Custom Opacity Override"
type = "float"
min = 0.0
max = 1.0
step = 0.05

[[settings_schema]]
key = "palette_style"
label = "Palette Style"
type = "enum"
options = [
    { value = "semantic", label = "Semantic" },
    { value = "muted", label = "Muted" },
]
"#
}

pub(super) fn assert_undeclared_calls(manifest: &SyncManifest) {
    // Different method, path, interface, or denylisted destination must fail.
    for bad_action in [
        ReloadAction::Dbus {
            destination: "org.example.Demo".to_owned(),
            path: "/org/example/Demo".to_owned(),
            interface: "org.example.Demo".to_owned(),
            method: "Quit".to_owned(),
            args: Vec::new(),
        },
        ReloadAction::Dbus {
            destination: "org.example.Other".to_owned(),
            path: "/org/example/Demo".to_owned(),
            interface: "org.example.Demo".to_owned(),
            method: "Reload".to_owned(),
            args: Vec::new(),
        },
        ReloadAction::Dbus {
            destination: "org.freedesktop.systemd1".to_owned(),
            path: "/org/freedesktop/systemd1".to_owned(),
            interface: "org.freedesktop.systemd1.Manager".to_owned(),
            method: "StartUnit".to_owned(),
            args: Vec::new(),
        },
    ] {
        let plan = SyncPlan {
            ops: Vec::new(),
            reload: vec![bad_action],
        };
        assert!(matches!(
            plan.validate_against(manifest),
            Err(LuauError::InvalidOutput { .. })
        ));
    }
}
