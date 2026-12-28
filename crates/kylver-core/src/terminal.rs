// SPDX-License-Identifier: MIT

use std::ffi::OsStr;
use std::path::Path;

pub const KYLVER_DEV_TERMINAL_ENV: &str = "KYLVER_DEV_TERMINAL";
pub const TERMINAL_ENV: &str = "TERMINAL";

pub const FALLBACK_TERMINALS: &[(&str, &[&str])] = &[
    ("foot", &[]),
    ("ghostty", &["-e"]),
    ("kitty", &["--"]),
    ("alacritty", &["-e"]),
    ("wezterm", &["start", "--"]),
    ("xdg-terminal-exec", &[]),
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedTerminal {
    pub program: String,
    pub launch_args: Vec<String>,
    pub exec_args: Vec<String>,
}

impl ResolvedTerminal {
    #[must_use]
    pub fn into_exec_command(self) -> (String, Vec<String>) {
        (self.program, self.exec_args)
    }

    #[must_use]
    pub fn wrap_exec_args(&self, argv: &[String]) -> Vec<String> {
        let mut wrapped = Vec::with_capacity(self.exec_args.len() + argv.len());
        wrapped.extend(self.exec_args.iter().cloned());
        wrapped.extend(argv.iter().cloned());
        wrapped
    }
}

#[must_use]
pub fn parse_exec_argv(exec: &str) -> Vec<String> {
    let mut argv = Vec::new();
    // An empty quoted argument is distinct from no argument.
    let mut current: Option<String> = None;
    let mut chars = exec.chars().peekable();

    while let Some(ch) = chars.next() {
        match ch {
            '\'' => {
                current
                    .get_or_insert_default()
                    .extend(chars.by_ref().take_while(|&c| c != '\''));
            }
            '"' => read_double_quoted(&mut chars, current.get_or_insert_default()),
            '\\' => {
                if let Some(next) = chars.next() {
                    current.get_or_insert_default().push(next);
                }
            }
            c if c.is_whitespace() => argv.extend(current.take()),
            _ => current.get_or_insert_default().push(ch),
        }
    }

    argv.extend(current);
    argv
}

fn read_double_quoted(chars: &mut std::iter::Peekable<std::str::Chars<'_>>, arg: &mut String) {
    while let Some(ch) = chars.next() {
        match ch {
            '"' => break,
            '\\' => arg.push(
                chars
                    .next_if(|c| matches!(c, '"' | '\\' | '$' | '`'))
                    .unwrap_or('\\'),
            ),
            _ => arg.push(ch),
        }
    }
}

#[must_use]
pub fn default_terminal_exec_flags(program: &str) -> &'static [&'static str] {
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

#[must_use]
pub fn configured_terminal(value: &str) -> Option<ResolvedTerminal> {
    let mut parts = parse_exec_argv(value).into_iter();
    let program = parts.next().filter(|p| !p.trim().is_empty())?;
    let mut exec_args: Vec<_> = parts.collect();
    let mut launch_args = exec_args.clone();
    if matches!(launch_args.last().map(String::as_str), Some("-e" | "--")) {
        launch_args.pop();
    }
    if !exec_args.iter().any(|a| a == "-e" || a == "--") {
        let flags = default_terminal_exec_flags(&program);
        if flags == ["start", "--"] && exec_args.iter().any(|a| a == "start") {
            exec_args.push("--".to_owned());
        } else {
            exec_args.extend(flags.iter().map(|flag| (*flag).to_owned()));
        }
    }
    Some(ResolvedTerminal {
        program,
        launch_args,
        exec_args,
    })
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn detect_terminal_on_path(path_var: Option<&OsStr>) -> Option<ResolvedTerminal> {
    let path_var = path_var?;
    for &(bin, flags) in FALLBACK_TERMINALS {
        if std::env::split_paths(path_var)
            .filter(|dir| !dir.as_os_str().is_empty())
            .any(|dir| is_executable_file(&dir.join(bin)))
        {
            return Some(ResolvedTerminal {
                program: bin.to_owned(),
                launch_args: Vec::new(),
                exec_args: flags.iter().map(|s| (*s).to_owned()).collect(),
            });
        }
    }
    None
}

#[must_use]
pub fn resolve_terminal_with_config_and_env(
    dev_terminal_env: Option<&str>,
    configured_terminal_spec: Option<&str>,
    terminal_env: Option<&str>,
    path_var: Option<&OsStr>,
) -> Option<ResolvedTerminal> {
    if let Some(terminal) = dev_terminal_env.and_then(configured_terminal) {
        return Some(terminal);
    }
    if let Some(terminal) = configured_terminal_spec.and_then(configured_terminal) {
        return Some(terminal);
    }
    if let Some(terminal) = terminal_env.and_then(configured_terminal) {
        return Some(terminal);
    }
    detect_terminal_on_path(path_var)
}

#[must_use]
pub fn resolve_terminal_with_env(
    dev_terminal_env: Option<&str>,
    terminal_env: Option<&str>,
    path_var: Option<&OsStr>,
) -> Option<ResolvedTerminal> {
    resolve_terminal_with_config_and_env(dev_terminal_env, None, terminal_env, path_var)
}

#[must_use]
pub fn resolve_terminal_spec_with_config_and_env(
    dev_terminal_env: Option<&str>,
    configured_terminal_spec: Option<&str>,
    terminal_env: Option<&str>,
    path_var: Option<&OsStr>,
) -> String {
    for raw in [dev_terminal_env, configured_terminal_spec, terminal_env]
        .into_iter()
        .flatten()
    {
        if configured_terminal(raw).is_some() {
            return raw.trim().to_owned();
        }
    }
    detect_terminal_on_path(path_var)
        .map(|term| term.program)
        .unwrap_or_default()
}

#[must_use]
pub fn resolve_terminal_spec_with_env(
    dev_terminal_env: Option<&str>,
    terminal_env: Option<&str>,
    path_var: Option<&OsStr>,
) -> String {
    resolve_terminal_spec_with_config_and_env(dev_terminal_env, None, terminal_env, path_var)
}

fn with_terminal_env<T>(f: impl FnOnce(Option<&str>, Option<&str>, Option<&OsStr>) -> T) -> T {
    let dev_terminal = std::env::var(KYLVER_DEV_TERMINAL_ENV).ok();
    let terminal_env = std::env::var(TERMINAL_ENV).ok();
    let path_var = std::env::var_os("PATH");
    f(
        dev_terminal.as_deref(),
        terminal_env.as_deref(),
        path_var.as_deref(),
    )
}

#[must_use]
pub fn detect_terminal() -> Option<ResolvedTerminal> {
    detect_terminal_with_config(None)
}

#[must_use]
pub fn detect_terminal_with_config(configured: Option<&str>) -> Option<ResolvedTerminal> {
    with_terminal_env(|dev, term_env, path| {
        resolve_terminal_with_config_and_env(dev, configured, term_env, path)
    })
}

#[must_use]
pub fn detect_terminal_spec() -> String {
    detect_terminal_spec_with_config(None)
}

#[must_use]
pub fn detect_terminal_spec_with_config(configured: Option<&str>) -> String {
    with_terminal_env(|dev, term_env, path| {
        resolve_terminal_spec_with_config_and_env(dev, configured, term_env, path)
    })
}

#[must_use]
pub fn detect_terminal_display_name(configured: Option<&str>) -> String {
    let spec = detect_terminal_spec_with_config(configured);
    if spec.is_empty() {
        "Not found".to_owned()
    } else {
        spec
    }
}

#[must_use]
pub fn missing_terminal_message() -> String {
    let supported = FALLBACK_TERMINALS
        .iter()
        .map(|&(bin, _)| bin)
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "Install one of ({supported}), configure [general].terminal in shell.toml, or set ${TERMINAL_ENV} or ${KYLVER_DEV_TERMINAL_ENV}."
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    fn make_temp_dir(label: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "kylver-core-terminal-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    fn write_bin(dir: &Path, name: &str, mode: u32) {
        let path = dir.join(name);
        fs::write(&path, "#!/bin/sh\n").expect("write mock binary");
        let mut perms = fs::metadata(&path).expect("stat mock binary").permissions();
        perms.set_mode(mode);
        fs::set_permissions(&path, perms).expect("chmod mock binary");
    }

    #[test]
    fn configured_terminal_separates_launch_and_exec_flags() {
        let cases: &[(&str, &str, &[&str], &[&str])] = &[
            ("/usr/bin/foot", "/usr/bin/foot", &[], &[]),
            ("ghostty", "ghostty", &[], &["-e"]),
            (
                "ghostty --gtk-single-instance=false",
                "ghostty",
                &["--gtk-single-instance=false"],
                &["--gtk-single-instance=false", "-e"],
            ),
            ("ghostty -e", "ghostty", &[], &["-e"]),
            ("/usr/bin/kitty", "/usr/bin/kitty", &[], &["--"]),
            ("wezterm", "wezterm", &[], &["start", "--"]),
            ("wezterm start", "wezterm", &["start"], &["start", "--"]),
            ("wezterm start --", "wezterm", &["start"], &["start", "--"]),
            ("xdg-terminal-exec", "xdg-terminal-exec", &[], &[]),
            (
                "/opt/my-term --title x",
                "/opt/my-term",
                &["--title", "x"],
                &["--title", "x", "-e"],
            ),
            ("/opt/my-term --", "/opt/my-term", &[], &["--"]),
        ];
        for &(value, program, launch, exec) in cases {
            let resolved = configured_terminal(value).expect("should parse terminal");
            assert_eq!(resolved.program, program, "{value}");
            assert_eq!(resolved.launch_args, launch, "{value}");
            assert_eq!(resolved.exec_args, exec, "{value}");
        }
        assert_eq!(configured_terminal(""), None);
        assert_eq!(configured_terminal("   \t "), None);
        assert_eq!(configured_terminal(r#""""#), None);
    }

    #[test]
    fn precedence_is_dev_env_then_terminal_env_then_path() {
        let dir = make_temp_dir("precedence");
        write_bin(&dir, "foot", 0o755);
        write_bin(&dir, "ghostty", 0o755);
        let path = dir.as_os_str();

        let dev =
            resolve_terminal_with_env(Some("alacritty --class dev"), Some("kitty"), Some(path))
                .expect("dev override");
        assert_eq!(dev.program, "alacritty");
        assert_eq!(dev.launch_args, vec!["--class", "dev"]);
        assert_eq!(dev.exec_args, vec!["--class", "dev", "-e"]);

        let dev_spec = resolve_terminal_spec_with_env(
            Some("  alacritty --class dev  "),
            Some("kitty"),
            Some(path),
        );
        assert_eq!(dev_spec, "alacritty --class dev");

        let term = resolve_terminal_with_env(Some("   "), Some("kitty"), Some(path))
            .expect("terminal env fallback");
        assert_eq!(term.program, "kitty");
        assert_eq!(term.exec_args, vec!["--"]);

        let path_term =
            resolve_terminal_with_env(None, Some(""), Some(path)).expect("path fallback");
        assert_eq!(path_term.program, "foot");
        assert!(path_term.exec_args.is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn configured_terminal_precedence_sits_between_dev_and_terminal_env() {
        let dir = make_temp_dir("configured-precedence");
        write_bin(&dir, "foot", 0o755);
        let path = dir.as_os_str();

        let dev_wins = resolve_terminal_with_config_and_env(
            Some("alacritty --class dev"),
            Some("ghostty"),
            Some("kitty"),
            Some(path),
        )
        .expect("dev wins over configured");
        assert_eq!(dev_wins.program, "alacritty");
        assert_eq!(
            resolve_terminal_spec_with_config_and_env(
                Some("alacritty --class dev"),
                Some("ghostty"),
                Some("kitty"),
                Some(path),
            ),
            "alacritty --class dev"
        );

        let configured_wins = resolve_terminal_with_config_and_env(
            None,
            Some("  ghostty --gtk-single-instance=false  "),
            Some("kitty"),
            Some(path),
        )
        .expect("configured wins over $TERMINAL and $PATH");
        assert_eq!(configured_wins.program, "ghostty");
        assert_eq!(
            configured_wins.launch_args,
            vec!["--gtk-single-instance=false"]
        );
        assert_eq!(
            configured_wins.exec_args,
            vec!["--gtk-single-instance=false", "-e"]
        );
        assert_eq!(
            resolve_terminal_spec_with_config_and_env(
                None,
                Some("  ghostty --gtk-single-instance=false  "),
                Some("kitty"),
                Some(path),
            ),
            "ghostty --gtk-single-instance=false"
        );

        let blank_configured =
            resolve_terminal_with_config_and_env(None, Some("   "), Some("kitty"), Some(path))
                .expect("blank configured falls back to $TERMINAL");
        assert_eq!(blank_configured.program, "kitty");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn path_with_ghostty_only_and_no_terminals_behave_accurately() {
        let ghostty_dir = make_temp_dir("ghostty");
        write_bin(&ghostty_dir, "ghostty", 0o755);
        write_bin(&ghostty_dir, "foot", 0o644);

        let detected = resolve_terminal_with_env(None, None, Some(ghostty_dir.as_os_str()))
            .expect("ghostty detected while non-executable foot ignored");
        assert_eq!(detected.program, "ghostty");
        assert!(detected.launch_args.is_empty());
        assert_eq!(detected.exec_args, vec!["-e"]);
        assert_eq!(
            resolve_terminal_spec_with_env(None, None, Some(ghostty_dir.as_os_str())),
            "ghostty"
        );

        let empty_dir = make_temp_dir("empty");
        assert_eq!(
            resolve_terminal_with_env(None, None, Some(empty_dir.as_os_str())),
            None
        );
        assert_eq!(
            resolve_terminal_spec_with_env(None, None, Some(empty_dir.as_os_str())),
            ""
        );
        assert_eq!(
            resolve_terminal_with_env(None, None, Some(OsStr::new(""))),
            None
        );
        assert_eq!(
            resolve_terminal_with_env(None, None, Some(OsStr::new("::"))),
            None
        );
        let padded_path = format!(":{}:", ghostty_dir.display());
        let padded_detected = resolve_terminal_with_env(None, None, Some(OsStr::new(&padded_path)))
            .expect("ghostty detected while empty PATH segments are ignored");
        assert_eq!(padded_detected.program, "ghostty");

        let msg = missing_terminal_message();
        for &(bin, _) in FALLBACK_TERMINALS {
            assert!(msg.contains(bin), "message missing {bin}: {msg}");
        }
        assert!(msg.contains("$TERMINAL"));
        assert!(msg.contains("$KYLVER_DEV_TERMINAL"));

        let _ = fs::remove_dir_all(&ghostty_dir);
        let _ = fs::remove_dir_all(&empty_dir);
    }
}
