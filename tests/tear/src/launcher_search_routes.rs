// SPDX-License-Identifier: MIT

mod choices;
mod direct_routes;
mod recent;
mod routes;
mod search;

use kylver_services::launcher::{
    AppBadge, BuiltInMenuRoute, DesktopApp, LauncherSnapshot, MAX_PIN_SHORTCUT_SLOTS, MenuItem,
    MenuTree, OpenWindowEntry, PinStore, RecentFile, ResolvedRoute, build_exec_command,
    build_kylver_menu_tree, digit_to_pin_index, fuzzy_subsequence_score, matches_query,
    parse_exec_argv, pin_slot_label, strip_desktop_field_codes,
};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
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
    fn add_app(&mut self, spec: AppSpec) {
        let cleaned = strip_desktop_field_codes(&spec.exec);
        if !cleaned.is_empty() {
            self.apps.retain(|a| a.desktop_id != spec.desktop_id);
            self.apps.push(make_app(AppSpec {
                exec: cleaned,
                ..spec
            }));
        }
    }

    fn snapshot(&self) -> LauncherSnapshot {
        let menu_tree = build_kylver_menu_tree(&self.apps, &self.presets);
        LauncherSnapshot {
            apps: self.apps.clone(),
            open_windows: self.windows.clone(),
            recent_files: self.recent.clone(),
            recent_files_status: Default::default(),
            pins: self.pins.clone(),
            menu_tree,
            theme_palettes: Default::default(),
            command_history: Default::default(),
            launcher_history: Default::default(),
            app_overrides: Default::default(),
            file_index: Default::default(),
            provider_diagnostics: Default::default(),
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
            apps: vec![make_app(AppSpec {
                desktop_id: "foot".to_owned(),
                name: "Foot Terminal".to_owned(),
                keywords: vec!["shell".to_owned(), "term".to_owned()],
                exec: "foot".to_owned(),
                terminal: false,
            })],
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
                app.add_app(AppSpec {
                    desktop_id,
                    name,
                    keywords,
                    exec,
                    terminal,
                });
            }
            LauncherAction::RemoveApp(desktop_id) => {
                app.apps.retain(|a| a.desktop_id != desktop_id);
            }
            LauncherAction::SetPresets(presets) => app.presets = presets,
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
                    icon_name: None,
                    icon_path: None,
                });
            }
            LauncherAction::ClearWindows => app.windows.clear(),
            LauncherAction::PinItem(id) => {
                let _ = app.pins.pin(&id);
            }
            LauncherAction::UnpinItem(id) => {
                let _ = app.pins.unpin(&id);
            }
            LauncherAction::ToggleShowOpenWindows => app.show_open_windows = !app.show_open_windows,
            LauncherAction::ResolveRouteCheck(raw) => routes::check(app, &raw),
            LauncherAction::SearchCheck { active_menu, query } => {
                app.err = search::check(app, &active_menu, &query).err()
            }
            LauncherAction::ExecParseCheck { raw_exec, terminal } => {
                app.err = check_exec(&raw_exec, terminal).err()
            }
            LauncherAction::XbelParseCheck {
                entries,
                limit,
                now_unix,
            } => app.err = recent::check(&entries, limit, now_unix).err(),
            LauncherAction::Iso8601Check(raw_ts) => app.err = recent::check_iso8601(&raw_ts).err(),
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

fn check_exec(raw_exec: &str, terminal: bool) -> Result<(), (String, String)> {
    let stripped = strip_desktop_field_codes(raw_exec);
    // Stripping field codes must be idempotent when no literal `%%` was present.
    if !raw_exec.contains("%%") {
        let stripped_twice = strip_desktop_field_codes(&stripped);
        if stripped != stripped_twice {
            return Err((
                "strip-field-codes-idempotent".to_owned(),
                format!(
                    "strip_desktop_field_codes not idempotent on {raw_exec:?}: {stripped:?} -> {stripped_twice:?}"
                ),
            ));
        }
    }
    check_command(&stripped, terminal)?;
    Ok(())
}

fn check_command(stripped: &str, terminal: bool) -> Result<(), (String, String)> {
    let argv = parse_exec_argv(stripped);
    let cmd_res = build_exec_command(stripped, terminal, Some("tok-abc"), Some(("foot", &[])));
    let has_non_empty_prog = argv.first().is_some_and(|p| !p.trim().is_empty());
    if has_non_empty_prog {
        match cmd_res {
            Ok(cmd) => {
                let strips_wayland_socket = cmd
                    .get_envs()
                    .any(|(k, v)| k == std::ffi::OsStr::new("WAYLAND_SOCKET") && v.is_none());
                if !strips_wayland_socket {
                    return Err((
                        "exec-strips-wayland-socket".to_owned(),
                        "build_exec_command did not remove WAYLAND_SOCKET".to_owned(),
                    ));
                }
            }
            Err(e) => {
                return Err((
                    "exec-valid-prog-builds".to_owned(),
                    format!("build_exec_command failed for valid argv {argv:?}: {e}"),
                ));
            }
        }
    } else if cmd_res.is_ok() {
        return Err((
            "exec-empty-prog-rejected".to_owned(),
            format!("build_exec_command accepted empty program for {stripped:?}"),
        ));
    }
    Ok(())
}

struct AppSpec {
    desktop_id: String,
    name: String,
    keywords: Vec<String>,
    exec: String,
    terminal: bool,
}

fn make_app(
    AppSpec {
        desktop_id,
        name,
        keywords,
        exec,
        terminal,
    }: AppSpec,
) -> DesktopApp {
    DesktopApp {
        id: format!("apps.{desktop_id}"),
        desktop_id: desktop_id.to_owned(),
        generic_name: String::new(),
        comment: format!("Launch {name}"),
        name,
        exec: exec.clone(),
        raw_exec: exec,
        icon_name: desktop_id.to_owned(),
        icon_path: None,
        keywords,
        categories: vec!["Utility".to_owned()],
        terminal,
        prefers_non_default_gpu: false,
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

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<LauncherAction>> {
        choices::all()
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

        check_tree(tree)?;
        check_pins(&snap)?;
        for id in &tree.order {
            let item = &tree.items[id];
            if item.id == "root" {
                continue;
            }
            check_item(tree, item)?;
        }

        Ok(())
    }
}

fn check_tree(tree: &MenuTree) -> Result<(), Failure> {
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
    Ok(())
}

fn assert_cond(cond: bool, name: &'static str, msg: impl Into<String>) -> Result<(), Failure> {
    if cond {
        Ok(())
    } else {
        Err(Failure::assert(name.to_owned(), msg.into()))
    }
}

fn check_pins(snap: &LauncherSnapshot) -> Result<(), Failure> {
    let resolved = snap.pins.resolve_entries(&snap.menu_tree);
    let assigned: Vec<u8> = resolved.iter().filter_map(|r| r.shortcut_slot).collect();
    assert_cond(
        assigned.len() <= MAX_PIN_SHORTCUT_SLOTS,
        "pin-shelf-cap",
        format!(
            "assigned {} slots > {MAX_PIN_SHORTCUT_SLOTS}",
            assigned.len()
        ),
    )?;
    let unavailable_has_slot = resolved
        .iter()
        .any(|r| !r.available && r.shortcut_slot.is_some());
    assert_cond(
        !unavailable_has_slot,
        "unavailable-pin-no-slot",
        "unavailable pin consumed a shortcut digit",
    )?;
    let tenth_ok = assigned.len() != MAX_PIN_SHORTCUT_SLOTS
        || (pin_slot_label(10) == Some("0") && digit_to_pin_index('0') == Some(9));
    assert_cond(
        tenth_ok,
        "pin-slot-10-ctrl-0",
        "tenth pin slot must map to digit 0",
    )?;
    let full_rejects =
        assigned.len() < MAX_PIN_SHORTCUT_SLOTS || !snap.pins.can_pin_on_shelf(&snap.menu_tree);
    assert_cond(
        full_rejects,
        "full-shelf-rejects-new-pin",
        "can_pin_on_shelf returned true when shelf is full",
    )
}

fn check_item(tree: &MenuTree, item: &MenuItem) -> Result<(), Failure> {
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
    Ok(())
}
