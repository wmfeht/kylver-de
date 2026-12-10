//! Self-contained RuneShell-inspired Start Menu & XDG `.desktop` application launcher driven by
//! [`kylver_tokens::SemanticTokens`].
//!
//! Scans standard XDG application directories in pure Rust (zero bash glue), ranks search queries
//! using RuneShell's multi-tier scoring rules, renders a two-column Home view (All Apps list +
//! 3×3 Pinned quick-launch grid with `Alt+1..9` shortcuts) that transitions into a full-width
//! ranked search list as soon as you type.

use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
};

use kylver_tokens::SemanticTokens;
use rune::{Cursor, Cx, El, TextStyle, col, el, row, spacer, text};

use crate::to_rune_color;

/// Default logical width of the centered Start Menu panel.
pub const START_MENU_WIDTH: f32 = 720.0;
/// Default logical height of the centered Start Menu panel.
pub const START_MENU_HEIGHT: f32 = 540.0;

const VISIBLE_LIST_ROWS: usize = 8;
const PINNED_MAX_TILES: usize = 9;
const PINNED_GRID_COLS: usize = 3;

/// Visual badge distinguishing terminal (TUI) and web applications.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppBadge {
    /// Standard native GUI application.
    None,
    /// Terminal user interface (`Terminal=true` or known TUI launcher).
    Tui,
    /// Browser-backed web application.
    WebApp,
}

impl AppBadge {
    /// Short pill label rendered next to the application name, if any.
    #[must_use]
    pub const fn label(self) -> Option<&'static str> {
        match self {
            Self::None => None,
            Self::Tui => Some("TUI"),
            Self::WebApp => Some("WEB"),
        }
    }
}

/// A launchable XDG `.desktop` application entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopApp {
    /// Desktop entry file stem (e.g. `"foot"`, `"chromium"`, `"com.mitchellh.ghostty"`).
    pub id: String,
    /// Human-readable display name from `Name=`.
    pub name: String,
    /// Optional subtitle from `GenericName=` or `Comment=`.
    pub description: String,
    /// Parsed executable program from `Exec=`.
    pub exec_program: String,
    /// Parsed argument vector from `Exec=` with XDG `%` field codes stripped.
    pub exec_args: Vec<String>,
    /// Whether `Terminal=true` was declared in the `.desktop` entry.
    pub terminal: bool,
    /// Secondary badge (`TUI`, `WEB`, or none).
    pub badge: AppBadge,
    /// Extra search keywords from `Keywords=`.
    pub keywords: Vec<String>,
}

impl DesktopApp {
    /// Two-letter monogram displayed inside the application icon tile.
    #[must_use]
    pub fn monogram(&self) -> String {
        let mut words = self
            .name
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| !w.is_empty());
        match (words.next(), words.next()) {
            (Some(a), Some(b)) => {
                let c1 = a.chars().next().unwrap_or('?');
                let c2 = b.chars().next().unwrap_or('?');
                format!("{}{}", c1.to_ascii_uppercase(), c2.to_ascii_uppercase())
            }
            (Some(a), None) => a.chars().take(2).map(|c| c.to_ascii_uppercase()).collect(),
            _ => "AP".to_owned(),
        }
    }
}

/// Reactive state owned by the Rune Start Menu runtime.
#[derive(Debug, Clone, PartialEq)]
pub struct StartMenuState {
    /// Semantic design tokens.
    pub tokens: SemanticTokens,
    /// Current live search query typed by the user.
    pub query: String,
    /// All discovered launchable XDG `.desktop` applications (sorted alphabetically).
    pub apps: Vec<DesktopApp>,
    /// Indices into [`Self::apps`] shown in the right-column 3×3 Pinned quick-launch grid.
    pub pinned: Vec<usize>,
    /// Ranked indices into [`Self::apps`] matching [`Self::query`].
    pub filtered: Vec<usize>,
    /// Currently highlighted row index inside [`Self::filtered`].
    pub selected: usize,
    /// First visible row index inside [`Self::filtered`] for windowed scrolling.
    pub scroll_offset: usize,
    /// Pending application launch requested by pressing `Return`, `Alt+1..9`, or clicking an item.
    pub pending_launch: Option<DesktopApp>,
    /// Pending dismissal requested by clicking `Esc` / close inside the menu.
    pub pending_dismiss: bool,
}

impl Default for StartMenuState {
    fn default() -> Self {
        Self::from_apps(Vec::new())
    }
}

impl StartMenuState {
    /// Creates a [`StartMenuState`] populated with an explicit list of apps (useful in tests).
    #[must_use]
    pub fn from_apps(apps: Vec<DesktopApp>) -> Self {
        let pinned = select_pinned_indices(&apps);
        let filtered = (0..apps.len()).collect();
        Self {
            tokens: SemanticTokens::dark_default(),
            query: String::new(),
            apps,
            pinned,
            filtered,
            selected: 0,
            scroll_offset: 0,
            pending_launch: None,
            pending_dismiss: false,
        }
    }

    /// Scans XDG `.desktop` directories, resets query/selection, and prepares the menu for display.
    pub fn open_and_refresh(&mut self) {
        self.apps = load_desktop_apps();
        self.pinned = select_pinned_indices(&self.apps);
        self.query.clear();
        self.pending_launch = None;
        self.pending_dismiss = false;
        self.recompute_filtered();
    }

    /// Appends a typed character to the live search query and re-ranks results.
    pub fn push_char(&mut self, ch: char) -> bool {
        if ch.is_control() {
            return false;
        }
        self.query.push(ch);
        self.recompute_filtered();
        true
    }

    /// Removes the last character from the search query.
    pub fn backspace(&mut self) -> bool {
        if self.query.pop().is_some() {
            self.recompute_filtered();
            true
        } else {
            false
        }
    }

    /// Clears the entire search query (`Ctrl+U` / clear button).
    pub fn clear_query(&mut self) -> bool {
        if self.query.is_empty() {
            return false;
        }
        self.query.clear();
        self.recompute_filtered();
        true
    }

    /// Moves keyboard selection by `delta` rows (wrapping cleanly at ends) and keeps the selected
    /// row inside the visible window.
    pub fn move_selection(&mut self, delta: isize) -> bool {
        let len = self.filtered.len();
        if len == 0 || delta == 0 {
            return false;
        }
        let cur = self.selected.min(len - 1) as isize;
        let next = (cur + delta).rem_euclid(len as isize) as usize;
        if next == self.selected {
            return false;
        }
        self.selected = next;
        self.ensure_selected_visible();
        true
    }

    /// Scrolls the visible list window by `delta_rows` without wrapping.
    pub fn scroll_by(&mut self, delta_rows: isize) -> bool {
        let len = self.filtered.len();
        if len <= VISIBLE_LIST_ROWS || delta_rows == 0 {
            return false;
        }
        let max_offset = len - VISIBLE_LIST_ROWS;
        let next =
            (self.scroll_offset as isize + delta_rows).clamp(0, max_offset as isize) as usize;
        if next == self.scroll_offset {
            return false;
        }
        self.scroll_offset = next;
        true
    }

    /// Activates the currently selected row (e.g. on `Return`), queueing its launch.
    pub fn activate_selected(&mut self) -> bool {
        let Some(&app_idx) = self.filtered.get(self.selected) else {
            return false;
        };
        let Some(app) = self.apps.get(app_idx).cloned() else {
            return false;
        };
        self.pending_launch = Some(app);
        true
    }

    /// Activates 1-based pinned quick-launch slot `1..=9` (`Alt+1..9`).
    pub fn activate_pinned_slot(&mut self, slot: usize) -> bool {
        let Some(zero_idx) = slot.checked_sub(1) else {
            return false;
        };
        let Some(&app_idx) = self.pinned.get(zero_idx) else {
            return false;
        };
        let Some(app) = self.apps.get(app_idx).cloned() else {
            return false;
        };
        self.pending_launch = Some(app);
        true
    }

    /// Consumes any queued application launch.
    pub fn take_launch(&mut self) -> Option<DesktopApp> {
        self.pending_launch.take()
    }

    /// Consumes any queued dismissal request.
    pub fn take_dismiss(&mut self) -> bool {
        std::mem::replace(&mut self.pending_dismiss, false)
    }

    fn activate_app_index(&mut self, app_idx: usize) {
        if let Some(app) = self.apps.get(app_idx).cloned() {
            self.pending_launch = Some(app);
        }
    }

    fn recompute_filtered(&mut self) {
        let pinned_set: HashSet<usize> = self.pinned.iter().copied().collect();
        self.filtered = rank_apps(&self.apps, &self.query, &pinned_set);
        self.selected = 0;
        self.scroll_offset = 0;
    }

    fn ensure_selected_visible(&mut self) {
        if self.selected < self.scroll_offset {
            self.scroll_offset = self.selected;
        } else if self.selected >= self.scroll_offset + VISIBLE_LIST_ROWS {
            self.scroll_offset = self.selected + 1 - VISIBLE_LIST_ROWS;
        }
    }
}

/// Renders the Rune Start Menu panel (Header search box, Home two-column Apps + Pinned Grid OR
/// full-width ranked search results, and Footer shortcut legend).
pub fn view(state: &StartMenuState, _cx: &mut Cx<StartMenuState>) -> El {
    let t = &state.tokens;
    let bg_panel = to_rune_color(t.surface.bar);
    let bg_elevated = to_rune_color(t.surface.elevated);
    let border_subtle = to_rune_color(t.border.subtle);
    let accent = to_rune_color(t.surface.accent);
    let text_strong = to_rune_color(t.text.strong);
    let text_muted = to_rune_color(t.text.muted);
    let text_accent = to_rune_color(t.text.accent);

    let panel_radius = t.scaled_radius(12.0);
    let inner_radius = t.concentric_inner_radius(panel_radius, 12.0).max(6.0);

    let body = if state.query.trim().is_empty() {
        home_body(state, inner_radius)
    } else {
        search_body(state, inner_radius)
    };

    col()
        .key("startmenu-panel")
        .role("dialog")
        .label("Kylver Start Menu")
        .w_full()
        .h_full()
        .radius(panel_radius)
        .fill(bg_panel)
        .border(1.0, border_subtle)
        .child(header_bar(
            state,
            inner_radius,
            bg_elevated,
            border_subtle,
            accent,
            text_strong,
            text_muted,
            text_accent,
        ))
        .child(hairline(border_subtle))
        .child(body)
        .child(hairline(border_subtle))
        .child(footer_bar(state, text_muted, text_accent))
}

#[expect(
    clippy::too_many_arguments,
    reason = "Explicit resolved Rune colors avoid recomputing sRGB->linear conversions per subview"
)]
fn header_bar(
    state: &StartMenuState,
    radius: f32,
    bg_elevated: rune::Color,
    border_subtle: rune::Color,
    accent: rune::Color,
    text_strong: rune::Color,
    text_muted: rune::Color,
    text_accent: rune::Color,
) -> El {
    let font_query = TextStyle::new(14.0, 500.0);
    let font_hint = TextStyle::new(11.0, 500.0);

    let query_content = if state.query.is_empty() {
        row().grow(1.0).items_center().child(
            text("Type to search applications...")
                .font(font_query)
                .color(text_muted.alpha(0.75)),
        )
    } else {
        row()
            .grow(1.0)
            .items_center()
            .gap(1.0)
            .child(
                text(state.query.clone())
                    .font(font_query)
                    .color(text_strong),
            )
            .child(el().w(2.0).h(16.0).radius(1.0).fill(accent))
    };

    let right_pill = if state.query.is_empty() {
        row()
            .key("startmenu-keycap")
            .px(7.0)
            .py(3.0)
            .radius(4.0)
            .fill(bg_elevated)
            .border(1.0, border_subtle)
            .child(text("Super+Space").font(font_hint).color(text_muted))
    } else {
        row()
            .key("startmenu-clear-btn")
            .role("button")
            .label("Clear search")
            .px(7.0)
            .py(3.0)
            .radius(4.0)
            .fill(bg_elevated)
            .border(1.0, border_subtle)
            .hover_fill(accent.alpha(0.20))
            .cursor(Cursor::Pointer)
            .on_press(|s: &mut StartMenuState| {
                s.clear_query();
            })
            .child(text("Clear").font(font_hint).color(text_strong))
    };

    let search_box = row()
        .key("startmenu-search-box")
        .w_full()
        .h(40.0)
        .px(12.0)
        .gap(10.0)
        .items_center()
        .radius(radius)
        .fill(bg_elevated)
        .border(1.0, accent.alpha(0.35))
        .child(
            text(">")
                .font(TextStyle::new(15.0, 700.0))
                .color(text_accent),
        )
        .child(query_content)
        .child(right_pill);

    row()
        .key("startmenu-header")
        .w_full()
        .px(14.0)
        .py(12.0)
        .child(search_box)
}

fn home_body(state: &StartMenuState, radius: f32) -> El {
    let border_subtle = to_rune_color(state.tokens.border.subtle);
    row()
        .key("startmenu-home-body")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .child(apps_list_column(state, radius, Some(332.0), "APPLICATIONS"))
        .child(el().w(1.0).h_full().fill(border_subtle))
        .child(pinned_grid_column(state, radius))
}

fn search_body(state: &StartMenuState, radius: f32) -> El {
    apps_list_column(state, radius, None, "SEARCH RESULTS")
}

fn apps_list_column(
    state: &StartMenuState,
    radius: f32,
    fixed_width: Option<f32>,
    heading: &str,
) -> El {
    let t = &state.tokens;
    let bg_elevated = to_rune_color(t.surface.elevated);
    let accent = to_rune_color(t.surface.accent);
    let text_strong = to_rune_color(t.text.strong);
    let text_muted = to_rune_color(t.text.muted);
    let text_accent = to_rune_color(t.text.accent);

    let font_heading = TextStyle::new(10.5, 600.0);
    let font_label = TextStyle::new(12.5, 500.0);
    let font_sub = TextStyle::new(10.5, 400.0);
    let font_badge = TextStyle::new(9.5, 600.0);
    let font_mono = TextStyle::new(10.5, 700.0);

    let total = state.filtered.len();
    let count_label = if total == 1 {
        "1 app".to_owned()
    } else {
        format!("{total} apps")
    };

    let header = row()
        .w_full()
        .px(14.0)
        .pt(10.0)
        .pb(6.0)
        .items_center()
        .child(text(heading).font(font_heading).color(text_muted))
        .child(spacer())
        .child(
            text(count_label)
                .font(font_sub)
                .color(text_muted.alpha(0.75)),
        );

    let mut list = col()
        .key("startmenu-app-list")
        .w_full()
        .grow(1.0)
        .px(8.0)
        .pb(8.0)
        .gap(3.0);

    if state.filtered.is_empty() {
        let msg = if state.query.trim().is_empty() {
            "No desktop applications found".to_owned()
        } else {
            format!("No matches for \"{}\"", state.query.trim())
        };
        list = list.child(
            row()
                .w_full()
                .py(28.0)
                .center()
                .child(text(msg).font(font_label).color(text_muted)),
        );
    } else {
        let start = state.scroll_offset.min(total.saturating_sub(1));
        let end = (start + VISIBLE_LIST_ROWS).min(total);
        for (list_pos, &app_idx) in state.filtered[start..end].iter().enumerate() {
            let filtered_idx = start + list_pos;
            let Some(app) = state.apps.get(app_idx) else {
                continue;
            };
            let selected = filtered_idx == state.selected;
            let row_fill = if selected {
                accent.alpha(0.22)
            } else {
                bg_elevated.alpha(0.0)
            };
            let icon_fill = if selected {
                accent.alpha(0.32)
            } else {
                bg_elevated
            };
            let icon_fg = if selected { text_accent } else { text_strong };

            let icon_tile = el()
                .w(28.0)
                .h(28.0)
                .center()
                .radius(radius.min(6.0))
                .fill(icon_fill)
                .child(text(app.monogram()).font(font_mono).color(icon_fg));

            let mut text_col = col().grow(1.0).shrink().min_w(0.0).gap(1.0).child(
                text(app.name.clone())
                    .font(font_label)
                    .color(if selected { text_accent } else { text_strong })
                    .truncate(),
            );

            if !app.description.is_empty() {
                text_col = text_col.child(
                    text(app.description.clone())
                        .font(font_sub)
                        .color(text_muted)
                        .truncate(),
                );
            }

            let mut item_row = row()
                .key(format!("startmenu-app-row-{}", app.id))
                .role("option")
                .label(app.name.clone())
                .w_full()
                .h(44.0)
                .px(8.0)
                .gap(10.0)
                .items_center()
                .radius(radius.min(7.0))
                .fill(row_fill)
                .hover_fill(text_strong.alpha(0.09))
                .press_fill(accent.alpha(0.30))
                .cursor(Cursor::Pointer)
                .on_press(move |s: &mut StartMenuState| {
                    s.activate_app_index(app_idx);
                })
                .child(icon_tile)
                .child(text_col);

            if let Some(badge_text) = app.badge.label() {
                item_row = item_row.child(
                    row()
                        .px(5.0)
                        .py(2.0)
                        .radius(4.0)
                        .fill(bg_elevated)
                        .child(text(badge_text).font(font_badge).color(text_muted)),
                );
            }

            list = list.child(item_row);
        }
    }

    let mut column = col().h_full().child(header).child(list);
    if let Some(w) = fixed_width {
        column = column.w(w);
    } else {
        column = column.grow(1.0).shrink().min_w(0.0);
    }
    column
}

fn pinned_grid_column(state: &StartMenuState, radius: f32) -> El {
    let t = &state.tokens;
    let bg_elevated = to_rune_color(t.surface.elevated);
    let border_subtle = to_rune_color(t.border.subtle);
    let accent = to_rune_color(t.surface.accent);
    let text_strong = to_rune_color(t.text.strong);
    let text_muted = to_rune_color(t.text.muted);
    let text_accent = to_rune_color(t.text.accent);

    let font_heading = TextStyle::new(10.5, 600.0);
    let font_sub = TextStyle::new(10.5, 400.0);
    let font_tile = TextStyle::new(11.5, 500.0);
    let font_mono = TextStyle::new(13.0, 700.0);
    let font_key = TextStyle::new(9.5, 600.0);

    let header = row()
        .w_full()
        .px(14.0)
        .pt(10.0)
        .pb(6.0)
        .items_center()
        .child(text("PINNED").font(font_heading).color(text_muted))
        .child(spacer())
        .child(text("Alt+1–9").font(font_sub).color(text_muted.alpha(0.75)));

    let mut grid = col()
        .key("startmenu-pinned-grid")
        .w_full()
        .grow(1.0)
        .px(12.0)
        .pb(12.0)
        .gap(8.0);

    if state.pinned.is_empty() {
        grid = grid.child(
            row()
                .w_full()
                .grow(1.0)
                .center()
                .child(text("No pinned apps").font(font_tile).color(text_muted)),
        );
    } else {
        for (row_idx, chunk) in state.pinned.chunks(PINNED_GRID_COLS).enumerate() {
            let mut tile_row = row()
                .key(format!("startmenu-pin-row-{row_idx}"))
                .w_full()
                .gap(8.0);
            for (col_idx, &app_idx) in chunk.iter().enumerate() {
                let Some(app) = state.apps.get(app_idx) else {
                    continue;
                };
                let slot_num = row_idx * PINNED_GRID_COLS + col_idx + 1;
                let tile = col()
                    .key(format!("startmenu-pin-{}", app.id))
                    .role("button")
                    .label(format!("{} (Alt+{slot_num})", app.name))
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
                    .h(112.0)
                    .px(10.0)
                    .py(10.0)
                    .gap(8.0)
                    .radius(radius)
                    .fill(bg_elevated)
                    .border(1.0, border_subtle)
                    .hover_fill(accent.alpha(0.18))
                    .press_fill(accent.alpha(0.30))
                    .press_scale(0.96)
                    .cursor(Cursor::Pointer)
                    .on_press(move |s: &mut StartMenuState| {
                        s.activate_app_index(app_idx);
                    })
                    .child(
                        row().w_full().items_center().child(spacer()).child(
                            text(slot_num.to_string())
                                .font(font_key)
                                .color(text_muted.alpha(0.75)),
                        ),
                    )
                    .child(
                        row().w_full().center().child(
                            el().w(36.0)
                                .h(36.0)
                                .center()
                                .radius(radius.min(8.0))
                                .fill(accent.alpha(0.20))
                                .child(text(app.monogram()).font(font_mono).color(text_accent)),
                        ),
                    )
                    .child(
                        row().w_full().center().child(
                            text(app.name.clone())
                                .font(font_tile)
                                .color(text_strong)
                                .truncate(),
                        ),
                    );
                tile_row = tile_row.child(tile);
            }
            // Pad incomplete final row so tiles keep uniform width.
            for _ in chunk.len()..PINNED_GRID_COLS {
                tile_row = tile_row.child(el().grow(1.0).shrink().min_w(0.0));
            }
            grid = grid.child(tile_row);
        }
    }

    col()
        .key("startmenu-pinned-col")
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .h_full()
        .child(header)
        .child(grid)
}

fn footer_bar(state: &StartMenuState, text_muted: rune::Color, text_accent: rune::Color) -> El {
    let font_footer = TextStyle::new(11.0, 500.0);
    let shown_range = if state.filtered.is_empty() {
        "0 results".to_owned()
    } else {
        format!("{}/{}", state.selected + 1, state.filtered.len())
    };
    row()
        .key("startmenu-footer")
        .w_full()
        .h(38.0)
        .px(14.0)
        .gap(12.0)
        .items_center()
        .child(
            text("Enter Launch  ·  Up/Down Navigate  ·  Alt+1–9 Quick  ·  Esc Close")
                .font(font_footer)
                .color(text_muted),
        )
        .child(spacer())
        .child(text(shown_range).font(font_footer).color(text_accent))
}

fn hairline(color: rune::Color) -> El {
    el().w_full().h(1.0).fill(color)
}

/// Scans standard XDG application directories for launchable `.desktop` entries.
#[must_use]
pub fn load_desktop_apps() -> Vec<DesktopApp> {
    let dirs = xdg_application_dirs();
    load_desktop_apps_from(&dirs)
}

/// Scans `.desktop` entries from explicit directories (higher-priority directories first).
#[must_use]
pub fn load_desktop_apps_from(dirs: &[PathBuf]) -> Vec<DesktopApp> {
    let mut seen = HashSet::new();
    let mut apps = Vec::new();

    for dir in dirs {
        let Ok(read_dir) = fs::read_dir(dir) else {
            continue;
        };
        for entry in read_dir.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("desktop") {
                continue;
            }
            let Some(file_stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            if !seen.insert(file_stem.to_owned()) {
                continue;
            }
            if let Some(app) = parse_desktop_file(file_stem, &path) {
                apps.push(app);
            }
        }
    }

    apps.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.id.cmp(&b.id))
    });
    apps
}

fn parse_desktop_file(app_id: &str, path: &Path) -> Option<DesktopApp> {
    let content = fs::read_to_string(path).ok()?;
    let mut in_entry = false;
    let mut name = None;
    let mut generic_name = None;
    let mut comment = None;
    let mut exec = None;
    let mut entry_type = None;
    let mut keywords: Vec<String> = Vec::new();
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
            "Exec" => exec = Some(value.to_owned()),
            "StartupWMClass" => startup_wm_class = Some(value.to_owned()),
            "Keywords" => {
                keywords = value
                    .split(';')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect();
            }
            "Hidden" => hidden = value.eq_ignore_ascii_case("true"),
            "NoDisplay" => no_display = value.eq_ignore_ascii_case("true"),
            "Terminal" => terminal = value.eq_ignore_ascii_case("true"),
            _ => {}
        }
    }

    if hidden || no_display || entry_type.as_deref() != Some("Application") {
        return None;
    }
    let name = name.filter(|s| !s.is_empty())?;
    let raw_exec = exec.filter(|s| !s.is_empty())?;
    let (exec_program, exec_args) = parse_exec_command(&raw_exec)?;
    let badge = classify_app_badge(&raw_exec, terminal, startup_wm_class.as_deref());
    let description = generic_name.or(comment).unwrap_or_default();

    Some(DesktopApp {
        id: app_id.to_owned(),
        name,
        description,
        exec_program,
        exec_args,
        terminal,
        badge,
        keywords,
    })
}

/// Parses a freedesktop `Exec=` line into `(program, args)`, handling quotes/escapes and stripping
/// XDG `%` field codes (`%u`, `%U`, `%f`, `%F`, `%i`, `%c`, `%k`, etc., turning `%%` into `%`).
#[must_use]
pub fn parse_exec_command(raw: &str) -> Option<(String, Vec<String>)> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_double = false;
    let mut in_single = false;
    let mut chars = raw.chars().peekable();

    while let Some(ch) = chars.next() {
        if in_single {
            if ch == '\'' {
                in_single = false;
            } else {
                current.push(ch);
            }
            continue;
        }
        if in_double {
            match ch {
                '"' => in_double = false,
                '\\' => {
                    if let Some(next) = chars.next() {
                        current.push(next);
                    }
                }
                _ => current.push(ch),
            }
            continue;
        }
        match ch {
            '"' => in_double = true,
            '\'' => in_single = true,
            '\\' => {
                if let Some(next) = chars.next() {
                    current.push(next);
                }
            }
            c if c.is_whitespace() => {
                if !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                }
            }
            _ => current.push(ch),
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }

    let mut cleaned = Vec::with_capacity(tokens.len());
    for token in tokens {
        let stripped = strip_field_codes(&token);
        if !stripped.is_empty() {
            cleaned.push(stripped);
        }
    }

    let mut iter = cleaned.into_iter();
    let program = iter.next()?;
    Some((program, iter.collect()))
}

fn strip_field_codes(token: &str) -> String {
    let mut out = String::with_capacity(token.len());
    let mut chars = token.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '%'
            && let Some(&next) = chars.peek()
        {
            chars.next();
            if next == '%' {
                out.push('%');
            }
            continue;
        }
        out.push(ch);
    }
    out
}

fn classify_app_badge(exec: &str, terminal: bool, wm_class: Option<&str>) -> AppBadge {
    let lower = exec.to_ascii_lowercase();
    if lower.contains("omarchy-launch-webapp")
        || lower.contains("omarchy-launch-or-focus-webapp")
        || wm_class.is_some_and(|wm| wm.starts_with("chrome-") || wm.starts_with("brave-"))
    {
        return AppBadge::WebApp;
    }
    if terminal
        || lower.contains("omarchy-launch-tui")
        || lower.contains("xdg-terminal-exec")
        || lower.contains("-tui")
    {
        return AppBadge::Tui;
    }
    AppBadge::None
}

fn xdg_application_dirs() -> Vec<PathBuf> {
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

fn select_pinned_indices(apps: &[DesktopApp]) -> Vec<usize> {
    const PREFERRED_IDS: [&str; 18] = [
        "foot",
        "com.mitchellh.ghostty",
        "kitty",
        "alacritty",
        "chromium",
        "firefox",
        "brave-browser",
        "dev.zed.zed",
        "code",
        "nvim",
        "org.gnome.nautilus",
        "thunar",
        "btop",
        "com.discordapp.discord",
        "spotify",
        "obsidian",
        "steam",
        "com.obsproject.studio",
    ];

    let mut chosen = Vec::with_capacity(PINNED_MAX_TILES);
    let mut used = HashSet::new();

    for pref in PREFERRED_IDS {
        if chosen.len() >= PINNED_MAX_TILES {
            break;
        }
        if let Some((idx, _)) = apps
            .iter()
            .enumerate()
            .find(|(idx, app)| !used.contains(idx) && app.id.eq_ignore_ascii_case(pref))
        {
            used.insert(idx);
            chosen.push(idx);
        }
    }

    for idx in 0..apps.len() {
        if chosen.len() >= PINNED_MAX_TILES {
            break;
        }
        if used.insert(idx) {
            chosen.push(idx);
        }
    }

    chosen
}

fn searchable_token(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut prev_space = false;
    for ch in value.chars() {
        if matches!(ch, '.' | '_' | '-') {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = ch.is_whitespace();
        }
    }
    out
}

fn app_search_haystack(app: &DesktopApp) -> String {
    let mut parts = Vec::with_capacity(2 + app.keywords.len());
    parts.push(app.name.clone());
    parts.push(searchable_token(&app.id));
    for kw in &app.keywords {
        parts.push(searchable_token(kw));
    }
    parts.join(" ").to_lowercase()
}

/// Filters and ranks applications for `query` using RuneShell's multi-tier scoring rules
/// (exact name -> whole-word name -> prefix -> substring -> keyword/id -> description).
#[must_use]
pub fn rank_apps(apps: &[DesktopApp], query: &str, pinned: &HashSet<usize>) -> Vec<usize> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return (0..apps.len()).collect();
    }

    let needle = trimmed.to_lowercase();
    let terms: Vec<&str> = needle.split_whitespace().collect();
    let mut scored: Vec<(i64, usize)> = Vec::new();

    for (idx, app) in apps.iter().enumerate() {
        let name_lower = app.name.to_lowercase();
        let haystack = app_search_haystack(app);
        let desc_lower = app.description.to_lowercase();

        let matches = terms.iter().all(|term| {
            haystack.contains(term)
                || desc_lower
                    .split_whitespace()
                    .any(|word| word.starts_with(term))
        });
        if !matches {
            continue;
        }

        let mut score: i64 = if name_lower == needle {
            0
        } else if name_lower.split_whitespace().any(|w| w == needle) {
            5
        } else if name_lower.starts_with(&needle) {
            10
        } else if name_lower.contains(&needle) {
            30
        } else if haystack.contains(&needle) {
            40
        } else {
            60
        };

        if pinned.contains(&idx) {
            score -= 1;
        }
        scored.push((score, idx));
    }

    scored.sort_by(|&(sa, ia), &(sb, ib)| {
        sa.cmp(&sb).then_with(|| {
            apps[ia]
                .name
                .to_lowercase()
                .cmp(&apps[ib].name.to_lowercase())
        })
    });
    scored.into_iter().map(|(_, idx)| idx).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_desktop_entries_strips_field_codes_and_ignores_actions() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::write(
            dir.path().join("chromium.desktop"),
            "[Desktop Entry]\nType=Application\nName=Chromium\nGenericName=Web Browser\nExec=chromium --enable-features=\"WebGPU\" %U\nKeywords=web;internet;\n\n[Desktop Action new-window]\nName=New Window\nExec=chromium --new-window\n",
        )
        .expect("write chromium");
        fs::write(
            dir.path().join("btop.desktop"),
            "[Desktop Entry]\nType=Application\nName=btop++\nComment=Resource monitor\nExec=btop\nTerminal=true\n",
        )
        .expect("write btop");
        fs::write(
            dir.path().join("hidden.desktop"),
            "[Desktop Entry]\nType=Application\nName=Hidden\nExec=true\nNoDisplay=true\n",
        )
        .expect("write hidden");

        let apps = load_desktop_apps_from(&[dir.path().to_path_buf()]);
        assert_eq!(apps.len(), 2);

        let btop = apps.iter().find(|a| a.id == "btop").expect("btop");
        assert!(btop.terminal);
        assert_eq!(btop.badge, AppBadge::Tui);
        assert_eq!(btop.exec_program, "btop");

        let chromium = apps.iter().find(|a| a.id == "chromium").expect("chromium");
        assert_eq!(chromium.name, "Chromium");
        assert_eq!(chromium.exec_program, "chromium");
        assert_eq!(chromium.exec_args, vec!["--enable-features=WebGPU"]);
    }

    #[test]
    fn search_ranking_prefers_prefix_and_exact_matches() {
        let apps = vec![
            DesktopApp {
                id: "foo-notes".to_owned(),
                name: "My Foot Notes".to_owned(),
                description: "Notes".to_owned(),
                exec_program: "notes".to_owned(),
                exec_args: Vec::new(),
                terminal: false,
                badge: AppBadge::None,
                keywords: Vec::new(),
            },
            DesktopApp {
                id: "foot".to_owned(),
                name: "Foot".to_owned(),
                description: "Wayland terminal".to_owned(),
                exec_program: "foot".to_owned(),
                exec_args: Vec::new(),
                terminal: false,
                badge: AppBadge::None,
                keywords: vec!["terminal".to_owned()],
            },
        ];

        let mut state = StartMenuState::from_apps(apps);
        for ch in "foot".chars() {
            assert!(state.push_char(ch));
        }
        assert_eq!(state.filtered, vec![1, 0]);
        assert!(state.activate_selected());
        assert_eq!(state.take_launch().expect("launch").id, "foot");
    }
}
