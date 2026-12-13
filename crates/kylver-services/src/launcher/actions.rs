//! Detached application and file launcher helpers inheriting `WAYLAND_DISPLAY` / `DISPLAY`
//! cleanly in 100% safe Rust.

use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;

use crate::ServiceError;
use crate::launcher::model::DesktopApp;

static SPAWNED_CHILDREN: Mutex<Vec<Child>> = Mutex::new(Vec::new());

/// Non-blockingly reaps any previously spawned detached child processes that have already exited,
/// returning the number of reaped children so long-lived `kylver-shell` processes do not
/// accumulate `<defunct>` zombies.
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

/// Spawns `cmd` detached from the shell process (redirecting stdio to `/dev/null` and stripping
/// the compositor's private `WAYLAND_SOCKET` FD) and tracks the child in [`SPAWNED_CHILDREN`] so
/// exited processes are reaped non-blockingly.
///
/// # Errors
/// Returns [`ServiceError::Spawn`] if spawning the command fails.
pub(crate) fn spawn_detached_tracked(
    mut cmd: Command,
    display_command: impl Into<String>,
) -> Result<(), ServiceError> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .env_remove("WAYLAND_SOCKET")
        .process_group(0);
    let child = cmd.spawn().map_err(|source| ServiceError::Spawn {
        command: display_command.into(),
        source,
    })?;
    track_spawned_child(child);
    Ok(())
}

const FALLBACK_TERMINALS: &[(&str, &[&str])] = &[
    ("foot", &[]),
    ("ghostty", &["-e"]),
    ("kitty", &["--"]),
    ("alacritty", &["-e"]),
    ("wezterm", &["start", "--"]),
    ("xdg-terminal-exec", &[]),
];

/// Tokenizes a desktop `Exec=` command string respecting POSIX-style single quotes, double quotes,
/// and backslash escapes.
#[must_use]
pub fn parse_exec_argv(exec: &str) -> Vec<String> {
    let mut argv = Vec::new();
    let mut current = String::new();
    let mut in_token = false;
    let mut in_single = false;
    let mut in_double = false;
    let mut chars = exec.chars().peekable();

    while let Some(ch) = chars.next() {
        if in_single {
            if ch == '\'' {
                in_single = false;
            } else {
                current.push(ch);
            }
            continue;
        }
        if in_double {
            match ch {
                '"' => in_double = false,
                '\\' => {
                    if let Some(&next) = chars.peek()
                        && matches!(next, '"' | '\\' | '$' | '`')
                    {
                        chars.next();
                        current.push(next);
                    } else {
                        current.push('\\');
                    }
                }
                _ => current.push(ch),
            }
            continue;
        }

        match ch {
            '\'' => {
                in_single = true;
                in_token = true;
            }
            '"' => {
                in_double = true;
                in_token = true;
            }
            '\\' => {
                if let Some(next) = chars.next() {
                    current.push(next);
                    in_token = true;
                }
            }
            c if c.is_whitespace() => {
                if in_token {
                    argv.push(std::mem::take(&mut current));
                    in_token = false;
                }
            }
            _ => {
                current.push(ch);
                in_token = true;
            }
        }
    }

    if in_token {
        argv.push(current);
    }
    argv
}

fn default_terminal_exec_flags(program: &str) -> &'static [&'static str] {
    let basename = Path::new(program)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(program);
    for &(bin, flags) in FALLBACK_TERMINALS {
        if basename.eq_ignore_ascii_case(bin) {
            return flags;
        }
    }
    &["-e"]
}

fn resolve_terminal_command_with_env(
    terminal_env: Option<&str>,
    path_var: Option<&std::ffi::OsStr>,
) -> Option<(String, Vec<String>)> {
    if let Some(env_term) = terminal_env {
        let parts = parse_exec_argv(env_term);
        if let Some((program, rest)) = parts.split_first()
            && !program.trim().is_empty()
        {
            let mut args = rest.to_vec();
            if !args.iter().any(|a| a == "-e" || a == "--") {
                let default_flags = default_terminal_exec_flags(program);
                if default_flags == ["start", "--"] && args.iter().any(|a| a == "start") {
                    args.push("--".to_owned());
                } else {
                    args.extend(default_flags.iter().map(|flag| (*flag).to_owned()));
                }
            }
            return Some((program.clone(), args));
        }
    }

    let path_var = path_var?;
    for &(bin, flags) in FALLBACK_TERMINALS {
        if std::env::split_paths(path_var).any(|dir| dir.join(bin).is_file()) {
            return Some((
                bin.to_owned(),
                flags.iter().map(|s| (*s).to_owned()).collect(),
            ));
        }
    }
    None
}

/// Detects the user's preferred terminal emulator (`$TERMINAL` or first available terminal in
/// `$PATH`).
#[must_use]
pub fn detect_terminal_command() -> Option<(String, Vec<String>)> {
    let terminal_env = std::env::var("TERMINAL").ok();
    let path_var = std::env::var_os("PATH");
    resolve_terminal_command_with_env(terminal_env.as_deref(), path_var.as_deref())
}

/// Builds a detached [`Command`] for launching a desktop `exec` string, inheriting
/// `WAYLAND_DISPLAY` and `DISPLAY` cleanly and setting `XDG_ACTIVATION_TOKEN` when supplied.
///
/// # Errors
/// Returns [`ServiceError::Launcher`] if `exec` is empty or if `terminal == true` and no terminal
/// emulator is available.
pub fn build_exec_command(
    exec: &str,
    terminal: bool,
    activation_token: Option<&str>,
    terminal_override: Option<(&str, &[&str])>,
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
        let (term_bin, term_args) = match terminal_override {
            Some((bin, flags)) => (
                bin.to_owned(),
                flags.iter().map(|s| (*s).to_owned()).collect(),
            ),
            None => detect_terminal_command().ok_or_else(|| {
                ServiceError::Launcher(
                    "no terminal emulator found in $TERMINAL or $PATH for Terminal=true entry"
                        .to_owned(),
                )
            })?,
        };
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
        .env_remove("WAYLAND_SOCKET");

    // Explicitly preserve display variables if present in the shell environment (Command inherits
    // the full environment by default; passing XDG_ACTIVATION_TOKEN focuses the launched surface).
    if let Some(token) = activation_token.filter(|t| !t.is_empty()) {
        cmd.env("XDG_ACTIVATION_TOKEN", token);
    }

    Ok(cmd)
}

/// Builds a detached [`Command`] for launching a [`DesktopApp`].
///
/// # Errors
/// Returns [`ServiceError::Launcher`] if the app's `Exec` command is empty or no terminal is
/// available for a `Terminal=true` app.
pub fn build_desktop_app_command(
    app: &DesktopApp,
    activation_token: Option<&str>,
    terminal_override: Option<(&str, &[&str])>,
) -> Result<Command, ServiceError> {
    build_exec_command(&app.exec, app.terminal, activation_token, terminal_override)
}

/// Builds a detached [`Command`] for opening a local file via `xdg-open`.
///
/// # Errors
/// Returns [`ServiceError::Launcher`] if `path` is empty.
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
        .env_remove("WAYLAND_SOCKET");
    if let Some(token) = activation_token.filter(|t| !t.is_empty()) {
        cmd.env("XDG_ACTIVATION_TOKEN", token);
    }
    Ok(cmd)
}

/// Spawns a desktop `Exec` command detached from the shell process, inheriting `WAYLAND_DISPLAY`
/// and `DISPLAY` cleanly.
///
/// # Errors
/// Returns [`ServiceError`] if `exec` is empty, no terminal is found for `terminal == true`, or
/// spawning fails.
pub fn spawn_exec(
    exec: &str,
    terminal: bool,
    activation_token: Option<&str>,
) -> Result<(), ServiceError> {
    let mut cmd = build_exec_command(exec, terminal, activation_token, None)?;
    let child = cmd.spawn().map_err(|source| ServiceError::Spawn {
        command: exec.trim().to_owned(),
        source,
    })?;
    track_spawned_child(child);
    Ok(())
}

/// Spawns a [`DesktopApp`] detached from the shell process, inheriting `WAYLAND_DISPLAY` and
/// `DISPLAY` cleanly.
///
/// # Errors
/// Returns [`ServiceError`] if the command is invalid or cannot be spawned.
pub fn spawn_desktop_app(
    app: &DesktopApp,
    activation_token: Option<&str>,
) -> Result<(), ServiceError> {
    spawn_exec(&app.exec, app.terminal, activation_token)
}

/// Opens a recently used local file or directory using `xdg-open`, inheriting `WAYLAND_DISPLAY`
/// and `DISPLAY` cleanly.
///
/// # Errors
/// Returns [`ServiceError`] if `path` does not exist or `xdg-open` cannot be spawned.
pub fn open_recent_file(path: &Path, activation_token: Option<&str>) -> Result<(), ServiceError> {
    open_recent_file_with_env(path, activation_token, None, None)
}

/// Opens a recently used local file or directory using `xdg-open` with explicit compositor display
/// environment overrides (`WAYLAND_DISPLAY` and `DISPLAY`).
///
/// # Errors
/// Returns [`ServiceError`] if `path` does not exist or `xdg-open` cannot be spawned.
pub fn open_recent_file_with_env(
    path: &Path,
    activation_token: Option<&str>,
    wayland_display: Option<&str>,
    xwayland_display: Option<&str>,
) -> Result<(), ServiceError> {
    if !path.exists() {
        return Err(ServiceError::Launcher(format!(
            "recent file does not exist: {}",
            path.display()
        )));
    }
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

fn build_command_line_with_env_inner(
    command: &str,
    terminal: bool,
    activation_token: Option<&str>,
    wayland_display: Option<&str>,
    xwayland_display: Option<&str>,
    terminal_override: Option<(&str, &[&str])>,
) -> Result<Command, ServiceError> {
    let clean_token = activation_token.map(str::trim).filter(|s| !s.is_empty());
    let mut cmd = build_exec_command(command, terminal, clean_token, terminal_override)?;
    if let Some(wd) = wayland_display.map(str::trim).filter(|s| !s.is_empty()) {
        cmd.env("WAYLAND_DISPLAY", wd);
    }
    if let Some(xd) = xwayland_display.map(str::trim).filter(|s| !s.is_empty()) {
        cmd.env("DISPLAY", xd);
    }
    Ok(cmd)
}

/// Builds a detached [`Command`] for an arbitrary command-runner command line with clean
/// compositor display environment hygiene (`WAYLAND_SOCKET` removed; non-empty `WAYLAND_DISPLAY`,
/// `DISPLAY`, and `XDG_ACTIVATION_TOKEN` injected).
///
/// The command line is tokenized directly via [`parse_exec_argv`] without an implicit shell
/// wrapper (`bash -c` / `sh -c`). When `terminal == true`, the parsed argv is wrapped inside
/// [`detect_terminal_command`].
///
/// # Errors
/// Returns [`ServiceError::Launcher`] if `command` tokenizes to an empty argv or blank program
/// name, or if `terminal == true` and no terminal emulator is available.
pub fn build_command_line_with_env(
    command: &str,
    terminal: bool,
    activation_token: Option<&str>,
    wayland_display: Option<&str>,
    xwayland_display: Option<&str>,
) -> Result<Command, ServiceError> {
    build_command_line_with_env_inner(
        command,
        terminal,
        activation_token,
        wayland_display,
        xwayland_display,
        None,
    )
}

/// Spawns an arbitrary command-runner command line detached from the shell process with clean
/// compositor display environment hygiene (`WAYLAND_SOCKET` removed; non-empty `WAYLAND_DISPLAY`,
/// `DISPLAY`, and `XDG_ACTIVATION_TOKEN` injected), process group isolation, and non-blocking
/// child reaping.
///
/// # Errors
/// Returns [`ServiceError::Launcher`] if `command` is empty or no terminal emulator is available
/// when `terminal == true`, or [`ServiceError::Spawn`] if spawning fails.
pub fn spawn_command_line_with_env(
    command: &str,
    terminal: bool,
    activation_token: Option<&str>,
    wayland_display: Option<&str>,
    xwayland_display: Option<&str>,
) -> Result<(), ServiceError> {
    let cmd = build_command_line_with_env(
        command,
        terminal,
        activation_token,
        wayland_display,
        xwayland_display,
    )?;
    spawn_detached_tracked(cmd, command.trim())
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

        let open_cmd = build_open_file_command(Path::new("/tmp/doc.pdf"), None).expect("open cmd");
        assert!(
            open_cmd
                .get_envs()
                .any(|(k, v)| k == OsStr::new("WAYLAND_SOCKET") && v.is_none()),
            "xdg-open must strip kylver-shell's private WAYLAND_SOCKET FD"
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
        assert!(build_exec_command("   ", false, None, None).is_err());
        assert!(build_exec_command(r#""""#, false, None, None).is_err());
        assert!(build_exec_command(r#"'' --flag"#, false, None, None).is_err());
    }

    #[test]
    fn resolves_terminal_env_wrapper_flags_by_basename() {
        assert_eq!(
            resolve_terminal_command_with_env(Some("/usr/bin/foot"), None),
            Some(("/usr/bin/foot".to_owned(), Vec::new()))
        );
        assert_eq!(
            resolve_terminal_command_with_env(Some("ghostty"), None),
            Some(("ghostty".to_owned(), vec!["-e".to_owned()]))
        );
        assert_eq!(
            resolve_terminal_command_with_env(Some("/usr/bin/kitty"), None),
            Some(("/usr/bin/kitty".to_owned(), vec!["--".to_owned()]))
        );
        assert_eq!(
            resolve_terminal_command_with_env(Some("wezterm"), None),
            Some((
                "wezterm".to_owned(),
                vec!["start".to_owned(), "--".to_owned()]
            ))
        );
        assert_eq!(
            resolve_terminal_command_with_env(Some("wezterm start"), None),
            Some((
                "wezterm".to_owned(),
                vec!["start".to_owned(), "--".to_owned()]
            ))
        );
        assert_eq!(
            resolve_terminal_command_with_env(Some("xdg-terminal-exec"), None),
            Some(("xdg-terminal-exec".to_owned(), Vec::new()))
        );
        assert_eq!(
            resolve_terminal_command_with_env(Some("/opt/my-term --title x"), None),
            Some((
                "/opt/my-term".to_owned(),
                vec!["--title".to_owned(), "x".to_owned(), "-e".to_owned()]
            ))
        );
        assert_eq!(
            resolve_terminal_command_with_env(Some("/opt/my-term --"), None),
            Some(("/opt/my-term".to_owned(), vec!["--".to_owned()]))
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
        assert!(cmd.get_envs().any(|(k, v)| {
            k == OsStr::new("WAYLAND_DISPLAY") && v == Some(OsStr::new("wayland-1"))
        }));
        assert!(
            cmd.get_envs()
                .any(|(k, v)| k == OsStr::new("DISPLAY") && v == Some(OsStr::new(":0")))
        );
        assert!(cmd.get_envs().any(|(k, v)| {
            k == OsStr::new("XDG_ACTIVATION_TOKEN") && v == Some(OsStr::new("act-tok-42"))
        }));

        // Blank/empty optional env values must not be injected.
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

        // Terminal-wrapped execution preserves parsed argv without shell injection.
        let term_cmd = build_command_line_with_env_inner(
            "htop -d 10",
            true,
            Some("tok-term"),
            Some("wayland-2"),
            None,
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

        // Reject empty and blank program names cleanly.
        assert!(build_command_line_with_env("", false, None, None, None).is_err());
        assert!(build_command_line_with_env("   \t ", false, None, None, None).is_err());
        assert!(build_command_line_with_env(r#""""#, false, None, None, None).is_err());
        assert!(build_command_line_with_env("'' --flag", false, None, None, None).is_err());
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
}
