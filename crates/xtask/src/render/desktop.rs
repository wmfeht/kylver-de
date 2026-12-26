// SPDX-License-Identifier: MIT

use super::{Path, managed_lines, safe_unquoted, terminated_lines};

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
