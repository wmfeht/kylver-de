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

/// Escapes a value as a Freedesktop `.desktop` key-file `string` (layer-1 escaping):
/// - `\` -> `\\`
/// - `\n` -> `\n` (literal backslash + `n`)
/// - `\r` -> `\r` (literal backslash + `r`)
/// - `\t` -> `\t` (literal backslash + `t`)
/// - leading ASCII spaces -> `\s` so key-file whitespace trimming does not strip them.
#[must_use]
pub fn escape_desktop_string(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut at_leading_spaces = true;
    for ch in raw.chars() {
        if at_leading_spaces && ch == ' ' {
            out.push_str("\\s");
            continue;
        }
        at_leading_spaces = false;
        match ch {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out
}

/// Formats an executable path for a Freedesktop `.desktop` `Exec=` key using the full two-layer
/// escaping defined by the Desktop Entry Specification:
/// 1. Clean paths matching `[A-Za-z0-9_./:@+-]+` remain unquoted.
/// 2. Paths with spaces, quotes, `%`, backslashes, or reserved characters are first wrapped in
///    `Exec=` double quotes with layer-2 escaping (`\` -> `\\`, `"` -> `\"`, `` ` `` -> `` \` ``,
///    `$` -> `\$`, `%` -> `%%`) and then encoded with layer-1 key-file `string` escaping
///    ([`escape_desktop_string`], producing `\` -> `\\\\`, `"` -> `\\"`, `` ` `` -> `` \\` ``,
///    `$` -> `\\$`, `%` -> `%%`, and `\t`/`\n`/`\r`).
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

    let mut layer2 = String::with_capacity(raw.len() + 2);
    layer2.push('"');
    for ch in raw.chars() {
        match ch {
            '\\' => layer2.push_str("\\\\"),
            '"' => layer2.push_str("\\\""),
            '`' => layer2.push_str("\\`"),
            '$' => layer2.push_str("\\$"),
            '%' => layer2.push_str("%%"),
            other => layer2.push(other),
        }
    }
    layer2.push('"');
    escape_desktop_string(&layer2)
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

fn rewrite_exec_start_line(
    line: &str,
    kylver_exec: &str,
    shell_exec: &str,
    portal_exec: &str,
) -> String {
    let Some(rest) = line.strip_prefix("ExecStart=") else {
        return line.to_owned();
    };
    if let Some(suffix) = rest.strip_prefix("/usr/bin/kylver-shell")
        && (suffix.is_empty() || suffix.starts_with(char::is_whitespace))
    {
        return format!("ExecStart={shell_exec}{suffix}");
    }
    if let Some(suffix) = rest.strip_prefix("/usr/bin/kylver-portal")
        && (suffix.is_empty() || suffix.starts_with(char::is_whitespace))
    {
        return format!("ExecStart={portal_exec}{suffix}");
    }
    if let Some(suffix) = rest.strip_prefix("/usr/bin/kylver")
        && (suffix.is_empty() || suffix.starts_with(char::is_whitespace))
    {
        return format!("ExecStart={kylver_exec}{suffix}");
    }
    line.to_owned()
}

fn rewrite_dbus_exec_line(line: &str, portal_bin: &str) -> String {
    let Some(rest) = line.strip_prefix("Exec=") else {
        return line.to_owned();
    };
    if let Some(suffix) = rest.strip_prefix("/usr/bin/kylver-portal")
        && (suffix.is_empty() || suffix.starts_with(char::is_whitespace))
    {
        return format!("Exec={portal_bin}{suffix}");
    }
    line.to_owned()
}

/// Renders a systemd unit template (`kylver-session.target`, `kylver.service`,
/// `kylver-shell.service`, or `xdg-desktop-portal-kylver.service`) for installation.
///
/// - Prepends `# managed-by: kylver` unless already present.
/// - Substitutes `@BIN_DIR@`, `@DATA_DIR@`, `@KYLVER_BIN@`, `@SHELL_BIN@`, and `@PORTAL_BIN@`
///   placeholders with properly systemd-escaped values.
/// - Rewrites `ExecStart=/usr/bin/kylver ...`, `ExecStart=/usr/bin/kylver-shell ...`, and
///   `ExecStart=/usr/bin/kylver-portal ...` to use the configured runtime binary path with systemd
///   quoting/escaping.
/// - When `params.ensure_malloc_tuning` is `true`, ensures `Environment=MALLOC_ARENA_MAX=2` and
///   `Environment=MALLOC_MMAP_THRESHOLD_=131072` appear once as active directives inside
///   `[Service]`.
#[must_use]
pub fn render_systemd_unit(template: &str, params: &UnitRenderParams<'_>) -> String {
    let kylver_bin = params.bin_dir.join("kylver");
    let shell_bin = params.bin_dir.join("kylver-shell");
    let portal_bin = params.bin_dir.join("kylver-portal");
    let kylver_exec = format_systemd_exec_path(&kylver_bin);
    let shell_exec = format_systemd_exec_path(&shell_bin);
    let portal_exec = format_systemd_exec_path(&portal_bin);
    let bin_dir_escaped = escape_systemd_quoted(&params.bin_dir.to_string_lossy());
    let data_dir_escaped = escape_systemd_quoted(&params.data_dir.to_string_lossy());
    let kylver_escaped = escape_systemd_quoted(&kylver_bin.to_string_lossy());
    let shell_escaped = escape_systemd_quoted(&shell_bin.to_string_lossy());
    let portal_escaped = escape_systemd_quoted(&portal_bin.to_string_lossy());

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
            .replace("@SHELL_BIN@", &shell_escaped)
            .replace("@PORTAL_BIN@", &portal_escaped);
        line = rewrite_exec_start_line(&line, &kylver_exec, &shell_exec, &portal_exec);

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

/// Renders a D-Bus `.service` / `.service.in` activation template, replacing `@SHELL_BIN@`,
/// `@KYLVER_BIN@`, `@PORTAL_BIN@`, and `@BIN_DIR@` with POSIX-quoted paths, rewriting
/// `Exec=/usr/bin/kylver-portal` to the configured runtime portal binary, preserving exact
/// `[D-BUS Service]` casing, and guaranteeing the `# managed-by: kylver` header.
#[must_use]
pub fn render_dbus_service(template: &str, bin_dir: &Path) -> String {
    let shell_bin = shell_quote_if_needed(&bin_dir.join("kylver-shell").to_string_lossy());
    let kylver_bin = shell_quote_if_needed(&bin_dir.join("kylver").to_string_lossy());
    let portal_bin = shell_quote_if_needed(&bin_dir.join("kylver-portal").to_string_lossy());
    let bin_dir_quoted = shell_quote_if_needed(&bin_dir.to_string_lossy());

    let mut lines: Vec<String> = template
        .lines()
        .map(|line| {
            let substituted = line
                .replace("@SHELL_BIN@", &shell_bin)
                .replace("@KYLVER_BIN@", &kylver_bin)
                .replace("@PORTAL_BIN@", &portal_bin)
                .replace("@BIN_DIR@", &bin_dir_quoted);
            rewrite_dbus_exec_line(&substituted, &portal_bin)
        })
        .collect();

    if !lines.iter().any(|line| line.trim() == MANAGED_MARKER) {
        lines.insert(0, MANAGED_MARKER.to_owned());
    }

    let mut rendered = lines.join("\n");
    rendered.push('\n');
    rendered
}

/// Renders a Kylver-managed INI/key-file configuration asset (such as `kylver.portal` or
/// `kylver-portals.conf`), prepending `# managed-by: kylver` when absent and normalizing the
/// trailing newline.
#[must_use]
pub fn render_managed_config_file(template: &str) -> String {
    let mut lines: Vec<String> = template.lines().map(str::to_owned).collect();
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
    let try_exec = escape_desktop_string(&kylver_bin.to_string_lossy());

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

    /// Layer-1 Freedesktop `.desktop` key-file `string` unescaper (`\s`, `\n`, `\t`, `\r`, `\\`).
    fn unescape_desktop_string(raw: &str) -> String {
        let mut out = String::with_capacity(raw.len());
        let mut chars = raw.chars();
        while let Some(ch) = chars.next() {
            if ch == '\\' {
                match chars.next() {
                    Some('s') => out.push(' '),
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some('r') => out.push('\r'),
                    Some('\\') => out.push('\\'),
                    Some(other) => panic!("invalid layer-1 desktop escape \\{other} in `{raw}`"),
                    None => panic!("trailing backslash in layer-1 desktop string `{raw}`"),
                }
            } else {
                out.push(ch);
            }
        }
        out
    }

    /// Layer-2 Freedesktop `Exec=` argument unescaper (splits argv, handles `"..."` quoting,
    /// `\"`, `` \` ``, `\$`, `\\`, and `%%` field-code unescaping).
    fn unescape_desktop_exec_args(layer1_decoded: &str) -> Vec<String> {
        let mut args = Vec::new();
        let mut current = String::new();
        let mut in_quotes = false;
        let mut in_token = false;
        let mut chars = layer1_decoded.chars().peekable();

        while let Some(ch) = chars.next() {
            if in_quotes {
                match ch {
                    '"' => in_quotes = false,
                    '\\' => match chars.next() {
                        Some(esc @ ('"' | '`' | '$' | '\\')) => current.push(esc),
                        Some(other) => {
                            panic!(
                                "invalid layer-2 quoted Exec escape \\{other} in `{layer1_decoded}`"
                            )
                        }
                        None => panic!("unterminated escape inside quotes in `{layer1_decoded}`"),
                    },
                    '%' => {
                        assert_eq!(
                            chars.next(),
                            Some('%'),
                            "unescaped `%` field code in `{layer1_decoded}`"
                        );
                        current.push('%');
                    }
                    other => current.push(other),
                }
            } else {
                match ch {
                    ' ' | '\t' => {
                        if in_token {
                            args.push(std::mem::take(&mut current));
                            in_token = false;
                        }
                    }
                    '"' => {
                        in_quotes = true;
                        in_token = true;
                    }
                    '%' => {
                        assert_eq!(
                            chars.next(),
                            Some('%'),
                            "unescaped `%` field code in `{layer1_decoded}`"
                        );
                        in_token = true;
                        current.push('%');
                    }
                    other => {
                        in_token = true;
                        current.push(other);
                    }
                }
            }
        }
        assert!(
            !in_quotes,
            "unterminated double quote in `{layer1_decoded}`"
        );
        if in_token {
            args.push(current);
        }
        args
    }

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
    fn desktop_exec_and_try_exec_round_trip_through_two_layer_freedesktop_unescaping() {
        assert_eq!(
            format_desktop_exec_path(Path::new("/usr/bin/kylver")),
            "/usr/bin/kylver"
        );

        let tricky = "/tmp/my dir \"quoted\" \\slash\\ `tick` $var 100%\t\n\r/kylver";
        let encoded_exec = format_desktop_exec_path(Path::new(tricky));
        assert_eq!(
            encoded_exec,
            r#""/tmp/my dir \\"quoted\\" \\\\slash\\\\ \\`tick\\` \\$var 100%%\t\n\r/kylver""#
        );

        // Two-pass decode: layer-1 key-file unescape followed by layer-2 Exec argument parsing.
        let exec_line_val = format!("{encoded_exec} --session");
        let pass1 = unescape_desktop_string(&exec_line_val);
        let argv = unescape_desktop_exec_args(&pass1);
        assert_eq!(argv, vec![tricky.to_owned(), "--session".to_owned()]);

        // TryExec uses layer-1 key-file string escaping including leading space `\s`.
        let leading_space_bin = Path::new("  /opt/a\\b\tc\nd\re");
        let tpl = "[Desktop Entry]\nExec=/usr/bin/kylver --session\nTryExec=/usr/bin/kylver\n";
        let rendered = render_wayland_session_desktop(tpl, leading_space_bin);
        let exec_val = rendered
            .lines()
            .find_map(|line| line.strip_prefix("Exec="))
            .expect("Exec= line");
        let try_exec_val = rendered
            .lines()
            .find_map(|line| line.strip_prefix("TryExec="))
            .expect("TryExec= line");

        assert!(
            try_exec_val.starts_with(r"\s\s/opt/a\\b\tc\nd\re/kylver"),
            "unexpected TryExec encoding: {try_exec_val}"
        );
        assert_eq!(
            unescape_desktop_string(try_exec_val),
            leading_space_bin.join("kylver").to_string_lossy()
        );
        assert_eq!(
            unescape_desktop_exec_args(&unescape_desktop_string(exec_val)),
            vec![
                leading_space_bin
                    .join("kylver")
                    .to_string_lossy()
                    .into_owned(),
                "--session".to_owned(),
            ]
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

    #[test]
    fn render_systemd_unit_rewrites_portal_exec_and_placeholder_with_prefix_boundary() {
        let template = "\
[Unit]
Description=Kylver XDG Desktop Portal Backend

[Service]
Type=dbus
BusName=org.freedesktop.impl.portal.desktop.kylver
ExecStart=/usr/bin/kylver-portal
# Placeholder check: @PORTAL_BIN@
";
        // Custom clean prefix
        let custom = render_systemd_unit(
            template,
            &UnitRenderParams {
                bin_dir: Path::new("/usr/local/bin"),
                data_dir: Path::new("/usr/local/share/kylver"),
                ensure_malloc_tuning: false,
            },
        );
        assert!(custom.starts_with("# managed-by: kylver\n"));
        assert!(custom.contains("ExecStart=/usr/local/bin/kylver-portal\n"));
        assert!(custom.contains("# Placeholder check: /usr/local/bin/kylver-portal\n"));
        assert!(!custom.contains(MALLOC_ARENA_ENV));

        // Spaced & special-char path
        let spaced = render_systemd_unit(
            template,
            &UnitRenderParams {
                bin_dir: Path::new(r#"/opt/my "bin" 100%"#),
                data_dir: Path::new("/opt/share/kylver"),
                ensure_malloc_tuning: false,
            },
        );
        assert!(spaced.contains(r#"ExecStart="/opt/my \"bin\" 100%%/kylver-portal""#));
        assert!(spaced.contains(r#"# Placeholder check: /opt/my \"bin\" 100%%/kylver-portal"#));

        // Arguments preserved & exact prefix boundary enforced
        let boundary_tpl = "\
[Service]
ExecStart=/usr/bin/kylver-portal --verbose
ExecStart=/usr/bin/kylver-portal-extra --keep
";
        let boundary = render_systemd_unit(
            boundary_tpl,
            &UnitRenderParams {
                bin_dir: Path::new("/opt/bin"),
                data_dir: Path::new("/opt/share/kylver"),
                ensure_malloc_tuning: false,
            },
        );
        assert!(boundary.contains("ExecStart=/opt/bin/kylver-portal --verbose\n"));
        assert!(boundary.contains("ExecStart=/usr/bin/kylver-portal-extra --keep\n"));
    }

    #[test]
    fn render_dbus_service_rewrites_portal_exec_preserves_header_casing_and_quotes_spaces() {
        let template = "\
[D-BUS Service]
Name=org.freedesktop.impl.portal.desktop.kylver
Exec=/usr/bin/kylver-portal
SystemdService=xdg-desktop-portal-kylver.service
";
        // Custom clean prefix
        let custom = render_dbus_service(template, Path::new("/usr/local/bin"));
        assert!(custom.starts_with("# managed-by: kylver\n"));
        assert!(custom.contains("[D-BUS Service]\n"));
        assert!(!custom.contains("[D-Bus Service]"));
        assert!(custom.contains("Exec=/usr/local/bin/kylver-portal\n"));
        assert!(custom.contains("SystemdService=xdg-desktop-portal-kylver.service\n"));

        // Spaced + single-quoted path uses POSIX single-quoting
        let spaced = render_dbus_service(template, Path::new("/opt/o'brien bin 100%"));
        assert!(spaced.starts_with("# managed-by: kylver\n"));
        assert!(spaced.contains("[D-BUS Service]\n"));
        assert!(spaced.contains("Exec='/opt/o'\\''brien bin 100%/kylver-portal'\n"));

        // @PORTAL_BIN@ placeholder, arguments, exact boundary, and non-duplication of marker
        let placeholder_tpl = "\
# managed-by: kylver
[D-BUS Service]
Exec=@PORTAL_BIN@ --flag
Exec=/usr/bin/kylver-portal --debug
Exec=/usr/bin/kylver-portal-extra
";
        let rendered = render_dbus_service(placeholder_tpl, Path::new("/opt/my bin"));
        assert_eq!(
            rendered
                .lines()
                .filter(|line| *line == MANAGED_MARKER)
                .count(),
            1
        );
        assert!(rendered.contains("Exec='/opt/my bin/kylver-portal' --flag\n"));
        assert!(rendered.contains("Exec='/opt/my bin/kylver-portal' --debug\n"));
        assert!(rendered.contains("Exec=/usr/bin/kylver-portal-extra\n"));
    }

    #[test]
    fn render_managed_config_file_prepends_marker_once_and_preserves_content() {
        let raw = "[portal]\nDBusName=org.freedesktop.impl.portal.desktop.kylver\n";
        let rendered = render_managed_config_file(raw);
        assert_eq!(
            rendered,
            "# managed-by: kylver\n[portal]\nDBusName=org.freedesktop.impl.portal.desktop.kylver\n"
        );
        assert_eq!(render_managed_config_file(&rendered), rendered);
    }
}
