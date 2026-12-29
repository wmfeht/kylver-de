// SPDX-License-Identifier: MIT

use std::{
    collections::HashSet,
    ffi::{OsStr, OsString},
    fs,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use kylver_core::{
    ResolvedTerminal, detect_terminal, detect_terminal_with_config, missing_terminal_message,
};
use kylver_tokens::paths::XdgEnv;
use tracing::{debug, error, info, warn};

use crate::{
    keyring::binary_exists_on_path,
    session::{KYLVER_DESKTOP_NAME, SessionEnv},
};

pub const MAX_AUTOSTART_DELAY: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutostartEntry {
    pub id: String,
    pub name: String,
    pub source_path: PathBuf,
    pub program: String,
    pub args: Vec<String>,
    pub working_dir: Option<PathBuf>,
    pub delay: Duration,
    pub terminal: bool,
}

#[must_use]
pub fn discover_autostart_entries(
    config_home: Option<&Path>,
    config_dirs: &[PathBuf],
    desktop_names: &[&str],
    path_env: Option<&OsStr>,
) -> Vec<AutostartEntry> {
    let search_dirs = autostart_dirs(config_home, config_dirs);
    let filter = EntryFilter {
        desktops: normalize_desktop_names(desktop_names),
        path_env,
    };
    let mut seen = HashSet::new();
    let mut entries: Vec<_> = search_dirs
        .into_iter()
        .flat_map(desktop_files)
        // Even an unreadable or hidden file shadows lower-priority entries.
        .filter(|(name, _)| seen.insert(name.clone()))
        .filter_map(|(name, path)| filter.read_entry(name, path))
        .collect();
    entries.sort_by(|a, b| a.id.cmp(&b.id));
    entries
}

fn autostart_dirs(config_home: Option<&Path>, config_dirs: &[PathBuf]) -> Vec<PathBuf> {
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

    search_dirs
}

fn desktop_files(dir: PathBuf) -> Vec<(OsString, PathBuf)> {
    let Ok(read_dir) = fs::read_dir(&dir) else {
        return Vec::new();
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

    desktop_files
}

struct EntryFilter<'a> {
    desktops: Vec<String>,
    path_env: Option<&'a OsStr>,
}

impl EntryFilter<'_> {
    fn read_entry(&self, file_name: OsString, path: PathBuf) -> Option<AutostartEntry> {
        let Ok(contents) = fs::read_to_string(&path) else {
            debug!(path = %path.display(), "skipping unreadable autostart desktop entry");
            return None;
        };

        let id = file_name.to_string_lossy().into_owned();
        DesktopEntry::parse(&contents).resolve(id, path, self)
    }
}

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

#[must_use]
pub fn parse_exec_line(exec: &str) -> Option<(String, Vec<String>)> {
    let raw_tokens = tokenize_exec(exec)?;
    let mut cleaned = Vec::with_capacity(raw_tokens.len());

    for token in raw_tokens {
        let (expanded, stripped_field_code) = strip_field_codes(&token.value);
        // Drop tokens that existed solely as field codes (e.g. `%U`, `"%f"`), while preserving
        // intentional empty quoted arguments (`""`) that contained no field codes.
        if expanded.is_empty() && !token.intentional_empty(stripped_field_code) {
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

#[derive(Debug, Default)]
struct ExecToken {
    value: String,
    was_quoted: bool,
}

impl ExecToken {
    fn intentional_empty(&self, stripped_field_code: bool) -> bool {
        !stripped_field_code && self.was_quoted
    }

    fn read_quoted(&mut self, chars: &mut std::str::Chars<'_>) -> Option<()> {
        self.was_quoted = true;
        loop {
            match chars.next()? {
                '"' => return Some(()),
                '\\' => {
                    let escaped = chars.next()?;
                    if !matches!(escaped, '"' | '`' | '$' | '\\') {
                        self.value.push('\\');
                    }
                    self.value.push(escaped);
                }
                other => self.value.push(other),
            }
        }
    }

    fn finish(&mut self, tokens: &mut Vec<Self>) {
        if self.was_quoted || !self.value.is_empty() {
            tokens.push(std::mem::take(self));
        }
    }
}

fn tokenize_exec(exec: &str) -> Option<Vec<ExecToken>> {
    let mut tokens = Vec::new();
    let mut current = ExecToken::default();
    let mut chars = exec.chars();

    while let Some(ch) = chars.next() {
        match ch {
            '"' => current.read_quoted(&mut chars)?,
            '\\' => current.value.push(chars.next().unwrap_or('\\')),
            c if c.is_ascii_whitespace() => current.finish(&mut tokens),
            other => current.value.push(other),
        }
    }
    current.finish(&mut tokens);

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

#[derive(Default)]
struct DesktopEntry<'a> {
    entry_type: Option<&'a str>,
    name: Option<&'a str>,
    exec: Option<&'a str>,
    try_exec: Option<&'a str>,
    working_dir: Option<&'a str>,
    hidden: bool,
    gnome_disabled: bool,
    only_show_in: Vec<&'a str>,
    not_show_in: Vec<&'a str>,
    delay: Duration,
    terminal: bool,
}

impl<'a> DesktopEntry<'a> {
    fn parse(contents: &'a str) -> Self {
        let mut in_desktop_entry = false;
        let mut entry = Self::default();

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
            entry.set_field(raw_key.trim(), raw_value.trim());
        }
        entry
    }

    fn set_field(&mut self, key: &str, value: &'a str) {
        match key {
            "Type" => self.entry_type = Some(value),
            "Name" => self.name = Some(value),
            "Exec" => self.exec = Some(value),
            "TryExec" => self.try_exec = Some(value),
            "Path" => self.working_dir = Some(value),
            "Hidden" => self.hidden = value.eq_ignore_ascii_case("true"),
            "X-GNOME-Autostart-enabled" => {
                self.gnome_disabled = value.eq_ignore_ascii_case("false");
            }
            "OnlyShowIn" => self.only_show_in = split_semicolon_list(value),
            "NotShowIn" => self.not_show_in = split_semicolon_list(value),
            "X-GNOME-Autostart-Delay" => self.delay = parse_clamped_delay(value),
            "Terminal" => self.terminal = value.eq_ignore_ascii_case("true"),
            _ => {}
        }
    }

    fn enabled(&self) -> bool {
        self.entry_type == Some("Application") && !self.hidden && !self.gnome_disabled
    }

    fn visible(&self, desktop_names: &[String]) -> bool {
        if !self.only_show_in.is_empty() && !matches_any_desktop(&self.only_show_in, desktop_names)
        {
            return false;
        }
        self.not_show_in.is_empty() || !matches_any_desktop(&self.not_show_in, desktop_names)
    }

    fn resolve(
        self,
        id: String,
        source_path: PathBuf,
        filter: &EntryFilter<'_>,
    ) -> Option<AutostartEntry> {
        if !self.enabled() || !self.visible(&filter.desktops) {
            return None;
        }

        if let Some(try_exec_cmd) = self.try_exec.filter(|s| !s.is_empty())
            && !binary_exists_on_path(try_exec_cmd, filter.path_env)
        {
            return None;
        }

        let (program, args) = parse_exec_line(self.exec?)?;
        let working_dir = self
            .working_dir
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        let display_name = self
            .name
            .filter(|s| !s.is_empty())
            .map_or_else(|| id.to_owned(), str::to_owned);

        Some(AutostartEntry {
            id,
            name: display_name,
            source_path,
            program,
            args,
            working_dir,
            delay: self.delay,
            terminal: self.terminal,
        })
    }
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

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AutostartLaunchReport {
    pub skipped_systemd: bool,
    pub launched_immediate: Vec<String>,
    pub scheduled_delayed: Vec<String>,
    pub failed: Vec<String>,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct AutostartRunner;

impl AutostartRunner {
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
        let configured_terminal = crate::stash::TerminalConfig::load_default().terminal;
        Self::launch_entries_with_hooks(
            entries,
            env,
            LaunchHooks {
                resolve_terminal: move || {
                    detect_terminal_with_config(configured_terminal.as_deref())
                },
                spawn_fn: spawn_detached_autostart_entry,
            },
        )
    }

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

        Self::launch_entries_with_hooks(
            entries,
            env,
            LaunchHooks {
                resolve_terminal: detect_terminal,
                spawn_fn,
            },
        )
    }

    fn launch_entries_with_hooks<T, F>(
        entries: Vec<AutostartEntry>,
        env: &SessionEnv,
        hooks: LaunchHooks<T, F>,
    ) -> AutostartLaunchReport
    where
        T: Fn() -> Option<ResolvedTerminal> + Send + Sync + 'static,
        F: Fn(&AutostartEntry, &SessionEnv) -> std::io::Result<()> + Send + Sync + 'static,
    {
        let mut report = AutostartLaunchReport::default();
        let mut delayed = Vec::new();

        for entry in entries {
            if entry.delay.is_zero() {
                match launch_single_entry(entry, env, &hooks) {
                    Ok(id) => report.launched_immediate.push(id),
                    Err(id) => report.failed.push(id),
                }
            } else {
                report.scheduled_delayed.push(entry.id.clone());
                delayed.push(entry);
            }
        }

        if !delayed.is_empty() {
            Self::schedule_delayed(delayed, env, hooks);
        }

        report
    }

    fn schedule_delayed<T, F>(
        mut delayed: Vec<AutostartEntry>,
        env: &SessionEnv,
        hooks: LaunchHooks<T, F>,
    ) where
        T: Fn() -> Option<ResolvedTerminal> + Send + Sync + 'static,
        F: Fn(&AutostartEntry, &SessionEnv) -> std::io::Result<()> + Send + Sync + 'static,
    {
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
                    let _ = launch_single_entry(entry, &env_clone, &hooks);
                }
            });
    }
}

struct LaunchHooks<T, F> {
    resolve_terminal: T,
    spawn_fn: F,
}

fn resolve_entry_for_launch(
    entry: &mut AutostartEntry,
    resolve_terminal: &impl Fn() -> Option<ResolvedTerminal>,
) -> std::io::Result<()> {
    if !entry.terminal {
        return Ok(());
    }
    let Some(term) = resolve_terminal() else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!(
                "no terminal emulator found for Terminal=true autostart entry `{}`. {}",
                entry.id,
                missing_terminal_message()
            ),
        ));
    };
    let mut argv = Vec::with_capacity(1 + entry.args.len());
    argv.push(std::mem::take(&mut entry.program));
    argv.append(&mut entry.args);
    entry.args = term.wrap_exec_args(&argv);
    entry.program = term.program;
    Ok(())
}

fn launch_single_entry<T, F>(
    mut entry: AutostartEntry,
    env: &SessionEnv,
    hooks: &LaunchHooks<T, F>,
) -> Result<String, String>
where
    T: Fn() -> Option<ResolvedTerminal>,
    F: Fn(&AutostartEntry, &SessionEnv) -> std::io::Result<()>,
{
    if let Err(err) = resolve_entry_for_launch(&mut entry, &hooks.resolve_terminal) {
        error!(
            id = %entry.id,
            program = %entry.program,
            error = %err,
            "skipping Terminal=true XDG autostart entry"
        );
        return Err(entry.id);
    }
    match (hooks.spawn_fn)(&entry, env) {
        Ok(()) => {
            info!(
                id = %entry.id,
                program = %entry.program,
                terminal = entry.terminal,
                delay_secs = entry.delay.as_secs(),
                "launched XDG autostart entry"
            );
            Ok(entry.id)
        }
        Err(err) => {
            warn!(
                id = %entry.id,
                program = %entry.program,
                error = %err,
                "failed to launch XDG autostart entry"
            );
            Err(entry.id)
        }
    }
}

fn build_detached_autostart_command(
    entry: &AutostartEntry,
    env: &SessionEnv,
) -> std::process::Command {
    let mut cmd = crate::rlimit::command(&entry.program);
    cmd.args(&entry.args).envs(env.as_map());
    crate::state::scrub_user_app_env(&mut cmd);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    if let Some(dir) = &entry.working_dir
        && dir.is_dir()
    {
        cmd.current_dir(dir);
    }

    cmd
}

fn spawn_detached_autostart_entry(entry: &AutostartEntry, env: &SessionEnv) -> std::io::Result<()> {
    let _child = build_detached_autostart_command(entry, env).spawn()?;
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
        AutostartEntry, AutostartRunner, LaunchHooks, MAX_AUTOSTART_DELAY,
        discover_autostart_entries, parse_exec_line, resolve_entry_for_launch,
    };
    use crate::session::SessionEnv;
    use kylver_core::configured_terminal;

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
        write_filtered_entries(&cfg, &non_exec);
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

    fn write_filtered_entries(cfg: &TempDir, non_exec: &Path) {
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
            terminal: false,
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
            terminal: false,
        };
        let sooner = AutostartEntry {
            id: "sooner.desktop".to_owned(),
            name: "Sooner".to_owned(),
            source_path: "/etc/xdg/autostart/sooner.desktop".into(),
            program: "/bin/true".to_owned(),
            args: Vec::new(),
            working_dir: None,
            delay: Duration::from_millis(10),
            terminal: false,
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

    #[test]
    fn parses_terminal_flag_from_desktop_entries() {
        let cfg = TempDir::new().expect("cfg");
        write_desktop(
            cfg.path(),
            "01-term-true.desktop",
            "[Desktop Entry]\nType=Application\nExec=btop --utf-force\nTerminal=true\n",
        );
        write_desktop(
            cfg.path(),
            "02-term-upper.desktop",
            "[Desktop Entry]\nType=Application\nExec=htop\nTerminal=TRUE\n",
        );
        write_desktop(
            cfg.path(),
            "03-term-false.desktop",
            "[Desktop Entry]\nType=Application\nExec=app\nTerminal=false\n",
        );
        write_desktop(
            cfg.path(),
            "04-term-omitted.desktop",
            "[Desktop Entry]\nType=Application\nExec=daemon\n",
        );

        let entries = discover_autostart_entries(Some(cfg.path()), &[], &["kylver"], None);
        assert_eq!(entries.len(), 4);
        assert!(entries[0].terminal);
        assert!(entries[1].terminal);
        assert!(!entries[2].terminal);
        assert!(!entries[3].terminal);
    }

    #[test]
    fn runner_wraps_terminal_entries_with_per_terminal_exec_flags() {
        let env = SessionEnv::for_compositor("wayland-0", None, "default", 24, []);
        let cases: &[(&str, &str, &[&str])] = &[
            ("alacritty", "alacritty", &["-e", "syncthing", "serve"]),
            ("foot", "foot", &["syncthing", "serve"]),
            ("kitty", "kitty", &["--", "syncthing", "serve"]),
            ("wezterm", "wezterm", &["start", "--", "syncthing", "serve"]),
        ];

        for &(spec, expected_bin, expected_args) in cases {
            let entry = AutostartEntry {
                id: "tui.desktop".to_owned(),
                name: "TUI".to_owned(),
                source_path: "/tmp/tui.desktop".into(),
                program: "syncthing".to_owned(),
                args: vec!["serve".to_owned()],
                working_dir: Some("/tmp".into()),
                delay: Duration::ZERO,
                terminal: true,
            };
            let captured = Arc::new(Mutex::new(
                Vec::<(String, Vec<String>, Option<String>)>::new(),
            ));
            let captured_clone = Arc::clone(&captured);
            let spec_owned = spec.to_owned();

            let report = AutostartRunner::launch_entries_with_hooks(
                vec![entry],
                &env,
                LaunchHooks {
                    resolve_terminal: move || configured_terminal(&spec_owned),
                    spawn_fn: move |item: &AutostartEntry, _: &SessionEnv| {
                        captured_clone.lock().expect("lock").push((
                            item.program.clone(),
                            item.args.clone(),
                            item.working_dir
                                .as_ref()
                                .map(|p| p.to_string_lossy().into_owned()),
                        ));
                        Ok(())
                    },
                },
            );

            assert_eq!(report.launched_immediate, vec!["tui.desktop"]);
            assert!(report.failed.is_empty());
            let expected_vec: Vec<String> = expected_args.iter().map(|s| (*s).to_owned()).collect();
            assert_eq!(
                *captured.lock().expect("lock"),
                vec![(
                    expected_bin.to_owned(),
                    expected_vec,
                    Some("/tmp".to_owned()),
                )],
                "terminal spec: {spec}"
            );
        }
    }

    #[test]
    fn runner_runs_gui_entries_directly_without_resolving_terminal() {
        let env = SessionEnv::for_compositor("wayland-0", None, "default", 24, []);
        let gui = AutostartEntry {
            id: "gui.desktop".to_owned(),
            name: "GUI".to_owned(),
            source_path: "/tmp/gui.desktop".into(),
            program: "/usr/bin/gui".to_owned(),
            args: vec!["--tray".to_owned()],
            working_dir: None,
            delay: Duration::ZERO,
            terminal: false,
        };
        let captured = Arc::new(Mutex::new(Vec::<(String, Vec<String>)>::new()));
        let captured_clone = Arc::clone(&captured);
        let report = AutostartRunner::launch_entries_with_hooks(
            vec![gui],
            &env,
            LaunchHooks {
                resolve_terminal: || panic!("terminal resolver must not run for Terminal=false"),
                spawn_fn: move |item: &AutostartEntry, _: &SessionEnv| {
                    captured_clone
                        .lock()
                        .expect("lock")
                        .push((item.program.clone(), item.args.clone()));
                    Ok(())
                },
            },
        );
        assert_eq!(report.launched_immediate, vec!["gui.desktop"]);
        assert!(report.failed.is_empty());
        assert_eq!(
            *captured.lock().expect("lock"),
            vec![("/usr/bin/gui".to_owned(), vec!["--tray".to_owned()])]
        );
    }

    #[test]
    fn runner_fails_clearly_without_spawning_when_no_terminal_is_available() {
        let env = SessionEnv::for_compositor("wayland-0", None, "default", 24, []);
        let entry = AutostartEntry {
            id: "missing-term.desktop".to_owned(),
            name: "Interactive Tool".to_owned(),
            source_path: "/tmp/missing-term.desktop".into(),
            program: "btop".to_owned(),
            args: vec!["--utf-force".to_owned()],
            working_dir: None,
            delay: Duration::ZERO,
            terminal: true,
        };

        let mut unresolved = entry.clone();
        let err = resolve_entry_for_launch(&mut unresolved, &|| None).expect_err("must fail");
        assert_eq!(err.kind(), std::io::ErrorKind::NotFound);
        let msg = err.to_string();
        assert!(msg.contains("missing-term.desktop"), "msg: {msg}");
        assert!(msg.contains("$TERMINAL"), "msg: {msg}");
        assert!(msg.contains("$KYLVER_DEV_TERMINAL"), "msg: {msg}");

        let spawned = Arc::new(Mutex::new(Vec::<String>::new()));
        let spawned_clone = Arc::clone(&spawned);
        let report = AutostartRunner::launch_entries_with_hooks(
            vec![entry],
            &env,
            LaunchHooks {
                resolve_terminal: || None,
                spawn_fn: move |item: &AutostartEntry, _: &SessionEnv| {
                    spawned_clone.lock().expect("lock").push(item.id.clone());
                    Ok(())
                },
            },
        );

        assert!(report.launched_immediate.is_empty());
        assert_eq!(report.failed, vec!["missing-term.desktop"]);
        assert!(spawned.lock().expect("lock").is_empty());
    }

    #[test]
    fn runner_resolves_terminal_from_shell_toml_general_terminal() {
        let dir = tempfile::tempdir().expect("tempdir");
        let shell_toml = dir.path().join("shell.toml");
        fs::write(
            &shell_toml,
            "[general]\nterminal = \"ghostty --title=Auto\"\n",
        )
        .expect("write shell.toml");
        let term_cfg =
            crate::stash::TerminalConfig::load_layered(std::slice::from_ref(&shell_toml));
        let env = SessionEnv::for_compositor("wayland-0", None, "default", 24, []);
        let entry = AutostartEntry {
            id: "btop.desktop".to_owned(),
            name: "btop".to_owned(),
            source_path: "/tmp/btop.desktop".into(),
            program: "btop".to_owned(),
            args: vec!["--utf-force".to_owned()],
            working_dir: None,
            delay: Duration::ZERO,
            terminal: true,
        };
        let captured = Arc::new(Mutex::new(Vec::<(String, Vec<String>)>::new()));
        let captured_clone = Arc::clone(&captured);
        let report = AutostartRunner::launch_entries_with_hooks(
            vec![entry],
            &env,
            LaunchHooks {
                resolve_terminal: move || term_cfg.resolve(),
                spawn_fn: move |item: &AutostartEntry, _: &SessionEnv| {
                    captured_clone
                        .lock()
                        .expect("lock")
                        .push((item.program.clone(), item.args.clone()));
                    Ok(())
                },
            },
        );
        assert_eq!(report.launched_immediate, vec!["btop.desktop"]);
        assert_eq!(
            *captured.lock().expect("lock"),
            vec![(
                "ghostty".to_owned(),
                vec![
                    "--title=Auto".to_owned(),
                    "-e".to_owned(),
                    "btop".to_owned(),
                    "--utf-force".to_owned(),
                ],
            )]
        );
    }

    #[test]
    fn detached_autostart_command_scrubs_nvidia_workaround_and_allocator_env() {
        let entry = AutostartEntry {
            id: "game.desktop".to_owned(),
            name: "Steam".to_owned(),
            source_path: "/tmp/game.desktop".into(),
            program: "steam".to_owned(),
            args: Vec::new(),
            working_dir: None,
            delay: Duration::ZERO,
            terminal: false,
        };
        let env = SessionEnv::from_pairs([
            ("WAYLAND_DISPLAY".to_owned(), "wayland-1".to_owned()),
            ("MALLOC_ARENA_MAX".to_owned(), "2".to_owned()),
            ("MALLOC_MMAP_THRESHOLD_".to_owned(), "131072".to_owned()),
            ("__GL_4718a5".to_owned(), "0".to_owned()),
        ]);
        let cmd = super::build_detached_autostart_command(&entry, &env);
        let envs: Vec<_> = cmd.get_envs().collect();
        for key in [
            "WAYLAND_SOCKET",
            "MALLOC_ARENA_MAX",
            "MALLOC_MMAP_THRESHOLD_",
            "__GL_4718a5",
        ] {
            assert!(
                envs.iter()
                    .any(|(k, v)| *k == std::ffi::OsStr::new(key) && v.is_none()),
                "autostart launch must strip {key}"
            );
        }
    }
}
