use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use kylver_services::launcher::{
    AppBadge, BuiltInMenuRoute, DesktopApp, LauncherSnapshot, MenuKind, OpenWindowEntry, PinStore,
    RecentFile, ResolvedRoute, RowSection, build_display_rows, build_exec_command,
    build_kylver_menu_tree, format_relative_time, fuzzy_subsequence_score, matches_query,
    parse_exec_argv, parse_iso8601_unix, parse_recent_xbel, parse_route_input, resolve_route,
    search_launcher, strip_desktop_field_codes,
};
use serde::{Deserialize, Serialize};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum LauncherAction {
    AddApp {
        desktop_id: String,
        name: String,
        keywords: Vec<String>,
        exec: String,
        terminal: bool,
    },
    RemoveApp(String),
    SetPresets(Vec<String>),
    AddWindow {
        id: u64,
        app_id: String,
        title: String,
        workspace_id: u32,
        focused: bool,
    },
    ClearWindows,
    PinItem(String),
    UnpinItem(String),
    ToggleShowOpenWindows,
    ResolveRouteCheck(String),
    SearchCheck {
        active_menu: String,
        query: String,
    },
    ExecParseCheck {
        raw_exec: String,
        terminal: bool,
    },
    XbelParseCheck {
        entries: Vec<XbelSpec>,
        limit: usize,
        now_unix: i64,
    },
    Iso8601Check(String),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct XbelSpec {
    pub href: String,
    pub modified: Option<String>,
    pub visited: Option<String>,
    pub attr_quote: char,
    pub extra_attr: Option<String>,
}

pub struct LauncherApp {
    pub apps: Vec<DesktopApp>,
    pub presets: Vec<String>,
    pub windows: Vec<OpenWindowEntry>,
    pub recent: Vec<RecentFile>,
    pub pins: PinStore,
    pub show_open_windows: bool,
    pub last_route_input: Option<String>,
    pub last_resolved: Option<ResolvedRoute>,
    pub err: Option<(String, String)>,
}

impl LauncherApp {
    fn snapshot(&self) -> LauncherSnapshot {
        let menu_tree = build_kylver_menu_tree(&self.apps, &self.presets);
        LauncherSnapshot {
            apps: self.apps.clone(),
            open_windows: self.windows.clone(),
            recent_files: self.recent.clone(),
            pins: self.pins.clone(),
            menu_tree,
            command_history: kylver_services::CommandHistoryStore::default(),
            path_executables: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct LauncherSnap {
    pub app_count: usize,
    pub preset_count: usize,
    pub window_count: usize,
    pub recent_count: usize,
    pub pin_count: usize,
    pub show_open_windows: bool,
}

pub struct LauncherHost;

impl Host for LauncherHost {
    type App = LauncherApp;
    type Action = LauncherAction;
    type Reply = ();
    type Snap = LauncherSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<LauncherApp, Failure> {
        let recent = vec![
            RecentFile {
                path: PathBuf::from("/home/alice/docs/report.pdf"),
                name: "report.pdf".to_owned(),
                parent_display: "~/docs".to_owned(),
                is_dir: false,
                modified_unix: 1_760_000_000,
                relative_time: "5 min ago".to_owned(),
            },
            RecentFile {
                path: PathBuf::from("/home/alice/work/firefox-notes.md"),
                name: "firefox-notes.md".to_owned(),
                parent_display: "~/work".to_owned(),
                is_dir: false,
                modified_unix: 1_759_999_000,
                relative_time: "22 min ago".to_owned(),
            },
        ];
        Ok(LauncherApp {
            apps: vec![make_app(
                "foot",
                "Foot Terminal",
                vec!["shell".to_owned(), "term".to_owned()],
                "foot",
                false,
            )],
            presets: vec!["kylver-dark".to_owned(), "tokyo-night".to_owned()],
            windows: Vec::new(),
            recent,
            pins: PinStore::default(),
            show_open_windows: true,
            last_route_input: None,
            last_resolved: None,
            err: None,
        })
    }

    fn act(
        &self,
        app: &mut LauncherApp,
        action: LauncherAction,
        _ctx: &HostCtx,
    ) -> Result<(), Failure> {
        app.err = None;
        match action {
            LauncherAction::AddApp {
                desktop_id,
                name,
                keywords,
                exec,
                terminal,
            } => {
                let cleaned = strip_desktop_field_codes(&exec);
                if !cleaned.is_empty() {
                    app.apps.retain(|a| a.desktop_id != desktop_id);
                    app.apps
                        .push(make_app(&desktop_id, &name, keywords, &cleaned, terminal));
                }
            }
            LauncherAction::RemoveApp(desktop_id) => {
                app.apps.retain(|a| a.desktop_id != desktop_id);
            }
            LauncherAction::SetPresets(presets) => {
                app.presets = presets;
            }
            LauncherAction::AddWindow {
                id,
                app_id,
                title,
                workspace_id,
                focused,
            } => {
                app.windows.retain(|w| w.window_id != id);
                app.windows.push(OpenWindowEntry {
                    window_id: id,
                    app_id,
                    title,
                    workspace_id,
                    focused,
                    floating: false,
                    fullscreen: false,
                });
            }
            LauncherAction::ClearWindows => {
                app.windows.clear();
            }
            LauncherAction::PinItem(id) => {
                let _ = app.pins.pin(&id);
            }
            LauncherAction::UnpinItem(id) => {
                let _ = app.pins.unpin(&id);
            }
            LauncherAction::ToggleShowOpenWindows => {
                app.show_open_windows = !app.show_open_windows;
            }
            LauncherAction::ResolveRouteCheck(raw) => {
                let snap = app.snapshot();
                let tree = &snap.menu_tree;
                let parsed = parse_route_input(&raw);
                let resolved = resolve_route(tree, &raw);
                app.last_route_input = Some(raw.clone());
                app.last_resolved = Some(resolved.clone());

                // Verify snapshot.resolve_route agrees with free function resolve_route.
                if snap.resolve_route(&raw) != resolved {
                    app.err = Some((
                        "resolve-route-method-agrees".to_owned(),
                        format!("snapshot.resolve_route({raw:?}) != resolve_route"),
                    ));
                    return Ok(());
                }

                // If parsed is None, must fall back to Root.
                if parsed.is_none()
                    && resolved != ResolvedRoute::BuiltInRoute(BuiltInMenuRoute::Root)
                {
                    app.err = Some((
                        "empty-route-falls-back-root".to_owned(),
                        format!("parse_route_input({raw:?}) was None but resolved to {resolved:?}"),
                    ));
                    return Ok(());
                }

                // Resolved route invariants.
                match &resolved {
                    ResolvedRoute::BuiltInRoute(route) => {
                        if resolved.submenu_id().is_some() {
                            app.err = Some((
                                "builtin-no-submenu-id".to_owned(),
                                format!("BuiltInRoute({route:?}) returned submenu_id"),
                            ));
                        }
                        if resolved.canonical_route_key() != format!("builtin:{}", route.as_str()) {
                            app.err = Some((
                                "builtin-canonical-key".to_owned(),
                                format!("unexpected canonical key for {route:?}"),
                            ));
                        }
                    }
                    ResolvedRoute::Submenu(path) => {
                        if path.is_empty() {
                            app.err = Some((
                                "submenu-non-empty-path".to_owned(),
                                format!("Submenu returned empty path for {raw:?}"),
                            ));
                        }
                        for node_id in path {
                            if node_id == "root" || tree.get(node_id).is_none() {
                                app.err = Some((
                                    "submenu-valid-nodes".to_owned(),
                                    format!(
                                        "Submenu path {path:?} contains invalid node {node_id:?}"
                                    ),
                                ));
                                break;
                            }
                        }
                        if let Some(last) = path.last()
                            && let Some(item) = tree.get(last)
                            && item.kind == MenuKind::App
                        {
                            app.err = Some((
                                "route-never-resolves-app".to_owned(),
                                format!("resolve_route({raw:?}) resolved to App {last:?}"),
                            ));
                        }
                    }
                    ResolvedRoute::Action {
                        item_id,
                        parent_path,
                        ..
                    } => {
                        match tree.get(item_id) {
                            None => {
                                app.err = Some((
                                    "action-exists-in-tree".to_owned(),
                                    format!("Action item_id {item_id:?} not in tree"),
                                ));
                            }
                            Some(item) => {
                                if item.kind == MenuKind::App {
                                    app.err = Some((
                                        "route-never-resolves-app".to_owned(),
                                        format!(
                                            "resolve_route({raw:?}) resolved to App {item_id:?}"
                                        ),
                                    ));
                                }
                                if item.is_container() {
                                    app.err = Some((
                                        "action-not-container".to_owned(),
                                        format!(
                                            "resolve_route({raw:?}) returned Action for container {item_id:?}"
                                        ),
                                    ));
                                }
                            }
                        }
                        for pid in parent_path {
                            if pid == "root" || tree.get(pid).is_none() {
                                app.err = Some((
                                    "action-valid-parent-path".to_owned(),
                                    format!(
                                        "Action {item_id:?} has invalid parent_path {parent_path:?}"
                                    ),
                                ));
                                break;
                            }
                        }
                    }
                    ResolvedRoute::ModalRedirect { modal_id, .. } => {
                        if modal_id.trim().is_empty() {
                            app.err = Some((
                                "modal-redirect-non-empty".to_owned(),
                                format!("ModalRedirect returned empty modal_id for {raw:?}"),
                            ));
                        }
                    }
                }

                // JSON wrapper equivalence: if raw is a plain non-JSON, non-quoted route token,
                // wrapping it in {"route": raw} must resolve identically!
                let trimmed = raw.trim();
                if !trimmed.is_empty() && !trimmed.starts_with('{') && !trimmed.starts_with('"') {
                    let wrapped = serde_json::json!({ "route": trimmed }).to_string();
                    let via_json = resolve_route(tree, &wrapped);
                    if via_json != resolved {
                        app.err = Some((
                            "json-route-equivalence".to_owned(),
                            format!(
                                "resolve_route({raw:?})={resolved:?} != resolve_route({wrapped:?})={via_json:?}"
                            ),
                        ));
                    }
                }
            }
            LauncherAction::SearchCheck { active_menu, query } => {
                let snap = app.snapshot();
                let rows = search_launcher(&snap, &active_menu, &query, app.show_open_windows);
                let direct = build_display_rows(
                    &snap.menu_tree,
                    &snap.pins,
                    &snap.open_windows,
                    &snap.recent_files,
                    &active_menu,
                    &query,
                    app.show_open_windows,
                );
                if rows != direct {
                    app.err = Some((
                        "search-launcher-agrees".to_owned(),
                        "search_launcher != build_display_rows".to_owned(),
                    ));
                    return Ok(());
                }

                // Never surface root item in any display row.
                if rows.iter().any(|r| r.item_id == "root") {
                    app.err = Some((
                        "no-root-row".to_owned(),
                        format!("root appeared in rows for menu={active_menu:?} query={query:?}"),
                    ));
                    return Ok(());
                }

                let trimmed = query.trim();
                if !trimmed.is_empty() {
                    // Must be sorted by (score, label.to_lowercase(), item_id).
                    for pair in rows.windows(2) {
                        let a = &pair[0];
                        let b = &pair[1];
                        let key_a = (a.score, a.label.to_lowercase(), &a.item_id);
                        let key_b = (b.score, b.label.to_lowercase(), &b.item_id);
                        if key_a > key_b {
                            app.err = Some((
                                "search-rows-sorted".to_owned(),
                                format!(
                                    "search rows out of order: {:?} > {:?}",
                                    (a.score, &a.label, &a.item_id),
                                    (b.score, &b.label, &b.item_id)
                                ),
                            ));
                            return Ok(());
                        }
                    }

                    // If show_open_windows is false, no window rows may appear.
                    if !app.show_open_windows
                        && rows.iter().any(|r| r.section == RowSection::Windows)
                    {
                        app.err = Some((
                            "respect-hide-open-windows".to_owned(),
                            format!(
                                "window row returned while show_open_windows=false (menu={active_menu:?}, query={query:?})"
                            ),
                        ));
                        return Ok(());
                    }

                    // Unique item_ids in search results.
                    let mut seen = BTreeSet::new();
                    for r in &rows {
                        if !seen.insert(&r.item_id) {
                            app.err = Some((
                                "search-unique-item-ids".to_owned(),
                                format!(
                                    "duplicate item_id {:?} in search results for menu={active_menu:?} query={query:?}",
                                    r.item_id
                                ),
                            ));
                            return Ok(());
                        }
                    }

                    // All menu tree items returned under a specific submenu must be descendants of it.
                    let effective_active = match active_menu.as_str() {
                        "windows" | "recent" => active_menu.as_str(),
                        "themes" if snap.menu_tree.get("appearance.themes").is_some() => {
                            "appearance.themes"
                        }
                        "power" if snap.menu_tree.get("session").is_some() => "session",
                        other if snap.menu_tree.get(other).is_some() => other,
                        _ => "root",
                    };
                    for r in &rows {
                        if !matches!(r.section, RowSection::Windows | RowSection::Recent)
                            && !snap
                                .menu_tree
                                .is_descendant_of(&r.item_id, effective_active)
                        {
                            app.err = Some((
                                "search-descendant-scope".to_owned(),
                                format!(
                                    "row {:?} is not a descendant of active menu {:?}",
                                    r.item_id, effective_active
                                ),
                            ));
                            return Ok(());
                        }
                    }
                } else {
                    // Empty query: check mode-specific invariants.
                    match active_menu.as_str() {
                        "windows" => {
                            if rows.len() != app.windows.len()
                                || rows.iter().any(|r| r.section != RowSection::Windows)
                            {
                                app.err = Some((
                                    "windows-view-exact".to_owned(),
                                    format!(
                                        "windows view len {} != {}",
                                        rows.len(),
                                        app.windows.len()
                                    ),
                                ));
                            }
                        }
                        "recent" => {
                            if rows.len() != app.recent.len()
                                || rows.iter().any(|r| r.section != RowSection::Recent)
                            {
                                app.err = Some((
                                    "recent-view-exact".to_owned(),
                                    format!(
                                        "recent view len {} != {}",
                                        rows.len(),
                                        app.recent.len()
                                    ),
                                ));
                            }
                        }
                        "apps" => {
                            for pair in rows.windows(2) {
                                let a = &pair[0];
                                let b = &pair[1];
                                let key_a = (a.label.to_lowercase(), &a.item_id);
                                let key_b = (b.label.to_lowercase(), &b.item_id);
                                if key_a > key_b {
                                    app.err = Some((
                                        "apps-view-sorted".to_owned(),
                                        format!(
                                            "apps view unsorted: {:?} > {:?}",
                                            a.label, b.label
                                        ),
                                    ));
                                    break;
                                }
                            }
                        }
                        "root" => {
                            // Pinned rows must all precede Main rows, and each section must have
                            // unique item_ids (a pinned direct child of root intentionally appears
                            // once in Pinned and once in Main with pinned=true).
                            let mut seen_non_pinned = false;
                            let mut seen_pinned_ids = BTreeSet::new();
                            let mut seen_main_ids = BTreeSet::new();
                            for r in &rows {
                                if r.section == RowSection::Pinned {
                                    if seen_non_pinned {
                                        app.err = Some((
                                            "pinned-before-main".to_owned(),
                                            "Pinned row appeared after non-Pinned row on root"
                                                .to_owned(),
                                        ));
                                        break;
                                    }
                                    if !seen_pinned_ids.insert(&r.item_id) {
                                        app.err = Some((
                                            "root-unique-pinned-ids".to_owned(),
                                            format!(
                                                "duplicate item_id {:?} in root Pinned section",
                                                r.item_id
                                            ),
                                        ));
                                        break;
                                    }
                                } else {
                                    seen_non_pinned = true;
                                    if !seen_main_ids.insert(&r.item_id) {
                                        app.err = Some((
                                            "root-unique-main-ids".to_owned(),
                                            format!(
                                                "duplicate item_id {:?} in root Main section",
                                                r.item_id
                                            ),
                                        ));
                                        break;
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            LauncherAction::ExecParseCheck { raw_exec, terminal } => {
                let stripped = strip_desktop_field_codes(&raw_exec);
                // Stripping field codes must be idempotent when no literal `%%` was present.
                if !raw_exec.contains("%%") {
                    let stripped_twice = strip_desktop_field_codes(&stripped);
                    if stripped != stripped_twice {
                        app.err = Some((
                            "strip-field-codes-idempotent".to_owned(),
                            format!(
                                "strip_desktop_field_codes not idempotent on {raw_exec:?}: {stripped:?} -> {stripped_twice:?}"
                            ),
                        ));
                        return Ok(());
                    }
                }
                let argv = parse_exec_argv(&stripped);
                let cmd_res =
                    build_exec_command(&stripped, terminal, Some("tok-abc"), Some(("foot", &[])));
                let has_non_empty_prog = argv.first().is_some_and(|p| !p.trim().is_empty());
                if has_non_empty_prog {
                    match cmd_res {
                        Ok(cmd) => {
                            let strips_wayland_socket = cmd.get_envs().any(|(k, v)| {
                                k == std::ffi::OsStr::new("WAYLAND_SOCKET") && v.is_none()
                            });
                            if !strips_wayland_socket {
                                app.err = Some((
                                    "exec-strips-wayland-socket".to_owned(),
                                    "build_exec_command did not remove WAYLAND_SOCKET".to_owned(),
                                ));
                            }
                        }
                        Err(e) => {
                            app.err = Some((
                                "exec-valid-prog-builds".to_owned(),
                                format!("build_exec_command failed for valid argv {argv:?}: {e}"),
                            ));
                        }
                    }
                } else if cmd_res.is_ok() {
                    app.err = Some((
                        "exec-empty-prog-rejected".to_owned(),
                        format!("build_exec_command accepted empty program for {stripped:?}"),
                    ));
                }
            }
            LauncherAction::XbelParseCheck {
                entries,
                limit,
                now_unix,
            } => {
                let mut xml =
                    String::from(r#"<?xml version="1.0" encoding="UTF-8"?><xbel version="1.0">"#);
                for spec in &entries {
                    let q = spec.attr_quote;
                    xml.push_str("\n  <bookmark ");
                    if let Some(ref extra) = spec.extra_attr {
                        xml.push_str(extra);
                        xml.push(' ');
                    }
                    xml.push_str(&format!("href={q}{}{q}", spec.href));
                    if let Some(ref m) = spec.modified {
                        xml.push_str(&format!(" modified={q}{m}{q}"));
                    }
                    if let Some(ref v) = spec.visited {
                        xml.push_str(&format!(" visited={q}{v}{q}"));
                    }
                    xml.push_str("/>");
                }
                xml.push_str("\n</xbel>");

                let parsed =
                    parse_recent_xbel(&xml, Some(Path::new("/home/alice")), now_unix, false, limit);
                if parsed.len() > limit {
                    app.err = Some((
                        "xbel-respects-limit".to_owned(),
                        format!("returned {} entries > limit {limit}", parsed.len()),
                    ));
                    return Ok(());
                }
                let mut seen_paths = BTreeSet::new();
                for item in &parsed {
                    if !seen_paths.insert(item.path.clone()) {
                        app.err = Some((
                            "xbel-unique-paths".to_owned(),
                            format!("duplicate path {:?} in parse_recent_xbel", item.path),
                        ));
                        return Ok(());
                    }
                    if item.path.to_string_lossy().contains('\0') {
                        app.err = Some((
                            "xbel-no-nul-path".to_owned(),
                            format!("NUL byte leaked into path {:?}", item.path),
                        ));
                        return Ok(());
                    }
                }
                for pair in parsed.windows(2) {
                    let a = &pair[0];
                    let b = &pair[1];
                    let ord_ok = a.modified_unix > b.modified_unix
                        || (a.modified_unix == b.modified_unix
                            && a.name.to_lowercase() <= b.name.to_lowercase());
                    if !ord_ok {
                        app.err = Some((
                            "xbel-sorted-newest-first".to_owned(),
                            format!("unsorted XBEL output: {a:?} before {b:?}"),
                        ));
                        return Ok(());
                    }
                }

                // Check duplicate-path recency invariant: if the same valid file URI appears
                // multiple times with different valid ISO-8601 modified timestamps, the newest
                // timestamp should win (not blindly keeping an older duplicate).
                let mut max_ts_by_href: BTreeMap<&str, i64> = BTreeMap::new();
                for spec in &entries {
                    if spec.extra_attr.is_none()
                        && spec.href.starts_with("file:///home/alice/")
                        && !spec.href.contains('%')
                        && !spec.href.contains('&')
                        && let Some(ref m) = spec.modified
                        && let Some(ts) = parse_iso8601_unix(m)
                    {
                        let entry = max_ts_by_href.entry(spec.href.as_str()).or_insert(ts);
                        if ts > *entry {
                            *entry = ts;
                        }
                    }
                }
                if limit >= entries.len() {
                    for (href, max_ts) in max_ts_by_href {
                        let expected_path = PathBuf::from(&href["file://".len()..]);
                        if let Some(found) = parsed.iter().find(|r| r.path == expected_path)
                            && found.modified_unix < max_ts
                        {
                            app.err = Some((
                                "xbel-dup-keeps-newest-timestamp".to_owned(),
                                format!(
                                    "duplicate XBEL path {:?} kept modified_unix={} < max_ts={max_ts}",
                                    expected_path, found.modified_unix
                                ),
                            ));
                            return Ok(());
                        }
                    }
                }

                // Exercise format_relative_time bounds without panicking.
                for ts in [i64::MIN, -1, 0, now_unix - 10, now_unix, now_unix + 3600] {
                    let rel = format_relative_time(ts, now_unix);
                    if rel.is_empty() {
                        app.err = Some((
                            "relative-time-non-empty".to_owned(),
                            format!("format_relative_time({ts}, {now_unix}) returned empty"),
                        ));
                        return Ok(());
                    }
                }
            }
            LauncherAction::Iso8601Check(raw_ts) => {
                if let Some(ts) = parse_iso8601_unix(&raw_ts) {
                    // Verify that clearly invalid calendar/time strings are NOT accepted.
                    let s = raw_ts.trim();
                    let valid_seps = s.len() >= 19
                        && s.as_bytes().get(4) == Some(&b'-')
                        && s.as_bytes().get(7) == Some(&b'-')
                        && matches!(s.as_bytes().get(10), Some(b'T' | b't' | b' '))
                        && s.as_bytes().get(13) == Some(&b':')
                        && s.as_bytes().get(16) == Some(&b':');
                    let hour_ok = s
                        .get(11..13)
                        .and_then(|h| h.parse::<u32>().ok())
                        .is_some_and(|h| h <= 23);
                    let min_ok = s
                        .get(14..16)
                        .and_then(|m| m.parse::<u32>().ok())
                        .is_some_and(|m| m <= 59);
                    let sec_ok = s
                        .get(17..19)
                        .and_then(|sec| sec.parse::<u32>().ok())
                        .is_some_and(|sec| sec <= 60);
                    if !valid_seps || !hour_ok || !min_ok || !sec_ok {
                        app.err = Some((
                            "iso8601-validates-time-fields".to_owned(),
                            format!(
                                "parse_iso8601_unix({raw_ts:?}) accepted invalid timestamp as {ts}"
                            ),
                        ));
                    }
                }
            }
        }
        Ok(())
    }

    fn observe(&self, app: &LauncherApp, _ctx: &HostCtx) -> Option<LauncherSnap> {
        Some(LauncherSnap {
            app_count: app.apps.len(),
            preset_count: app.presets.len(),
            window_count: app.windows.len(),
            recent_count: app.recent.len(),
            pin_count: app.pins.ids().len(),
            show_open_windows: app.show_open_windows,
        })
    }
}

fn make_app(
    desktop_id: &str,
    name: &str,
    keywords: Vec<String>,
    exec: &str,
    terminal: bool,
) -> DesktopApp {
    DesktopApp {
        id: format!("apps.{desktop_id}"),
        desktop_id: desktop_id.to_owned(),
        name: name.to_owned(),
        generic_name: String::new(),
        comment: format!("Launch {name}"),
        exec: exec.to_owned(),
        raw_exec: exec.to_owned(),
        icon_name: desktop_id.to_owned(),
        icon_path: None,
        keywords,
        categories: vec!["Utility".to_owned()],
        terminal,
        startup_wm_class: None,
        badge: if terminal {
            AppBadge::Tui
        } else {
            AppBadge::None
        },
        desktop_file: PathBuf::from(format!("/usr/share/applications/{desktop_id}.desktop")),
    }
}

pub struct LauncherSearchRoutesTest;

impl Test for LauncherSearchRoutesTest {
    type State = ();
    type Action = LauncherAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "launcher-search-routes".to_owned(),
            description: Some(
                "Launcher menu tree, route parsing/resolution, ranked search, exec parsing, and XBEL recent files".to_owned(),
            ),
            max_steps: Some(25),
            bug: None,
            services: None,
            hosts: vec!["launcher".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("launcher", LauncherHost)
    }

    fn state(&self) -> () {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<LauncherAction>> {
        let mut out = vec![
            Choice::exact(LauncherAction::AddApp {
                desktop_id: "firefox".to_owned(),
                name: "Firefox".to_owned(),
                keywords: vec!["browser".to_owned(), "web".to_owned()],
                exec: "firefox --new-window %u".to_owned(),
                terminal: false,
            }),
            Choice::exact(LauncherAction::AddApp {
                desktop_id: "org.kde.kate".to_owned(),
                name: "Kate Editor".to_owned(),
                keywords: vec!["text".to_owned(), "code".to_owned()],
                exec: "kate -b %U".to_owned(),
                terminal: false,
            }),
            Choice::exact(LauncherAction::AddApp {
                desktop_id: "btop".to_owned(),
                name: "btop++".to_owned(),
                keywords: vec!["monitor".to_owned()],
                exec: "btop".to_owned(),
                terminal: true,
            }),
            Choice::exact(LauncherAction::RemoveApp("firefox".to_owned())),
            Choice::exact(LauncherAction::SetPresets(vec![
                "kylver-dark".to_owned(),
                "tokyo-night".to_owned(),
                "nord".to_owned(),
            ])),
            Choice::exact(LauncherAction::SetPresets(vec![
                "my_custom_theme".to_owned(),
                "theme.v2".to_owned(),
                "UPPER_CASE".to_owned(),
            ])),
            Choice::exact(LauncherAction::AddWindow {
                id: 1,
                app_id: "firefox".to_owned(),
                title: "Firefox Release Notes".to_owned(),
                workspace_id: 2,
                focused: true,
            }),
            Choice::exact(LauncherAction::AddWindow {
                id: 2,
                app_id: "foot".to_owned(),
                title: "   ".to_owned(),
                workspace_id: 1,
                focused: false,
            }),
            Choice::exact(LauncherAction::ClearWindows),
            Choice::exact(LauncherAction::PinItem("apps.foot".to_owned())).weight(2),
            Choice::exact(LauncherAction::PinItem("apps.firefox".to_owned())).weight(2),
            Choice::exact(LauncherAction::PinItem("session.lock".to_owned())),
            Choice::exact(LauncherAction::PinItem("settings".to_owned())),
            Choice::exact(LauncherAction::PinItem("appearance".to_owned())),
            Choice::exact(LauncherAction::UnpinItem("settings".to_owned())),
            Choice::exact(LauncherAction::UnpinItem("apps.foot".to_owned())),
            Choice::exact(LauncherAction::ToggleShowOpenWindows),
        ];

        for route in [
            "",
            "   ",
            "root",
            "apps",
            "windows",
            "recent",
            "themes",
            "power",
            "appearance",
            "appearance.themes",
            "appearance.themes.tokyo-night",
            "appearance.themes.my_custom_theme",
            "appearance.themes.theme.v2",
            "appearance.wallpapers",
            "style.themes",
            "power.reboot",
            "session.lock",
            "lock-screen",
            "apps.foot",
            "apps.firefox",
            "\"appearance.themes\"",
            r#"{"route":"power.reboot"}"#,
            r#"{"menu":"recent"}"#,
            r#"{"mode":"themes"}"#,
            r#"{"other":"ignored"}"#,
            "{not valid json",
            "unknown.deep.path",
            "...",
            "POWER_MENU",
        ] {
            out.push(Choice::exact(LauncherAction::ResolveRouteCheck(
                route.to_owned(),
            )));
        }

        for menu in [
            "root",
            "apps",
            "windows",
            "recent",
            "themes",
            "power",
            "appearance",
            "appearance.themes",
            "session",
            "nonexistent",
        ] {
            for query in [
                "",
                "  ",
                "f",
                "ffx",
                "firefox",
                "lock",
                "nord",
                "report",
                "zzznomatch",
            ] {
                out.push(Choice::exact(LauncherAction::SearchCheck {
                    active_menu: menu.to_owned(),
                    query: query.to_owned(),
                }));
            }
        }

        for (raw_exec, terminal) in [
            ("firefox --new-window %u %%", false),
            (
                r#"env "FOO=bar baz" /usr/bin/app --title 'My App' "%F""#,
                false,
            ),
            ("btop --utf-force", true),
            (r#"sh -c 'echo "100%%" %u'"#, false),
            (r#"app "a\"b" 'c\d' e\ f"#, false),
            ("   ", false),
            (r#""""#, false),
            ("%u %F", false),
            (r#"app "unclosed quote"#, false),
            (r#"app "trailing\\" %f"#, false),
        ] {
            out.push(Choice::exact(LauncherAction::ExecParseCheck {
                raw_exec: raw_exec.to_owned(),
                terminal,
            }));
        }

        // XBEL test payloads covering entities, percent-decoding, duplicate paths, quoting, limits.
        out.push(
            Choice::exact(LauncherAction::XbelParseCheck {
                entries: vec![
                    XbelSpec {
                        href: "file:///home/alice/docs/a.txt".to_owned(),
                        modified: Some("2026-12-01T10:00:00Z".to_owned()),
                        visited: None,
                        attr_quote: '"',
                        extra_attr: None,
                    },
                    XbelSpec {
                        href: "file:///home/alice/docs/a.txt".to_owned(),
                        modified: Some("2026-12-02T17:00:00Z".to_owned()),
                        visited: None,
                        attr_quote: '"',
                        extra_attr: None,
                    },
                ],
                limit: 5,
                now_unix: 1_796_234_400,
            })
            .weight(2),
        );
        out.push(
            Choice::exact(LauncherAction::XbelParseCheck {
                entries: vec![
                    XbelSpec {
                        href: "file:///home/alice/notes%20%26%20plan.md".to_owned(),
                        modified: Some("2026-12-02T17:50:00Z".to_owned()),
                        visited: None,
                        attr_quote: '"',
                        extra_attr: None,
                    },
                    XbelSpec {
                        href: "file://localhost/home/alice/Alice&#39;s &amp;lt;doc&amp;gt;.txt"
                            .to_owned(),
                        modified: None,
                        visited: Some("2026-12-02T17:40:00Z".to_owned()),
                        attr_quote: '\'',
                        extra_attr: None,
                    },
                    XbelSpec {
                        href: "file:///home/alice/bad%00nul.txt".to_owned(),
                        modified: Some("2026-12-02T17:55:00Z".to_owned()),
                        visited: None,
                        attr_quote: '"',
                        extra_attr: None,
                    },
                    XbelSpec {
                        href: "https://example.com/remote.pdf".to_owned(),
                        modified: Some("2026-12-02T17:59:00Z".to_owned()),
                        visited: None,
                        attr_quote: '"',
                        extra_attr: None,
                    },
                ],
                limit: 2,
                now_unix: 1_796_234_400,
            })
            .weight(2),
        );
        out.push(Choice::exact(LauncherAction::XbelParseCheck {
            entries: vec![XbelSpec {
                href: "file:///home/alice/real.txt".to_owned(),
                modified: Some("2026-12-02T17:50:00Z".to_owned()),
                visited: None,
                attr_quote: '\'',
                extra_attr: Some("title='href=\"file:///home/alice/fake.txt\"'".to_owned()),
            }],
            limit: 5,
            now_unix: 1_796_234_400,
        }));
        out.push(Choice::exact(LauncherAction::XbelParseCheck {
            entries: vec![XbelSpec {
                href: "file:///home/alice/one.txt".to_owned(),
                modified: Some("2026-12-02T17:50:00Z".to_owned()),
                visited: None,
                attr_quote: '"',
                extra_attr: None,
            }],
            limit: 0,
            now_unix: 1_796_234_400,
        }));

        for ts in [
            "2026-12-02T18:00:00Z",
            "2026-12-02T25:99:99Z",
            "2026X12Y02Z18A00B00Z",
            "2026-02-31T12:00:00Z",
            "2026-12-02T12:00:00+02:00",
            "not-a-timestamp",
            "",
        ] {
            out.push(Choice::exact(LauncherAction::Iso8601Check(ts.to_owned())));
        }

        out
    }

    fn act(&self, w: &mut World<'_, ()>, action: LauncherAction) -> Result<(), Failure> {
        w.send("launcher", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        let app = w.app::<LauncherApp>("launcher");
        if let Some((ref name, ref msg)) = app.err {
            return Err(Failure::assert(name.clone(), msg.clone()));
        }

        let snap = app.snapshot();
        let tree = &snap.menu_tree;

        // Every entry in tree.order exists in tree.items and tree.items.len() == tree.order.len().
        if tree.order.len() != tree.items.len() {
            return Err(Failure::assert(
                "tree-order-matches-items",
                format!(
                    "tree.order.len()={} != tree.items.len()={}",
                    tree.order.len(),
                    tree.items.len()
                ),
            ));
        }

        // Root must exist and never match queries.
        let Some(root) = tree.get("root") else {
            return Err(Failure::assert("tree-has-root", "missing root node"));
        };
        if matches_query(root, "") || matches_query(root, "kylver") {
            return Err(Failure::assert(
                "root-never-matches-query",
                "matches_query(root, ..) returned true",
            ));
        }

        // Every non-root item matches its own label and empty query; fuzzy_subsequence_score
        // returns None for <2 non-whitespace chars.
        if fuzzy_subsequence_score("a", "alpha").is_some()
            || fuzzy_subsequence_score(" ", "alpha").is_some()
        {
            return Err(Failure::assert(
                "fuzzy-min-len",
                "fuzzy_subsequence_score matched <2 chars",
            ));
        }
        for id in &tree.order {
            let item = &tree.items[id];
            if item.id == "root" {
                continue;
            }
            if !matches_query(item, "") {
                return Err(Failure::assert(
                    "empty-query-matches-all-non-root",
                    format!("empty query failed to match {:?}", item.id),
                ));
            }
            if !item.label.trim().is_empty() && !matches_query(item, &item.label) {
                return Err(Failure::assert(
                    "item-matches-own-label",
                    format!(
                        "item {:?} did not match its own label {:?}",
                        item.id, item.label
                    ),
                ));
            }
            // ancestor_path must end in item.id and depth_for == ancestor_path.len() - 1
            let anc = tree.ancestor_path(&item.id);
            if anc.last().map(String::as_str) != Some(item.id.as_str()) {
                return Err(Failure::assert(
                    "ancestor-path-ends-at-self",
                    format!("ancestor_path({:?}) = {anc:?}", item.id),
                ));
            }
            if tree.depth_for(&item.id) != anc.len().saturating_sub(1) {
                return Err(Failure::assert(
                    "depth-matches-ancestor-path",
                    format!(
                        "depth_for({:?})={} != anc.len()-1 ({})",
                        item.id,
                        tree.depth_for(&item.id),
                        anc.len().saturating_sub(1)
                    ),
                ));
            }
        }

        Ok(())
    }
}
