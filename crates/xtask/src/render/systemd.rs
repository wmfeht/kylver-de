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

// Work around NVIDIA R610-R620 vkQueueSubmit host-memory leak (AutoFL interval accumulator).
// Remove once fixed upstream: https://forums.developer.nvidia.com/t/host-memory-leak-in-wayland-explicit-sync-present-path-eglgears-wayland-repro-rtx-5080-610-43-02/371770
pub const NVIDIA_VK_SUBMIT_LEAK_ENV: &str = "Environment=__GL_4718a5=0";

#[derive(Debug, Clone)]
pub struct UnitRenderParams<'a> {
    pub bin_dir: &'a Path,
    pub data_dir: &'a Path,
    pub ensure_malloc_tuning: bool,
    pub ensure_nvidia_vk_workaround: bool,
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
        let line = rewrite_exec(line, "ExecCondition=", &executables);
        directives.observe(line.trim_start(), lines.len());
        lines.push(line);
    }
    directives.finish(
        lines,
        params.ensure_malloc_tuning,
        params.ensure_nvidia_vk_workaround,
    )
}

#[derive(Default)]
struct UnitDirectives {
    managed: bool,
    in_service: bool,
    first_service_end: Option<usize>,
    arena: bool,
    mmap: bool,
    nvidia_vk_workaround: bool,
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
            self.nvidia_vk_workaround |= line_has_active_env_key(trimmed, "__GL_4718a5");
        }
    }

    fn end_section(&mut self, index: usize) {
        if self.in_service {
            self.first_service_end.get_or_insert(index);
        }
    }

    // Inspect all service sections before adding missing directives to the first one.
    fn finish(mut self, mut lines: Vec<String>, tune: bool, nvidia_vk_workaround: bool) -> String {
        self.end_section(lines.len());
        if let Some(mut index) = self.first_service_end {
            insert_env_if_missing(
                &mut lines,
                &mut index,
                tune && !self.arena,
                MALLOC_ARENA_ENV,
            );
            insert_env_if_missing(&mut lines, &mut index, tune && !self.mmap, MALLOC_MMAP_ENV);
            insert_env_if_missing(
                &mut lines,
                &mut index,
                nvidia_vk_workaround && !self.nvidia_vk_workaround,
                NVIDIA_VK_SUBMIT_LEAK_ENV,
            );
        }
        if !self.managed {
            lines.insert(0, MANAGED_MARKER.to_owned());
        }
        super::terminated_lines(&lines)
    }
}

fn insert_env_if_missing(lines: &mut Vec<String>, index: &mut usize, missing: bool, line: &str) {
    if missing {
        lines.insert(*index, line.to_owned());
        *index += 1;
    }
}
