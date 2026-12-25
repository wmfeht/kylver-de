// SPDX-License-Identifier: MIT

//! Built-in Kylver launcher menu tree (`root`, `apps`, `windows`, `recent`, `appearance`,
//! `utilities`, `session` / `power`) and pure-Rust route resolution.

use serde_json::Value;

use crate::launcher::model::{
    BuiltInMenuRoute, DesktopApp, LauncherActionKind, MenuItem, MenuKind, MenuTree, PowerActionKind,
};
use crate::launcher::search::leaf_id_for;
use crate::launcher::settings_pages::direct_launcher_settings_destinations;

/// Outcome of resolving a launcher route string or JSON payload against a [`MenuTree`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResolvedRoute {
    /// Built-in top-level route (`root`, `apps`, `windows`, `recent`, `themes`, `power`).
    BuiltInRoute(BuiltInMenuRoute),
    /// Resolved submenu container plus its ancestor breadcrumb chain below `root`
    /// (e.g. `["appearance", "appearance.themes"]`).
    Submenu(Vec<String>),
    /// Resolved leaf action item together with its parent submenu breadcrumb chain.
    Action {
        /// Matched [`MenuItem::id`].
        item_id: String,
        /// Ancestor submenu chain from below `root` to the item's parent.
        parent_path: Vec<String>,
        /// Typed action to invoke.
        action_kind: LauncherActionKind,
    },
    /// Direct redirect to a standalone shell modal (e.g. clipboard history, emoji picker,
    /// theme picker, wallpaper picker) with optional JSON arguments.
    ModalRedirect {
        /// Target modal extension identifier (e.g. `"kylver.clipboard"`).
        modal_id: String,
        /// Optional JSON arguments forwarded to the modal (defaults to `{}`).
        args: Value,
    },
}

impl ResolvedRoute {
    /// Canonical route identity key used to compare whether two route requests target the same
    /// destination.
    #[must_use]
    pub fn canonical_route_key(&self) -> String {
        match self {
            Self::BuiltInRoute(route) => format!("builtin:{}", route.as_str()),
            Self::Submenu(path) => path
                .last()
                .map_or_else(|| "builtin:root".to_owned(), |id| format!("submenu:{id}")),
            Self::Action { item_id, .. } => format!("action:{item_id}"),
            Self::ModalRedirect { modal_id, .. } => format!("modal:{modal_id}"),
        }
    }

    /// Target submenu ID if this resolved route is a [`Self::Submenu`].
    #[must_use]
    pub fn submenu_id(&self) -> Option<&str> {
        match self {
            Self::Submenu(path) => path.last().map(String::as_str),
            _ => None,
        }
    }

    /// Target modal ID if this resolved route is a [`Self::ModalRedirect`].
    #[must_use]
    pub fn modal_id(&self) -> Option<&str> {
        match self {
            Self::ModalRedirect { modal_id, .. } => Some(modal_id.as_str()),
            _ => None,
        }
    }
}

pub const RELOAD_THEME_ITEM_ID: &str = "appearance.reload-theme";

/// Ensures the built-in `"appearance.reload-theme"` action is present under `"appearance"`.
pub fn ensure_reload_theme_item(tree: &mut MenuTree) {
    if tree.get("appearance").is_none() || tree.get(RELOAD_THEME_ITEM_ID).is_some() {
        return;
    }
    let next_order = tree.order.len();
    tree.insert(MenuItem {
        id: RELOAD_THEME_ITEM_ID.to_owned(),
        parent: "appearance".to_owned(),
        kind: MenuKind::Action,
        icon: "refresh".to_owned(),
        label: "Reload Theme".to_owned(),
        title: "Reload Theme".to_owned(),
        description: "Reload Kylver theme TOML files from disk".to_owned(),
        action_kind: LauncherActionKind::BuiltInRoute {
            route: BuiltInMenuRoute::Root,
        },
        aliases: vec![
            "reload".to_owned(),
            "refresh-theme".to_owned(),
            "theme-reload".to_owned(),
        ],
        order: next_order,
        ..MenuItem::default()
    });
}

/// Builds the canonical Kylver launcher [`MenuTree`] populated with installed `apps` and available
/// theme `preset_names` (built-in presets plus user custom themes).
#[must_use]
pub fn build_kylver_menu_tree<S: AsRef<str>>(apps: &[DesktopApp], _preset_names: &[S]) -> MenuTree {
    let mut tree = MenuTree::new();
    let mut order = 0usize;
    let mut next_order = || {
        let cur = order;
        order += 1;
        cur
    };

    add_navigation(&mut tree, &mut next_order);
    add_appearance(&mut tree, &mut next_order);
    add_utilities(&mut tree, &mut next_order);
    add_system_menus(&mut tree, &mut next_order);
    add_power_actions(&mut tree, &mut next_order);
    for app in apps {
        tree.insert(app.to_menu_item(next_order()));
    }
    tree
}

fn add_navigation(tree: &mut MenuTree, next_order: &mut impl FnMut() -> usize) {
    tree.insert(MenuItem {
        id: "root".to_owned(),
        parent: String::new(),
        kind: MenuKind::Menu,
        icon: "layout-grid".to_owned(),
        label: "Kylver".to_owned(),
        title: "Kylver".to_owned(),
        action_kind: LauncherActionKind::BuiltInRoute {
            route: BuiltInMenuRoute::Root,
        },
        order: next_order(),
        ..MenuItem::default()
    });

    // Top-level: Apps
    tree.insert(MenuItem {
        id: "apps".to_owned(),
        parent: "root".to_owned(),
        kind: MenuKind::Menu,
        icon: "layout-grid".to_owned(),
        label: "Apps".to_owned(),
        title: "Applications".to_owned(),
        description: "Installed desktop applications".to_owned(),
        action_kind: LauncherActionKind::BuiltInRoute {
            route: BuiltInMenuRoute::Apps,
        },
        aliases: vec!["app".to_owned(), "applications".to_owned()],
        order: next_order(),
        ..MenuItem::default()
    });

    // Top-level: Open Windows
    tree.insert(MenuItem {
        id: "windows".to_owned(),
        parent: "root".to_owned(),
        kind: MenuKind::Menu,
        icon: "app-window".to_owned(),
        label: "Open Windows".to_owned(),
        title: "Open Windows".to_owned(),
        description: "Switch to a running compositor window".to_owned(),
        action_kind: LauncherActionKind::BuiltInRoute {
            route: BuiltInMenuRoute::Windows,
        },
        aliases: vec!["window".to_owned(), "open-windows".to_owned()],
        order: next_order(),
        ..MenuItem::default()
    });

    // Top-level: Recent Files
    tree.insert(MenuItem {
        id: "recent".to_owned(),
        parent: "root".to_owned(),
        kind: MenuKind::Menu,
        icon: "clock".to_owned(),
        label: "Recent Files".to_owned(),
        title: "Recent Files".to_owned(),
        description: "Recently opened files and folders".to_owned(),
        action_kind: LauncherActionKind::BuiltInRoute {
            route: BuiltInMenuRoute::Recent,
        },
        aliases: vec![
            "recent".to_owned(),
            "recents".to_owned(),
            "recent-files".to_owned(),
        ],
        order: next_order(),
        ..MenuItem::default()
    });
}

fn add_appearance(tree: &mut MenuTree, next_order: &mut impl FnMut() -> usize) {
    tree.insert(MenuItem {
        id: "appearance".to_owned(),
        parent: "root".to_owned(),
        kind: MenuKind::Menu,
        icon: "palette".to_owned(),
        label: "Appearance".to_owned(),
        title: "Appearance".to_owned(),
        description: "Themes and visual styling".to_owned(),
        action_kind: LauncherActionKind::Submenu {
            target: "appearance".to_owned(),
        },
        aliases: vec!["style".to_owned()],
        order: next_order(),
        ..MenuItem::default()
    });

    tree.insert(MenuItem {
        id: "appearance.wallpapers".to_owned(),
        parent: "appearance".to_owned(),
        kind: MenuKind::Action,
        icon: "image".to_owned(),
        label: "Wallpapers".to_owned(),
        title: "Wallpapers".to_owned(),
        description: "Browse and switch desktop wallpapers".to_owned(),
        action_kind: LauncherActionKind::OpenModal {
            modal_id: "kylver.wallpaper-picker".to_owned(),
        },
        aliases: vec![
            "wallpaper".to_owned(),
            "wallpapers".to_owned(),
            "background".to_owned(),
            "backgrounds".to_owned(),
            "kylver.wallpaper-picker".to_owned(),
        ],
        order: next_order(),
        ..MenuItem::default()
    });

    tree.insert(MenuItem {
        id: "appearance.theme-picker".to_owned(),
        parent: "appearance".to_owned(),
        kind: MenuKind::Action,
        icon: "palette".to_owned(),
        label: "Theme Picker".to_owned(),
        title: "Theme Picker".to_owned(),
        description: "Browse and preview Kylver color themes".to_owned(),
        action_kind: LauncherActionKind::OpenModal {
            modal_id: "kylver.theme-picker".to_owned(),
        },
        aliases: vec![
            "theme".to_owned(),
            "themes".to_owned(),
            "theme-picker".to_owned(),
            "themes-carousel".to_owned(),
            "kylver.theme-picker".to_owned(),
        ],
        order: next_order(),
        ..MenuItem::default()
    });
}

fn add_utilities(tree: &mut MenuTree, next_order: &mut impl FnMut() -> usize) {
    tree.insert(MenuItem {
        id: "utilities".to_owned(),
        parent: "root".to_owned(),
        kind: MenuKind::Menu,
        icon: "sliders".to_owned(),
        label: "Utilities".to_owned(),
        title: "Utilities".to_owned(),
        description: "Clipboard history, emoji picker, and desktop tools".to_owned(),
        action_kind: LauncherActionKind::Submenu {
            target: "utilities".to_owned(),
        },
        aliases: vec!["tools".to_owned(), "utils".to_owned()],
        order: next_order(),
        ..MenuItem::default()
    });

    tree.insert(MenuItem {
        id: "utilities.clipboard".to_owned(),
        parent: "utilities".to_owned(),
        kind: MenuKind::Action,
        icon: "clipboard".to_owned(),
        label: "Clipboard History".to_owned(),
        title: "Clipboard History".to_owned(),
        description: "Browse, pin, and paste recent clipboard items".to_owned(),
        action_kind: LauncherActionKind::OpenModal {
            modal_id: "kylver.clipboard".to_owned(),
        },
        aliases: vec![
            "clipboard".to_owned(),
            "clipboard-history".to_owned(),
            "clip".to_owned(),
            "kylver.clipboard".to_owned(),
        ],
        order: next_order(),
        ..MenuItem::default()
    });

    tree.insert(MenuItem {
        id: "utilities.emojis".to_owned(),
        parent: "utilities".to_owned(),
        kind: MenuKind::Action,
        icon: "smile".to_owned(),
        label: "Emoji Picker".to_owned(),
        title: "Emoji Picker".to_owned(),
        description: "Search and copy emojis and symbols".to_owned(),
        action_kind: LauncherActionKind::OpenModal {
            modal_id: "kylver.emojis".to_owned(),
        },
        aliases: vec![
            "emoji".to_owned(),
            "emojis".to_owned(),
            "symbols".to_owned(),
            "kylver.emojis".to_owned(),
        ],
        order: next_order(),
        ..MenuItem::default()
    });
}

fn add_system_menus(tree: &mut MenuTree, next_order: &mut impl FnMut() -> usize) {
    // Top-level: Settings
    tree.insert(MenuItem {
        id: "settings".to_owned(),
        parent: "root".to_owned(),
        kind: MenuKind::Action,
        icon: "settings".to_owned(),
        label: "Settings".to_owned(),
        title: "Settings".to_owned(),
        description: "Configure appearance, bar, launcher, notifications, keybinds, and extensions"
            .to_owned(),
        action_kind: LauncherActionKind::OpenSettings { page: None },
        aliases: vec![
            "preferences".to_owned(),
            "config".to_owned(),
            "control-center".to_owned(),
        ],
        order: next_order(),
        ..MenuItem::default()
    });
    for dest in direct_launcher_settings_destinations() {
        tree.insert(MenuItem {
            id: format!("settings.{}", dest.slug),
            parent: "settings".to_owned(),
            kind: MenuKind::Action,
            icon: dest.icon.to_owned(),
            label: dest.title.to_owned(),
            title: dest.title.to_owned(),
            description: dest.description.to_owned(),
            action_kind: LauncherActionKind::OpenSettings {
                page: Some(dest.slug.to_owned()),
            },
            aliases: dest.aliases.iter().map(|s| (*s).to_owned()).collect(),
            order: next_order(),
            ..MenuItem::default()
        });
    }

    // Top-level: Session / Power
    tree.insert(MenuItem {
        id: "session".to_owned(),
        parent: "root".to_owned(),
        kind: MenuKind::Menu,
        icon: "power".to_owned(),
        label: "Session & Power".to_owned(),
        title: "Session & Power".to_owned(),
        description: "Lock, suspend, log out, reboot, or shut down".to_owned(),
        action_kind: LauncherActionKind::Submenu {
            target: "session".to_owned(),
        },
        aliases: vec![
            "session".to_owned(),
            "power".to_owned(),
            "power-menu".to_owned(),
            "system".to_owned(),
        ],
        order: next_order(),
        ..MenuItem::default()
    });
}

fn add_power_actions(tree: &mut MenuTree, next_order: &mut impl FnMut() -> usize) {
    struct PowerItemSpec {
        id: &'static str,
        icon: &'static str,
        label: &'static str,
        description: &'static str,
        kind: PowerActionKind,
        aliases: &'static [&'static str],
    }

    let power_items: &[PowerItemSpec] = &[
        PowerItemSpec {
            id: "session.lock",
            icon: "lock",
            label: "Lock",
            description: "Lock the active desktop session",
            kind: PowerActionKind::Lock,
            aliases: &["lock-screen"],
        },
        PowerItemSpec {
            id: "session.suspend",
            icon: "moon",
            label: "Suspend",
            description: "Put the machine into sleep state",
            kind: PowerActionKind::Suspend,
            aliases: &["sleep"],
        },
        PowerItemSpec {
            id: "session.logout",
            icon: "log-out",
            label: "Log Out",
            description: "Exit the current Kylver session",
            kind: PowerActionKind::Logout,
            aliases: &["sign-out", "quit"],
        },
        PowerItemSpec {
            id: "session.reboot",
            icon: "rotate-ccw",
            label: "Reboot",
            description: "Restart the machine",
            kind: PowerActionKind::Reboot,
            aliases: &["restart"],
        },
        PowerItemSpec {
            id: "session.shutdown",
            icon: "power",
            label: "Shut Down",
            description: "Power off the machine",
            kind: PowerActionKind::Shutdown,
            aliases: &["poweroff", "power-off"],
        },
    ];

    for spec in power_items {
        tree.insert(MenuItem {
            id: spec.id.to_owned(),
            parent: "session".to_owned(),
            kind: MenuKind::Action,
            icon: spec.icon.to_owned(),
            label: spec.label.to_owned(),
            description: spec.description.to_owned(),
            action_kind: LauncherActionKind::PowerAction { action: spec.kind },
            aliases: spec.aliases.iter().map(|s| (*s).to_owned()).collect(),
            order: next_order(),
            ..MenuItem::default()
        });
    }
}

/// Extracts a route token from a plain route string (`"apps"`, `"utilities"`), quoted
/// string, or JSON payload (`{"route":"apps"}`, `{"menu":"power"}`, `{"mode":"recent"}`).
#[must_use]
pub fn parse_route_input(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    if trimmed.starts_with('{') {
        let parsed: Value = serde_json::from_str(trimmed).ok()?;
        return route_from_object(&parsed);
    }

    let quoted = trimmed.starts_with('"') && trimmed.ends_with('"');
    if quoted && let Ok(unwrapped) = serde_json::from_str::<String>(trimmed) {
        let candidate = unwrapped.trim();
        return (!candidate.is_empty()).then(|| candidate.to_owned());
    }

    Some(trimmed.to_owned())
}

fn route_from_object(parsed: &Value) -> Option<String> {
    let obj = parsed.as_object()?;
    ["route", "menu", "mode"]
        .into_iter()
        .filter_map(|key| obj.get(key)?.as_str())
        .map(str::trim)
        .find(|candidate| !candidate.is_empty())
        .map(str::to_owned)
}

/// Resolves a route string or JSON payload against `tree`.
///
/// Resolution order:
/// 1. Built-in top-level routes (`root`, `apps`, `windows`, `recent`, `themes`, `power`).
/// 2. Direct modal redirects (`clipboard`, `clipboard-history`, `kylver.clipboard`, `emoji`,
///    `emojis`, `kylver.emojis`, `theme-picker`, `kylver.theme-picker`, `wallpaper`, `wallpapers`,
///    `kylver.wallpaper-picker`).
/// 3. Exact non-app item ID in `tree` (e.g. `"appearance.themes"`, `"session.lock"`).
/// 4. Explicit alias match on non-app items.
/// 5. Dotted submenu traversal (`"appearance.themes"`, `"style.themes"`, `"power.reboot"`).
/// 6. Short leaf-ID or label match across non-app items (preferring containers and shallower
///    depth).
/// 7. Safe fallback to [`ResolvedRoute::BuiltInRoute`]`(`[`BuiltInMenuRoute::Root`]`)`.
#[must_use]
pub fn resolve_route(tree: &MenuTree, route: &str) -> ResolvedRoute {
    let Some(extracted) = parse_route_input(route) else {
        return ResolvedRoute::BuiltInRoute(BuiltInMenuRoute::Root);
    };
    let normalized = normalize_token(&extracted);
    if normalized.is_empty() {
        return ResolvedRoute::BuiltInRoute(BuiltInMenuRoute::Root);
    }

    if let Some(builtin) = builtin_route_for_token(&normalized) {
        return ResolvedRoute::BuiltInRoute(builtin);
    }

    if let Some(modal_id) = modal_redirect_for_token(&normalized) {
        return ResolvedRoute::ModalRedirect {
            modal_id: modal_id.to_owned(),
            args: parse_route_args(route),
        };
    }

    let matched = resolve_exact_id(tree, &normalized)
        .or_else(|| resolve_explicit_alias(tree, &normalized))
        .or_else(|| resolve_dotted_path(tree, &normalized))
        .or_else(|| resolve_short_name(tree, &normalized));

    match matched {
        Some(entry) => classify_matched_item(tree, entry),
        None => ResolvedRoute::BuiltInRoute(BuiltInMenuRoute::Root),
    }
}

fn parse_route_args(raw: &str) -> Value {
    let trimmed = raw.trim();
    if trimmed.starts_with('{')
        && let Ok(Value::Object(mut obj)) = serde_json::from_str::<Value>(trimmed)
    {
        return obj.remove("args").unwrap_or_else(|| serde_json::json!({}));
    }
    serde_json::json!({})
}

fn modal_redirect_for_token(token: &str) -> Option<&'static str> {
    match token {
        "clipboard" | "clipboard-history" | "kylver.clipboard" => Some("kylver.clipboard"),
        "emoji" | "emojis" | "kylver.emojis" => Some("kylver.emojis"),
        "theme" | "themes" | "appearance.themes" | "theme-picker" | "kylver.theme-picker" => {
            Some("kylver.theme-picker")
        }
        "wallpaper" | "wallpapers" | "kylver.wallpaper-picker" => Some("kylver.wallpaper-picker"),
        _ => None,
    }
}

fn normalize_token(input: &str) -> String {
    input.trim().to_ascii_lowercase().replace('_', "-")
}

fn normalize_label(label: &str) -> String {
    let mut out = String::with_capacity(label.len());
    let mut prev_dash = false;
    for ch in label.trim().chars() {
        if ch.is_whitespace() || matches!(ch, '_' | '-') {
            if !prev_dash {
                out.push('-');
                prev_dash = true;
            }
        } else {
            for lower in ch.to_lowercase() {
                out.push(lower);
            }
            prev_dash = false;
        }
    }
    out
}

fn builtin_route_for_token(token: &str) -> Option<BuiltInMenuRoute> {
    match token {
        "" | "root" | "home" | "menu" => Some(BuiltInMenuRoute::Root),
        "apps" | "app" | "applications" => Some(BuiltInMenuRoute::Apps),
        "windows" | "window" | "open-windows" => Some(BuiltInMenuRoute::Windows),
        "recent" | "recents" | "recent-files" => Some(BuiltInMenuRoute::Recent),
        "power" | "power-menu" => Some(BuiltInMenuRoute::Power),
        _ => None,
    }
}

fn route_items(tree: &MenuTree) -> impl Iterator<Item = &MenuItem> {
    tree.order
        .iter()
        .filter_map(|id| tree.get(id))
        .filter(|entry| entry.kind != MenuKind::App)
}

fn resolve_exact_id<'a>(tree: &'a MenuTree, normalized: &str) -> Option<&'a MenuItem> {
    if let Some(entry) = tree.get(normalized)
        && entry.kind != MenuKind::App
    {
        return Some(entry);
    }
    route_items(tree).find(|entry| normalize_token(&entry.id) == normalized)
}

fn resolve_explicit_alias<'a>(tree: &'a MenuTree, normalized: &str) -> Option<&'a MenuItem> {
    route_items(tree).find(|entry| matches_alias(entry, normalized))
}

fn matches_alias(entry: &MenuItem, normalized: &str) -> bool {
    entry
        .aliases
        .iter()
        .any(|alias| normalize_token(alias) == normalized)
}

fn resolve_dotted_path<'a>(tree: &'a MenuTree, normalized: &str) -> Option<&'a MenuItem> {
    if !normalized.contains('.') {
        return None;
    }
    let segments: Vec<&str> = normalized.split('.').filter(|s| !s.is_empty()).collect();
    if segments.is_empty() {
        return None;
    }

    let mut current_parent = "root";
    let mut matched: Option<&MenuItem> = None;

    for segment in segments {
        let child = find_direct_child_matching(tree, current_parent, segment)?;
        current_parent = child.open_target();
        matched = Some(child);
    }

    matched
}

fn find_direct_child_matching<'a>(
    tree: &'a MenuTree,
    parent_id: &str,
    segment: &str,
) -> Option<&'a MenuItem> {
    let expected_id = if parent_id == "root" {
        segment.to_owned()
    } else {
        format!("{parent_id}.{segment}")
    };

    let children = || route_items(tree).filter(|child| child.parent == parent_id);
    children()
        .find(|child| {
            normalize_token(&child.id) == expected_id
                || normalize_token(leaf_id_for(&child.id)) == segment
        })
        .or_else(|| children().find(|child| matches_alias(child, segment)))
        .or_else(|| {
            let normalized_segment = normalize_label(segment);
            children().find(|child| normalize_label(&child.label) == normalized_segment)
        })
}

fn resolve_short_name<'a>(tree: &'a MenuTree, normalized: &str) -> Option<&'a MenuItem> {
    if normalized.contains('.') {
        return None;
    }
    let normalized_label = normalize_label(normalized);
    // min_by_key keeps the first item in declaration order on equal ranks.
    route_items(tree)
        .filter(|entry| entry.id != "root")
        .filter_map(|entry| {
            let match_tier = if normalize_token(leaf_id_for(&entry.id)) == normalized {
                0_u8
            } else if normalize_label(&entry.label) == normalized_label {
                1_u8
            } else {
                return None;
            };
            let container_rank: u8 = u8::from(!entry.is_container());
            Some((
                match_tier * 2 + container_rank,
                tree.depth_for(&entry.id),
                entry,
            ))
        })
        .min_by_key(|&(tier, depth, _)| (tier, depth))
        .map(|(_, _, entry)| entry)
}

fn classify_matched_item(tree: &MenuTree, entry: &MenuItem) -> ResolvedRoute {
    if entry.is_container() {
        let target = entry.open_target();
        let path = if tree.get(target).is_some() {
            tree.ancestor_path(target)
        } else {
            tree.ancestor_path(&entry.id)
        };
        if path.is_empty() {
            return ResolvedRoute::BuiltInRoute(BuiltInMenuRoute::Root);
        }
        return ResolvedRoute::Submenu(path);
    }

    let parent_path = if entry.parent.is_empty() || entry.parent == "root" {
        Vec::new()
    } else {
        tree.ancestor_path(&entry.parent)
    };
    ResolvedRoute::Action {
        item_id: entry.id.clone(),
        parent_path,
        action_kind: entry.action_kind.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_builtin_dotted_submenu_and_leaf_routes() {
        let tree = build_kylver_menu_tree(&[], kylver_tokens::bundled_preset_names());

        assert_eq!(
            resolve_route(&tree, "root"),
            ResolvedRoute::BuiltInRoute(BuiltInMenuRoute::Root)
        );
        assert_eq!(
            resolve_route(&tree, "apps"),
            ResolvedRoute::BuiltInRoute(BuiltInMenuRoute::Apps)
        );
        assert_eq!(
            resolve_route(&tree, "windows"),
            ResolvedRoute::BuiltInRoute(BuiltInMenuRoute::Windows)
        );
        assert_eq!(
            resolve_route(&tree, "recent"),
            ResolvedRoute::BuiltInRoute(BuiltInMenuRoute::Recent)
        );
        assert_eq!(
            resolve_route(&tree, "themes"),
            ResolvedRoute::ModalRedirect {
                modal_id: "kylver.theme-picker".to_owned(),
                args: serde_json::json!({}),
            }
        );
        assert_eq!(
            resolve_route(&tree, "power"),
            ResolvedRoute::BuiltInRoute(BuiltInMenuRoute::Power)
        );
        assert_eq!(
            resolve_route(&tree, r#"{"route":"appearance.themes"}"#),
            ResolvedRoute::ModalRedirect {
                modal_id: "kylver.theme-picker".to_owned(),
                args: serde_json::json!({}),
            }
        );
        assert!(tree.get("appearance.themes").is_none());
        assert!(
            !tree
                .order
                .iter()
                .any(|id| id.starts_with("appearance.themes."))
        );
        assert_eq!(
            resolve_route(&tree, "power.reboot"),
            ResolvedRoute::Action {
                item_id: "session.reboot".to_owned(),
                parent_path: vec!["session".to_owned()],
                action_kind: LauncherActionKind::PowerAction {
                    action: PowerActionKind::Reboot,
                },
            }
        );
        assert_eq!(
            resolve_route(&tree, "settings"),
            ResolvedRoute::Action {
                item_id: "settings".to_owned(),
                parent_path: Vec::new(),
                action_kind: LauncherActionKind::OpenSettings { page: None },
            }
        );
        assert_eq!(
            resolve_route(&tree, "unknown.route"),
            ResolvedRoute::BuiltInRoute(BuiltInMenuRoute::Root)
        );
    }

    #[test]
    fn resolves_unified_modal_redirect_routes_and_preserves_inline_themes() {
        let tree = build_kylver_menu_tree(&[], kylver_tokens::bundled_preset_names());

        for (token, expected_modal) in [
            ("clipboard", "kylver.clipboard"),
            ("clipboard-history", "kylver.clipboard"),
            ("clipboard_history", "kylver.clipboard"),
            ("kylver.clipboard", "kylver.clipboard"),
            ("emoji", "kylver.emojis"),
            ("emojis", "kylver.emojis"),
            ("kylver.emojis", "kylver.emojis"),
            ("theme-picker", "kylver.theme-picker"),
            ("kylver.theme-picker", "kylver.theme-picker"),
            ("wallpaper", "kylver.wallpaper-picker"),
            ("wallpapers", "kylver.wallpaper-picker"),
            ("kylver.wallpaper-picker", "kylver.wallpaper-picker"),
        ] {
            let resolved = resolve_route(&tree, token);
            assert_eq!(
                resolved,
                ResolvedRoute::ModalRedirect {
                    modal_id: expected_modal.to_owned(),
                    args: serde_json::json!({}),
                },
                "token `{token}` should redirect to `{expected_modal}`"
            );
            assert_eq!(
                resolved.canonical_route_key(),
                format!("modal:{expected_modal}")
            );
            assert_eq!(resolved.modal_id(), Some(expected_modal));
            assert_eq!(resolved.submenu_id(), None);
        }

        // JSON payload forwards optional `args` for modal redirects.
        let with_args = resolve_route(&tree, r#"{"route":"clipboard","args":{"filter":"pinned"}}"#);
        assert_eq!(
            with_args,
            ResolvedRoute::ModalRedirect {
                modal_id: "kylver.clipboard".to_owned(),
                args: serde_json::json!({"filter": "pinned"}),
            }
        );

        assert_eq!(
            resolve_route(&tree, "themes"),
            ResolvedRoute::ModalRedirect {
                modal_id: "kylver.theme-picker".to_owned(),
                args: serde_json::json!({}),
            }
        );
        assert_eq!(
            resolve_route(&tree, "appearance.themes"),
            ResolvedRoute::ModalRedirect {
                modal_id: "kylver.theme-picker".to_owned(),
                args: serde_json::json!({}),
            }
        );
        assert_eq!(
            resolve_route(&tree, "power"),
            ResolvedRoute::BuiltInRoute(BuiltInMenuRoute::Power)
        );
    }

    #[test]
    fn menu_tree_includes_theme_picker_and_utilities_modal_entries() {
        let tree = build_kylver_menu_tree(&[], kylver_tokens::bundled_preset_names());

        let theme_picker = tree
            .get("appearance.theme-picker")
            .expect("appearance.theme-picker entry present");
        assert_eq!(theme_picker.parent, "appearance");
        assert_eq!(theme_picker.label, "Theme Picker");
        assert_eq!(theme_picker.icon, "palette");
        assert_eq!(
            theme_picker.action_kind,
            LauncherActionKind::OpenModal {
                modal_id: "kylver.theme-picker".to_owned(),
            }
        );

        let utilities = tree.get("utilities").expect("utilities submenu present");
        assert_eq!(utilities.parent, "root");
        assert!(utilities.is_container());

        let clipboard = tree
            .get("utilities.clipboard")
            .expect("utilities.clipboard entry present");
        assert_eq!(clipboard.parent, "utilities");
        assert_eq!(clipboard.label, "Clipboard History");
        assert_eq!(clipboard.icon, "clipboard");
        assert_eq!(
            clipboard.action_kind,
            LauncherActionKind::OpenModal {
                modal_id: "kylver.clipboard".to_owned(),
            }
        );

        let emojis = tree
            .get("utilities.emojis")
            .expect("utilities.emojis entry present");
        assert_eq!(emojis.parent, "utilities");
        assert_eq!(emojis.label, "Emoji Picker");
        assert_eq!(emojis.icon, "smile");
        assert_eq!(
            emojis.action_kind,
            LauncherActionKind::OpenModal {
                modal_id: "kylver.emojis".to_owned(),
            }
        );

        // Browsing utilities submenu resolves cleanly.
        assert_eq!(
            resolve_route(&tree, "utilities"),
            ResolvedRoute::Submenu(vec!["utilities".to_owned()])
        );
    }

    #[test]
    fn resolves_direct_settings_destinations_and_keeps_top_level_submenus() {
        let tree = build_kylver_menu_tree(&[], kylver_tokens::bundled_preset_names());

        assert_eq!(
            resolve_route(&tree, "notifications"),
            ResolvedRoute::Action {
                item_id: "settings.notifications".to_owned(),
                parent_path: vec!["settings".to_owned()],
                action_kind: LauncherActionKind::OpenSettings {
                    page: Some("notifications".to_owned()),
                },
            }
        );
        assert_eq!(
            resolve_route(&tree, "settings.keybinds"),
            ResolvedRoute::Action {
                item_id: "settings.keybinds".to_owned(),
                parent_path: vec!["settings".to_owned()],
                action_kind: LauncherActionKind::OpenSettings {
                    page: Some("keybinds".to_owned()),
                },
            }
        );
        assert_eq!(
            resolve_route(&tree, "preferences"),
            ResolvedRoute::Action {
                item_id: "settings".to_owned(),
                parent_path: Vec::new(),
                action_kind: LauncherActionKind::OpenSettings { page: None },
            }
        );
        assert_eq!(
            resolve_route(&tree, "appearance"),
            ResolvedRoute::Submenu(vec!["appearance".to_owned()])
        );
    }
}
