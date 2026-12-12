//! Native Rust Freedesktop XDG Autostart Specification (v0.5) discovery, filtering, and
//! non-blocking detached launcher for standalone (non-systemd) Kylver sessions.
//!
//! When `systemd --user` is managing `xdg-desktop-autostart.target`, [`AutostartRunner`] skips
//! launching so autostart applications are never double-spawned.

use std::{
    collections::HashSet,
    ffi::{OsStr, OsString},
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

use kylver_tokens::paths::XdgEnv;
use tracing::{debug, info, warn};

use crate::{
    keyring::binary_exists_on_path,
    session::{KYLVER_DESKTOP_NAME, SessionEnv},
};

/// Upper bound enforced on `X-GNOME-Autostart-Delay` (`30 s`).
pub const MAX_AUTOSTART_DELAY: Duration = Duration::from_secs(30);

/// Validated XDG autostart `.desktop` entry ready for execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutostartEntry {
    /// Desktop filename (e.g. `"nm-applet.desktop"`), uniquely identifying the entry for shadowing.
    pub id: String,
    /// Display name from `Name=` (falling back to [`Self::id`] if omitted).
    pub name: String,
    /// Full path of the winning `.desktop` file.
    pub source_path: PathBuf,
    /// Executable program parsed from `Exec=`.
    pub program: String,
    /// Parsed `Exec=` arguments with Desktop Entry field codes stripped and `%%` unescaped.
    pub args: Vec<String>,
    /// Optional working directory from `Path=`.
    pub working_dir: Option<PathBuf>,
    /// Startup delay from `X-GNOME-Autostart-Delay` clamped to `0..=30s`.
    pub delay: Duration,
}

/// Discovers and filters XDG autostart entries per the Freedesktop Autostart Specification v0.5.
///
/// Directories are scanned in descending precedence: `$XDG_CONFIG_HOME/autostart` first, followed
/// by `<dir>/autostart` for each directory in `config_dirs`. The first `.desktop` file seen for a
/// given filename completely shadows any lower-priority file with the same name — even when the
/// shadowing user entry sets `Hidden=true` or `X-GNOME-Autostart-enabled=false` to disable a
/// system entry.
#[must_use]
pub fn discover_autostart_entries(
    config_home: Option<&Path>,
    config_dirs: &[PathBuf],
    desktop_names: &[&str],
    path_env: Option<&OsStr>,
) -> Vec<AutostartEntry> {
    let mut search_dirs = Vec::with_capacity(1 + config_dirs.len());
    if let Some(home) = config_home.filter(|p| !p.as_os_str().is_empty()) {
        search_dirs.push(home.join("autostart"));
    }
    for dir in config_dirs {
        if !dir.as_os_str().is_empty() {
            let candidate = dir.join("autostart");
            if !search_dirs.contains(&candidate) {
                search_dirs.push(candidate);
            }
        }
    }

    let normalized_desktops = normalize_desktop_names(desktop_names);
    let mut seen_filenames: HashSet<OsString> = HashSet::new();
    let mut entries = Vec::new();

    for dir in search_dirs {
        let Ok(read_dir) = fs::read_dir(&dir) else {
            continue;
        };

        let mut desktop_files: Vec<(OsString, PathBuf)> = read_dir
            .filter_map(Result::ok)
            .filter_map(|item| {
                let file_name = item.file_name();
                let path = item.path();
                let is_desktop = path
                    .extension()
                    .and_then(OsStr::to_str)
                    .is_some_and(|ext| ext == "desktop");
                if is_desktop && path.is_file() {
                    Some((file_name, path))
                } else {
                    None
                }
            })
            .collect();

        desktop_files.sort_by(|a, b| a.0.cmp(&b.0));

        for (file_name, path) in desktop_files {
            // Higher-priority file completely shadows any lower-priority file of the same name,
            // regardless of whether the higher-priority file is hidden or filtered out.
            if !seen_filenames.insert(file_name.clone()) {
                continue;
            }

            let Ok(contents) = fs::read_to_string(&path) else {
                debug!(path = %path.display(), "skipping unreadable autostart desktop entry");
                continue;
            };

            let id = file_name.to_string_lossy().into_owned();
            if let Some(entry) =
                parse_desktop_entry(&id, &path, &contents, &normalized_desktops, path_env)
            {
                entries.push(entry);
            }
        }
    }

    entries.sort_by(|a, b| a.id.cmp(&b.id));
    entries
}

/// Discovers XDG autostart entries using the current process's [`XdgEnv`] and `$PATH`.
#[must_use]
pub fn discover_autostart_entries_from_env() -> Vec<AutostartEntry> {
    let xdg = XdgEnv::from_env();
    let config_home = xdg.config_home();
    let config_dirs = xdg.config_dirs();
    let path_env = std::env::var_os("PATH");
    discover_autostart_entries(
        config_home.as_deref(),
        &config_dirs,
        &[KYLVER_DESKTOP_NAME],
        path_env.as_deref(),
    )
}

/// Parses a Desktop Entry `Exec=` value into `(program, args)` per the Freedesktop Desktop Entry
/// Specification.
///
/// Supports double-quoted arguments with `\"`, `` \` ``, `\$`, and `\\` unescaping, strips
/// Desktop Entry field codes (`%f`, `%F`, `%u`, `%U`, `%d`, `%D`, `%n`, `%N`, `%i`, `%c`, `%k`,
/// `%v`, `%m`), and unescapes `%%` to literal `%`. Returns `None` if the line is empty, contains
/// an unterminated quote, or yields no executable program after stripping field codes.
#[must_use]
pub fn parse_exec_line(exec: &str) -> Option<(String, Vec<String>)> {
    let raw_tokens = tokenize_exec(exec)?;
    let mut cleaned = Vec::with_capacity(raw_tokens.len());

    for token in raw_tokens {
        let (expanded, stripped_field_code) = strip_field_codes(&token.value);
        // Drop tokens that existed solely as field codes (e.g. `%U`, `"%f"`), while preserving
        // intentional empty quoted arguments (`""`) that contained no field codes.
        if expanded.is_empty() && (stripped_field_code || !token.was_quoted) {
            continue;
        }
        cleaned.push(expanded);
    }

    let mut iter = cleaned.into_iter();
    let program = iter.next()?;
    if program.is_empty() {
        return None;
    }
    Some((program, iter.collect()))
}

#[derive(Debug)]
struct ExecToken {
    value: String,
    was_quoted: bool,
}

fn tokenize_exec(exec: &str) -> Option<Vec<ExecToken>> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut has_token = false;
    let mut was_quoted = false;
    let mut chars = exec.chars().peekable();

    while let Some(ch) = chars.next() {
        if in_quotes {
            match ch {
                '"' => {
                    in_quotes = false;
                }
                '\\' => {
                    let escaped = chars.next()?;
                    match escaped {
                        '"' | '`' | '$' | '\\' => current.push(escaped),
                        other => {
                            current.push('\\');
                            current.push(other);
                        }
                    }
                }
                other => current.push(other),
            }
        } else {
            match ch {
                '"' => {
                    in_quotes = true;
                    has_token = true;
                    was_quoted = true;
                }
                '\\' => {
                    has_token = true;
                    if let Some(escaped) = chars.next() {
                        current.push(escaped);
                    } else {
                        current.push('\\');
                    }
                }
                c if c.is_ascii_whitespace() => {
                    if has_token {
                        tokens.push(ExecToken {
                            value: std::mem::take(&mut current),
                            was_quoted,
                        });
                        has_token = false;
                        was_quoted = false;
                    }
                }
                other => {
                    has_token = true;
                    current.push(other);
                }
            }
        }
    }

    if in_quotes {
        return None;
    }

    if has_token {
        tokens.push(ExecToken {
            value: current,
            was_quoted,
        });
    }

    Some(tokens)
}

fn strip_field_codes(token: &str) -> (String, bool) {
    let mut out = String::with_capacity(token.len());
    let mut stripped_any = false;
    let mut chars = token.chars().peekable();

    while let Some(ch) = chars.next() {
        if ch == '%' {
            match chars.peek().copied() {
                Some('%') => {
                    let _ = chars.next();
                    out.push('%');
                }
                Some(
                    'f' | 'F' | 'u' | 'U' | 'd' | 'D' | 'n' | 'N' | 'i' | 'c' | 'k' | 'v' | 'm',
                ) => {
                    let _ = chars.next();
                    stripped_any = true;
                }
                _ => out.push('%'),
            }
        } else {
            out.push(ch);
        }
    }

    (out, stripped_any)
}

fn parse_desktop_entry(
    id: &str,
    source_path: &Path,
    contents: &str,
    desktop_names: &[String],
    path_env: Option<&OsStr>,
) -> Option<AutostartEntry> {
    let mut in_desktop_entry = false;
    let mut entry_type: Option<&str> = None;
    let mut name: Option<&str> = None;
    let mut exec_raw: Option<&str> = None;
    let mut try_exec: Option<&str> = None;
    let mut working_dir: Option<&str> = None;
    let mut hidden = false;
    let mut gnome_enabled = true;
    let mut only_show_in: Vec<&str> = Vec::new();
    let mut not_show_in: Vec<&str> = Vec::new();
    let mut delay = Duration::ZERO;

    for raw_line in contents.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_desktop_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_desktop_entry {
            continue;
        }
        let Some((raw_key, raw_value)) = line.split_once('=') else {
            continue;
        };
        let key = raw_key.trim();
        let value = raw_value.trim();

        match key {
            "Type" => entry_type = Some(value),
            "Name" => name = Some(value),
            "Exec" => exec_raw = Some(value),
            "TryExec" => try_exec = Some(value),
            "Path" => working_dir = Some(value),
            "Hidden" => hidden = value.eq_ignore_ascii_case("true"),
            "X-GNOME-Autostart-enabled" => {
                gnome_enabled = !value.eq_ignore_ascii_case("false");
            }
            "OnlyShowIn" => only_show_in = split_semicolon_list(value),
            "NotShowIn" => not_show_in = split_semicolon_list(value),
            "X-GNOME-Autostart-Delay" => delay = parse_clamped_delay(value),
            _ => {}
        }
    }

    if entry_type != Some("Application") || hidden || !gnome_enabled {
        return None;
    }

    if !only_show_in.is_empty() && !matches_any_desktop(&only_show_in, desktop_names) {
        return None;
    }

    if !not_show_in.is_empty() && matches_any_desktop(&not_show_in, desktop_names) {
        return None;
    }

    if let Some(try_exec_cmd) = try_exec.filter(|s| !s.is_empty())
        && !binary_exists_on_path(try_exec_cmd, path_env)
    {
        return None;
    }

    let (program, args) = parse_exec_line(exec_raw?)?;
    let working_dir = working_dir.filter(|s| !s.is_empty()).map(PathBuf::from);
    let display_name = name
        .filter(|s| !s.is_empty())
        .map_or_else(|| id.to_owned(), str::to_owned);

    Some(AutostartEntry {
        id: id.to_owned(),
        name: display_name,
        source_path: source_path.to_path_buf(),
        program,
        args,
        working_dir,
        delay,
    })
}

fn split_semicolon_list(raw: &str) -> Vec<&str> {
    raw.split(';')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .collect()
}

fn normalize_desktop_names(desktop_names: &[&str]) -> Vec<String> {
    desktop_names
        .iter()
        .flat_map(|item| item.split(':'))
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(str::to_owned)
        .collect()
}

fn matches_any_desktop(list: &[&str], desktop_names: &[String]) -> bool {
    list.iter()
        .any(|listed| desktop_names.iter().any(|d| listed.eq_ignore_ascii_case(d)))
}

fn parse_clamped_delay(raw: &str) -> Duration {
    let max_secs = MAX_AUTOSTART_DELAY.as_secs();
    if let Ok(secs) = raw.parse::<i64>() {
        let clamped =
            u64::try_from(secs.clamp(0, i64::try_from(max_secs).unwrap_or(30))).unwrap_or(0);
        return Duration::from_secs(clamped);
    }
    if let Ok(secs_f) = raw.parse::<f64>()
        && secs_f.is_finite()
    {
        return Duration::from_secs_f64(secs_f.clamp(0.0, max_secs as f64));
    }
    Duration::ZERO
}

/// Summary returned by [`AutostartRunner`] launch operations.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AutostartLaunchReport {
    /// `true` when launch was suppressed because `xdg-desktop-autostart.target` is active.
    pub skipped_systemd: bool,
    /// Entry IDs launched immediately (`delay == 0`).
    pub launched_immediate: Vec<String>,
    /// Entry IDs scheduled for non-blocking delayed launch (`delay > 0`).
    pub scheduled_delayed: Vec<String>,
    /// Entry IDs whose immediate launch returned an I/O error.
    pub failed: Vec<String>,
}

/// Executes XDG autostart entries in standalone (non-systemd) Kylver sessions.
#[derive(Debug, Clone, Copy, Default)]
pub struct AutostartRunner;

impl AutostartRunner {
    /// Launches discovered XDG autostart entries unless `systemd_autostart_active` is `true`.
    ///
    /// When `systemd_autostart_active` is `true`, returns immediately with
    /// `report.skipped_systemd = true` so `xdg-desktop-autostart.target` remains the sole owner
    /// of autostart applications (preventing duplicate tray applets and agents).
    pub fn launch_if_not_systemd_managed(
        env: &SessionEnv,
        systemd_autostart_active: bool,
    ) -> AutostartLaunchReport {
        if systemd_autostart_active {
            info!("xdg-desktop-autostart.target is active; skipping native XDG autostart runner");
            return AutostartLaunchReport {
                skipped_systemd: true,
                ..AutostartLaunchReport::default()
            };
        }

        let entries = discover_autostart_entries_from_env();
        Self::launch_entries_if_not_systemd_managed(
            entries,
            env,
            false,
            spawn_detached_autostart_entry,
        )
    }

    /// Injectable launcher implementation backing [`Self::launch_if_not_systemd_managed`],
    /// allowing hermetic tests to verify suppression, immediate spawns, and delayed scheduling.
    pub fn launch_entries_if_not_systemd_managed<F>(
        entries: Vec<AutostartEntry>,
        env: &SessionEnv,
        systemd_autostart_active: bool,
        spawn_fn: F,
    ) -> AutostartLaunchReport
    where
        F: Fn(&AutostartEntry, &SessionEnv) -> std::io::Result<()> + Send + Sync + 'static,
    {
        if systemd_autostart_active {
            return AutostartLaunchReport {
                skipped_systemd: true,
                ..AutostartLaunchReport::default()
            };
        }

        let mut report = AutostartLaunchReport::default();
        let mut delayed = Vec::new();

        for entry in entries {
            if entry.delay.is_zero() {
                match spawn_fn(&entry, env) {
                    Ok(()) => {
                        info!(id = %entry.id, program = %entry.program, "launched XDG autostart entry");
                        report.launched_immediate.push(entry.id);
                    }
                    Err(err) => {
                        warn!(
                            id = %entry.id,
                            program = %entry.program,
                            error = %err,
                            "failed to launch XDG autostart entry"
                        );
                        report.failed.push(entry.id);
                    }
                }
            } else {
                report.scheduled_delayed.push(entry.id.clone());
                delayed.push(entry);
            }
        }

        if !delayed.is_empty() {
            delayed.sort_by_key(|entry| entry.delay);
            let env_clone = env.clone();
            let _ = std::thread::Builder::new()
                .name("kylver-autostart-delay".to_owned())
                .spawn(move || {
                    let mut elapsed = Duration::ZERO;
                    for entry in delayed {
                        if let Some(remaining) = entry.delay.checked_sub(elapsed)
                            && !remaining.is_zero()
                        {
                            std::thread::sleep(remaining);
                            elapsed = entry.delay;
                        }
                        match spawn_fn(&entry, &env_clone) {
                            Ok(()) => {
                                info!(
                                    id = %entry.id,
                                    program = %entry.program,
                                    delay_secs = entry.delay.as_secs(),
                                    "launched delayed XDG autostart entry"
                                );
                            }
                            Err(err) => {
                                warn!(
                                    id = %entry.id,
                                    program = %entry.program,
                                    error = %err,
                                    "failed to launch delayed XDG autostart entry"
                                );
                            }
                        }
                    }
                });
        }

        report
    }
}

fn spawn_detached_autostart_entry(entry: &AutostartEntry, env: &SessionEnv) -> std::io::Result<()> {
    let mut cmd = Command::new(&entry.program);
    cmd.args(&entry.args)
        .envs(env.as_map())
        .env_remove("WAYLAND_SOCKET")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    if let Some(dir) = &entry.working_dir
        && dir.is_dir()
    {
        cmd.current_dir(dir);
    }

    let _child = cmd.spawn()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        os::unix::fs::PermissionsExt,
        path::Path,
        sync::{Arc, Mutex},
        time::Duration,
    };

    use tempfile::TempDir;

    use super::{
        AutostartEntry, AutostartRunner, MAX_AUTOSTART_DELAY, discover_autostart_entries,
        parse_exec_line,
    };
    use crate::session::SessionEnv;

    fn write_desktop(dir: &Path, filename: &str, body: &str) {
        let autostart_dir = dir.join("autostart");
        fs::create_dir_all(&autostart_dir).expect("create autostart dir");
        fs::write(autostart_dir.join(filename), body).expect("write desktop file");
    }

    fn write_executable(dir: &Path, name: &str) -> std::path::PathBuf {
        let path = dir.join(name);
        fs::write(&path, "#!/bin/sh\nexit 0\n").expect("write executable");
        let mut perms = fs::metadata(&path).expect("stat executable").permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&path, perms).expect("chmod executable");
        path
    }

    #[test]
    fn user_hidden_entry_completely_shadows_system_entry() {
        let user_cfg = TempDir::new().expect("user cfg");
        let sys_cfg = TempDir::new().expect("sys cfg");

        write_desktop(
            sys_cfg.path(),
            "applet.desktop",
            "[Desktop Entry]\nType=Application\nName=System Applet\nExec=/usr/bin/applet\n",
        );
        write_desktop(
            sys_cfg.path(),
            "keep.desktop",
            "[Desktop Entry]\nType=Application\nName=Keep Me\nExec=/usr/bin/keep\n",
        );
        write_desktop(
            user_cfg.path(),
            "applet.desktop",
            "[Desktop Entry]\nType=Application\nHidden=true\nExec=/usr/bin/applet\n",
        );

        let entries = discover_autostart_entries(
            Some(user_cfg.path()),
            &[sys_cfg.path().to_path_buf()],
            &["kylver"],
            None,
        );

        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].id, "keep.desktop");
        assert_eq!(entries[0].program, "/usr/bin/keep");
    }

    #[test]
    fn filters_type_gnome_enabled_show_in_try_exec_and_delay_clamping() {
        let cfg = TempDir::new().expect("cfg");
        let bin_dir = TempDir::new().expect("bin");
        let real_bin = write_executable(bin_dir.path(), "present-tool");
        let non_exec = bin_dir.path().join("not-exec");
        fs::write(&non_exec, "plain text").expect("write non-exec");

        write_desktop(
            cfg.path(),
            "01-valid.desktop",
            &format!(
                "[Desktop Entry]\n\
                 Type=Application\n\
                 Name=Valid App\n\
                 TryExec=present-tool\n\
                 Exec={} --tray %U\n\
                 Path=/tmp\n\
                 X-GNOME-Autostart-Delay=99\n\
                 OnlyShowIn=GNOME;kylver;\n",
                real_bin.display()
            ),
        );
        write_desktop(
            cfg.path(),
            "02-disabled-gnome.desktop",
            "[Desktop Entry]\nType=Application\nExec=/bin/true\nX-GNOME-Autostart-enabled=false\n",
        );
        write_desktop(
            cfg.path(),
            "03-not-app.desktop",
            "[Desktop Entry]\nType=Link\nExec=/bin/true\n",
        );
        write_desktop(
            cfg.path(),
            "04-only-kde.desktop",
            "[Desktop Entry]\nType=Application\nExec=/bin/true\nOnlyShowIn=KDE;\n",
        );
        write_desktop(
            cfg.path(),
            "05-not-kylver.desktop",
            "[Desktop Entry]\nType=Application\nExec=/bin/true\nNotShowIn=KDE;Kylver;\n",
        );
        write_desktop(
            cfg.path(),
            "06-missing-tryexec.desktop",
            "[Desktop Entry]\nType=Application\nTryExec=definitely-missing-bin\nExec=/bin/true\n",
        );
        write_desktop(
            cfg.path(),
            "07-nonexec-tryexec.desktop",
            &format!(
                "[Desktop Entry]\nType=Application\nTryExec={}\nExec=/bin/true\n",
                non_exec.display()
            ),
        );
        write_desktop(
            cfg.path(),
            "08-negative-delay.desktop",
            "[Desktop Entry]\nType=Application\nExec=/bin/true\nX-GNOME-Autostart-Delay=-5\n",
        );

        let entries = discover_autostart_entries(
            Some(cfg.path()),
            &[],
            &["kylver"],
            Some(bin_dir.path().as_os_str()),
        );

        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].id, "01-valid.desktop");
        assert_eq!(entries[0].name, "Valid App");
        assert_eq!(entries[0].program, real_bin.to_string_lossy());
        assert_eq!(entries[0].args, vec!["--tray"]);
        assert_eq!(entries[0].working_dir.as_deref(), Some(Path::new("/tmp")));
        assert_eq!(entries[0].delay, MAX_AUTOSTART_DELAY);

        assert_eq!(entries[1].id, "08-negative-delay.desktop");
        assert_eq!(entries[1].delay, Duration::ZERO);
    }

    #[test]
    fn parse_exec_line_handles_quoting_escapes_and_field_codes() {
        let parsed = parse_exec_line(
            r#""/opt/My App/bin/launcher" --label "100%% ready" --msg "say \"hi\"" %f %F %u %U %d %D %n %N %i %c %k %v %m"#,
        )
        .expect("parse complex Exec=");
        assert_eq!(parsed.0, "/opt/My App/bin/launcher");
        assert_eq!(
            parsed.1,
            vec!["--label", "100% ready", "--msg", r#"say "hi""#]
        );

        assert_eq!(
            parse_exec_line("app --pct=50%% --icon %i"),
            Some((
                "app".to_owned(),
                vec!["--pct=50%".to_owned(), "--icon".to_owned()]
            ))
        );
        assert_eq!(parse_exec_line("%U"), None);
        assert_eq!(parse_exec_line(r#""unterminated"#), None);
    }

    #[test]
    fn runner_suppresses_launch_when_systemd_autostart_is_active() {
        let env = SessionEnv::for_compositor("wayland-0", None, "default", 24, []);
        let entry = AutostartEntry {
            id: "demo.desktop".to_owned(),
            name: "Demo".to_owned(),
            source_path: "/etc/xdg/autostart/demo.desktop".into(),
            program: "/bin/true".to_owned(),
            args: Vec::new(),
            working_dir: None,
            delay: Duration::ZERO,
        };
        let spawned = Arc::new(Mutex::new(Vec::<String>::new()));
        let spawned_clone = Arc::clone(&spawned);

        let report = AutostartRunner::launch_entries_if_not_systemd_managed(
            vec![entry.clone()],
            &env,
            true,
            move |item, _| {
                spawned_clone.lock().expect("lock").push(item.id.clone());
                Ok(())
            },
        );
        assert!(report.skipped_systemd);
        assert!(report.launched_immediate.is_empty());
        assert!(spawned.lock().expect("lock").is_empty());

        let spawned_clone = Arc::clone(&spawned);
        let report = AutostartRunner::launch_entries_if_not_systemd_managed(
            vec![entry],
            &env,
            false,
            move |item, passed_env| {
                assert_eq!(passed_env.get("WAYLAND_DISPLAY"), Some("wayland-0"));
                spawned_clone.lock().expect("lock").push(item.id.clone());
                Ok(())
            },
        );
        assert!(!report.skipped_systemd);
        assert_eq!(report.launched_immediate, vec!["demo.desktop"]);
        assert_eq!(*spawned.lock().expect("lock"), vec!["demo.desktop"]);
    }

    #[test]
    fn runner_schedules_delayed_entries_in_ascending_delay_order() {
        let env = SessionEnv::for_compositor("wayland-0", None, "default", 24, []);
        let later = AutostartEntry {
            id: "later.desktop".to_owned(),
            name: "Later".to_owned(),
            source_path: "/etc/xdg/autostart/later.desktop".into(),
            program: "/bin/true".to_owned(),
            args: Vec::new(),
            working_dir: None,
            delay: Duration::from_millis(40),
        };
        let sooner = AutostartEntry {
            id: "sooner.desktop".to_owned(),
            name: "Sooner".to_owned(),
            source_path: "/etc/xdg/autostart/sooner.desktop".into(),
            program: "/bin/true".to_owned(),
            args: Vec::new(),
            working_dir: None,
            delay: Duration::from_millis(10),
        };

        let spawned = Arc::new(Mutex::new(Vec::<String>::new()));
        let spawned_clone = Arc::clone(&spawned);
        let report = AutostartRunner::launch_entries_if_not_systemd_managed(
            vec![later, sooner],
            &env,
            false,
            move |item, _| {
                spawned_clone.lock().expect("lock").push(item.id.clone());
                Ok(())
            },
        );

        assert!(!report.skipped_systemd);
        assert!(report.launched_immediate.is_empty());
        assert_eq!(
            report.scheduled_delayed,
            vec!["later.desktop", "sooner.desktop"]
        );

        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while spawned.lock().expect("lock").len() < 2 && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            *spawned.lock().expect("lock"),
            vec!["sooner.desktop", "later.desktop"]
        );
    }
}
