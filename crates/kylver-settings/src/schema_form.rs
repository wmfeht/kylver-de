//! Shared RuneShell [`SettingFieldSchema`] native control renderer.
//!
//! Renders declarative `[[settings_schema]]` fields (`Bool`, `Int`, `Float`, `Enum`, `String`,
//! `StringList`, `ObjectList`) with optional `section` header grouping, descriptions, bounded
//! sliders, unbounded number steppers, segmented toggles / choice menus, and chip-list editors.
//! Shared between Shell Extensions (`pages/extensions.rs`) and External App Sync plugins
//! (`pages/app_sync.rs`).

use std::borrow::Cow;
use std::rc::Rc;

use kylver_kit::{IconName, KylverLook};
use kylver_luau::{SettingFieldKind, SettingFieldSchema};
use kylver_services::EditorTarget;
use rune::{Cursor, El, Tx, col, row, text};
use serde_json::{Number, Value};

use crate::controls::{
    BadgeTone, ChoiceOption, ChoiceSpec, OwnedSegmentChoice, PickHandler, Range, RowSpec,
    action_button, badge_pill, choice_menu, control_border, keyed_apply_text_field,
    keyed_draft_text_field_submit, keyed_number_stepper, keyed_slider_control, option_row,
    panel_border, row_desc_font, row_title_font, section_heading_font, segmented_toggles_owned,
    small_medium_font, switch_row,
};
use crate::state::SettingsState;

/// Owner target receiving mutations dispatched from a shared RuneShell schema form.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SchemaFormTarget {
    /// Shell extension identified by its plugin ID (e.g. `"kylver.clock"`).
    Extension(String),
    /// External theme & settings sync plugin identified by its plugin ID (e.g. `"kylver.kitty"`).
    SyncTarget(String),
}

impl SchemaFormTarget {
    /// Builds a stable Rune element key prefix for `field_key`.
    #[must_use]
    pub fn row_key(&self, field_key: &str) -> String {
        match self {
            Self::Extension(id) => format!("ext-{id}-{field_key}"),
            Self::SyncTarget(id) => format!("sync-{id}-{field_key}"),
        }
    }

    /// Label shown on the editor handoff button for [`SettingFieldKind::ObjectList`] fields.
    #[must_use]
    const fn object_list_editor_label(&self) -> &'static str {
        match self {
            Self::Extension(_) => "Open extension in Editor",
            Self::SyncTarget(_) => "Edit reducer in Editor",
        }
    }

    fn apply_value(&self, state: &mut SettingsState, key: &str, value: Value) {
        match self {
            Self::Extension(id) => state.update_extension_setting(id, key, value),
            Self::SyncTarget(id) => state.update_sync_target_setting(id, key, value),
        }
    }

    fn add_string_list_item(&self, state: &mut SettingsState, key: &str, raw_item: &str) {
        match self {
            Self::Extension(id) => state.add_extension_string_list_item(id, key, raw_item),
            Self::SyncTarget(id) => state.add_sync_target_string_list_item(id, key, raw_item),
        }
    }

    fn remove_string_list_item(&self, state: &mut SettingsState, key: &str, index: usize) {
        match self {
            Self::Extension(id) => state.remove_extension_string_list_item(id, key, index),
            Self::SyncTarget(id) => state.remove_sync_target_string_list_item(id, key, index),
        }
    }

    /// Opens the backing Luau editor for an [`SettingFieldKind::ObjectList`] field.
    ///
    /// For [`Self::SyncTarget`], always routes through [`SettingsState::customize_sync_reducer`]
    /// so bundled sync targets perform safe copy-on-edit and reload plugins cleanly.
    pub fn open_object_list_editor(
        &self,
        state: &mut SettingsState,
        editor_target: Option<&EditorTarget>,
    ) {
        match self {
            Self::SyncTarget(id) => state.customize_sync_reducer(id),
            Self::Extension(_) => {
                if let Some(target) = editor_target {
                    state.open_in_editor(target);
                }
            }
        }
    }
}

/// Returns `true` if `needle` (already lowercased) matches any field key, label, description, or
/// section title in `schema`.
#[must_use]
pub fn schema_matches_search(schema: &[SettingFieldSchema], needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    schema
        .iter()
        .any(|field| field_matches_needle(field, needle))
}

/// Returns `true` if `needle` (already lowercased) matches a single [`SettingFieldSchema`].
#[must_use]
pub fn field_matches_needle(field: &SettingFieldSchema, needle: &str) -> bool {
    needle.is_empty()
        || field.key.to_ascii_lowercase().contains(needle)
        || field.label.to_ascii_lowercase().contains(needle)
        || field
            .description
            .as_deref()
            .is_some_and(|d| d.to_ascii_lowercase().contains(needle))
        || field
            .section
            .as_deref()
            .is_some_and(|s| s.to_ascii_lowercase().contains(needle))
}

/// Builds card-ready rows for `fields`, grouping named `section` fields in first-seen section
/// order with compact subsection headers while keeping ungrouped (`section: None`) fields at the
/// top with no extra header.
#[must_use]
pub fn build_schema_rows<'a>(
    state: &SettingsState,
    look: &KylverLook,
    target: &SchemaFormTarget,
    fields: &[&'a SettingFieldSchema],
    value_lookup: &impl Fn(&str) -> Option<&'a Value>,
    editor_target: Option<EditorTarget>,
    menu_layer: &mut Vec<El>,
) -> Vec<Option<El>> {
    let mut ungrouped: Vec<&SettingFieldSchema> = Vec::new();
    let mut sections: Vec<(String, Vec<&SettingFieldSchema>)> = Vec::new();

    for &field in fields {
        let section_name = field
            .section
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        match section_name {
            None => ungrouped.push(field),
            Some(sec) => {
                if let Some((_, group)) = sections
                    .iter_mut()
                    .find(|(name, _)| name.eq_ignore_ascii_case(sec))
                {
                    group.push(field);
                } else {
                    sections.push((sec.to_owned(), vec![field]));
                }
            }
        }
    }

    let mut rows = Vec::new();
    for field in ungrouped {
        rows.push(Some(schema_field_row(
            state,
            look,
            target,
            field,
            value_lookup(&field.key),
            editor_target.clone(),
            menu_layer,
        )));
    }

    for (sec_idx, (section_title, group)) in sections.into_iter().enumerate() {
        let sec_key = format!("schema-section-{}-{}", target.row_key("sec"), sec_idx);
        rows.push(Some(
            row()
                .key(sec_key)
                .w_full()
                .px(18.0)
                .pt(12.0)
                .pb(8.0)
                .fill(look.kit.alpha(look.fill.muted, 0.45))
                .child(
                    text(section_title.to_ascii_uppercase())
                        .font(section_heading_font(look))
                        .color(look.kit.c.text_muted),
                ),
        ));
        for field in group {
            rows.push(Some(schema_field_row(
                state,
                look,
                target,
                field,
                value_lookup(&field.key),
                editor_target.clone(),
                menu_layer,
            )));
        }
    }

    rows
}

/// Renders a single native Rune control row for a RuneShell [`SettingFieldSchema`].
#[must_use]
pub fn schema_field_row(
    state: &SettingsState,
    look: &KylverLook,
    target: &SchemaFormTarget,
    field: &SettingFieldSchema,
    current_val: Option<&Value>,
    editor_target: Option<EditorTarget>,
    menu_layer: &mut Vec<El>,
) -> El {
    let key = field.key.clone();
    let row_key = target.row_key(&field.key);
    let desc = field.description.as_deref().unwrap_or("");

    match &field.kind {
        SettingFieldKind::Bool => {
            let checked = current_val.and_then(Value::as_bool).unwrap_or(false);
            let target = target.clone();
            switch_row(
                look,
                RowSpec::new(&row_key, &field.label, desc),
                checked,
                move |s, on, _| target.apply_value(s, &key, Value::Bool(on)),
            )
        }
        SettingFieldKind::Int {
            min,
            max,
            step,
            unit,
        } => {
            let val = current_val
                .and_then(Value::as_i64)
                .or_else(|| {
                    current_val
                        .and_then(Value::as_f64)
                        .map(|f| f.round() as i64)
                })
                .unwrap_or_else(|| min.unwrap_or(0));
            let step_f = step.filter(|&s| s > 0).unwrap_or(1) as f64;
            let unit_str = unit.as_deref().unwrap_or("");
            let target = target.clone();
            let control = if let (Some(lo), Some(hi)) = (*min, *max) {
                let (lo, hi) = if lo <= hi { (lo, hi) } else { (hi, lo) };
                keyed_slider_control(
                    state,
                    look,
                    row_key.clone(),
                    field.label.clone(),
                    val as f64,
                    Range::new(lo as f64, hi as f64, step_f),
                    unit_str,
                    move |s, v, _| {
                        target.apply_value(s, &key, Value::Number(Number::from(v.round() as i64)));
                    },
                )
            } else {
                let (lo, hi) = unbounded_int_range(*min, *max, val);
                keyed_number_stepper(
                    look,
                    row_key.clone(),
                    field.label.clone(),
                    val as f64,
                    Range::new(lo as f64, hi as f64, step_f),
                    unit_str,
                    false,
                    move |s, v, _| {
                        target.apply_value(s, &key, Value::Number(Number::from(v.round() as i64)));
                    },
                )
            };
            option_row(look, RowSpec::new(&row_key, &field.label, desc), control)
        }
        SettingFieldKind::Float {
            min,
            max,
            step,
            unit,
        } => {
            let finite_min = min.filter(|v| v.is_finite());
            let finite_max = max.filter(|v| v.is_finite());
            let val = current_val
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite())
                .unwrap_or_else(|| finite_min.unwrap_or(0.0));
            let step_f = step
                .filter(|&v| v.is_finite() && v > 0.0)
                .unwrap_or(0.1)
                .max(0.001);
            let unit_str = unit.as_deref().unwrap_or("");
            let target = target.clone();
            let control = if let (Some(lo), Some(hi)) = (finite_min, finite_max) {
                let (lo, hi) = if lo <= hi { (lo, hi) } else { (hi, lo) };
                keyed_slider_control(
                    state,
                    look,
                    row_key.clone(),
                    field.label.clone(),
                    val,
                    Range::new(lo, hi, step_f),
                    unit_str,
                    move |s, v, _| {
                        if let Some(num) = Number::from_f64(v) {
                            target.apply_value(s, &key, Value::Number(num));
                        }
                    },
                )
            } else {
                let (lo, hi) = unbounded_float_range(finite_min, finite_max, val);
                keyed_number_stepper(
                    look,
                    row_key.clone(),
                    field.label.clone(),
                    val,
                    Range::new(lo, hi, step_f),
                    unit_str,
                    false,
                    move |s, v, _| {
                        if let Some(num) = Number::from_f64(v) {
                            target.apply_value(s, &key, Value::Number(num));
                        }
                    },
                )
            };
            option_row(look, RowSpec::new(&row_key, &field.label, desc), control)
        }
        SettingFieldKind::Enum { options } => {
            let current = current_val
                .and_then(Value::as_str)
                .or_else(|| options.first().map(|o| o.value.as_str()))
                .unwrap_or("");
            let control = if options.len() <= 3 {
                let choices: Vec<OwnedSegmentChoice> = options
                    .iter()
                    .map(|opt| {
                        let target = target.clone();
                        let key = key.clone();
                        let val = opt.value.clone();
                        let active = opt.value == current;
                        (
                            opt.label.clone(),
                            active,
                            Rc::new(move |s: &mut SettingsState, _: &mut Tx| {
                                target.apply_value(s, &key, Value::String(val.clone()));
                            }) as PickHandler,
                        )
                    })
                    .collect();
                segmented_toggles_owned(look, &row_key, choices)
            } else {
                let current_label = options
                    .iter()
                    .find(|o| o.value == current)
                    .map_or_else(|| current.to_owned(), |o| o.label.clone());
                let menu_opts: Vec<ChoiceOption> = options
                    .iter()
                    .map(|opt| {
                        let target = target.clone();
                        let key = key.clone();
                        let val = opt.value.clone();
                        let selected = opt.value == current;
                        ChoiceOption::new(opt.label.clone(), selected, move |s, _| {
                            target.apply_value(s, &key, Value::String(val.clone()));
                        })
                    })
                    .collect();
                choice_menu(
                    state,
                    look,
                    ChoiceSpec {
                        id: Cow::Owned(row_key.clone()),
                        title: Cow::Owned(field.label.clone()),
                        current: current_label,
                        disabled: menu_opts.is_empty(),
                        options: menu_opts,
                    },
                    menu_layer,
                )
            };
            option_row(look, RowSpec::new(&row_key, &field.label, desc), control)
        }
        SettingFieldKind::String { placeholder, .. } => {
            let current = current_val.and_then(Value::as_str).unwrap_or("");
            let ph = placeholder
                .clone()
                .unwrap_or_else(|| format!("Enter {}", field.label.to_ascii_lowercase()));
            let target = target.clone();
            let control = keyed_apply_text_field(
                state,
                look,
                row_key.clone(),
                field.label.clone(),
                ph,
                current,
                200.0,
                move |s, text_val, _| {
                    target.apply_value(s, &key, Value::String(text_val));
                },
            );
            option_row(look, RowSpec::new(&row_key, &field.label, desc), control)
        }
        SettingFieldKind::StringList => {
            string_list_schema_row(state, look, &row_key, target, &key, field, current_val)
        }
        SettingFieldKind::ObjectList { .. } => {
            let count = current_val.and_then(Value::as_array).map_or(0, Vec::len);
            let count_label = if count == 1 {
                "1 item".to_owned()
            } else {
                format!("{count} items")
            };
            let btn_label = target.object_list_editor_label();
            let target_cb = target.clone();
            let open_btn = action_button(
                look,
                format!("settings-objlist-open-{row_key}"),
                btn_label,
                Some(IconName::ExternalLink),
                false,
                false,
                move |s, _| target_cb.open_object_list_editor(s, editor_target.as_ref()),
            );
            let control = row()
                .gap(8.0)
                .items_center()
                .child(badge_pill(look, count_label, BadgeTone::Muted))
                .child(open_btn);
            option_row(look, RowSpec::new(&row_key, &field.label, desc), control)
        }
    }
}

fn string_list_schema_row(
    state: &SettingsState,
    look: &KylverLook,
    row_key: &str,
    target: &SchemaFormTarget,
    key: &str,
    field: &SettingFieldSchema,
    current_val: Option<&Value>,
) -> El {
    let c = &look.kit.c;
    let items: Vec<String> = current_val
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();

    let mut chips = row().w_full().wrap().gap(6.0).items_center();
    if items.is_empty() {
        chips = chips.child(
            text("No items configured.")
                .font(row_desc_font(look))
                .color(c.text_muted),
        );
    } else {
        for (idx, item) in items.into_iter().enumerate() {
            let rm_target = target.clone();
            let rm_key = key.to_owned();
            let chip = row()
                .key(format!("settings-strlist-{row_key}-chip-{idx}"))
                .px(8.0)
                .py(4.0)
                .gap(6.0)
                .items_center()
                .radius(look.round(999.0).min(12.0))
                .fill(look.fill.muted)
                .border(1.0, control_border(look))
                .child(
                    text(item.clone())
                        .font(small_medium_font(look))
                        .color(c.text_base),
                )
                .child(
                    row()
                        .key(format!("settings-strlist-{row_key}-rm-{idx}"))
                        .role("button")
                        .label(format!("Remove {item}"))
                        .size(16.0, 16.0)
                        .center()
                        .radius(look.round(4.0))
                        .hover(c.hover)
                        .cursor(Cursor::Pointer)
                        .focusable(true)
                        .press_on_return()
                        .on_press_tx(move |s: &mut SettingsState, _| {
                            rm_target.remove_string_list_item(s, &rm_key, idx);
                        })
                        .child(look.icon_el(IconName::Close, 11.0, c.text_muted)),
                );
            chips = chips.child(chip);
        }
    }

    let draft_key = format!("strlist-draft-{row_key}");
    let add_target_enter = target.clone();
    let add_key_enter = key.to_owned();
    let draft_key_enter = draft_key.clone();
    let input = keyed_draft_text_field_submit(
        state,
        look,
        draft_key.clone(),
        format!("Add item to {}", field.label),
        "Add item\u{2026}".to_owned(),
        200.0,
        move |s, raw, _| {
            if !raw.trim().is_empty() {
                add_target_enter.add_string_list_item(s, &add_key_enter, &raw);
                if let Some(ed) = s.draft_edits.get_mut(&draft_key_enter) {
                    ed.clear();
                }
            }
        },
    );

    let add_target_btn = target.clone();
    let add_key_btn = key.to_owned();
    let draft_key_btn = draft_key;
    let add_btn = action_button(
        look,
        format!("settings-strlist-{row_key}-add"),
        "Add",
        Some(IconName::Plus),
        false,
        false,
        move |s, _| {
            let raw = s
                .draft_edits
                .get(&draft_key_btn)
                .map(|ed| ed.text.clone())
                .unwrap_or_default();
            if !raw.trim().is_empty() {
                add_target_btn.add_string_list_item(s, &add_key_btn, &raw);
                if let Some(ed) = s.draft_edits.get_mut(&draft_key_btn) {
                    ed.clear();
                }
            }
        },
    );

    let mut body = col()
        .key(format!("settings-row-{row_key}"))
        .w_full()
        .min_w(0.0)
        .px(18.0)
        .py(15.0)
        .gap(10.0)
        .child(
            text(field.label.clone())
                .font(row_title_font(look))
                .color(c.text_base),
        );

    if let Some(desc) = field.description.as_deref()
        && !desc.is_empty()
    {
        body = body.child(
            text(desc.to_owned())
                .font(row_desc_font(look))
                .color(c.text_muted)
                .wrap(),
        );
    }

    body.child(chips).child(
        row()
            .w_full()
            .pt(2.0)
            .gap(8.0)
            .items_center()
            .border_sides([0.0, 0.0, 0.0, 0.0], panel_border(look))
            .child(input)
            .child(add_btn),
    )
}

fn unbounded_int_range(min: Option<i64>, max: Option<i64>, val: i64) -> (i64, i64) {
    const SPAN: i64 = 10_000;
    match (min, max) {
        (Some(lo), None) => (lo, lo.saturating_add(SPAN).max(val)),
        (None, Some(hi)) => (hi.saturating_sub(SPAN).min(val), hi),
        (None, None) => (val.min(-SPAN), val.max(SPAN)),
        (Some(lo), Some(hi)) => {
            if lo <= hi {
                (lo, hi)
            } else {
                (hi, lo)
            }
        }
    }
}

fn unbounded_float_range(min: Option<f64>, max: Option<f64>, val: f64) -> (f64, f64) {
    const SPAN: f64 = 10_000.0;
    let v = if val.is_finite() { val } else { 0.0 };
    match (min, max) {
        (Some(lo), None) => {
            let hi = if (lo + SPAN).is_finite() {
                (lo + SPAN).max(v)
            } else {
                lo.max(v)
            };
            (lo, hi)
        }
        (None, Some(hi)) => {
            let lo = if (hi - SPAN).is_finite() {
                (hi - SPAN).min(v)
            } else {
                hi.min(v)
            };
            (lo, hi)
        }
        (None, None) => (v.min(-SPAN), v.max(SPAN)),
        (Some(lo), Some(hi)) => {
            if lo <= hi {
                (lo, hi)
            } else {
                (hi, lo)
            }
        }
    }
}
