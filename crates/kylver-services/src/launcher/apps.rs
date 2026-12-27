// SPDX-License-Identifier: MIT

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use crate::icon_lookup::XdgIconCache;
use crate::launcher::model::{AppBadge, DesktopApp};

#[must_use]
pub fn load_desktop_apps(icon_cache: Option<&XdgIconCache>) -> Vec<DesktopApp> {
    let dirs = xdg_application_dirs();
    load_desktop_apps_from(&dirs, icon_cache)
}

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

#[must_use]
pub fn parse_desktop_file(
    desktop_id: &str,
    path: &Path,
    icon_cache: Option<&XdgIconCache>,
) -> Option<DesktopApp> {
    let content = fs::read_to_string(path).ok()?;
    let entry = DesktopEntry::parse(&content);
    let (name, raw_exec) = entry.launch_fields()?;
    let cleaned_exec = strip_desktop_field_codes(raw_exec);
    if cleaned_exec.is_empty() {
        return None;
    }

    let badge = classify_app_badge(
        &cleaned_exec,
        entry.terminal,
        entry.startup_wm_class,
        &entry.categories,
    );
    let icon_name = entry.icon.to_owned();
    let icon_path = if icon_name.is_empty() {
        None
    } else {
        icon_cache.and_then(|cache| cache.resolve(&icon_name, None))
    };

    Some(DesktopApp {
        id: format!("apps.{desktop_id}"),
        desktop_id: desktop_id.to_owned(),
        name: name.to_owned(),
        generic_name: entry.generic_name.to_owned(),
        comment: entry.comment.to_owned(),
        exec: cleaned_exec,
        raw_exec: raw_exec.to_owned(),
        icon_name,
        icon_path,
        keywords: entry.keywords,
        categories: entry.categories,
        terminal: entry.terminal,
        prefers_non_default_gpu: entry.prefers_non_default_gpu,
        startup_wm_class: entry.startup_wm_class.map(str::to_owned),
        badge,
        desktop_file: path.to_path_buf(),
    })
}

#[derive(Default)]
struct DesktopEntry<'a> {
    entry_type: &'a str,
    name: &'a str,
    generic_name: &'a str,
    comment: &'a str,
    icon: &'a str,
    exec: &'a str,
    startup_wm_class: Option<&'a str>,
    keywords: Vec<String>,
    categories: Vec<String>,
    hidden: bool,
    no_display: bool,
    terminal: bool,
    prefers_non_default_gpu: bool,
}

impl<'a> DesktopEntry<'a> {
    fn parse(content: &'a str) -> Self {
        let mut entry = Self::default();
        let mut in_entry = false;
        for line in content.lines().map(str::trim) {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if line.starts_with('[') && line.ends_with(']') {
                in_entry = line == "[Desktop Entry]";
            } else if in_entry && let Some((key, value)) = line.split_once('=') {
                entry.set(key.trim(), value.trim());
            }
        }
        entry
    }

    fn set(&mut self, key: &str, value: &'a str) {
        match key {
            "Type" => self.entry_type = value,
            "Name" => self.name = value,
            "GenericName" => self.generic_name = value,
            "Comment" => self.comment = value,
            "Icon" => self.icon = value,
            "Exec" => self.exec = value,
            "StartupWMClass" => self.startup_wm_class = Some(value),
            "Keywords" => self.keywords = split_semicolon_list(value),
            "Categories" => self.categories = split_semicolon_list(value),
            "Hidden" => self.hidden = value.eq_ignore_ascii_case("true"),
            "NoDisplay" => self.no_display = value.eq_ignore_ascii_case("true"),
            "Terminal" => self.terminal = value.eq_ignore_ascii_case("true"),
            "PrefersNonDefaultGPU" => {
                self.prefers_non_default_gpu = value.eq_ignore_ascii_case("true");
            }
            _ => {}
        }
    }

    fn launch_fields(&self) -> Option<(&'a str, &'a str)> {
        if self.hidden || self.no_display {
            return None;
        }
        if self.entry_type != "Application" {
            return None;
        }
        if self.name.is_empty() || self.exec.is_empty() {
            return None;
        }
        Some((self.name, self.exec))
    }
}

fn split_semicolon_list(value: &str) -> Vec<String> {
    value
        .split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

#[must_use]
pub fn classify_app_badge(
    exec: &str,
    terminal: bool,
    wm_class: Option<&str>,
    categories: &[String],
) -> AppBadge {
    let lower_exec = exec.to_ascii_lowercase();
    let web_exec = ["--app=", "--app-url=", "webapp"]
        .iter()
        .any(|pattern| lower_exec.contains(pattern));
    if web_exec || wm_class.is_some_and(is_web_app_class) {
        return AppBadge::WebApp;
    }
    let tui = terminal
        || ["xdg-terminal-exec", "-tui"]
            .iter()
            .any(|pattern| lower_exec.contains(pattern));
    if tui
        || categories
            .iter()
            .any(|cat| cat.eq_ignore_ascii_case("ConsoleOnly"))
    {
        return AppBadge::Tui;
    }
    AppBadge::None
}

fn is_web_app_class(wm: &str) -> bool {
    let lower = wm.to_ascii_lowercase();
    ["chrome-", "brave-", "msedge-", "webapp-"]
        .iter()
        .any(|prefix| lower.starts_with(prefix))
}

const fn is_desktop_field_code(code: char) -> bool {
    matches!(
        code,
        'f' | 'F' | 'u' | 'U' | 'd' | 'D' | 'n' | 'N' | 'i' | 'c' | 'k' | 'v' | 'm'
    )
}

#[must_use]
pub fn strip_desktop_field_codes(exec: &str) -> String {
    let mut tokens = Vec::new();
    let mut token = ExecToken::default();
    let mut chars = exec.chars().peekable();
    while let Some(ch) = chars.next() {
        match (token.quote, ch) {
            (_, '%') => token.percent(&mut chars),
            (Some(q), c) if q == c => token.delimiter(c, None),
            (None, '\'' | '"') => token.delimiter(ch, Some(ch)),
            (None | Some('"'), '\\') => token.escape(chars.next()),
            (None, c) if c.is_whitespace() => token.flush(&mut tokens),
            _ => token.literal(ch),
        }
    }
    token.flush(&mut tokens);
    tokens.join(" ")
}

#[derive(Default)]
struct ExecToken {
    text: String,
    quote: Option<char>,
    stripped: bool,
    has_content: bool,
}

impl ExecToken {
    fn literal(&mut self, ch: char) {
        self.text.push(ch);
        self.has_content = true;
    }

    fn delimiter(&mut self, ch: char, quote: Option<char>) {
        self.text.push(ch);
        self.quote = quote;
    }

    fn escape(&mut self, next: Option<char>) {
        self.text.push('\\');
        if let Some(ch) = next {
            self.literal(ch);
        }
    }

    fn percent(&mut self, chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
        if chars.next_if(|&ch| is_desktop_field_code(ch)).is_some() {
            self.stripped = true;
        } else {
            chars.next_if_eq(&'%');
            self.literal('%');
        }
    }

    fn flush(&mut self, tokens: &mut Vec<String>) {
        let token = std::mem::take(self);
        // Keep explicit empty quotes, but not quotes left behind by a field code.
        let field_only = token.stripped && !token.has_content;
        if token.text.is_empty() || field_only {
            return;
        }
        tokens.push(token.text);
    }
}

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

    #[test]
    fn parses_prefers_non_default_gpu_flag() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::write(
            dir.path().join("blender.desktop"),
            "[Desktop Entry]\nType=Application\nName=Blender\nExec=blender\nPrefersNonDefaultGPU=true\n",
        )
        .expect("write blender");
        fs::write(
            dir.path().join("notes.desktop"),
            "[Desktop Entry]\nType=Application\nName=Notes\nExec=notes\n",
        )
        .expect("write notes");
        fs::write(
            dir.path().join("explicit-false.desktop"),
            "[Desktop Entry]\nType=Application\nName=Explicit False\nExec=app\nPrefersNonDefaultGPU=false\n",
        )
        .expect("write false");

        let apps = load_desktop_apps_from(&[dir.path().to_path_buf()], None);
        let by_id: HashMap<_, _> = apps
            .iter()
            .map(|a| (a.desktop_id.as_str(), a.prefers_non_default_gpu))
            .collect();
        assert_eq!(by_id.get("blender"), Some(&true));
        assert_eq!(by_id.get("notes"), Some(&false));
        assert_eq!(by_id.get("explicit-false"), Some(&false));
    }
}
