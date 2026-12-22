// SPDX-License-Identifier: MIT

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
use kylver_luau::{EnumOption, SettingFieldKind, SettingFieldSchema};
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
use crate::search::SearchQuery;
use crate::state::SettingsState;

/// Owner target receiving mutations dispatched from a shared RuneShell schema form.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SchemaFormTarget {
    /// Shell extension identified by its plugin ID (e.g. `"kylver.clock"`).
    Extension(String),
    /// External theme & settings sync plugin identified by its plugin ID (e.g. `"kylver.kitty"`).
    SyncTarget(String),
    /// Compositor layout plugin identified by its plugin ID (e.g. `"kylver.master"`).
    Layout(String),
}

impl SchemaFormTarget {
    /// Builds a stable Rune element key prefix for `field_key`.
    #[must_use]
    pub fn row_key(&self, field_key: &str) -> String {
        match self {
            Self::Extension(id) => format!("ext-{id}-{field_key}"),
            Self::SyncTarget(id) => format!("sync-{id}-{field_key}"),
            Self::Layout(id) => format!("layout-{id}-{field_key}"),
        }
    }

    /// Label shown on the editor handoff button for [`SettingFieldKind::ObjectList`] fields.
    #[must_use]
    const fn object_list_editor_label(&self) -> &'static str {
        match self {
            Self::Extension(_) => "Open extension in Editor",
            Self::SyncTarget(_) => "Edit reducer in Editor",
            Self::Layout(_) => "Edit layout in Editor",
        }
    }

    fn apply_value(&self, state: &mut SettingsState, key: &str, value: Value) {
        match self {
            Self::Extension(id) => state.update_extension_setting(id, key, value),
            Self::SyncTarget(id) => state.update_sync_target_setting(id, key, value),
            Self::Layout(id) => state.update_layout_default(id, key, value),
        }
    }

    fn add_string_list_item(&self, state: &mut SettingsState, key: &str, raw_item: &str) {
        match self {
            Self::Extension(id) => state.add_extension_string_list_item(id, key, raw_item),
            Self::SyncTarget(id) => state.add_sync_target_string_list_item(id, key, raw_item),
            Self::Layout(id) => state.add_layout_string_list_item(id, key, raw_item),
        }
    }

    fn remove_string_list_item(&self, state: &mut SettingsState, key: &str, index: usize) {
        match self {
            Self::Extension(id) => state.remove_extension_string_list_item(id, key, index),
            Self::SyncTarget(id) => state.remove_sync_target_string_list_item(id, key, index),
            Self::Layout(id) => state.remove_layout_string_list_item(id, key, index),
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
            Self::Extension(_) | Self::Layout(_) => {
                if let Some(target) = editor_target {
                    state.open_in_editor(target);
                }
            }
        }
    }
}

/// Returns `true` if `query` matches any field key, label, description, or section title in
/// `schema`.
#[must_use]
pub fn schema_matches_query(schema: &[SettingFieldSchema], query: &SearchQuery) -> bool {
    if query.is_empty() {
        return true;
    }
    schema.iter().any(|field| field_matches_query(field, query))
}

/// Returns `true` if `query` matches a single [`SettingFieldSchema`].
#[must_use]
pub fn field_matches_query(field: &SettingFieldSchema, query: &SearchQuery) -> bool {
    query.matches_fields(&[
        &field.key,
        &field.label,
        field.description.as_deref().unwrap_or(""),
        field.section.as_deref().unwrap_or(""),
    ])
}

/// Returns `true` if `needle` matches any field key, label, description, or section title in
/// `schema`.
#[must_use]
pub fn schema_matches_search(schema: &[SettingFieldSchema], needle: &str) -> bool {
    schema_matches_query(schema, &SearchQuery::parse(needle))
}

/// Returns `true` if `needle` matches a single [`SettingFieldSchema`].
#[must_use]
pub fn field_matches_needle(field: &SettingFieldSchema, needle: &str) -> bool {
    field_matches_query(field, &SearchQuery::parse(needle))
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
    let mut groups = FieldGroups::default();
    for &field in fields {
        groups.insert(field);
    }

    let mut render = |field: &SettingFieldSchema| {
        Some(schema_field_row(
            state,
            look,
            target,
            field,
            value_lookup(&field.key),
            editor_target.clone(),
            menu_layer,
        ))
    };
    let mut rows: Vec<_> = groups.ungrouped.into_iter().map(&mut render).collect();
    for (index, (title, group)) in groups.sections.into_iter().enumerate() {
        let key = format!("schema-section-{}-{index}", target.row_key("sec"));
        rows.push(Some(section_header(look, key, title)));
        rows.extend(group.into_iter().map(&mut render));
    }
    rows
}

#[derive(Default)]
struct FieldGroups<'a> {
    ungrouped: Vec<&'a SettingFieldSchema>,
    sections: Vec<(&'a str, Vec<&'a SettingFieldSchema>)>,
}

impl<'a> FieldGroups<'a> {
    fn insert(&mut self, field: &'a SettingFieldSchema) {
        let section_name = field
            .section
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let Some(title) = section_name else {
            self.ungrouped.push(field);
            return;
        };
        if let Some((_, group)) = self
            .sections
            .iter_mut()
            .find(|(name, _)| name.eq_ignore_ascii_case(title))
        {
            group.push(field);
        } else {
            self.sections.push((title, vec![field]));
        }
    }
}

fn section_header(look: &KylverLook, sec_key: String, section_title: &str) -> El {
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
        )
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
    let row_key = target.row_key(&field.key);
    let desc = field.description.as_deref().unwrap_or("");
    let spec = RowSpec::new(&row_key, &field.label, desc);
    let renderer = FieldRow {
        state,
        look,
        target,
        field,
        current_val,
        row_key: &row_key,
    };
    let control = match &field.kind {
        SettingFieldKind::Bool => {
            let checked = current_val.and_then(Value::as_bool).unwrap_or(false);
            let target = target.clone();
            let key = field.key.clone();
            return switch_row(look, spec, checked, move |s, on, _| {
                target.apply_value(s, &key, Value::Bool(on))
            });
        }
        SettingFieldKind::Int {
            min,
            max,
            step,
            unit,
        } => renderer.number_control(
            NumericField::integer(current_val, *min, *max, *step),
            unit.as_deref().unwrap_or(""),
            |v| Some(Number::from(v.round() as i64)),
        ),
        SettingFieldKind::Float {
            min,
            max,
            step,
            unit,
        } => renderer.number_control(
            NumericField::float(current_val, *min, *max, *step),
            unit.as_deref().unwrap_or(""),
            Number::from_f64,
        ),
        SettingFieldKind::Enum { options } => renderer.choice_control(options, menu_layer),
        SettingFieldKind::String { placeholder, .. } => {
            renderer.text_control(placeholder.as_deref())
        }
        SettingFieldKind::StringList => return renderer.string_list_row(),
        SettingFieldKind::ObjectList { .. } => renderer.object_list_control(editor_target),
    };
    option_row(look, spec, control)
}

struct FieldRow<'a> {
    state: &'a SettingsState,
    look: &'a KylverLook,
    target: &'a SchemaFormTarget,
    field: &'a SettingFieldSchema,
    current_val: Option<&'a Value>,
    row_key: &'a str,
}

struct NumericField {
    value: f64,
    range: Range,
    bounded: bool,
}

impl NumericField {
    fn integer(
        current_val: Option<&Value>,
        min: Option<i64>,
        max: Option<i64>,
        step: Option<i64>,
    ) -> Self {
        let val = current_val
            .and_then(Value::as_i64)
            .or_else(|| {
                current_val
                    .and_then(Value::as_f64)
                    .map(|f| f.round() as i64)
            })
            .unwrap_or_else(|| min.unwrap_or(0));
        let step_f = step.filter(|&s| s > 0).unwrap_or(1) as f64;
        let (lo, hi) = int_range(min, max, val);
        Self {
            value: val as f64,
            range: Range::new(lo as f64, hi as f64, step_f),
            bounded: min.is_some() && max.is_some(),
        }
    }

    fn float(
        current_val: Option<&Value>,
        min: Option<f64>,
        max: Option<f64>,
        step: Option<f64>,
    ) -> Self {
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
        let (lo, hi) = float_range(finite_min, finite_max, val);
        Self {
            value: val,
            range: Range::new(lo, hi, step_f),
            bounded: finite_min.is_some() && finite_max.is_some(),
        }
    }
}

impl FieldRow<'_> {
    fn number_control(
        &self,
        numeric: NumericField,
        unit: &str,
        encode: fn(f64) -> Option<Number>,
    ) -> El {
        let target = self.target.clone();
        let key = self.field.key.clone();
        let apply = move |s: &mut SettingsState, v, _: &mut Tx| {
            if let Some(num) = encode(v) {
                target.apply_value(s, &key, Value::Number(num));
            }
        };
        let id = self.row_key.to_owned();
        let label = self.field.label.clone();
        if numeric.bounded {
            keyed_slider_control(
                self.state,
                self.look,
                id,
                label,
                numeric.value,
                numeric.range,
                unit,
                apply,
            )
        } else {
            keyed_number_stepper(
                self.look,
                id,
                label,
                numeric.value,
                numeric.range,
                unit,
                false,
                apply,
            )
        }
    }

    fn choice_control(&self, options: &[EnumOption], menu_layer: &mut Vec<El>) -> El {
        let current = self
            .current_val
            .and_then(Value::as_str)
            .or_else(|| options.first().map(|o| o.value.as_str()))
            .unwrap_or("");
        if options.len() <= 3 {
            let choices: Vec<OwnedSegmentChoice> = options
                .iter()
                .map(|opt| {
                    let target = self.target.clone();
                    let key = self.field.key.clone();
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
            segmented_toggles_owned(self.look, self.row_key, choices)
        } else {
            let current_label = options
                .iter()
                .find(|o| o.value == current)
                .map_or_else(|| current.to_owned(), |o| o.label.clone());
            let menu_opts: Vec<ChoiceOption> = options
                .iter()
                .map(|opt| {
                    let target = self.target.clone();
                    let key = self.field.key.clone();
                    let val = opt.value.clone();
                    let selected = opt.value == current;
                    ChoiceOption::new(opt.label.clone(), selected, move |s, _| {
                        target.apply_value(s, &key, Value::String(val.clone()));
                    })
                })
                .collect();
            choice_menu(
                self.state,
                self.look,
                ChoiceSpec {
                    id: Cow::Owned(self.row_key.to_owned()),
                    title: Cow::Owned(self.field.label.clone()),
                    current: current_label,
                    disabled: menu_opts.is_empty(),
                    options: menu_opts,
                },
                menu_layer,
            )
        }
    }

    fn text_control(&self, placeholder: Option<&str>) -> El {
        let current = self.current_val.and_then(Value::as_str).unwrap_or("");
        let ph = placeholder
            .map(str::to_owned)
            .unwrap_or_else(|| format!("Enter {}", self.field.label.to_ascii_lowercase()));
        let target = self.target.clone();
        let key = self.field.key.clone();
        keyed_apply_text_field(
            self.state,
            self.look,
            self.row_key.to_owned(),
            self.field.label.clone(),
            ph,
            current,
            200.0,
            move |s, text_val, _| {
                target.apply_value(s, &key, Value::String(text_val));
            },
        )
    }

    fn object_list_control(&self, editor_target: Option<EditorTarget>) -> El {
        let look = self.look;
        let count = self
            .current_val
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        let count_label = if count == 1 {
            "1 item".to_owned()
        } else {
            format!("{count} items")
        };
        let btn_label = self.target.object_list_editor_label();
        let target_cb = self.target.clone();
        let open_btn = action_button(
            look,
            format!("settings-objlist-open-{}", self.row_key),
            btn_label,
            Some(IconName::ExternalLink),
            false,
            false,
            move |s, _| target_cb.open_object_list_editor(s, editor_target.as_ref()),
        );
        row()
            .gap(8.0)
            .items_center()
            .child(badge_pill(look, count_label, BadgeTone::Muted))
            .child(open_btn)
    }

    fn string_list_chips(&self) -> El {
        let look = self.look;
        let c = &look.kit.c;
        let items: Vec<&str> = self
            .current_val
            .and_then(Value::as_array)
            .map(|arr| arr.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();

        let mut chips = row().w_full().flex_wrap().gap(6.0).items_center();
        if items.is_empty() {
            return chips.child(
                text("No items configured.")
                    .font(row_desc_font(look))
                    .color(c.text_muted),
            );
        }
        for (idx, item) in items.into_iter().enumerate() {
            chips = chips.child(self.string_list_chip(idx, item));
        }
        chips
    }

    fn string_list_chip(&self, idx: usize, item: &str) -> El {
        let look = self.look;
        let c = &look.kit.c;
        let row_key = self.row_key;
        let rm_target = self.target.clone();
        let rm_key = self.field.key.clone();
        row()
            .key(format!("settings-strlist-{row_key}-chip-{idx}"))
            .max_w_full()
            .min_w(0.0)
            .px(8.0)
            .py(4.0)
            .gap(6.0)
            .items_center()
            .radius(look.round(999.0).min(12.0))
            .fill(look.fill.muted)
            .border(1.0, control_border(look))
            .child(
                text(item.to_owned())
                    .shrink()
                    .min_w(0.0)
                    .truncate()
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
                    .on_press(move |s: &mut SettingsState| {
                        rm_target.remove_string_list_item(s, &rm_key, idx);
                    })
                    .child(look.icon_el(IconName::Close, 11.0, c.text_muted)),
            )
    }

    fn string_list_inputs(&self) -> (El, El) {
        let draft_key = format!("strlist-draft-{}", self.row_key);
        let target = self.target.clone();
        let key = self.field.key.clone();
        let edit_key = draft_key.clone();
        let submit = move |s: &mut SettingsState, raw: &str| {
            if raw.trim().is_empty() {
                return;
            }
            target.add_string_list_item(s, &key, raw);
            if let Some(ed) = s.draft_edits.get_mut(&edit_key) {
                ed.clear();
            }
        };
        let on_enter = submit.clone();
        let input = keyed_draft_text_field_submit(
            self.state,
            self.look,
            draft_key.clone(),
            format!("Add item to {}", self.field.label),
            "Add item\u{2026}".to_owned(),
            200.0,
            move |s, raw, _| on_enter(s, &raw),
        );

        let add_btn = action_button(
            self.look,
            format!("settings-strlist-{}-add", self.row_key),
            "Add",
            Some(IconName::Plus),
            false,
            false,
            move |s, _| {
                let raw = s
                    .draft_edits
                    .get(&draft_key)
                    .map(|ed| ed.text.clone())
                    .unwrap_or_default();
                submit(s, &raw);
            },
        );
        (input, add_btn)
    }

    fn string_list_row(&self) -> El {
        let look = self.look;
        let field = self.field;
        let c = &look.kit.c;
        let chips = self.string_list_chips();
        let (input, add_btn) = self.string_list_inputs();
        let mut body = col()
            .key(format!("settings-row-{}", self.row_key))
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
}

fn int_range(min: Option<i64>, max: Option<i64>, val: i64) -> (i64, i64) {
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

fn float_range(min: Option<f64>, max: Option<f64>, val: f64) -> (f64, f64) {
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
