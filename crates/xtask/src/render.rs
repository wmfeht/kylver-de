// SPDX-License-Identifier: MIT

use std::path::Path;

use crate::fs_ops::MANAGED_MARKER;

mod desktop;
pub use desktop::{
    escape_desktop_string, format_desktop_exec_path, render_settings_desktop,
    render_wayland_session_desktop,
};

mod systemd;
pub use systemd::{
    MALLOC_ARENA_ENV, MALLOC_MMAP_ENV, NVIDIA_VK_SUBMIT_LEAK_ENV, UnitRenderParams,
    escape_systemd_quoted, format_systemd_exec_path, render_systemd_unit,
};

fn safe_unquoted(raw: &str) -> bool {
    !raw.is_empty() && raw.bytes().all(safe_path_byte)
}

fn safe_path_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'/' | b':' | b'@' | b'+' | b'-')
}

#[must_use]
pub fn shell_quote_if_needed(raw: &str) -> String {
    if safe_unquoted(raw) {
        raw.to_owned()
    } else {
        let escaped = raw.replace('\'', "'\\''");
        format!("'{escaped}'")
    }
}

fn rewrite_exec(line: String, directive: &str, paths: &[(&str, &str)]) -> String {
    let Some(rest) = line.strip_prefix(directive) else {
        return line;
    };
    for &(original, replacement) in paths {
        let Some(suffix) = rest.strip_prefix(original) else {
            continue;
        };
        if suffix.is_empty() || suffix.starts_with(char::is_whitespace) {
            return format!("{directive}{replacement}{suffix}");
        }
    }
    line
}

#[must_use]
pub fn render_dbus_service(template: &str, bin_dir: &Path) -> String {
    let shell_bin = shell_quote_if_needed(&bin_dir.join("kylver-shell").to_string_lossy());
    let kylver_bin = shell_quote_if_needed(&bin_dir.join("kylver").to_string_lossy());
    let portal_bin = shell_quote_if_needed(&bin_dir.join("kylver-portal").to_string_lossy());
    let bin_dir_quoted = shell_quote_if_needed(&bin_dir.to_string_lossy());

    let paths = [("/usr/bin/kylver-portal", portal_bin.as_str())];
    let lines = template
        .lines()
        .map(|line| {
            let substituted = line
                .replace("@SHELL_BIN@", &shell_bin)
                .replace("@KYLVER_BIN@", &kylver_bin)
                .replace("@PORTAL_BIN@", &portal_bin)
                .replace("@BIN_DIR@", &bin_dir_quoted);
            rewrite_exec(substituted, "Exec=", &paths)
        })
        .collect();

    managed_lines(lines)
}

fn managed_lines(mut lines: Vec<String>) -> String {
    if !lines.iter().any(|line| line.trim() == MANAGED_MARKER) {
        lines.insert(0, MANAGED_MARKER.to_owned());
    }

    terminated_lines(&lines)
}

fn terminated_lines(lines: &[String]) -> String {
    let mut rendered = lines.join("\n");
    rendered.push('\n');
    rendered
}

#[must_use]
pub fn render_managed_config_file(template: &str) -> String {
    managed_lines(template.lines().map(str::to_owned).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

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

    fn quoted_escape(chars: &mut std::str::Chars<'_>, layer1_decoded: &str) -> char {
        match chars.next() {
            Some(esc @ ('"' | '`' | '$' | '\\')) => esc,
            Some(other) => {
                panic!("invalid layer-2 quoted Exec escape \\{other} in `{layer1_decoded}`")
            }
            None => panic!("unterminated escape inside quotes in `{layer1_decoded}`"),
        }
    }

    fn unescape_desktop_exec_args(layer1_decoded: &str) -> Vec<String> {
        let mut args = Vec::new();
        let mut current: Option<String> = None;
        let mut in_quotes = false;
        let mut chars = layer1_decoded.chars();
        while let Some(ch) = chars.next() {
            match ch {
                ' ' | '\t' if !in_quotes => args.extend(current.take()),
                '"' => {
                    in_quotes = !in_quotes;
                    current.get_or_insert_default();
                }
                '\\' if in_quotes => current
                    .get_or_insert_default()
                    .push(quoted_escape(&mut chars, layer1_decoded)),
                '%' => {
                    assert_eq!(
                        chars.next(),
                        Some('%'),
                        "unescaped `%` field code in `{layer1_decoded}`"
                    );
                    current.get_or_insert_default().push('%');
                }
                other => current.get_or_insert_default().push(other),
            }
        }
        assert!(
            !in_quotes,
            "unterminated double quote in `{layer1_decoded}`"
        );
        args.extend(current);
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
ExecCondition=/usr/bin/kylver-shell --check-enabled
ExecStart=/usr/bin/kylver-shell
# Environment=MALLOC_ARENA_MAX=2
; Environment=MALLOC_MMAP_THRESHOLD_=131072

[Install]
WantedBy=kylver-session.target kylver.service
";
        let rendered = render_systemd_unit(
            template,
            &UnitRenderParams {
                bin_dir: Path::new("/opt/my bin 100%"),
                data_dir: Path::new("/opt/share/kylver"),
                ensure_malloc_tuning: true,
                ensure_nvidia_vk_workaround: false,
            },
        );
        assert!(rendered.starts_with("# managed-by: kylver\n"));
        assert!(
            rendered.contains("ExecCondition=\"/opt/my bin 100%%/kylver-shell\" --check-enabled")
        );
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
                ensure_nvidia_vk_workaround: false,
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
                ensure_nvidia_vk_workaround: false,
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
                ensure_nvidia_vk_workaround: false,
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
                ensure_nvidia_vk_workaround: false,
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

    #[test]
    fn render_systemd_unit_injects_nvidia_vk_workaround_once_and_ignores_comments() {
        let commented = "\
[Unit]
Description=Compositor

[Service]
ExecStart=/usr/bin/kylver --external-shell
# Environment=__GL_4718a5=0
";
        let rendered = render_systemd_unit(
            commented,
            &UnitRenderParams {
                bin_dir: Path::new("/usr/bin"),
                data_dir: Path::new("/usr/share/kylver"),
                ensure_malloc_tuning: true,
                ensure_nvidia_vk_workaround: true,
            },
        );
        assert_eq!(
            rendered
                .lines()
                .filter(|line| *line == NVIDIA_VK_SUBMIT_LEAK_ENV)
                .count(),
            1
        );

        let rerendered = render_systemd_unit(
            &rendered,
            &UnitRenderParams {
                bin_dir: Path::new("/usr/bin"),
                data_dir: Path::new("/usr/share/kylver"),
                ensure_malloc_tuning: true,
                ensure_nvidia_vk_workaround: true,
            },
        );
        assert_eq!(
            rerendered
                .lines()
                .filter(|line| *line == NVIDIA_VK_SUBMIT_LEAK_ENV)
                .count(),
            1
        );
    }
}
