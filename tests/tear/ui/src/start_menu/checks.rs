// SPDX-License-Identifier: MIT

use super::{ContextMenuOrigin, Failure, StartMenuState, TreeRowKind, ViewMode};

pub(super) fn validate(s: &StartMenuState) -> Result<(), Failure> {
    row_selection("tree", &s.tree_rows, s.tree_selected)?;
    pinned_selection(s)?;
    row_selection("browse", &s.browse_rows, s.browse_selected)?;
    row_selection("search", &s.search_rows, s.search_selected)?;
    search_results(s)?;
    browse_route(s)?;
    context_target(s)?;
    recent_files(s)?;
    visibility(s)?;
    home_folder(s)?;
    windows_row(s)?;
    shortcuts(s)?;
    dgpu_flags(s)?;
    Ok(())
}

fn row_selection<T>(name: &str, rows: &[T], selected: usize) -> Result<(), Failure> {
    if rows.is_empty() {
        if selected != 0 {
            return Err(Failure::assert(
                format!("{name}-selected-empty-zero"),
                format!("{name}_rows empty but {name}_selected={selected}"),
            ));
        }
    } else if selected >= rows.len() {
        return Err(Failure::assert(
            format!("{name}-selected-in-bounds"),
            format!(
                "{name}_selected={selected} >= {name}_rows.len()={}",
                rows.len()
            ),
        ));
    }
    Ok(())
}

fn pinned_selection(s: &StartMenuState) -> Result<(), Failure> {
    if s.pinned_tiles.is_empty() {
        if s.pinned_selected != 0 {
            return Err(Failure::assert(
                "pinned-selected-empty-zero",
                format!(
                    "pinned_tiles empty but pinned_selected={}",
                    s.pinned_selected
                ),
            ));
        }
        if s.edit_pins {
            return Err(Failure::assert(
                "pinned-edit-mode-clears-when-empty",
                "edit_pins is true when pinned_tiles is empty".to_owned(),
            ));
        }
    } else if s.pinned_selected >= s.pinned_tiles.len() {
        return Err(Failure::assert(
            "pinned-selected-in-bounds",
            format!(
                "pinned_selected={} >= pinned_tiles.len()={}",
                s.pinned_selected,
                s.pinned_tiles.len()
            ),
        ));
    }
    Ok(())
}

fn search_results(s: &StartMenuState) -> Result<(), Failure> {
    // 2. When not searching, search_rows must be empty.
    if !s.is_searching() && !s.search_rows.is_empty() {
        return Err(Failure::assert(
            "search-rows-empty-when-not-searching",
            format!(
                "not searching (query={:?}) but search_rows.len()={}",
                s.query.text,
                s.search_rows.len()
            ),
        ));
    }
    Ok(())
}

fn browse_route(s: &StartMenuState) -> Result<(), Failure> {
    // 3. ViewMode::Browse consistency with active_menu and breadcrumbs.
    if let ViewMode::Browse {
        ref route,
        ref breadcrumbs,
    } = s.mode
    {
        if s.active_menu != *route {
            return Err(Failure::assert(
                "browse-active-menu-matches-route",
                format!("active_menu={:?} != Browse.route={route:?}", s.active_menu),
            ));
        }
        let nested = !route.is_empty() && route != "root";
        if nested && breadcrumbs.is_empty() {
            return Err(Failure::assert(
                "browse-breadcrumbs-nonempty",
                format!("Browse route={route:?} has empty breadcrumbs"),
            ));
        }
    }
    Ok(())
}

fn context_target(s: &StartMenuState) -> Result<(), Failure> {
    // 4. Context menu target validity (especially PinnedTile index after unpin/snapshot update).
    if let Some(ref cm) = s.context_menu
        && let ContextMenuOrigin::PinnedTile { index } = cm.origin
    {
        check_pin_target(s, index, &cm.item_id)?;
    }
    Ok(())
}

fn check_pin_target(s: &StartMenuState, index: usize, item_id: &str) -> Result<(), Failure> {
    match s.pinned_tiles.get(index) {
        None => {
            return Err(Failure::assert(
                "start-menu-context-menu-valid-pin-index",
                format!(
                    "context menu references out-of-bounds PinnedTile {index} (len={})",
                    s.pinned_tiles.len()
                ),
            ));
        }
        Some(tile) if tile.item_id != item_id => {
            return Err(Failure::assert(
                "start-menu-context-menu-matches-pin-item",
                format!(
                    "context menu at PinnedTile {index} targets {:?} but tile is {:?}",
                    item_id, tile.item_id
                ),
            ));
        }
        _ => {}
    }
    Ok(())
}

fn recent_files(s: &StartMenuState) -> Result<(), Failure> {
    // 5. Recent folder max_recent cap respected in both tree_rows and Browse("recent").
    tree_recent_limit(s)?;
    browse_recent_limit(s)
}

fn tree_recent_limit(s: &StartMenuState) -> Result<(), Failure> {
    let recent_in_tree = s
        .tree_rows
        .iter()
        .filter(|r| matches!(r.row_kind, TreeRowKind::RecentFile(_)))
        .count();
    if recent_in_tree > s.config.max_recent {
        return Err(Failure::assert(
            "tree-recent-respects-max",
            format!(
                "tree_rows has {recent_in_tree} recent files > max_recent {}",
                s.config.max_recent
            ),
        ));
    }
    Ok(())
}

fn browse_recent_limit(s: &StartMenuState) -> Result<(), Failure> {
    if matches!(&s.mode, ViewMode::Browse { route, .. } if route == "recent")
        && s.browse_rows.len() > s.config.max_recent
    {
        return Err(Failure::assert(
            "browse-recent-respects-max",
            format!(
                "browse_rows(recent) has {} > max_recent {}",
                s.browse_rows.len(),
                s.config.max_recent
            ),
        ));
    }
    Ok(())
}

fn visibility(s: &StartMenuState) -> Result<(), Failure> {
    // 6. Hidden state invariants.
    if !s.visible && s.context_menu.is_some() {
        return Err(Failure::assert(
            "hidden-clears-context-menu",
            "panel is hidden but context_menu is still Some".to_owned(),
        ));
    }
    Ok(())
}

fn home_folder(s: &StartMenuState) -> Result<(), Failure> {
    // 7. menu_folder must exist in menu_tree (unless "root") when in Home.
    let in_folder = matches!(s.mode, ViewMode::Home) && s.menu_folder != "root";
    if in_folder && s.launcher.menu_tree.get(&s.menu_folder).is_none() {
        return Err(Failure::assert(
            "menu-folder-exists",
            format!(
                "Home menu_folder={:?} does not exist in menu_tree",
                s.menu_folder
            ),
        ));
    }
    Ok(())
}

fn windows_row(s: &StartMenuState) -> Result<(), Failure> {
    // 8. show_open_windows == false hides "windows" row in root tree_rows.
    let hidden_at_root = !s.config.show_open_windows && s.menu_folder == "root";
    if hidden_at_root && s.tree_rows.iter().any(|r| r.item_id == "windows") {
        return Err(Failure::assert(
            "hide-windows-row-when-disabled",
            "show_open_windows is false but root tree_rows still contains 'windows'".to_owned(),
        ));
    }
    Ok(())
}

fn shortcuts(s: &StartMenuState) -> Result<(), Failure> {
    // 9. Pinned tile shortcuts strictly 1..=9 for first 9 tiles and None afterward.
    for (i, tile) in s.pinned_tiles.iter().enumerate() {
        if i < kylver_services::launcher::MAX_PIN_SHORTCUT_SLOTS && tile.shortcut.is_none() {
            return Err(Failure::assert(
                "pinned-shortcut-assigned",
                format!("pinned tile {i} missing shortcut"),
            ));
        }
        if i >= kylver_services::launcher::MAX_PIN_SHORTCUT_SLOTS && tile.shortcut.is_some() {
            return Err(Failure::assert(
                "pinned-shortcut-capped",
                format!("pinned tile {i} unexpectedly has shortcut"),
            ));
        }
    }
    Ok(())
}

fn dgpu_flags(s: &StartMenuState) -> Result<(), Failure> {
    for app in &s.launcher.apps {
        if let Some(item) = s.launcher.menu_tree.get(&app.id)
            && item.prefers_non_default_gpu != app.prefers_non_default_gpu
        {
            return Err(Failure::assert(
                "launcher-menu-item-preserves-dgpu-flag",
                format!(
                    "menu item {} prefers_non_default_gpu={} != app {}",
                    app.id, item.prefers_non_default_gpu, app.prefers_non_default_gpu
                ),
            ));
        }
    }
    Ok(())
}
