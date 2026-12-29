// SPDX-License-Identifier: MIT

use clap::CommandFactory;

use super::*;

mod capture;
mod color_profile;
mod display;
mod hdr_calibration;
mod hdr_calibration_runner;
mod input;
mod rules;
mod selection;
mod session;
mod shell;
mod sync;

fn parse(args: &[&str]) -> Result<Cli, clap::Error> {
    let mut argv = Vec::with_capacity(args.len() + 1);
    argv.push("kylverctl");
    argv.extend_from_slice(args);
    Cli::try_parse_from(argv)
}

#[track_caller]
fn assert_request(args: &[&str], expected: ControlRequest) {
    let cli = parse(args).unwrap_or_else(|err| panic!("failed to parse {args:?}: {err}"));
    assert_eq!(cli.to_request(), Some(expected), "argv: {args:?}");
}

#[track_caller]
fn assert_rejected(cases: &[&[&str]]) {
    for args in cases {
        assert!(parse(args).is_err(), "expected parse failure for {args:?}");
    }
}

#[test]
fn clap_command_definition_passes_debug_assert() {
    Cli::command().debug_assert();
}

#[test]
fn ping_uses_default_flags() {
    let ping = parse(&["ping"]).expect("ping");
    assert!(!ping.json);
    assert_eq!(ping.socket, None);
    assert_eq!(
        ping.to_request().expect("ipc request"),
        ControlRequest::Ping
    );
}

#[test]
fn status_accepts_trailing_json() {
    let status = parse(&["status", "--json"]).expect("status --json");
    assert!(status.json);
    assert_eq!(
        status.to_request().expect("ipc request"),
        ControlRequest::Status
    );
}

#[test]
fn status_accepts_leading_global_flags() {
    let status_leading =
        parse(&["--json", "--socket", "/tmp/k.sock", "status"]).expect("leading global flags");
    assert!(status_leading.json);
    assert_eq!(status_leading.socket, Some(PathBuf::from("/tmp/k.sock")));
    assert_eq!(status_leading.socket_path(), PathBuf::from("/tmp/k.sock"));
    assert_eq!(
        status_leading.to_request().expect("ipc request"),
        ControlRequest::Status
    );
}

#[test]
fn workspace_with_socket_override() {
    let ws = parse(&["workspace", "3", "--socket", "/run/test.sock"]).expect("workspace 3");
    assert_eq!(ws.socket, Some(PathBuf::from("/run/test.sock")));
    assert_eq!(
        ws.to_request().expect("ipc request"),
        ControlRequest::SwitchWorkspace {
            id: 3,
            output: None,
        }
    );
}

#[test]
fn quit() {
    let quit = parse(&["quit"]).expect("quit");
    assert_eq!(
        quit.to_request().expect("ipc request"),
        ControlRequest::Quit
    );
}

#[test]
fn doctor_is_local_by_default() {
    let bare = parse(&["doctor"]).expect("doctor");
    assert!(!bare.json);
    assert_eq!(bare.socket, None);
    assert_eq!(
        bare.command,
        Command::Doctor {
            automation: false,
            strict: false
        }
    );
    assert_eq!(bare.to_request(), None);
}

#[test]
fn strict_doctor_with_global_flags_is_local() {
    let strict_json = parse(&["doctor", "--strict", "--json", "--socket", "/tmp/k.sock"])
        .expect("doctor --strict --json");
    assert!(strict_json.json);
    assert_eq!(strict_json.socket, Some(PathBuf::from("/tmp/k.sock")));
    assert_eq!(
        strict_json.command,
        Command::Doctor {
            automation: false,
            strict: true
        }
    );
    assert_eq!(strict_json.to_request(), None);
}

#[test]
fn rejects_missing_or_invalid_commands_and_workspaces() {
    assert_rejected(&[
        &[],
        &["bogus"],
        &["workspace"],
        &["workspace", "0"],
        &["workspace", "-1"],
        &["workspace", "abc"],
    ]);
}

#[test]
fn rejects_empty_socket_paths() {
    assert_rejected(&[&["--socket", "", "ping"], &["--socket", "   ", "ping"]]);
}
