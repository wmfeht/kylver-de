//! Template rendering and quoting/escaping helpers for systemd units, D-Bus activation files,
//! and Freedesktop `.desktop` entries.

use std::path::Path;

use crate::fs_ops::MANAGED_MARKER;

/// Required glibc malloc tuning directive for `kylver-shell.service` to cap per-thread arenas.
pub const MALLOC_ARENA_ENV: &str = "Environment=MALLOC_ARENA_MAX=2";

/// Required glibc malloc mmap threshold directive for `kylver-shell.service` so large image
/// buffers return directly to the kernel via `munmap()`.
pub const MALLOC_MMAP_ENV: &str = "Environment=MALLOC_MMAP_THRESHOLD_=131072";

/// Escapes a string for insertion inside a systemd double-quoted directive (`"..."`):
/// - `\` -> `\\`
/// - `"` -> `\"`
/// - `%` -> `%%` (prevents systemd specifier expansion)
#[must_use]
pub fn escape_systemd_quoted(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '%' => out.push_str("%%"),
            other => out.push(other),
        }
    }
    out
}

/// Formats a filesystem path as a systemd executable argument.
///
/// Simple POSIX paths matching `[A-Za-z0-9_./:@+-]+` are returned verbatim so standard FHS paths
/// such as `/usr/bin/kylver` stay crisp; paths containing whitespace, `%`, quotes, backslashes,
/// or other special characters are escaped via [`escape_systemd_quoted`] and wrapped in `"..."`.
#[must_use]
pub fn format_systemd_exec_path(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let is_safe_unquoted = !raw.is_empty()
        && raw.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'/' | b':' | b'@' | b'+' | b'-')
        });
    if is_safe_unquoted {
        raw.into_owned()
    } else {
        format!("\"{}\"", escape_systemd_quoted(&raw))
    }
}

/// POSIX shell-quotes a path only when it contains whitespace or shell metacharacters.
///
/// Used for D-Bus `.service` `Exec=` lines parsed by GLib/POSIX shell word splitting.
#[must_use]
pub fn shell_quote_if_needed(raw: &str) -> String {
    let is_safe = !raw.is_empty()
        && raw.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'/' | b':' | b'@' | b'+' | b'-')
        });
    if is_safe {
        raw.to_owned()
    } else {
        let escaped = raw.replace('\'', "'\\''");
        format!("'{escaped}'")
    }
}

/// Formats an executable path for a Freedesktop `.desktop` `Exec=` key.
///
/// Clean paths remain unquoted; paths containing spaces, quotes, `%`, or desktop-entry reserved
/// characters are double-quoted and escaped per the Freedesktop Desktop Entry Specification.
#[must_use]
pub fn format_desktop_exec_path(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let is_safe = !raw.is_empty()
        && raw.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'/' | b':' | b'@' | b'+' | b'-')
        });
    if is_safe {
        return raw.into_owned();
    }

    let mut out = String::with_capacity(raw.len() + 2);
    out.push('"');
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '`' => out.push_str("\\`"),
            '$' => out.push_str("\\$"),
            '%' => out.push_str("%%"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

/// Parameters used when rendering systemd user units.
#[derive(Debug, Clone)]
pub struct UnitRenderParams<'a> {
    /// Runtime binary directory (without `DESTDIR` staging prefix).
    pub bin_dir: &'a Path,
    /// Runtime Kylver data directory (without `DESTDIR` staging prefix).
    pub data_dir: &'a Path,
    /// Whether to ensure `MALLOC_ARENA_MAX=2` and `MALLOC_MMAP_THRESHOLD_=131072` are active inside
    /// `[Service]` (enabled for `kylver-shell.service`).
    pub ensure_malloc_tuning: bool,
}

fn line_has_active_env_key(trimmed: &str, key: &str) -> bool {
    if trimmed.starts_with('#') || trimmed.starts_with(';') {
        return false;
    }
    let Some(rest) = trimmed.strip_prefix("Environment=") else {
        return false;
    };
    let needle = format!("{key}=");
    rest.starts_with(&needle)
        || rest.contains(&format!("\"{needle}"))
        || rest.contains(&format!(" {needle}"))
        || rest.contains(&format!("\t{needle}"))
}

fn rewrite_exec_start_line(line: &str, kylver_exec: &str, shell_exec: &str) -> String {
    let Some(rest) = line.strip_prefix("ExecStart=") else {
        return line.to_owned();
    };
    if let Some(suffix) = rest.strip_prefix("/usr/bin/kylver-shell")
        && (suffix.is_empty() || suffix.starts_with(char::is_whitespace))
    {
        return format!("ExecStart={shell_exec}{suffix}");
    }
    if let Some(suffix) = rest.strip_prefix("/usr/bin/kylver")
        && (suffix.is_empty() || suffix.starts_with(char::is_whitespace))
    {
        return format!("ExecStart={kylver_exec}{suffix}");
    }
    line.to_owned()
}

/// Renders a systemd unit template (`kylver-session.target`, `kylver.service`, or
/// `kylver-shell.service`) for installation.
///
/// - Prepends `# managed-by: kylver` unless already present.
/// - Substitutes `@BIN_DIR@`, `@DATA_DIR@`, `@KYLVER_BIN@`, and `@SHELL_BIN@` placeholders with
///   properly systemd-escaped values.
/// - Rewrites `ExecStart=/usr/bin/kylver ...` and `ExecStart=/usr/bin/kylver-shell ...` to use the
///   configured runtime binary path with systemd quoting/escaping.
/// - When `params.ensure_malloc_tuning` is `true`, ensures `Environment=MALLOC_ARENA_MAX=2` and
///   `Environment=MALLOC_MMAP_THRESHOLD_=131072` appear once as active directives inside
///   `[Service]`.
#[must_use]
pub fn render_systemd_unit(template: &str, params: &UnitRenderParams<'_>) -> String {
    let kylver_bin = params.bin_dir.join("kylver");
    let shell_bin = params.bin_dir.join("kylver-shell");
    let kylver_exec = format_systemd_exec_path(&kylver_bin);
    let shell_exec = format_systemd_exec_path(&shell_bin);
    let bin_dir_escaped = escape_systemd_quoted(&params.bin_dir.to_string_lossy());
    let data_dir_escaped = escape_systemd_quoted(&params.data_dir.to_string_lossy());
    let kylver_escaped = escape_systemd_quoted(&kylver_bin.to_string_lossy());
    let shell_escaped = escape_systemd_quoted(&shell_bin.to_string_lossy());

    let mut processed_lines = Vec::new();
    let mut has_managed_marker = false;
    let mut has_malloc_arena = false;
    let mut has_malloc_mmap = false;
    let mut in_service = false;

    for raw_line in template.lines() {
        let mut line = raw_line
            .replace("@BIN_DIR@", &bin_dir_escaped)
            .replace("@DATA_DIR@", &data_dir_escaped)
            .replace("@KYLVER_BIN@", &kylver_escaped)
            .replace("@SHELL_BIN@", &shell_escaped);
        line = rewrite_exec_start_line(&line, &kylver_exec, &shell_exec);

        let trimmed = line.trim_start();
        if trimmed == MANAGED_MARKER {
            has_managed_marker = true;
        }
        if trimmed.starts_with('[') && trimmed.trim_end().ends_with(']') {
            in_service = trimmed.trim_end() == "[Service]";
        } else if in_service {
            if line_has_active_env_key(trimmed, "MALLOC_ARENA_MAX") {
                has_malloc_arena = true;
            }
            if line_has_active_env_key(trimmed, "MALLOC_MMAP_THRESHOLD_") {
                has_malloc_mmap = true;
            }
        }
        processed_lines.push(line);
    }

    let mut out_lines = Vec::with_capacity(processed_lines.len() + 3);
    if !has_managed_marker {
        out_lines.push(MANAGED_MARKER.to_owned());
    }

    let mut in_service_pass2 = false;
    let mut inserted_arena = false;
    let mut inserted_mmap = false;

    let push_missing_malloc =
        |out: &mut Vec<String>, inserted_arena: &mut bool, inserted_mmap: &mut bool| {
            if params.ensure_malloc_tuning {
                if !has_malloc_arena && !*inserted_arena {
                    out.push(MALLOC_ARENA_ENV.to_owned());
                    *inserted_arena = true;
                }
                if !has_malloc_mmap && !*inserted_mmap {
                    out.push(MALLOC_MMAP_ENV.to_owned());
                    *inserted_mmap = true;
                }
            }
        };

    for line in processed_lines {
        let trimmed = line.trim_start();
        if trimmed.starts_with('[') && trimmed.trim_end().ends_with(']') {
            if in_service_pass2 {
                push_missing_malloc(&mut out_lines, &mut inserted_arena, &mut inserted_mmap);
            }
            in_service_pass2 = trimmed.trim_end() == "[Service]";
            out_lines.push(line);
        } else {
            out_lines.push(line);
        }
    }

    if in_service_pass2 {
        push_missing_malloc(&mut out_lines, &mut inserted_arena, &mut inserted_mmap);
    }

    let mut rendered = out_lines.join("\n");
    rendered.push('\n');
    rendered
}

/// Renders a D-Bus `.service.in` activation template, replacing `@SHELL_BIN@`, `@KYLVER_BIN@`,
/// and `@BIN_DIR@` with POSIX-quoted paths and guaranteeing the `# managed-by: kylver` header.
#[must_use]
pub fn render_dbus_service(template: &str, bin_dir: &Path) -> String {
    let shell_bin = shell_quote_if_needed(&bin_dir.join("kylver-shell").to_string_lossy());
    let kylver_bin = shell_quote_if_needed(&bin_dir.join("kylver").to_string_lossy());
    let bin_dir_quoted = shell_quote_if_needed(&bin_dir.to_string_lossy());

    let mut lines: Vec<String> = template
        .lines()
        .map(|line| {
            line.replace("@SHELL_BIN@", &shell_bin)
                .replace("@KYLVER_BIN@", &kylver_bin)
                .replace("@BIN_DIR@", &bin_dir_quoted)
        })
        .collect();

    if !lines.iter().any(|line| line.trim() == MANAGED_MARKER) {
        lines.insert(0, MANAGED_MARKER.to_owned());
    }

    let mut rendered = lines.join("\n");
    rendered.push('\n');
    rendered
}

/// Renders `data/kylver.desktop` for Wayland session installation (`share/wayland-sessions/`),
/// pointing `Exec=` and `TryExec=` at the runtime `kylver` binary path.
#[must_use]
pub fn render_wayland_session_desktop(template: &str, bin_dir: &Path) -> String {
    let kylver_bin = bin_dir.join("kylver");
    let exec_path = format_desktop_exec_path(&kylver_bin);
    let try_exec = kylver_bin.to_string_lossy();

    let lines: Vec<String> = template
        .lines()
        .map(|line| {
            if line.starts_with("Exec=") {
                format!("Exec={exec_path} --session")
            } else if line.starts_with("TryExec=") {
                format!("TryExec={try_exec}")
            } else {
                line.to_owned()
            }
        })
        .collect();

    let mut rendered = lines.join("\n");
    rendered.push('\n');
    rendered
}

/// Renders `data/kylver-settings.desktop` for application menu installation
/// (`share/applications/`), adding `# managed-by: kylver` and pointing `Exec=` at the installed
/// `kylver-settings` binary path.
#[must_use]
pub fn render_settings_desktop(template: &str, bin_dir: &Path) -> String {
    let settings_bin = bin_dir.join("kylver-settings");
    let exec_path = format_desktop_exec_path(&settings_bin);

    let mut lines: Vec<String> = template
        .lines()
        .map(|line| {
            if line.starts_with("Exec=") {
                format!("Exec={exec_path}")
            } else {
                line.to_owned()
            }
        })
        .collect();

    if !lines.iter().any(|line| line.trim() == MANAGED_MARKER) {
        lines.insert(0, MANAGED_MARKER.to_owned());
    }

    let mut rendered = lines.join("\n");
    rendered.push('\n');
    rendered
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn systemd_escaping_handles_backslash_quote_percent_and_spaces() {
        assert_eq!(escape_systemd_quoted(r#"a\b"c%d"#), r#"a\\b\"c%%d"#);
        assert_eq!(
            format_systemd_exec_path(Path::new("/usr/bin/kylver")),
            "/usr/bin/kylver"
        );
        assert_eq!(
            format_systemd_exec_path(Path::new(r#"/tmp/my dir 100%/a"b\c/kylver"#)),
            r#""/tmp/my dir 100%%/a\"b\\c/kylver""#
        );
    }

    #[test]
    fn render_systemd_unit_handles_section_boundaries_and_commented_malloc_directives() {
        let template = "\
[Unit]
Description=Test

[Service]
ExecStart=/usr/bin/kylver-shell
# Environment=MALLOC_ARENA_MAX=2
; Environment=MALLOC_MMAP_THRESHOLD_=131072

[Install]
WantedBy=kylver-session.target
";
        let rendered = render_systemd_unit(
            template,
            &UnitRenderParams {
                bin_dir: Path::new("/opt/my bin 100%"),
                data_dir: Path::new("/opt/share/kylver"),
                ensure_malloc_tuning: true,
            },
        );
        assert!(rendered.starts_with("# managed-by: kylver\n"));
        assert!(rendered.contains("ExecStart=\"/opt/my bin 100%%/kylver-shell\""));
        let pos_service = rendered.find("[Service]").expect("[Service] section");
        let pos_arena = rendered
            .find("\nEnvironment=MALLOC_ARENA_MAX=2\n")
            .expect("inserted MALLOC_ARENA_MAX");
        let pos_mmap = rendered
            .find("\nEnvironment=MALLOC_MMAP_THRESHOLD_=131072\n")
            .expect("inserted MALLOC_MMAP_THRESHOLD_");
        let pos_install = rendered.find("[Install]").expect("[Install] section");
        assert!(pos_service < pos_arena && pos_arena < pos_mmap && pos_mmap < pos_install);
    }

    #[test]
    fn render_systemd_unit_does_not_duplicate_active_malloc_directives() {
        let template = "\
[Service]
ExecStart=/usr/bin/kylver-shell
Environment=MALLOC_ARENA_MAX=2
Environment=MALLOC_MMAP_THRESHOLD_=131072
";
        let rendered = render_systemd_unit(
            template,
            &UnitRenderParams {
                bin_dir: Path::new("/usr/bin"),
                data_dir: Path::new("/usr/share/kylver"),
                ensure_malloc_tuning: true,
            },
        );
        assert_eq!(
            rendered
                .lines()
                .filter(|line| *line == MALLOC_ARENA_ENV)
                .count(),
            1
        );
        assert_eq!(
            rendered
                .lines()
                .filter(|line| *line == MALLOC_MMAP_ENV)
                .count(),
            1
        );
    }
}
