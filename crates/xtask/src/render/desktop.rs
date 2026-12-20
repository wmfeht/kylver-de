// SPDX-License-Identifier: MIT

use super::{Path, managed_lines, safe_unquoted, terminated_lines};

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
    if safe_unquoted(&raw) {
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

    terminated_lines(&lines)
}

/// Renders `data/kylver-settings.desktop` for application menu installation
/// (`share/applications/`), adding `# managed-by: kylver` and pointing `Exec=` at the installed
/// `kylver-settings` binary path.
#[must_use]
pub fn render_settings_desktop(template: &str, bin_dir: &Path) -> String {
    let settings_bin = bin_dir.join("kylver-settings");
    let exec_path = format_desktop_exec_path(&settings_bin);

    let lines = template
        .lines()
        .map(|line| {
            if line.starts_with("Exec=") {
                format!("Exec={exec_path}")
            } else {
                line.to_owned()
            }
        })
        .collect();

    managed_lines(lines)
}
