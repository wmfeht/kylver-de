// SPDX-License-Identifier: MIT

use super::{MANAGED_MARKER, Path, rewrite_exec, safe_unquoted};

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

#[must_use]
pub fn format_systemd_exec_path(path: &Path) -> String {
    let raw = path.to_string_lossy();
    if safe_unquoted(&raw) {
        raw.into_owned()
    } else {
        format!("\"{}\"", escape_systemd_quoted(&raw))
    }
}

pub const MALLOC_ARENA_ENV: &str = "Environment=MALLOC_ARENA_MAX=2";

pub const MALLOC_MMAP_ENV: &str = "Environment=MALLOC_MMAP_THRESHOLD_=131072";

#[derive(Debug, Clone)]
pub struct UnitRenderParams<'a> {
    pub bin_dir: &'a Path,
    pub data_dir: &'a Path,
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

#[must_use]
pub fn render_systemd_unit(template: &str, params: &UnitRenderParams<'_>) -> String {
    let kylver_bin = params.bin_dir.join("kylver");
    let shell_bin = params.bin_dir.join("kylver-shell");
    let broker_exec = format_systemd_exec_path(&params.bin_dir.join("kylver-broker"));
    let portal_bin = params.bin_dir.join("kylver-portal");
    let kylver_exec = format_systemd_exec_path(&kylver_bin);
    let shell_exec = format_systemd_exec_path(&shell_bin);
    let portal_exec = format_systemd_exec_path(&portal_bin);
    let bin_dir_escaped = escape_systemd_quoted(&params.bin_dir.to_string_lossy());
    let data_dir_escaped = escape_systemd_quoted(&params.data_dir.to_string_lossy());
    let kylver_escaped = escape_systemd_quoted(&kylver_bin.to_string_lossy());
    let shell_escaped = escape_systemd_quoted(&shell_bin.to_string_lossy());
    let portal_escaped = escape_systemd_quoted(&portal_bin.to_string_lossy());

    let executables = [
        ("/usr/bin/kylver-shell", shell_exec.as_str()),
        ("/usr/bin/kylver-broker", broker_exec.as_str()),
        ("/usr/bin/kylver-portal", portal_exec.as_str()),
        ("/usr/bin/kylver", kylver_exec.as_str()),
    ];
    let mut lines = Vec::new();
    let mut directives = UnitDirectives::default();
    for raw_line in template.lines() {
        let line = raw_line
            .replace("@BIN_DIR@", &bin_dir_escaped)
            .replace("@DATA_DIR@", &data_dir_escaped)
            .replace("@KYLVER_BIN@", &kylver_escaped)
            .replace("@SHELL_BIN@", &shell_escaped)
            .replace("@PORTAL_BIN@", &portal_escaped);
        let line = rewrite_exec(line, "ExecStart=", &executables);
        directives.observe(line.trim_start(), lines.len());
        lines.push(line);
    }
    directives.finish(lines, params.ensure_malloc_tuning)
}

#[derive(Default)]
struct UnitDirectives {
    managed: bool,
    in_service: bool,
    first_service_end: Option<usize>,
    arena: bool,
    mmap: bool,
}

impl UnitDirectives {
    fn observe(&mut self, trimmed: &str, index: usize) {
        if trimmed == MANAGED_MARKER {
            self.managed = true;
        }
        if trimmed.starts_with('[') && trimmed.trim_end().ends_with(']') {
            self.end_section(index);
            self.in_service = trimmed.trim_end() == "[Service]";
        } else if self.in_service {
            self.arena |= line_has_active_env_key(trimmed, "MALLOC_ARENA_MAX");
            self.mmap |= line_has_active_env_key(trimmed, "MALLOC_MMAP_THRESHOLD_");
        }
    }

    fn end_section(&mut self, index: usize) {
        if self.in_service {
            self.first_service_end.get_or_insert(index);
        }
    }

    // Inspect all service sections before adding missing directives to the first one.
    fn finish(mut self, mut lines: Vec<String>, tune: bool) -> String {
        self.end_section(lines.len());
        if tune && let Some(mut index) = self.first_service_end {
            if !self.arena {
                lines.insert(index, MALLOC_ARENA_ENV.to_owned());
                index += 1;
            }
            if !self.mmap {
                lines.insert(index, MALLOC_MMAP_ENV.to_owned());
            }
        }
        if !self.managed {
            lines.insert(0, MANAGED_MARKER.to_owned());
        }
        super::terminated_lines(&lines)
    }
}
