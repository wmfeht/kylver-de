// SPDX-License-Identifier: MIT

/// Recognized user-scoped path anchors permitted in sync plugin manifests and plans.
const SYNC_ANCHORS: &[(&str, &str)] = &[
    ("$XDG_CONFIG_HOME/", ".config"),
    ("$XDG_DATA_HOME/", ".local/share"),
    ("$XDG_CACHE_HOME/", ".cache"),
    ("$XDG_STATE_HOME/", ".local/state"),
    ("$HOME/", ""),
];

/// Sensitive home-relative subpaths unconditionally blocked from sync plugin reads and writes.
///
/// Matched segment-by-segment (case-sensitive on Linux) after normalizing redundant `/` and `.`
/// path components.
const FORBIDDEN_HOME_SUBPATHS: &[&[&str]] = &[
    // Credentials, keys & security stores
    &[".ssh"],
    &[".gnupg"],
    &[".pki"],
    &[".local", "share", "keyrings"],
    &[".netrc"],
    &[".aws"],
    &[".kube"],
    &[".docker"],
    &[".password-store"],
    // Shell & session startup / persistence hooks
    &[".bashrc"],
    &[".bash_profile"],
    &[".bash_login"],
    &[".bash_logout"],
    &[".profile"],
    &[".zshrc"],
    &[".zshenv"],
    &[".zprofile"],
    &[".zlogin"],
    &[".zlogout"],
    &[".kshrc"],
    &[".cshrc"],
    &[".tcshrc"],
    &[".xprofile"],
    &[".xinitrc"],
    &[".xsession"],
    &[".xsessionrc"],
    &[".pam_environment"],
    // User execution, autostart, systemd, D-Bus activation & desktop entries
    &[".local", "bin"],
    &[".config", "autostart"],
    &[".config", "systemd"],
    &[".config", "environment.d"],
    &[".local", "share", "systemd"],
    &[".local", "share", "dbus-1"],
    &[".local", "share", "applications"],
    // Git config (core.fsmonitor / core.sshCommand / credential helpers)
    &[".gitconfig"],
    &[".config", "git"],
    // Kylver's own configuration, data, state & plugins
    &[".config", "kylver"],
    &[".local", "share", "kylver"],
    &[".local", "state", "kylver"],
];

/// Returns `true` if `anchor_rel` targets a sensitive home subpath blocked from external sync.
///
/// Accepts either:
/// - a logical anchored path (`$XDG_CONFIG_HOME/...`, `$XDG_DATA_HOME/...`, `$XDG_CACHE_HOME/...`,
///   `$XDG_STATE_HOME/...`, or `$HOME/...`), or
/// - a home-relative path (such as `.ssh/config`, `.config/kylver/theme.toml`, or `.bashrc`).
///
/// Bare anchors (`"$HOME"`, `"$XDG_CONFIG_HOME"`, etc.), unknown `$` variables, tilde paths
/// (`"~"`, `"~/.ssh/..."`), raw absolute `/` paths, NUL bytes, and `..` traversal components are
/// unconditionally treated as forbidden (`true`). Matching is exact-segment and case-sensitive
/// (Linux semantics) after collapsing redundant `/` and `.` segments.
#[must_use]
pub fn is_forbidden_sync_path(anchor_rel: &str) -> bool {
    let path = LogicalPath(anchor_rel);
    if anchor_rel.is_empty() {
        return true;
    }

    let Some(segments) = path.home_relative_segments() else {
        return true;
    };

    if segments.is_empty() {
        return true;
    }

    FORBIDDEN_HOME_SUBPATHS.iter().any(|prefix| {
        segments
            .get(..prefix.len())
            .is_some_and(|start| start == *prefix)
    })
}

fn contains_glob_meta(segment: &str) -> bool {
    segment.contains(['*', '?', '[', ']'])
}

/// Validates and canonically normalizes an anchored logical sync path.
///
/// Accepted anchors:
/// - `$XDG_CONFIG_HOME/<rel>`
/// - `$XDG_DATA_HOME/<rel>`
/// - `$XDG_CACHE_HOME/<rel>`
/// - `$XDG_STATE_HOME/<rel>`
/// - `$HOME/.<dotfile_or_dir>[/<rel>]`
///
/// Rejects raw absolute paths, unanchored relative paths, tilde paths, NUL bytes, `..` traversal
/// segments, non-dotfile paths directly under `$HOME/`, sensitive denylisted subpaths (via
/// [`is_forbidden_sync_path`]), glob metacharacters (`*`, `?`, `[`, `]`) anywhere when
/// `allow_globs` is `false`, and glob metacharacters in top-level app directory segments even when
/// `allow_globs` is `true` (preventing `$HOME/.ss*/*`, `$XDG_CONFIG_HOME/kylve*/*`,
/// `$XDG_DATA_HOME/keyring*/*`, etc.).
///
/// # Errors
/// Returns a descriptive error string explaining why the path was rejected.
pub fn normalize_sync_logical_path(raw: &str, allow_globs: bool) -> Result<String, String> {
    LogicalPath(raw).normalize(allow_globs)
}

struct LogicalPath<'a>(&'a str);

impl LogicalPath<'_> {
    fn anchor(&self) -> Option<(&'static str, &'static str)> {
        SYNC_ANCHORS
            .iter()
            .find(|(prefix, _)| self.0.starts_with(prefix))
            .copied()
    }

    fn normalize(&self, allow_globs: bool) -> Result<String, String> {
        let raw = self.0;
        self.validate_path_syntax(allow_globs)?;
        let Some((anchor_prefix, _home_prefix)) = self.anchor() else {
            return Err(format!(
                "path `{raw}` must start with $XDG_CONFIG_HOME/, $XDG_DATA_HOME/, $XDG_CACHE_HOME/, $XDG_STATE_HOME/, or $HOME/.<dotfile>"
            ));
        };

        let normalized_segments = self.subpath(anchor_prefix)?;
        if allow_globs {
            self.validate_glob_scope(anchor_prefix == "$HOME/", &normalized_segments)?;
        }

        let normalized = format!("{anchor_prefix}{}", normalized_segments.join("/"));
        if is_forbidden_sync_path(&normalized) {
            return Err(format!(
                "path `{raw}` targets a forbidden sensitive location"
            ));
        }
        Ok(normalized)
    }

    fn subpath(&self, anchor_prefix: &str) -> Result<Vec<String>, String> {
        let raw = self.0;
        let rest = &raw[anchor_prefix.len()..];
        let normalized_segments = normalize_relative_segments(rest).ok_or_else(|| {
            format!("path `{raw}` contains forbidden `..` traversal or invalid segments")
        })?;

        if normalized_segments.is_empty() {
            return Err(format!(
                "path `{raw}` must specify a file or subpath beneath `{anchor_prefix}`"
            ));
        }

        let first = normalized_segments[0].as_str();
        if anchor_prefix == "$HOME/" && !is_dotfile(first) {
            return Err(format!(
                "path `{raw}` under $HOME/ must target a dotfile or dot-directory ($HOME/.<name>)"
            ));
        }

        Ok(normalized_segments)
    }

    fn validate_path_syntax(&self, allow_globs: bool) -> Result<(), String> {
        let raw = self.0;
        if raw.is_empty() {
            return Err("path must not be empty".to_owned());
        }
        if raw.contains('\0') {
            return Err("path must not contain NUL bytes".to_owned());
        }
        if raw.starts_with('/') {
            return Err(format!(
                "path `{raw}` must use a user-scoped anchor ($XDG_*_HOME/ or $HOME/.<dotfile>), not an absolute root path"
            ));
        }
        if raw.starts_with('~') {
            return Err(format!(
                "path `{raw}` must use an explicit $XDG_*_HOME/ or $HOME/.<dotfile> anchor, not `~`"
            ));
        }
        if !allow_globs && contains_glob_meta(raw) {
            return Err(format!(
                "write path `{raw}` must not contain glob wildcards (`*`, `?`, `[`, or `]`)"
            ));
        }
        Ok(())
    }

    fn validate_glob_scope(&self, home: bool, segments: &[String]) -> Result<(), String> {
        let raw = self.0;
        let first = segments[0].as_str();
        if contains_glob_meta(first) {
            return Err(format!(
                "read path `{raw}` must not contain glob metacharacters in the top-level directory segment `{first}`"
            ));
        }
        match (home, first) {
            (true, ".config") => {
                if let Some(sub) = segments.get(1).filter(|sub| contains_glob_meta(sub)) {
                    return Err(format!(
                        "read path `{raw}` must not contain glob metacharacters in `.config/{sub}`"
                    ));
                }
            }
            (true, ".local") => {
                if let Some(sub) = segments
                    .iter()
                    .skip(1)
                    .take(2)
                    .find(|sub| contains_glob_meta(sub))
                {
                    return Err(format!(
                        "read path `{raw}` must not contain glob metacharacters under `.local/{sub}`"
                    ));
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn invalid_home_prefix(&self) -> bool {
        self.0.contains('\0') || self.0.starts_with('~')
    }

    fn home_relative_segments(&self) -> Option<Vec<String>> {
        let raw = self.0;
        if self.invalid_home_prefix() {
            return None;
        }

        let Some((anchor, home_prefix)) = self.anchor() else {
            return self.unanchored_segments();
        };
        let rest = &raw[anchor.len()..];
        let rel_segments = normalize_relative_segments(rest)?;
        if rel_segments.is_empty() {
            // Anchored path with no subpath beneath it (e.g. `$XDG_CONFIG_HOME/` or `$HOME/.`)
            return None;
        }
        let mut all: Vec<_> = home_prefix
            .split_terminator('/')
            .map(str::to_owned)
            .collect();
        all.extend(rel_segments);
        Some(all)
    }

    fn unanchored_segments(&self) -> Option<Vec<String>> {
        // Bare anchors, unknown variables and absolute paths are never home-relative.
        if self.0.starts_with(['$', '/']) {
            return None;
        }
        normalize_relative_segments(self.0)
    }
}

fn is_dotfile(first: &str) -> bool {
    first.starts_with('.') && !matches!(first, "." | "..") && first.len() > 1
}

fn normalize_relative_segments(rel: &str) -> Option<Vec<String>> {
    let mut out = Vec::new();
    for segment in rel.split('/') {
        if matches!(segment, "" | ".") {
            continue;
        }
        if segment == ".." || segment.contains('\\') {
            return None;
        }
        out.push(segment.to_owned());
    }
    Some(out)
}
