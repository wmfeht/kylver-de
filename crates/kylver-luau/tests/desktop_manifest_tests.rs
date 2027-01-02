// SPDX-License-Identifier: MIT

use std::fs;
use std::path::Path;

use kylver_luau::{
    DesktopAspect, ExtensionCapability, ExtensionKind, ExtensionManifest, LuauError,
    compile_desktop_permissions, compute_package_digest,
};

fn parse_manifest(toml: &str) -> Result<ExtensionManifest, LuauError> {
    ExtensionManifest::from_toml_str(toml, Path::new("manifest.toml"))
}

const TIDE_MANIFEST: &str = r#"
id = "local.tide"
name = "Tide"
version = "1.0.0"
description = "Local time with a slowly shifting mesh dial"
entry = "init.luau"
kinds = ["desktop"]
capabilities = ["ui", "clock", "timer", "config"]

[desktop]
api = 1
preferred_size = [320, 320]
min_size = [200, 200]
aspect = "preserve"
"#;

const STATUS_MANIFEST: &str = r#"
id = "local.desk-status"
name = "Desk status"
version = "1.0.0"
entry = "init.luau"
kinds = ["desktop"]
capabilities = ["ui", "timer", "ipc", "process", "power", "media", "system"]

[desktop]
api = 1
preferred_size = [320, 128]
min_size = [240, 96]

[[permissions.ipc.call]]
id = "play-pause"
target = "kylver.media"
action = "play-pause"
args = []
trigger = "activate"
timeout_ms = 1500
min_interval_ms = 250
reason = "Play or pause media."

[[permissions.ipc.receive]]
id = "set-units"
action = "set-units"
callers = ["kylverctl"]
args = [{ type = "enum", values = ["short", "long"] }]
reason = "Change units."

[[permissions.process.run]]
id = "uptime"
program = "/usr/bin/uptime"
args = ["--pretty"]
trigger = "timer"
timer_key = "refresh"
min_interval_ms = 60000
timeout_ms = 1000
max_output_bytes = 4096
reason = "Show uptime."

[permissions.services]
read = ["power.battery", "media.now_playing", "system.cpu"]
"#;

#[test]
fn parses_valid_tide_and_status_manifests() {
    let tide = parse_manifest(TIDE_MANIFEST).expect("tide manifest valid");
    assert_eq!(tide.kinds, vec![ExtensionKind::Desktop]);
    let spec = tide.desktop.as_ref().expect("desktop spec present");
    assert_eq!(spec.api, 1);
    assert_eq!(spec.aspect, DesktopAspect::Preserve);
    let table = compile_desktop_permissions(&tide).expect("compile empty permissions");
    assert!(table.rules().is_empty());

    let status = parse_manifest(STATUS_MANIFEST).expect("status manifest valid");
    assert!(status.has_capability(ExtensionCapability::System));
    let perms = compile_desktop_permissions(&status).expect("compile status permissions");
    assert_eq!(perms.rules().len(), 3);
    assert!(perms.allows_service("power.battery"));
    assert!(perms.allows_service("media.now_playing"));
    assert!(perms.allows_service("system.cpu"));
    let fp1 = perms
        .get("play-pause")
        .expect("rule exists")
        .fingerprint
        .clone();
    let fp2 = compile_desktop_permissions(&status)
        .expect("recompile")
        .get("play-pause")
        .expect("rule exists")
        .fingerprint
        .clone();
    assert_eq!(fp1, fp2);
}

#[test]
fn rejects_mixed_kinds_missing_desktop_and_unknown_api() {
    let mixed = TIDE_MANIFEST.replace("kinds = [\"desktop\"]", "kinds = [\"desktop\", \"bar\"]");
    assert!(matches!(
        parse_manifest(&mixed),
        Err(LuauError::ManifestValidation { .. })
    ));

    let no_desktop = r#"
id = "local.nod"
name = "NoDesktop"
version = "1.0.0"
kinds = ["desktop"]
capabilities = ["ui"]
"#;
    assert!(matches!(
        parse_manifest(no_desktop),
        Err(LuauError::ManifestValidation { .. })
    ));

    let bad_api = TIDE_MANIFEST.replace("api = 1", "api = 2");
    assert!(matches!(
        parse_manifest(&bad_api),
        Err(LuauError::UnsupportedDesktopApiVersion { version: 2, .. })
    ));
}

#[test]
fn rejects_all_unsupported_api_1_capabilities() {
    let unsupported = [
        "fs",
        "http",
        "socket.tcp",
        "socket.unix",
        "capture",
        "clipboard",
        "polkit",
        "portal",
        "lock",
        "compositor",
        "launcher",
        "tray",
        "network",
        "pipewire",
        "idle",
        "fcitx5",
        "bluetooth",
        "notifications",
        "theme",
        "tz",
    ];
    for cap in unsupported {
        let src = TIDE_MANIFEST.replace(
            "capabilities = [\"ui\", \"clock\", \"timer\", \"config\"]",
            &format!("capabilities = [\"ui\", \"{cap}\"]"),
        );
        assert!(
            matches!(
                parse_manifest(&src),
                Err(LuauError::ManifestValidation { .. })
            ),
            "expected capability '{cap}' to be rejected"
        );
    }
}

#[test]
fn rejects_bare_privileged_capabilities_and_missing_service_scopes() {
    for cap in ["ipc", "process", "power", "media", "system"] {
        let src = TIDE_MANIFEST.replace(
            "capabilities = [\"ui\", \"clock\", \"timer\", \"config\"]",
            &format!("capabilities = [\"ui\", \"{cap}\"]"),
        );
        assert!(
            matches!(
                parse_manifest(&src),
                Err(LuauError::ManifestValidation { .. })
            ),
            "expected bare '{cap}' to be rejected"
        );
    }
}

#[test]
fn rejects_unknown_fields_wildcards_interpolation_and_bad_bounds() {
    let unknown_top = format!("{TIDE_MANIFEST}\nextra_flag = true\n");
    assert!(parse_manifest(&unknown_top).is_err());

    let unknown_desktop =
        TIDE_MANIFEST.replace("aspect = \"preserve\"", "aspect = \"preserve\"\nfoo = 1");
    assert!(parse_manifest(&unknown_desktop).is_err());

    let wildcard = STATUS_MANIFEST.replace("target = \"kylver.media\"", "target = \"kylver.*\"");
    assert!(parse_manifest(&wildcard).is_err());

    let interp_prog = STATUS_MANIFEST.replace("/usr/bin/uptime", "/usr/bin/$CMD");
    assert!(parse_manifest(&interp_prog).is_err());

    let interp_arg = STATUS_MANIFEST.replace("\"--pretty\"", "\"{{fmt}}\"");
    assert!(parse_manifest(&interp_arg).is_err());

    let rel_prog = STATUS_MANIFEST.replace("/usr/bin/uptime", "uptime");
    assert!(parse_manifest(&rel_prog).is_err());

    let timeout_high = STATUS_MANIFEST.replace("timeout_ms = 1500", "timeout_ms = 5001");
    assert!(parse_manifest(&timeout_high).is_err());

    let output_high =
        STATUS_MANIFEST.replace("max_output_bytes = 4096", "max_output_bytes = 32769");
    assert!(parse_manifest(&output_high).is_err());

    let missing_timeout = STATUS_MANIFEST.replace("timeout_ms = 1500\n", "");
    assert!(parse_manifest(&missing_timeout).is_err());

    let dup_id = STATUS_MANIFEST.replace("id = \"uptime\"", "id = \"play-pause\"");
    assert!(parse_manifest(&dup_id).is_err());

    let empty_enum = STATUS_MANIFEST.replace("[\"short\", \"long\"]", "[]");
    assert!(parse_manifest(&empty_enum).is_err());

    let dup_enum = STATUS_MANIFEST.replace("[\"short\", \"long\"]", "[\"short\", \"short\"]");
    assert!(parse_manifest(&dup_enum).is_err());
}

#[test]
fn non_desktop_manifests_remain_compatible() {
    let legacy = r#"
id = "kylver.legacy"
name = "Legacy"
version = "1.0.0"
kinds = ["bar", "panel"]
capabilities = ["ui", "fs", "http", "process", "ipc"]
"#;
    let parsed = parse_manifest(legacy).expect("legacy manifest parses unchanged");
    assert!(parsed.has_kind(ExtensionKind::Bar));
    assert!(parsed.has_capability(ExtensionCapability::Fs));
}

#[test]
fn package_digest_is_deterministic_and_rejects_symlink_escape() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().join("pkg");
    let outside = dir.path().join("secret.luau");
    fs::create_dir_all(&root).expect("mkdir");
    fs::write(root.join("manifest.toml"), TIDE_MANIFEST).expect("write manifest");
    fs::write(root.join("init.luau"), "return {}\n").expect("write init");
    fs::write(&outside, "return {}\n").expect("write outside");

    let d1 = compute_package_digest(&root).expect("digest 1");
    let d2 = compute_package_digest(&root).expect("digest 2");
    assert_eq!(d1, d2);

    fs::write(root.join("init.luau"), "return { x = 1 }\n").expect("modify init");
    let d3 = compute_package_digest(&root).expect("digest 3");
    assert_ne!(d1, d3);

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&outside, root.join("escape.luau")).expect("symlink");
        assert!(compute_package_digest(&root).is_err());
    }
}
