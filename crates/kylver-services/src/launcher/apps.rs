//! Pure-Rust XDG `.desktop` application scanner with field-code stripping, TUI/web-app badge
//! classification, and optional XDG icon resolution.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use crate::icon_lookup::XdgIconCache;
use crate::launcher::model::{AppBadge, DesktopApp};

/// Scans standard XDG application directories for launchable `.desktop` entries.
#[must_use]
pub fn load_desktop_apps(icon_cache: Option<&XdgIconCache>) -> Vec<DesktopApp> {
    let dirs = xdg_application_dirs();
    load_desktop_apps_from(&dirs, icon_cache)
}

/// Scans `.desktop` entries from explicit directories (higher-priority directories first).
///
/// Duplicate desktop IDs (matching file stems) are resolved in favor of the earlier directory,
/// matching the Freedesktop Desktop Entry specification.
#[must_use]
pub fn load_desktop_apps_from(
    dirs: &[PathBuf],
    icon_cache: Option<&XdgIconCache>,
) -> Vec<DesktopApp> {
    let mut seen = HashSet::new();
    let mut apps = Vec::new();

    for dir in dirs {
        let Ok(read_dir) = fs::read_dir(dir) else {
            continue;
        };
        let mut entries: Vec<PathBuf> = read_dir
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("desktop"))
            .collect();
        entries.sort();

        for path in entries {
            let Some(file_stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            if !seen.insert(file_stem.to_owned()) {
                continue;
            }
            if let Some(app) = parse_desktop_file(file_stem, &path, icon_cache) {
                apps.push(app);
            }
        }
    }

    apps.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.desktop_id.cmp(&b.desktop_id))
    });
    apps
}

/// Parses a single `.desktop` file into a [`DesktopApp`], returning `None` if the entry is
/// hidden, `NoDisplay=true`, non-application, or missing required `Name`/`Exec` keys.
#[must_use]
pub fn parse_desktop_file(
    desktop_id: &str,
    path: &Path,
    icon_cache: Option<&XdgIconCache>,
) -> Option<DesktopApp> {
    let content = fs::read_to_string(path).ok()?;
    let mut in_entry = false;
    let mut name = None;
    let mut generic_name = None;
    let mut comment = None;
    let mut icon = None;
    let mut exec = None;
    let mut entry_type = None;
    let mut keywords: Vec<String> = Vec::new();
    let mut categories: Vec<String> = Vec::new();
    let mut hidden = false;
    let mut no_display = false;
    let mut terminal = false;
    let mut startup_wm_class = None;

    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_entry {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let value = value.trim();
        match key {
            "Type" => entry_type = Some(value.to_owned()),
            "Name" => name = Some(value.to_owned()),
            "GenericName" => generic_name = Some(value.to_owned()),
            "Comment" => comment = Some(value.to_owned()),
            "Icon" => icon = Some(value.to_owned()),
            "Exec" => exec = Some(value.to_owned()),
            "StartupWMClass" => startup_wm_class = Some(value.to_owned()),
            "Keywords" => {
                keywords = split_semicolon_list(value);
            }
            "Categories" => {
                categories = split_semicolon_list(value);
            }
            "Hidden" => hidden = value.eq_ignore_ascii_case("true"),
            "NoDisplay" => no_display = value.eq_ignore_ascii_case("true"),
            "Terminal" => terminal = value.eq_ignore_ascii_case("true"),
            _ => {}
        }
    }

    if hidden || no_display {
        return None;
    }
    if entry_type.as_deref() != Some("Application") {
        return None;
    }
    let name = name.filter(|s| !s.is_empty())?;
    let raw_exec = exec.filter(|s| !s.is_empty())?;
    let cleaned_exec = strip_desktop_field_codes(&raw_exec);
    if cleaned_exec.is_empty() {
        return None;
    }

    let badge = classify_app_badge(
        &cleaned_exec,
        terminal,
        startup_wm_class.as_deref(),
        &categories,
    );
    let icon_name = icon.unwrap_or_default();
    let icon_path = if icon_name.is_empty() {
        None
    } else {
        icon_cache.and_then(|cache| cache.resolve(&icon_name, None))
    };

    Some(DesktopApp {
        id: format!("apps.{desktop_id}"),
        desktop_id: desktop_id.to_owned(),
        name,
        generic_name: generic_name.unwrap_or_default(),
        comment: comment.unwrap_or_default(),
        exec: cleaned_exec,
        raw_exec,
        icon_name,
        icon_path,
        keywords,
        categories,
        terminal,
        startup_wm_class,
        badge,
        desktop_file: path.to_path_buf(),
    })
}

fn split_semicolon_list(value: &str) -> Vec<String> {
    value
        .split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Classifies an application entry as a TUI app, browser web app, or standard desktop app.
#[must_use]
pub fn classify_app_badge(
    exec: &str,
    terminal: bool,
    wm_class: Option<&str>,
    categories: &[String],
) -> AppBadge {
    let lower_exec = exec.to_ascii_lowercase();
    if lower_exec.contains("--app=")
        || lower_exec.contains("--app-url=")
        || lower_exec.contains("webapp")
        || wm_class.is_some_and(|wm| {
            let lower = wm.to_ascii_lowercase();
            lower.starts_with("chrome-")
                || lower.starts_with("brave-")
                || lower.starts_with("msedge-")
                || lower.starts_with("webapp-")
        })
    {
        return AppBadge::WebApp;
    }
    if terminal
        || lower_exec.contains("xdg-terminal-exec")
        || lower_exec.contains("-tui")
        || categories
            .iter()
            .any(|cat| cat.eq_ignore_ascii_case("ConsoleOnly"))
    {
        return AppBadge::Tui;
    }
    AppBadge::None
}

/// Returns `true` when `code` is a Freedesktop Desktop Entry `Exec=` field code letter.
const fn is_desktop_field_code(code: char) -> bool {
    matches!(
        code,
        'f' | 'F' | 'u' | 'U' | 'd' | 'D' | 'n' | 'N' | 'i' | 'c' | 'k' | 'v' | 'm'
    )
}

/// Strips Freedesktop `Exec=` field codes (`%f`, `%F`, `%u`, `%U`, `%d`, `%D`, `%n`, `%N`, `%i`,
/// `%c`, `%k`, `%v`, `%m`), unescapes literal `%%` into `%`, preserves unrelated percent
/// sequences (such as `%20` in URLs) and internal spaces inside quoted arguments, and drops
/// tokens that consisted solely of stripped field codes (such as `"%u"` or `'%F'`).
#[must_use]
pub fn strip_desktop_field_codes(exec: &str) -> String {
    let mut tokens: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut in_token = false;
    let mut in_single = false;
    let mut in_double = false;
    let mut saw_field_code = false;
    let mut has_non_quote_content = false;
    let mut chars = exec.chars().peekable();

    let flush_token = |tokens: &mut Vec<String>,
                       current: &mut String,
                       in_token: &mut bool,
                       saw_field_code: &mut bool,
                       has_non_quote_content: &mut bool| {
        if *in_token {
            let tok = std::mem::take(current);
            // Drop tokens whose entire payload came from stripped field codes (e.g. `%u`, `"%F"`).
            if !(*saw_field_code && !*has_non_quote_content) {
                tokens.push(tok);
            }
            *in_token = false;
            *saw_field_code = false;
            *has_non_quote_content = false;
        }
    };

    while let Some(ch) = chars.next() {
        if ch == '%' {
            if let Some(&next) = chars.peek() {
                if next == '%' {
                    chars.next();
                    current.push('%');
                    in_token = true;
                    has_non_quote_content = true;
                    continue;
                }
                if is_desktop_field_code(next) {
                    chars.next();
                    in_token = true;
                    saw_field_code = true;
                    continue;
                }
            }
            current.push('%');
            in_token = true;
            has_non_quote_content = true;
            continue;
        }

        if in_single {
            current.push(ch);
            if ch == '\'' {
                in_single = false;
            } else {
                has_non_quote_content = true;
            }
            continue;
        }

        if in_double {
            match ch {
                '"' => {
                    current.push('"');
                    in_double = false;
                }
                '\\' => {
                    current.push('\\');
                    if let Some(next) = chars.next() {
                        current.push(next);
                        has_non_quote_content = true;
                    }
                }
                _ => {
                    current.push(ch);
                    has_non_quote_content = true;
                }
            }
            continue;
        }

        match ch {
            '\'' => {
                in_single = true;
                in_token = true;
                current.push('\'');
            }
            '"' => {
                in_double = true;
                in_token = true;
                current.push('"');
            }
            '\\' => {
                in_token = true;
                current.push('\\');
                if let Some(next) = chars.next() {
                    current.push(next);
                    has_non_quote_content = true;
                }
            }
            c if c.is_whitespace() => {
                flush_token(
                    &mut tokens,
                    &mut current,
                    &mut in_token,
                    &mut saw_field_code,
                    &mut has_non_quote_content,
                );
            }
            _ => {
                in_token = true;
                has_non_quote_content = true;
                current.push(ch);
            }
        }
    }

    flush_token(
        &mut tokens,
        &mut current,
        &mut in_token,
        &mut saw_field_code,
        &mut has_non_quote_content,
    );

    tokens.join(" ")
}

/// Returns the standard XDG application directories ordered from highest to lowest priority.
#[must_use]
pub fn xdg_application_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(data_home) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        dirs.push(PathBuf::from(data_home).join("applications"));
    } else if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        dirs.push(PathBuf::from(home).join(".local/share/applications"));
    }
    let data_dirs = std::env::var("XDG_DATA_DIRS")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".to_owned());
    for dir in data_dirs.split(':').filter(|s| !s.is_empty()) {
        dirs.push(PathBuf::from(dir).join("applications"));
    }
    dirs
}

/// Converts an arbitrary label into a lowercase ASCII hyphenated slug.
#[must_use]
pub fn slugify(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut last_dash = false;
    for ch in value.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash && !out.is_empty() {
            out.push('-');
            last_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        "item".to_owned()
    } else {
        out
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    #[test]
    fn parses_desktop_entries_strips_field_codes_and_resolves_icons() {
        let dir = tempfile::tempdir().expect("tempdir");
        let apps_dir = dir.path().join("applications");
        let icons_dir = dir.path().join("icons/hicolor/scalable/apps");
        fs::create_dir_all(&apps_dir).expect("mkdir apps");
        fs::create_dir_all(&icons_dir).expect("mkdir icons");
        let icon_file = icons_dir.join("firefox.svg");
        fs::write(&icon_file, b"<svg/>").expect("write icon");

        fs::write(
            apps_dir.join("firefox.desktop"),
            "[Desktop Entry]\nType=Application\nName=Firefox\nGenericName=Web Browser\nExec=firefox --new-window %u %%\nIcon=firefox\nKeywords=web;internet;\nCategories=Network;WebBrowser;\n",
        )
        .expect("write firefox");
        fs::write(
            apps_dir.join("hidden.desktop"),
            "[Desktop Entry]\nType=Application\nName=Hidden\nExec=true\nNoDisplay=true\n",
        )
        .expect("write hidden");
        fs::write(
            apps_dir.join("link.desktop"),
            "[Desktop Entry]\nType=Link\nName=Docs\nURL=https://example.org\n",
        )
        .expect("write link");

        let icon_cache =
            XdgIconCache::with_roots(16, vec![dir.path().join("icons")], Some(Vec::new()));
        let apps = load_desktop_apps_from(&[apps_dir], Some(&icon_cache));
        assert_eq!(apps.len(), 1);
        assert_eq!(apps[0].id, "apps.firefox");
        assert_eq!(apps[0].desktop_id, "firefox");
        assert_eq!(apps[0].name, "Firefox");
        assert_eq!(apps[0].description(), "Web Browser");
        assert_eq!(apps[0].exec, "firefox --new-window %");
        assert_eq!(apps[0].icon_path.as_deref(), Some(icon_file.as_path()));
        assert_eq!(apps[0].badge, AppBadge::None);
        assert!(apps[0].keywords.contains(&"internet".to_owned()));
    }

    #[test]
    fn higher_priority_dir_shadows_lower_priority_desktop_id() {
        let dir = tempfile::tempdir().expect("tempdir");
        let user_apps = dir.path().join("user");
        let sys_apps = dir.path().join("sys");
        fs::create_dir_all(&user_apps).expect("mkdir user");
        fs::create_dir_all(&sys_apps).expect("mkdir sys");

        fs::write(
            user_apps.join("foot.desktop"),
            "[Desktop Entry]\nType=Application\nName=Foot Custom\nExec=foot --custom\n",
        )
        .expect("write user foot");
        fs::write(
            sys_apps.join("foot.desktop"),
            "[Desktop Entry]\nType=Application\nName=Foot System\nExec=foot\n",
        )
        .expect("write sys foot");

        let apps = load_desktop_apps_from(&[user_apps, sys_apps], None);
        assert_eq!(apps.len(), 1);
        assert_eq!(apps[0].name, "Foot Custom");
        assert_eq!(apps[0].exec, "foot --custom");
    }

    #[test]
    fn classifies_tui_and_web_app_badges() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::write(
            dir.path().join("grafana.desktop"),
            "[Desktop Entry]\nType=Application\nName=Grafana\nExec=chromium --app=https://grafana.internal\n",
        )
        .expect("write grafana");
        fs::write(
            dir.path().join("btop.desktop"),
            "[Desktop Entry]\nType=Application\nName=btop\nExec=btop\nTerminal=true\n",
        )
        .expect("write btop");
        fs::write(
            dir.path().join("chat.desktop"),
            "[Desktop Entry]\nType=Application\nName=Chat\nExec=brave https://chat.example\nStartupWMClass=brave-chat\n",
        )
        .expect("write chat");

        let apps = load_desktop_apps_from(&[dir.path().to_path_buf()], None);
        let by_id: HashMap<_, _> = apps.iter().map(|a| (a.id.as_str(), a.badge)).collect();
        assert_eq!(by_id.get("apps.grafana"), Some(&AppBadge::WebApp));
        assert_eq!(by_id.get("apps.chat"), Some(&AppBadge::WebApp));
        assert_eq!(by_id.get("apps.btop"), Some(&AppBadge::Tui));
    }

    #[test]
    fn strip_desktop_field_codes_preserves_quotes_urls_and_drops_quoted_field_codes() {
        assert_eq!(
            strip_desktop_field_codes(r#"app --title "My   Cool   App" "%F" '%u' %U %%"#),
            r#"app --title "My   Cool   App" %"#
        );
        assert_eq!(
            strip_desktop_field_codes(
                r#"chromium --app="https://example.com/my%20app?q=100%%" "%u""#
            ),
            r#"chromium --app="https://example.com/my%20app?q=100%""#
        );
        // Verify cleaned exec round-trips through parse_exec_argv preserving multi-space quoted arg.
        let cleaned = strip_desktop_field_codes(r#"editor --name "Two  Spaces" "%F""#);
        assert_eq!(
            crate::launcher::actions::parse_exec_argv(&cleaned),
            vec!["editor", "--name", "Two  Spaces"]
        );
    }
}
