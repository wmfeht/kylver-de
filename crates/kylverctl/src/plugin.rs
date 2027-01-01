// SPDX-License-Identifier: MIT

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use clap::Subcommand;
use kylver_protocol::ipc::ControlResponse;

use crate::format::format_error_response;

pub const PREVIEW_BINARY_NAME: &str = "kylver-plugin-preview";
pub const PREVIEW_BINARY_ENV: &str = "KYLVER_PLUGIN_PREVIEW_BIN";

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum PluginSubcommand {
    #[command(
        about = "Preview a shell extension or chrome decoration pack with dummy data",
        disable_help_flag = true
    )]
    Preview {
        #[arg(
            trailing_var_arg = true,
            allow_hyphen_values = true,
            value_name = "PATH_OR_ARGS"
        )]
        args: Vec<String>,
    },
}

#[must_use]
pub(crate) fn resolve_preview_binary_with(
    env_bin: Option<&Path>,
    current_exe: Option<&Path>,
    home: Option<&Path>,
) -> PathBuf {
    kylver_tokens::resolve_companion_binary_with(
        PREVIEW_BINARY_NAME,
        env_bin,
        current_exe,
        home,
        true,
    )
}

pub(crate) fn build_preview_command(binary: &Path, args: &[String]) -> Command {
    let mut cmd = Command::new(binary);
    cmd.args(args);
    cmd
}

pub(crate) fn execute(command: &PluginSubcommand, json: bool, err: &mut impl Write) -> ExitCode {
    match command {
        PluginSubcommand::Preview { args } => {
            if args.is_empty() {
                let payload = ControlResponse::err(
                    "missing <PATH> argument (usage: kylverctl plugin preview <PATH> [ARGS...]; pass --help for options)"
                        .to_owned(),
                );
                let _ = writeln!(err, "{}", format_error_response(&payload, json));
                return ExitCode::FAILURE;
            }
            let env_bin = std::env::var_os(PREVIEW_BINARY_ENV).map(PathBuf::from);
            let current_exe = std::env::current_exe().ok();
            let home = std::env::var_os("HOME").map(PathBuf::from);
            let binary = resolve_preview_binary_with(
                env_bin.as_deref(),
                current_exe.as_deref(),
                home.as_deref(),
            );
            let mut cmd = build_preview_command(&binary, args);
            match cmd.status() {
                Ok(status) => status.code().map_or(ExitCode::FAILURE, |code| {
                    ExitCode::from(u8::try_from(code).unwrap_or(1))
                }),
                Err(spawn_err) => {
                    let payload = ControlResponse::err(format!(
                        "failed to run `{}`: {spawn_err}",
                        binary.display()
                    ));
                    let _ = writeln!(err, "{}", format_error_response(&payload, json));
                    ExitCode::FAILURE
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use clap::Parser;
    use tempfile::TempDir;

    use super::*;
    use crate::cli::{Cli, Command};

    fn write_exec(path: &Path, body: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("create parent");
        }
        std::fs::write(path, body).expect("write script");
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("chmod +x");
    }

    #[test]
    fn cli_parses_plugin_preview_and_forwards_trailing_flags() {
        let cli = Cli::try_parse_from([
            "kylverctl",
            "plugin",
            "preview",
            "extensions/kylver.audio",
            "--fixture",
            "stress",
            "--snap",
            "/tmp/out.png",
        ])
        .expect("parse plugin preview");
        assert!(cli.to_request().is_none());
        let Command::Plugin {
            command: PluginSubcommand::Preview { args },
        } = cli.command
        else {
            panic!("expected Plugin Preview command");
        };
        assert_eq!(
            args,
            vec![
                "extensions/kylver.audio",
                "--fixture",
                "stress",
                "--snap",
                "/tmp/out.png"
            ]
        );
    }

    #[test]
    fn cli_forwards_list_fixtures_and_help_without_path_or_separator() {
        for flag in ["--list-fixtures", "--help", "-h"] {
            let cli = Cli::try_parse_from(["kylverctl", "plugin", "preview", flag])
                .expect("parse plugin preview flag");
            let Command::Plugin {
                command: PluginSubcommand::Preview { args },
            } = cli.command
            else {
                panic!("expected Plugin Preview command");
            };
            assert_eq!(args, vec![flag]);
        }

        let separated =
            Cli::try_parse_from(["kylverctl", "plugin", "preview", "--", "--list-fixtures"])
                .expect("parse separated flag");
        let Command::Plugin {
            command: PluginSubcommand::Preview { args },
        } = separated.command
        else {
            panic!("expected Plugin Preview command");
        };
        assert_eq!(args, vec!["--list-fixtures"]);
    }

    #[test]
    fn execute_rejects_empty_preview_args_cleanly() {
        let mut err = Vec::new();
        let code = execute(
            &PluginSubcommand::Preview { args: Vec::new() },
            false,
            &mut err,
        );
        assert_eq!(code, ExitCode::FAILURE);
        let msg = String::from_utf8(err).expect("utf8 stderr");
        assert!(msg.contains("missing <PATH>"), "unexpected error: {msg}");
    }

    #[test]
    fn resolves_companion_binary_with_env_local_sibling_and_path_fallback() {
        let tmp = TempDir::new().expect("tempdir");
        let env_bin = tmp.path().join("override/preview");
        let home = tmp.path().join("home");
        let local_bin = home.join(".local/bin").join(PREVIEW_BINARY_NAME);
        let sys_ctl = Path::new("/usr/bin/kylverctl");
        write_exec(&local_bin, "#!/bin/sh\n");

        assert_eq!(
            resolve_preview_binary_with(Some(&env_bin), Some(sys_ctl), Some(&home)),
            env_bin
        );
        assert_eq!(
            resolve_preview_binary_with(None, Some(sys_ctl), Some(&home)),
            local_bin
        );

        let target_dir = tmp.path().join("target/debug");
        let sibling = target_dir.join(PREVIEW_BINARY_NAME);
        let deps_ctl = target_dir.join("deps/kylverctl-abc");
        write_exec(&sibling, "#!/bin/sh\n");
        assert_eq!(
            resolve_preview_binary_with(None, Some(&deps_ctl), None),
            sibling
        );
        assert_eq!(
            resolve_preview_binary_with(None, None, None),
            PathBuf::from(PREVIEW_BINARY_NAME)
        );
    }

    #[test]
    fn build_preview_command_preserves_path_and_args() {
        let cmd = build_preview_command(
            Path::new("/bin/echo"),
            &[
                "decorations/left".to_owned(),
                "--tabs".to_owned(),
                "5".to_owned(),
            ],
        );
        let argv: Vec<String> = cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(argv, vec!["decorations/left", "--tabs", "5"]);
    }
}
