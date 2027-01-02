// SPDX-License-Identifier: MIT

use super::{LauncherAction, LauncherApp};
use kylver_services::launcher::{
    DisplayRow, DisplayRowRequest, LauncherSnapshot, RowSection, build_display_rows,
    search_launcher,
};
use kylver_tear_support::composite::Choice;
use std::collections::BTreeSet;

pub(super) fn check(
    app: &LauncherApp,
    active_menu: &str,
    query: &str,
) -> Result<(), (String, String)> {
    let snap = app.snapshot();
    let rows = display_rows(&snap, active_menu, query, app.show_open_windows)?;
    let trimmed = query.trim();
    if !trimmed.is_empty() {
        check_order(&rows)?;
        // If show_open_windows is false, no window rows may appear.
        if !app.show_open_windows && rows.iter().any(|r| r.section == RowSection::Windows) {
            return Err((
                "respect-hide-open-windows".to_owned(),
                format!(
                    "window row returned while show_open_windows=false (menu={active_menu:?}, query={query:?})"
                ),
            ));
        }

        check_unique(&rows, active_menu, query)?;
        check_scope(&snap, &rows, active_menu)?;
        check_match_ranges(&rows)?;
    } else {
        check_empty_query(app, active_menu, &rows)?;
    }
    Ok(())
}

fn check_order(rows: &[DisplayRow]) -> Result<(), (String, String)> {
    // Must be sorted by (score, label.to_lowercase(), item_id).
    for pair in rows.windows(2) {
        let a = &pair[0];
        let b = &pair[1];
        let key_a = (a.score, a.label.to_lowercase(), &a.item_id);
        let key_b = (b.score, b.label.to_lowercase(), &b.item_id);
        if key_a > key_b {
            return Err((
                "search-rows-sorted".to_owned(),
                format!(
                    "search rows out of order: {:?} > {:?}",
                    (a.score, &a.label, &a.item_id),
                    (b.score, &b.label, &b.item_id)
                ),
            ));
        }
    }
    Ok(())
}

fn check_unique(
    rows: &[DisplayRow],
    active_menu: &str,
    query: &str,
) -> Result<(), (String, String)> {
    // Unique item_ids in search results.
    let mut seen = BTreeSet::new();
    for r in rows {
        if !seen.insert(&r.item_id) {
            return Err((
                "search-unique-item-ids".to_owned(),
                format!(
                    "duplicate item_id {:?} in search results for menu={active_menu:?} query={query:?}",
                    r.item_id
                ),
            ));
        }
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum RangeField {
    Label,
    Detail,
}

impl RangeField {
    fn inspect(self, row: &DisplayRow) -> (&str, &[(usize, usize)], &str, &str) {
        match self {
            Self::Label => (
                &row.label,
                &row.match_ranges,
                "valid-label-match-ranges",
                "match_ranges",
            ),
            Self::Detail => (
                &row.detail,
                &row.detail_match_ranges,
                "valid-detail-match-ranges",
                "detail_match_ranges",
            ),
        }
    }
}

fn is_valid_range(text: &str, (s, e): (usize, usize)) -> bool {
    if s > e || e > text.len() {
        return false;
    }
    text.is_char_boundary(s) && text.is_char_boundary(e)
}

fn check_field_ranges(row: &DisplayRow, field: RangeField) -> Result<(), (String, String)> {
    let (text, ranges, check_name, name) = field.inspect(row);
    for &range in ranges {
        if !is_valid_range(text, range) {
            return Err((
                check_name.to_owned(),
                format!("invalid {name} {range:?} for {text:?}"),
            ));
        }
    }
    Ok(())
}

fn check_match_ranges(rows: &[DisplayRow]) -> Result<(), (String, String)> {
    for r in rows {
        check_field_ranges(r, RangeField::Label)?;
        check_field_ranges(r, RangeField::Detail)?;
    }
    Ok(())
}

fn check_scope(
    snap: &LauncherSnapshot,
    rows: &[DisplayRow],
    active_menu: &str,
) -> Result<(), (String, String)> {
    // All menu tree items returned under a specific submenu must be descendants of it.
    let effective_active = effective_menu(snap, active_menu);
    for r in rows {
        if !matches!(r.section, RowSection::Windows | RowSection::Recent)
            && !snap
                .menu_tree
                .is_descendant_of(&r.item_id, effective_active)
        {
            return Err((
                "search-descendant-scope".to_owned(),
                format!(
                    "row {:?} is not a descendant of active menu {:?}",
                    r.item_id, effective_active
                ),
            ));
        }
    }
    Ok(())
}

fn check_view(
    rows: &[DisplayRow],
    section: RowSection,
    expected: usize,
    view: &str,
) -> Result<(), (String, String)> {
    if rows.len() != expected || rows.iter().any(|r| r.section != section) {
        return Err((
            format!("{view}-view-exact"),
            format!("{view} view len {} != {expected}", rows.len()),
        ));
    }
    Ok(())
}

fn check_apps(rows: &[DisplayRow]) -> Result<(), (String, String)> {
    for pair in rows.windows(2) {
        let a = &pair[0];
        let b = &pair[1];
        let key_a = (a.label.to_lowercase(), &a.item_id);
        let key_b = (b.label.to_lowercase(), &b.item_id);
        if key_a > key_b {
            return Err((
                "apps-view-sorted".to_owned(),
                format!("apps view unsorted: {:?} > {:?}", a.label, b.label),
            ));
        }
    }
    Ok(())
}

fn check_root(rows: &[DisplayRow]) -> Result<(), (String, String)> {
    // Pinned rows must all precede Main rows, and each section must have
    // unique item_ids (a pinned direct child of root intentionally appears
    // once in Pinned and once in Main with pinned=true).
    let mut seen_non_pinned = false;
    let mut seen_pinned_ids = BTreeSet::new();
    let mut seen_main_ids = BTreeSet::new();
    for r in rows {
        if r.section == RowSection::Pinned {
            if seen_non_pinned {
                return Err((
                    "pinned-before-main".to_owned(),
                    "Pinned row appeared after non-Pinned row on root".to_owned(),
                ));
            }
            if !seen_pinned_ids.insert(&r.item_id) {
                return Err((
                    "root-unique-pinned-ids".to_owned(),
                    format!("duplicate item_id {:?} in root Pinned section", r.item_id),
                ));
            }
        } else {
            seen_non_pinned = true;
            if !seen_main_ids.insert(&r.item_id) {
                return Err((
                    "root-unique-main-ids".to_owned(),
                    format!("duplicate item_id {:?} in root Main section", r.item_id),
                ));
            }
        }
    }
    Ok(())
}

fn display_rows(
    snap: &LauncherSnapshot,
    active_menu: &str,
    query: &str,
    show_open_windows: bool,
) -> Result<Vec<DisplayRow>, (String, String)> {
    let rows = search_launcher(snap, active_menu, query, show_open_windows);
    let direct = build_display_rows(&DisplayRowRequest {
        tree: &snap.menu_tree,
        pins: &snap.pins,
        open_windows: &snap.open_windows,
        recent_files: &snap.recent_files,
        active_menu,
        query,
        show_open_windows,
    });
    if rows != direct {
        return Err((
            "search-launcher-agrees".to_owned(),
            "search_launcher != build_display_rows".to_owned(),
        ));
    }

    // Never surface root item in any display row.
    if rows.iter().any(|r| r.item_id == "root") {
        return Err((
            "no-root-row".to_owned(),
            format!("root appeared in rows for menu={active_menu:?} query={query:?}"),
        ));
    }

    Ok(rows)
}

fn check_empty_query(
    app: &LauncherApp,
    active_menu: &str,
    rows: &[DisplayRow],
) -> Result<(), (String, String)> {
    // Empty query: check mode-specific invariants.
    match active_menu {
        "windows" => {
            check_view(rows, RowSection::Windows, app.windows.len(), "windows")?;
        }
        "recent" => check_view(rows, RowSection::Recent, app.recent.len(), "recent")?,
        "apps" => check_apps(rows)?,
        "root" => check_root(rows)?,
        _ => {}
    }
    Ok(())
}

pub(super) fn choices(out: &mut Vec<Choice<LauncherAction>>) {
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
}

fn effective_menu<'a>(snap: &LauncherSnapshot, active_menu: &'a str) -> &'a str {
    match active_menu {
        "windows" | "recent" => active_menu,
        "themes" if snap.menu_tree.get("appearance.themes").is_some() => "appearance.themes",
        "power" if snap.menu_tree.get("session").is_some() => "session",
        other if snap.menu_tree.get(other).is_some() => other,
        _ => "root",
    }
}
