// SPDX-License-Identifier: MIT

use super::*;

fn sanitize_non_neg(v: f32, fallback: f32) -> f32 {
    if v.is_finite() {
        v.max(0.0)
    } else {
        fallback.max(0.0)
    }
}

fn sanitize_dim(v: f32, fallback: f32) -> f32 {
    if v.is_finite() && v > 0.0 {
        v.max(1.0)
    } else {
        fallback.max(1.0)
    }
}

fn solve_square_window_pose(
    (win_w, win_h): (f32, f32),
    cell_rect: Rect,
    selected: bool,
    card_idx: usize,
) -> (Rect, WindowPose) {
    let w = sanitize_dim(win_w, 1.0);
    let h = sanitize_dim(win_h, 1.0);
    let cell_size = sanitize_dim(cell_rect.width, DEFAULT_OVERVIEW_CELL_SIZE);
    let inner = (cell_size - 2.0 * CELL_INNER_PAD).max(1.0);
    let base_scale = (inner / w).min(inner / h).min(1.0);
    let max_fit_scale = ((cell_size - 4.0).max(1.0) / w.max(h)).min(1.0);
    let scale = if selected {
        (base_scale * OVERVIEW_SELECTED_SCALE_BOOST).min(max_fit_scale)
    } else {
        base_scale
    };
    let vis_w = (w * scale).max(1.0);
    let vis_h = (h * scale).max(1.0);
    let vis_x = cell_rect.x + (cell_size - vis_w) * 0.5;
    let vis_y = cell_rect.y + (cell_size - vis_h) * 0.5;

    // Solve center-anchored `WindowPose` preserving exact logical `(w, h)` for zero client reflow.
    let rect_x = vis_x - (w - vis_w) * 0.5;
    let rect_y = vis_y - (h - vis_h) * 0.5;

    let pose = preview_pose(Rect::new(rect_x, rect_y, w, h), scale, selected, card_idx);
    (Rect::new(vis_x, vis_y, vis_w, vis_h), pose)
}

fn usable_vertical_viewport(out_h: f32, top_inset: f32) -> (f32, f32) {
    let avail_top = top_inset + OVERVIEW_FILTER_HUD_INSET + OVERVIEW_TOP_MARGIN;
    let avail_h = (out_h - OVERVIEW_BOTTOM_MARGIN - avail_top).max(1.0);
    (avail_top, avail_h)
}

fn compute_grid_cell_metrics(
    input: &GlobalOverviewLayoutInput<'_>,
    (out_w, max_cell_h): (f32, f32),
    card_gap: f32,
) -> (f32, f32, usize, f32) {
    let raw_avail_w = (out_w - 2.0 * OVERVIEW_SIDE_MARGIN).max(1.0);
    let avail_w = if raw_avail_w >= 320.0 {
        raw_avail_w.min(OVERVIEW_MAX_CONTAINER_WIDTH)
    } else {
        raw_avail_w
    };
    let container_x = (out_w - avail_w) * 0.5;

    let max_cell = MAX_OVERVIEW_CELL_SIZE.min(max_cell_h.max(1.0));
    let target_cell_pref = input.cell_size;
    let target_cell = if target_cell_pref.is_finite() {
        target_cell_pref
            .clamp(MIN_OVERVIEW_CELL_SIZE, MAX_OVERVIEW_CELL_SIZE)
            .min(max_cell)
    } else {
        DEFAULT_OVERVIEW_CELL_SIZE.min(max_cell)
    };
    let gap = sanitize_non_neg(card_gap, DEFAULT_OVERVIEW_CARD_GAP);
    let cols = ((avail_w + gap) / (target_cell + gap)).floor().max(1.0) as usize;
    let cell_size =
        ((avail_w - (cols.saturating_sub(1) as f32) * gap) / (cols as f32)).clamp(1.0, max_cell);

    (avail_w, container_x, cols, cell_size)
}

fn output_suffix(count: usize, name: Option<&str>) -> Option<&str> {
    if count <= 1 {
        return None;
    }
    name.filter(|name| !name.is_empty())
}

fn origin_badge_for_window(win: &GlobalOverviewWindow, output_count: usize) -> String {
    if win.stashed {
        let show_output = output_count > 1 || win.stash_origin_output_missing;
        let out = show_output
            .then_some(win.output_name.as_deref())
            .flatten()
            .map(str::trim)
            .filter(|name| !name.is_empty());
        return match out {
            Some(name) => format!("From {name} · WS {}", win.workspace),
            None => format!("From WS {}", win.workspace),
        };
    }
    if let Some(name) = output_suffix(output_count, win.output_name.as_deref()) {
        format!("WS {} · {name}", win.workspace)
    } else {
        format!("WS {}", win.workspace)
    }
}

fn workspace_section_badge(is_origin: bool, is_preview: bool, has_preview: bool) -> Option<String> {
    if is_preview {
        Some("PREVIEW".to_owned())
    } else if is_origin && has_preview {
        Some("ORIGIN".to_owned())
    } else if is_origin {
        Some("ACTIVE".to_owned())
    } else {
        None
    }
}

struct VerticalViewport {
    height: f32,
    mid_y: f32,
}

fn window_lookup(
    sections: &[GlobalOverviewSectionInput],
) -> BTreeMap<WindowId, &GlobalOverviewWindow> {
    let mut win_lookup: BTreeMap<WindowId, &GlobalOverviewWindow> = BTreeMap::new();
    for sec in sections {
        for win in &sec.windows {
            win_lookup.insert(win.id, win);
        }
    }
    win_lookup
}

fn ghost_icon(cell_rect: Rect) -> Rect {
    let cell_size = cell_rect.width;
    let icon_side = GHOST_ICON_LOGICAL_SIZE
        .min((cell_size - 2.0 * CELL_INNER_PAD).max(1.0))
        .max(1.0);
    let icon_x = cell_rect.x + (cell_size - icon_side) * 0.5;
    let icon_y = cell_rect.y + (cell_size - icon_side) * 0.5;
    Rect::new(icon_x, icon_y, icon_side, icon_side)
}

enum CardSource<'a> {
    Window(&'a GlobalOverviewWindow, Option<String>),
    Ghost(String),
}

struct SectionSpan {
    top: f32,
    bottom: f32,
    first_row_mid_y: f32,
    last_row_mid_y: f32,
    is_origin_workspace: bool,
    is_preview_workspace: bool,
}

struct Grid<'a> {
    input: &'a GlobalOverviewLayoutInput<'a>,
    layout: GlobalOverviewLayout,
    out_w: f32,
    out_h: f32,
    top_inset: f32,
    fallback: (f32, f32),
    card_gap: f32,
    label_gap: f32,
    label_height: f32,
    total_row_h: f32,
    avail_w: f32,
    container_x: f32,
}

struct Slot {
    cell: Rect,
    section: usize,
    row: usize,
    col: usize,
    index: usize,
}

/// Computes the global multi-workspace uniform-square wrapping overview grid (unfiltered mode)
/// or single vertically centered fuzzy-ranked horizontal row with optional ghost launcher cards
/// (filtered mode).
///
/// All card, header, and window pose coordinates are returned in **content space**; live scroll
/// offset `(-scroll_x, -scroll_y)` is applied centrally by [`crate::SpringReconciler`].
#[must_use]
pub fn compute_global_overview_layout(
    input: &GlobalOverviewLayoutInput<'_>,
) -> GlobalOverviewLayout {
    let grid = Grid::new(input);
    let query = input.filter_query.trim();
    if query.is_empty() && !input.stash_only {
        grid.sections()
    } else {
        grid.filtered(query)
    }
}

impl<'a> Grid<'a> {
    fn new(input: &'a GlobalOverviewLayoutInput<'a>) -> Self {
        let out_w = input.output_size.width.max(1) as f32;
        let out_h = input.output_size.height.max(1) as f32;
        let top_inset_f = input.top_inset.max(0) as f32;
        let fallback_win_w = (out_w * 0.5).max(1.0);
        let fallback_win_h = (out_h - top_inset_f).max(1.0);
        let card_gap = sanitize_non_neg(input.card_gap, DEFAULT_OVERVIEW_CARD_GAP);
        let label_height = sanitize_non_neg(input.label_height, DEFAULT_OVERVIEW_LABEL_HEIGHT);
        let label_gap = sanitize_non_neg(input.label_gap, DEFAULT_OVERVIEW_LABEL_GAP);
        let row_block_h = label_gap + label_height;

        let (_, avail_h) = usable_vertical_viewport(out_h, top_inset_f);
        let max_cell_h = (avail_h - row_block_h).max(1.0);
        let (avail_w, container_x, cols, cell_size) =
            compute_grid_cell_metrics(input, (out_w, max_cell_h), card_gap);
        let total_row_h = cell_size + row_block_h;
        Self {
            input,
            layout: GlobalOverviewLayout {
                cell_size,
                cols,
                ..Default::default()
            },
            out_w,
            out_h,
            top_inset: top_inset_f,
            fallback: (fallback_win_w, fallback_win_h),
            card_gap,
            label_gap,
            label_height,
            total_row_h,
            avail_w,
            container_x,
        }
    }

    fn add_card(&mut self, slot: Slot, source: CardSource<'_>) {
        let (item, win, origin_badge) = match source {
            CardSource::Window(win, badge) => (OverviewItemId::Window(win.id), Some(win), badge),
            CardSource::Ghost(id) => (OverviewItemId::GhostApp(id), None, None),
        };
        let cell_rect = slot.cell;
        let cell_size = self.layout.cell_size;
        let selected = self.input.selected == Some(&item);
        let hovered = self.input.hovered == Some(&item);
        let label_rect = Rect::new(
            cell_rect.x,
            cell_rect.y + cell_size + self.label_gap,
            cell_size,
            self.label_height,
        );
        let (visual_rect, stashed, suspend_state) = if let Some(win) = win {
            let size = (
                sanitize_dim(win.width, self.fallback.0),
                sanitize_dim(win.height, self.fallback.1),
            );
            let (visual, pose) = solve_square_window_pose(size, cell_rect, selected, slot.index);
            self.layout.poses.insert(win.id, pose);
            (visual, win.stashed, win.suspend_state)
        } else {
            (ghost_icon(cell_rect), false, StashSuspendState::Active)
        };
        self.layout.cards.push(OverviewCardGeometry {
            item: item.clone(),
            cell_rect,
            visual_rect,
            label_rect,
            section_idx: slot.section,
            row_in_section: slot.row,
            col_in_row: slot.col,
            selected,
            hovered,
            stashed,
            suspend_state,
            origin_badge,
        });
        self.layout.filtered_items.push(item);
    }

    fn header(&mut self, sec: &GlobalOverviewSectionInput, cursor_y: f32) -> (bool, bool) {
        let input = self.input;
        let active_preview = input
            .preview_workspace
            .filter(|&pw| pw != input.origin_workspace);
        let (label, badge, is_origin_workspace, is_preview_workspace) = match &sec.kind {
            OverviewSectionKind::Workspace {
                workspace,
                output_name,
                is_active,
            } => {
                let lbl =
                    if let Some(name) = output_suffix(input.output_count, output_name.as_deref()) {
                        format!("WORKSPACE {workspace} · {name}")
                    } else {
                        format!("WORKSPACE {workspace}")
                    };
                let is_origin = *is_active || *workspace == input.origin_workspace;
                let is_preview = active_preview == Some(*workspace);
                let bdg = workspace_section_badge(is_origin, is_preview, active_preview.is_some());
                (lbl, bdg, is_origin, is_preview)
            }
            OverviewSectionKind::Stash => ("STASH".to_owned(), None, false, false),
        };

        let is_empty = sec.windows.is_empty();
        self.layout.sections.push(OverviewSectionHeaderGeometry {
            kind: sec.kind.clone(),
            label,
            badge,
            rect: Rect::new(
                self.container_x,
                cursor_y,
                self.avail_w,
                SECTION_HEADER_HEIGHT,
            ),
            is_empty_placeholder: is_empty,
            is_preview: is_preview_workspace,
        });
        (is_origin_workspace, is_preview_workspace)
    }

    fn rows(
        &mut self,
        section_idx: usize,
        sec: &GlobalOverviewSectionInput,
        rows_top: f32,
    ) -> (f32, f32, f32) {
        if sec.windows.is_empty() {
            let mid = rows_top + EMPTY_SECTION_PLACEHOLDER_HEIGHT * 0.5;
            return (mid, mid, rows_top + EMPTY_SECTION_PLACEHOLDER_HEIGHT);
        }
        let cols = self.layout.cols;
        let cell_size = self.layout.cell_size;
        let total_row_h = self.total_row_h;
        let num_rows = sec.windows.len().div_ceil(cols);
        for (i, win) in sec.windows.iter().enumerate() {
            let row_in_section = i / cols;
            let col_in_row = i % cols;
            let cell_x = self.container_x + (col_in_row as f32) * (cell_size + self.card_gap);
            let cell_y = rows_top + (row_in_section as f32) * (total_row_h + ROW_GAP);
            let cell_rect = Rect::new(cell_x, cell_y, cell_size, cell_size);
            let slot = Slot {
                cell: cell_rect,
                section: section_idx,
                row: row_in_section,
                col: col_in_row,
                index: self.layout.cards.len(),
            };
            let badge = (self.input.output_count > 1 || win.stashed)
                .then(|| origin_badge_for_window(win, self.input.output_count));
            self.add_card(slot, CardSource::Window(win, badge));
        }
        let first_mid = rows_top + total_row_h * 0.5;
        let last_mid = rows_top
            + ((num_rows.saturating_sub(1)) as f32) * (total_row_h + ROW_GAP)
            + total_row_h * 0.5;
        let bottom = rows_top
            + (num_rows as f32) * total_row_h
            + (num_rows.saturating_sub(1) as f32) * ROW_GAP;
        (first_mid, last_mid, bottom)
    }

    fn sections(mut self) -> GlobalOverviewLayout {
        let input = self.input;
        self.layout.sections.reserve(input.sections.len());
        let mut spans = Vec::with_capacity(input.sections.len());

        let mut cursor_y = 0.0_f32;
        for (section_idx, sec) in input.sections.iter().enumerate() {
            let section_top = cursor_y;
            let (is_origin_workspace, is_preview_workspace) = self.header(sec, cursor_y);
            cursor_y += SECTION_HEADER_HEIGHT + SECTION_HEADER_GAP;
            let (first_row_mid_y, last_row_mid_y, bottom) = self.rows(section_idx, sec, cursor_y);
            cursor_y = bottom;
            spans.push(SectionSpan {
                top: section_top,
                bottom,
                first_row_mid_y,
                last_row_mid_y,
                is_origin_workspace,
                is_preview_workspace,
            });

            if section_idx + 1 < input.sections.len() {
                cursor_y += SECTION_GAP;
            }
        }
        self.scroll(&spans);
        self.layout
    }

    fn scroll(&mut self, spans: &[SectionSpan]) {
        if spans.is_empty() {
            return;
        }
        let input = self.input;
        let (avail_top, avail_h) = usable_vertical_viewport(self.out_h, self.top_inset);
        let viewport_mid_y = avail_top + avail_h * 0.5;
        // Compute symmetric vertical centering overscroll bounds `[min_camera_y, max_camera_y]`.
        let first = &spans[0];
        let first_h = first.bottom - first.top;
        let min_cam = if first_h <= avail_h {
            (first.top + first.bottom) * 0.5 - viewport_mid_y
        } else {
            (first.first_row_mid_y - viewport_mid_y).min(first.top - avail_top)
        };

        let last = &spans[spans.len() - 1];
        let last_h = last.bottom - last.top;
        let max_cam = if last_h <= avail_h {
            (last.top + last.bottom) * 0.5 - viewport_mid_y
        } else {
            (last.last_row_mid_y - viewport_mid_y).max(last.bottom - (avail_top + avail_h))
        }
        .max(min_cam);

        let cam_y = if input.manual_scroll && input.camera_y.is_finite() {
            input.camera_y.clamp(min_cam, max_cam)
        } else {
            self.focus_target(
                spans,
                VerticalViewport {
                    height: avail_h,
                    mid_y: viewport_mid_y,
                },
            )
            .clamp(min_cam, max_cam)
        };
        self.layout.camera_y = cam_y;
        self.layout.min_camera_y = min_cam;
        self.layout.max_camera_y = max_cam;
    }

    fn focus_target(&self, spans: &[SectionSpan], viewport: VerticalViewport) -> f32 {
        let cards = &self.layout.cards;
        let selected_card_idx = cards.iter().rposition(|card| card.selected);
        let focus_sec_idx = selected_card_idx
            .map(|idx| cards[idx].section_idx)
            .or_else(|| spans.iter().position(|s| s.is_preview_workspace))
            .or_else(|| spans.iter().position(|s| s.is_origin_workspace))
            .unwrap_or(0);
        let span = &spans[focus_sec_idx];
        let sec_h = span.bottom - span.top;
        if sec_h <= viewport.height {
            (span.top + span.bottom) * 0.5 - viewport.mid_y
        } else if let Some(sel_idx) = selected_card_idx
            && cards[sel_idx].section_idx == focus_sec_idx
        {
            let row_mid_y = cards[sel_idx].cell_rect.y + self.total_row_h * 0.5;
            row_mid_y - viewport.mid_y
        } else {
            span.first_row_mid_y - viewport.mid_y
        }
    }

    fn filtered(mut self, trimmed_query: &str) -> GlobalOverviewLayout {
        let input = self.input;
        let cell_size = self.layout.cell_size;
        let card_gap = self.card_gap;
        let (stash_sections, rank_sections, max_ghosts) = if input.stash_only {
            let only_stash: Vec<GlobalOverviewSectionInput> = input
                .sections
                .iter()
                .filter(|s| s.kind == OverviewSectionKind::Stash)
                .cloned()
                .collect();
            (Some(only_stash), None, 0)
        } else {
            (None, Some(input.sections.as_slice()), input.max_ghost_cards)
        };
        let target_sections = stash_sections
            .as_deref()
            .unwrap_or_else(|| rank_sections.unwrap_or(&[]));
        let ranked = rank_global_overview_items(
            target_sections,
            input.app_catalog,
            trimmed_query,
            max_ghosts,
        );
        let win_lookup = window_lookup(target_sections);

        let (avail_top, avail_h) = usable_vertical_viewport(self.out_h, self.top_inset);
        let row_top = avail_top + ((avail_h - self.total_row_h) * 0.5).max(0.0);
        self.layout.cards.reserve(ranked.len());
        self.layout.filtered_items.reserve(ranked.len());
        let mut selected_center_x: Option<f32> = None;

        for (col_idx, item) in ranked.into_iter().enumerate() {
            let cell_x = (col_idx as f32) * (cell_size + card_gap);
            let cell_y = row_top;
            let cell_rect = Rect::new(cell_x, cell_y, cell_size, cell_size);
            let selected = input.selected == Some(&item);
            if selected {
                selected_center_x = Some(cell_x + cell_size * 0.5);
            }
            let slot = Slot {
                cell: cell_rect,
                section: 0,
                row: 0,
                col: col_idx,
                index: col_idx,
            };
            let source = match item {
                OverviewItemId::GhostApp(id) => CardSource::Ghost(id),
                OverviewItemId::Window(wid) => {
                    let Some(&win) = win_lookup.get(&wid) else {
                        continue;
                    };
                    let badge = origin_badge_for_window(win, input.output_count);
                    CardSource::Window(win, Some(badge))
                }
            };
            self.add_card(slot, source);
        }
        self.pan(selected_center_x);
        self.layout
    }

    fn pan(&mut self, selected_center_x: Option<f32>) {
        let input = self.input;
        let row_len = self.layout.cards.len();
        if row_len > 0 {
            let row_w =
                (row_len as f32) * self.layout.cell_size + ((row_len - 1) as f32) * self.card_gap;
            let manual = (input.manual_pan && input.camera_x.is_finite()).then_some(input.camera_x);
            self.layout.camera_x = HorizontalViewport {
                width: self.out_w,
                padding: OVERVIEW_SIDE_MARGIN,
            }
            .camera(row_w, manual, selected_center_x);
        }
    }
}
