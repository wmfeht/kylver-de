// SPDX-License-Identifier: MIT

use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;

use crate::ServiceError;
use crate::launcher::model::DesktopApp;

static SPAWNED_CHILDREN: Mutex<Vec<Child>> = Mutex::new(Vec::new());

pub fn reap_exited_children() -> usize {
    let mut guard = SPAWNED_CHILDREN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let before = guard.len();
    guard.retain_mut(|child| matches!(child.try_wait(), Ok(None)));
    before.saturating_sub(guard.len())
}

fn track_spawned_child(child: Child) {
    let mut guard = SPAWNED_CHILDREN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.retain_mut(|existing| matches!(existing.try_wait(), Ok(None)));
    guard.push(child);
}

pub(crate) fn spawn_detached_tracked(
    mut cmd: Command,
    display_command: impl Into<String>,
) -> Result<(), ServiceError> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .env_remove("WAYLAND_SOCKET")
        .env_remove("__GL_4718a5")
        .process_group(0);
    let child = cmd.spawn().map_err(|source| ServiceError::Spawn {
        command: display_command.into(),
        source,
    })?;
    track_spawned_child(child);
    Ok(())
}

pub use kylver_core::{KYLVER_DEV_TERMINAL_ENV, missing_terminal_message, parse_exec_argv};

#[must_use]
pub fn detect_terminal_command() -> Option<(String, Vec<String>)> {
    detect_terminal_command_with_config(None)
}

#[must_use]
pub fn detect_terminal_command_with_config(
    configured_terminal: Option<&str>,
) -> Option<(String, Vec<String>)> {
    kylver_core::detect_terminal_with_config(configured_terminal)
        .map(kylver_core::ResolvedTerminal::into_exec_command)
}

enum TerminalChoice<'a> {
    Override(&'a str, &'a [&'a str]),
    Configured(Option<&'a str>),
}

fn resolve_terminal_for_exec(
    choice: TerminalChoice<'_>,
) -> Result<(String, Vec<String>), ServiceError> {
    match choice {
        TerminalChoice::Override(bin, flags) => Ok((
            bin.to_owned(),
            flags.iter().map(|s| (*s).to_owned()).collect(),
        )),
        TerminalChoice::Configured(configured) => detect_terminal_command_with_config(configured)
            .ok_or_else(|| {
                ServiceError::Launcher(format!(
                    "no terminal emulator found for Terminal=true entry. {}",
                    missing_terminal_message()
                ))
            }),
    }
}

fn build_exec_command_inner(
    exec: &str,
    terminal: bool,
    activation_token: Option<&str>,
    terminal_choice: TerminalChoice<'_>,
) -> Result<Command, ServiceError> {
    let argv = parse_exec_argv(exec);
    let Some((program, args)) = argv.split_first() else {
        return Err(ServiceError::Launcher(
            "desktop application has an empty Exec command".to_owned(),
        ));
    };
    if program.trim().is_empty() {
        return Err(ServiceError::Launcher(
            "desktop application has an empty Exec program".to_owned(),
        ));
    }

    let mut cmd = if terminal {
        let (term_bin, term_args) = resolve_terminal_for_exec(terminal_choice)?;
        let mut c = Command::new(term_bin);
        c.args(term_args).arg(program).args(args);
        c
    } else {
        let mut c = Command::new(program);
        c.args(args);
        c
    };

    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        // Strip the compositor's private WAYLAND_SOCKET FD used by kylver-shell so launched
        // applications connect cleanly via WAYLAND_DISPLAY instead of failing with EBADF.
        .env_remove("WAYLAND_SOCKET")
        .env_remove("__GL_4718a5");

    // Explicitly preserve display variables if present in the shell environment (Command inherits
    // the full environment by default; passing XDG_ACTIVATION_TOKEN focuses the launched surface).
    if let Some(token) = activation_token.filter(|t| !t.is_empty()) {
        cmd.env("XDG_ACTIVATION_TOKEN", token);
    }

    Ok(cmd)
}

pub fn build_exec_command(
    exec: &str,
    terminal: bool,
    activation_token: Option<&str>,
    terminal_override: Option<(&str, &[&str])>,
) -> Result<Command, ServiceError> {
    let choice = match terminal_override {
        Some((bin, flags)) => TerminalChoice::Override(bin, flags),
        None => TerminalChoice::Configured(None),
    };
    build_exec_command_inner(exec, terminal, activation_token, choice)
}

pub fn build_exec_command_with_terminal(
    exec: &str,
    terminal: bool,
    activation_token: Option<&str>,
    configured_terminal: Option<&str>,
) -> Result<Command, ServiceError> {
    build_exec_command_inner(
        exec,
        terminal,
        activation_token,
        TerminalChoice::Configured(configured_terminal),
    )
}

pub fn build_desktop_app_command(
    app: &DesktopApp,
    activation_token: Option<&str>,
    terminal_override: Option<(&str, &[&str])>,
) -> Result<Command, ServiceError> {
    build_exec_command(&app.exec, app.terminal, activation_token, terminal_override)
}

pub fn build_open_file_command(
    path: &Path,
    activation_token: Option<&str>,
) -> Result<Command, ServiceError> {
    if path.as_os_str().is_empty() {
        return Err(ServiceError::Launcher(
            "cannot open an empty file path".to_owned(),
        ));
    }
    let mut cmd = Command::new("xdg-open");
    cmd.arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .env_remove("WAYLAND_SOCKET")
        .env_remove("__GL_4718a5");
    if let Some(token) = activation_token.filter(|t| !t.is_empty()) {
        cmd.env("XDG_ACTIVATION_TOKEN", token);
    }
    Ok(cmd)
}

pub fn spawn_exec(
    exec: &str,
    terminal: bool,
    activation_token: Option<&str>,
) -> Result<(), ServiceError> {
    spawn_exec_with_env(exec, terminal, activation_token, &[])
}

pub fn spawn_exec_with_env(
    exec: &str,
    terminal: bool,
    activation_token: Option<&str>,
    env_overrides: &[(&str, &str)],
) -> Result<(), ServiceError> {
    let mut cmd = build_exec_command(exec, terminal, activation_token, None)?;
    for &(key, value) in env_overrides {
        cmd.env(key, value);
    }
    let child = cmd.spawn().map_err(|source| ServiceError::Spawn {
        command: exec.trim().to_owned(),
        source,
    })?;
    track_spawned_child(child);
    Ok(())
}

pub fn spawn_desktop_app(
    app: &DesktopApp,
    activation_token: Option<&str>,
) -> Result<(), ServiceError> {
    spawn_desktop_app_with_env(app, activation_token, &[])
}

pub fn spawn_desktop_app_with_env(
    app: &DesktopApp,
    activation_token: Option<&str>,
    env_overrides: &[(&str, &str)],
) -> Result<(), ServiceError> {
    spawn_exec_with_env(&app.exec, app.terminal, activation_token, env_overrides)
}

pub fn open_recent_file(path: &Path, activation_token: Option<&str>) -> Result<(), ServiceError> {
    open_recent_file_with_env(path, activation_token, None, None)
}

pub fn open_recent_file_with_env(
    path: &Path,
    activation_token: Option<&str>,
    wayland_display: Option<&str>,
    xwayland_display: Option<&str>,
) -> Result<(), ServiceError> {
    std::fs::metadata(path)?;
    let mut cmd = build_open_file_command(path, activation_token)?;
    if let Some(wd) = wayland_display.filter(|s| !s.is_empty()) {
        cmd.env("WAYLAND_DISPLAY", wd);
    }
    if let Some(xd) = xwayland_display.filter(|s| !s.is_empty()) {
        cmd.env("DISPLAY", xd);
    }
    let child = cmd.spawn().map_err(|source| ServiceError::Spawn {
        command: format!("xdg-open {}", path.display()),
        source,
    })?;
    track_spawned_child(child);
    Ok(())
}

#[derive(Clone, Copy, Debug, Default)]
pub struct CommandLaunchEnv<'a> {
    pub activation_token: Option<&'a str>,
    pub wayland_display: Option<&'a str>,
    pub xwayland_display: Option<&'a str>,
    pub configured_terminal: Option<&'a str>,
}

fn build_command_line_with_env_inner(
    command: &str,
    terminal: bool,
    env: CommandLaunchEnv<'_>,
    terminal_override: Option<(&str, &[&str])>,
) -> Result<Command, ServiceError> {
    let clean_token = env
        .activation_token
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let terminal_choice = match terminal_override {
        Some((bin, flags)) => TerminalChoice::Override(bin, flags),
        None => TerminalChoice::Configured(env.configured_terminal),
    };
    let mut cmd = build_exec_command_inner(command, terminal, clean_token, terminal_choice)?;
    if let Some(wd) = env.wayland_display.map(str::trim).filter(|s| !s.is_empty()) {
        cmd.env("WAYLAND_DISPLAY", wd);
    }
    if let Some(xd) = env
        .xwayland_display
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        cmd.env("DISPLAY", xd);
    }
    Ok(cmd)
}

pub fn build_command_line(
    command: &str,
    terminal: bool,
    env: CommandLaunchEnv<'_>,
) -> Result<Command, ServiceError> {
    build_command_line_with_env_inner(command, terminal, env, None)
}

pub fn spawn_command_line(
    command: &str,
    terminal: bool,
    env: CommandLaunchEnv<'_>,
) -> Result<(), ServiceError> {
    let cmd = build_command_line(command, terminal, env)?;
    spawn_detached_tracked(cmd, command.trim())
}

pub fn build_command_line_with_env(
    command: &str,
    terminal: bool,
    activation_token: Option<&str>,
    wayland_display: Option<&str>,
    xwayland_display: Option<&str>,
) -> Result<Command, ServiceError> {
    build_command_line(
        command,
        terminal,
        CommandLaunchEnv {
            activation_token,
            wayland_display,
            xwayland_display,
            configured_terminal: None,
        },
    )
}

pub fn spawn_command_line_with_env(
    command: &str,
    terminal: bool,
    activation_token: Option<&str>,
    wayland_display: Option<&str>,
    xwayland_display: Option<&str>,
) -> Result<(), ServiceError> {
    spawn_command_line(
        command,
        terminal,
        CommandLaunchEnv {
            activation_token,
            wayland_display,
            xwayland_display,
            configured_terminal: None,
        },
    )
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;
    use std::path::PathBuf;

    use super::*;
    use crate::launcher::model::AppBadge;

    #[test]
    fn parses_exec_argv_with_quotes_and_escapes() {
        assert_eq!(
            parse_exec_argv(r#"env "FOO=bar baz" /usr/bin/app --title 'My App' a\ b"#),
            vec![
                "env",
                "FOO=bar baz",
                "/usr/bin/app",
                "--title",
                "My App",
                "a b"
            ]
        );
        assert!(parse_exec_argv("   ").is_empty());
    }

    #[test]
    fn builds_commands_for_gui_tui_and_recent_files_without_panicking() {
        let gui_app = DesktopApp {
            id: "apps.firefox".to_owned(),
            desktop_id: "firefox".to_owned(),
            name: "Firefox".to_owned(),
            generic_name: String::new(),
            comment: String::new(),
            exec: "firefox --new-window".to_owned(),
            raw_exec: "firefox --new-window %u".to_owned(),
            icon_name: "firefox".to_owned(),
            icon_path: None,
            keywords: Vec::new(),
            categories: Vec::new(),
            terminal: false,
            prefers_non_default_gpu: false,
            startup_wm_class: None,
            badge: AppBadge::None,
            desktop_file: PathBuf::from("/usr/share/applications/firefox.desktop"),
        };

        let gui_cmd =
            build_desktop_app_command(&gui_app, Some("tok-123"), None).expect("build gui cmd");
        assert_eq!(gui_cmd.get_program(), OsStr::new("firefox"));
        let args: Vec<_> = gui_cmd.get_args().collect();
        assert_eq!(args, vec![OsStr::new("--new-window")]);
        assert!(gui_cmd.get_envs().any(|(k, v)| {
            k == OsStr::new("XDG_ACTIVATION_TOKEN") && v == Some(OsStr::new("tok-123"))
        }));
        assert!(
            gui_cmd
                .get_envs()
                .any(|(k, v)| k == OsStr::new("WAYLAND_SOCKET") && v.is_none()),
            "launched desktop apps must strip kylver-shell's private WAYLAND_SOCKET FD"
        );
        assert!(
            gui_cmd
                .get_envs()
                .any(|(k, v)| k == OsStr::new("__GL_4718a5") && v.is_none()),
            "launched desktop apps must strip __GL_4718a5"
        );

        let open_cmd = build_open_file_command(Path::new("/tmp/doc.pdf"), None).expect("open cmd");
        assert!(
            open_cmd
                .get_envs()
                .any(|(k, v)| k == OsStr::new("WAYLAND_SOCKET") && v.is_none()),
            "xdg-open must strip kylver-shell's private WAYLAND_SOCKET FD"
        );
        assert!(
            open_cmd
                .get_envs()
                .any(|(k, v)| k == OsStr::new("__GL_4718a5") && v.is_none()),
            "xdg-open must strip __GL_4718a5"
        );

        let mut tui_app = gui_app;
        tui_app.exec = "btop --utf-force".to_owned();
        tui_app.terminal = true;
        let tui_cmd =
            build_desktop_app_command(&tui_app, None, Some(("foot", &[]))).expect("build tui cmd");
        assert_eq!(tui_cmd.get_program(), OsStr::new("foot"));
        let tui_args: Vec<_> = tui_cmd.get_args().collect();
        assert_eq!(
            tui_args,
            vec![OsStr::new("btop"), OsStr::new("--utf-force")]
        );

        let missing = Path::new("/nonexistent/kylver-test-file-does-not-exist");
        assert!(open_recent_file(missing, None).is_err());
        for invalid in ["   ", r#""""#, r#"'' --flag"#] {
            assert!(build_exec_command(invalid, false, None, None).is_err());
        }
    }

    #[test]
    fn resolves_terminal_env_wrapper_flags_by_basename() {
        let cases: &[(&str, &str, &[&str])] = &[
            ("/usr/bin/foot", "/usr/bin/foot", &[]),
            ("ghostty", "ghostty", &["-e"]),
            ("/usr/bin/kitty", "/usr/bin/kitty", &["--"]),
            ("wezterm", "wezterm", &["start", "--"]),
            ("wezterm start", "wezterm", &["start", "--"]),
            ("xdg-terminal-exec", "xdg-terminal-exec", &[]),
            (
                "/opt/my-term --title x",
                "/opt/my-term",
                &["--title", "x", "-e"],
            ),
            ("/opt/my-term --", "/opt/my-term", &["--"]),
        ];
        for &(value, program, flags) in cases {
            let args = flags.iter().map(|s| (*s).to_owned()).collect();
            assert_eq!(
                kylver_core::resolve_terminal_with_env(None, Some(value), None)
                    .map(kylver_core::ResolvedTerminal::into_exec_command),
                Some((program.to_owned(), args)),
                "{value}"
            );
        }
        assert_eq!(
            kylver_core::resolve_terminal_with_env(
                Some("ghostty --gtk-single-instance=false"),
                Some("kitty"),
                None,
            )
            .map(kylver_core::ResolvedTerminal::into_exec_command),
            Some((
                "ghostty".to_owned(),
                vec!["--gtk-single-instance=false".to_owned(), "-e".to_owned()],
            ))
        );
    }

    static REAP_TEST_GUARD: Mutex<()> = Mutex::new(());

    #[test]
    fn spawned_short_lived_child_is_reaped_non_blockingly() {
        let _guard = REAP_TEST_GUARD
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _ = reap_exited_children();
        spawn_exec("true", false, None).expect("spawn true");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let mut reaped = 0;
        while reaped == 0 && std::time::Instant::now() < deadline {
            reaped += reap_exited_children();
            if reaped == 0 {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
        assert!(reaped >= 1, "exited child should be reaped cleanly");
    }

    #[test]
    fn build_command_line_with_env_enforces_argv_and_compositor_env_hygiene() {
        let cmd = build_command_line_with_env(
            "notify-send 'Hello World' --urgency=low",
            false,
            Some("act-tok-42"),
            Some("wayland-1"),
            Some(":0"),
        )
        .expect("build command line");

        assert_eq!(cmd.get_program(), OsStr::new("notify-send"));
        let args: Vec<_> = cmd.get_args().collect();
        assert_eq!(
            args,
            vec![OsStr::new("Hello World"), OsStr::new("--urgency=low")]
        );
        assert!(
            cmd.get_envs()
                .any(|(k, v)| k == OsStr::new("WAYLAND_SOCKET") && v.is_none()),
            "WAYLAND_SOCKET must be stripped"
        );
        for (key, value) in [
            ("WAYLAND_DISPLAY", "wayland-1"),
            ("DISPLAY", ":0"),
            ("XDG_ACTIVATION_TOKEN", "act-tok-42"),
        ] {
            assert!(
                cmd.get_envs()
                    .any(|(k, v)| k == OsStr::new(key) && v == Some(OsStr::new(value))),
                "{key}"
            );
        }
    }

    #[test]
    fn blank_compositor_values_are_not_injected() {
        let clean = build_command_line_with_env("htop", false, Some("   "), Some(""), Some("  "))
            .expect("build clean command");
        assert!(
            !clean
                .get_envs()
                .any(|(k, _)| k == OsStr::new("WAYLAND_DISPLAY"))
        );
        assert!(!clean.get_envs().any(|(k, _)| k == OsStr::new("DISPLAY")));
        assert!(
            !clean
                .get_envs()
                .any(|(k, _)| k == OsStr::new("XDG_ACTIVATION_TOKEN"))
        );
    }

    #[test]
    fn terminal_wrapper_preserves_parsed_argv_without_shell_injection() {
        let term_cmd = build_command_line_with_env_inner(
            "htop -d 10",
            true,
            CommandLaunchEnv {
                activation_token: Some("tok-term"),
                wayland_display: Some("wayland-2"),
                xwayland_display: None,
                configured_terminal: None,
            },
            Some(("ghostty", &["-e"])),
        )
        .expect("build terminal command");
        assert_eq!(term_cmd.get_program(), OsStr::new("ghostty"));
        let term_args: Vec<_> = term_cmd.get_args().collect();
        assert_eq!(
            term_args,
            vec![
                OsStr::new("-e"),
                OsStr::new("htop"),
                OsStr::new("-d"),
                OsStr::new("10")
            ]
        );
        assert!(term_cmd.get_envs().any(|(k, v)| {
            k == OsStr::new("WAYLAND_DISPLAY") && v == Some(OsStr::new("wayland-2"))
        }));
        assert!(
            term_cmd
                .get_envs()
                .any(|(k, v)| k == OsStr::new("WAYLAND_SOCKET") && v.is_none())
        );
    }

    #[test]
    fn command_line_rejects_empty_and_blank_program_names() {
        for invalid in ["", "   \t ", r#""""#, "'' --flag"] {
            assert!(build_command_line_with_env(invalid, false, None, None, None).is_err());
        }
    }

    #[test]
    fn spawn_command_line_with_env_spawns_detached_and_is_reaped() {
        let _guard = REAP_TEST_GUARD
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _ = reap_exited_children();

        let dir = tempfile::tempdir().expect("tempdir");
        let out_path = dir.path().join("env.txt");
        let command = format!(
            "sh -c 'printf \"%s|%s|%s|%s\" \"${{WAYLAND_SOCKET-unset}}\" \"$WAYLAND_DISPLAY\" \"$DISPLAY\" \"$XDG_ACTIVATION_TOKEN\" > \"$1\"' _ '{}'",
            out_path.display()
        );
        spawn_command_line_with_env(
            &command,
            false,
            Some("tok-e2e"),
            Some("wayland-9"),
            Some(":9"),
        )
        .expect("spawn command line");

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let mut reaped = 0;
        while reaped == 0 && std::time::Instant::now() < deadline {
            reaped += reap_exited_children();
            if reaped == 0 {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
        assert!(
            reaped >= 1,
            "spawned command-runner child should be reaped cleanly"
        );
        let recorded = std::fs::read_to_string(&out_path).expect("read child env output");
        assert_eq!(recorded, "unset|wayland-9|:9|tok-e2e");
    }

    #[test]
    fn configured_terminal_wraps_exec_and_command_line() {
        let exec_cmd = build_exec_command_with_terminal(
            "btop --utf-force",
            true,
            None,
            Some("ghostty --gtk-single-instance=false"),
        )
        .expect("build exec with configured terminal");
        assert_eq!(exec_cmd.get_program(), OsStr::new("ghostty"));
        let exec_args: Vec<_> = exec_cmd.get_args().collect();
        assert_eq!(
            exec_args,
            vec![
                OsStr::new("--gtk-single-instance=false"),
                OsStr::new("-e"),
                OsStr::new("btop"),
                OsStr::new("--utf-force"),
            ]
        );

        let cli_cmd = build_command_line(
            "htop -d 5",
            true,
            CommandLaunchEnv {
                configured_terminal: Some("kitty"),
                ..CommandLaunchEnv::default()
            },
        )
        .expect("build command line with configured terminal");
        assert_eq!(cli_cmd.get_program(), OsStr::new("kitty"));
        let cli_args: Vec<_> = cli_cmd.get_args().collect();
        assert_eq!(
            cli_args,
            vec![
                OsStr::new("--"),
                OsStr::new("htop"),
                OsStr::new("-d"),
                OsStr::new("5"),
            ]
        );
    }
}
