// SPDX-License-Identifier: MIT

use std::fs;
use std::process::Command;

use serde_json::{Value, json};

fn check() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_kylver-broker"));
    command.env_clear().arg("--check-decisions");
    command
}

fn status(command: &mut Command, expected: &str) {
    let result = command.output().expect("check decisions");
    let success = matches!(expected, "disabled" | "ready");
    assert_eq!(result.status.success(), success);
    assert_eq!(
        serde_json::from_slice::<Value>(&result.stdout).expect("check output"),
        json!({"status":expected, "ready":expected=="ready"})
    );
    let stderr = std::str::from_utf8(&result.stderr).expect("diagnostic");
    assert_eq!(
        stderr,
        if success {
            ""
        } else {
            "Error: decisions check failed\n"
        }
    );
}

#[test]
fn decisions_check_uses_xdg_then_home_defaults_without_starting_the_daemon() {
    let home = tempfile::tempdir().expect("home");
    let dir = home.path().join(".config/kylver");
    let mut command = check();
    command
        .env("HOME", home.path())
        .env("GEMINI_API_KEY", "test-key");
    status(&mut command, "disabled");
    assert!(!dir.exists());

    fs::create_dir_all(&dir).expect("config directory");
    fs::write(dir.join("decisions.toml"), "enabled=true").expect("config");
    status(&mut command, "ready");
    status(command.env("XDG_CONFIG_HOME", "relative"), "ready");
    status(command.env("XDG_CONFIG_HOME", home.path()), "disabled");
    status(
        command.env("XDG_CONFIG_HOME", home.path().join(".config")),
        "ready",
    );
}

#[test]
fn decisions_check_validates_keys_and_never_echoes_credentials_or_paths() {
    let home = tempfile::tempdir().expect("home");
    let path = home.path().join("private-canary.toml");
    let mut command = check();
    command
        .arg("--decisions-config")
        .arg(&path)
        .env("GEMINI_API_KEY", "not-the-configured-key");
    status(&mut command, "invalid_config");

    fs::write(&path, "enabled=false").expect("disabled config");
    status(&mut command, "disabled");
    fs::write(
        &path,
        r#"
enabled=true
provider="gemini"
model="gemini-decision-1"
api_key_env="_TEST_KEY_1"
send_crop=true
timeout_ms=100
max_requests=128
"#,
    )
    .expect("config");
    status(&mut command, "key_unavailable");
    for invalid in [
        "",
        "two words",
        "line\r\nheader",
        "\t",
        "clé",
        &"a".repeat(1025),
    ] {
        status(command.env("_TEST_KEY_1", invalid), "key_unavailable");
    }
    status(command.env("_TEST_KEY_1", "SECRET-CANARY_4"), "ready");
}

#[test]
fn decisions_check_only_accepts_decision_models_without_exposing_the_key() {
    let home = tempfile::tempdir().expect("home");
    let path = home.path().join("decisions.toml");
    let mut command = check();
    command
        .arg("--decisions-config")
        .arg(&path)
        .env("GEMINI_API_KEY", "SECRET-CANARY");
    for (model, expected) in [
        ("gemini-decision-1", "ready"),
        ("gemini-decision-2", "ready"),
        ("gemini-decision-3", "invalid_config"),
        ("gemini-3.5-flash-lite", "invalid_config"),
    ] {
        fs::write(&path, format!("enabled=true\nmodel='{model}'")).expect("config");
        status(&mut command, expected);
    }
}

#[test]
fn decisions_check_rejects_invalid_config_without_exposing_content() {
    let home = tempfile::tempdir().expect("home");
    let path = home.path().join("private.toml");
    let mut command = check();
    command.arg("--decisions-config").arg(&path);
    for invalid in [
        "api_key='secret-canary'",
        "endpoint='https://example.invalid'",
        "provider='other'",
        "enabled='secret-canary'",
        "enabled=true\nenabled=false",
        "model='../models/other'",
        "model='foo:bar'",
        "model=''",
        "api_key_env='1KEY'",
        "api_key_env='NAME=VALUE'",
        "api_key_env=''",
        "max_requests=0",
        "max_requests=129",
        "timeout_ms=99",
        "timeout_ms=8001",
        "not valid toml",
        &"#".repeat(16 * 1024 + 1),
    ] {
        fs::write(&path, invalid).expect("invalid config");
        status(&mut command, "invalid_config");
    }
    fs::write(&path, [0xff]).expect("invalid UTF8");
    status(&mut command, "invalid_config");
    status(
        check().arg("--decisions-config").arg(home.path()),
        "invalid_config",
    );
}

#[test]
fn decisions_check_rejects_invalid_argument_combinations() {
    for option in ["--decisions-config", "--clear-journal", "--check-decisions"] {
        let output = check().arg(option).output().expect("broker");
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
    }
}

#[test]
fn decisions_provider_requires_consent_enabled_config_and_key_before_binding() {
    let dir = tempfile::tempdir().expect("private directory");
    let path = dir.path().join("decisions.toml");
    let socket = dir.path().join("decisions.sock");
    for (consent, enabled, key) in [
        (false, true, true),
        (true, false, true),
        (true, true, false),
    ] {
        fs::write(&path, format!("enabled={enabled}")).expect("write");
        let mut command = Command::new(env!("CARGO_BIN_EXE_kylver-broker"));
        command.env_clear().arg("--decisions-socket").arg(&socket);
        if consent {
            command.arg("--allow-remote-decisions");
        }
        if key {
            command.env("GEMINI_API_KEY", "mock-key-canary");
        }
        let result = command
            .arg("--decisions-config")
            .arg(&path)
            .output()
            .expect("exec");
        assert!(!result.status.success());
        assert!(result.stdout.is_empty());
        assert!(!String::from_utf8_lossy(&result.stderr).contains("mock-key-canary"));
        assert!(!socket.exists());
    }
}
