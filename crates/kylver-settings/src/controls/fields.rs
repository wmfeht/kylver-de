// SPDX-License-Identifier: MIT

use super::{action_button, compact_font, control_border};
use crate::state::SettingsState;
use kylver_kit::{IconName, KylverLook};
use rune::{Cursor, El, Key, KeyEvent, TextEdit, Tx, row, text_input};
use std::rc::Rc;

pub(super) struct Search {
    pub key: &'static str,
    pub placeholder: &'static str,
    pub width: Option<f32>,
}

pub(super) fn search(
    look: &KylverLook,
    edit: &TextEdit,
    spec: Search,
    get_mut: fn(&mut SettingsState) -> &mut TextEdit,
) -> El {
    let Search {
        key,
        placeholder,
        width,
    } = spec;
    let kit = &look.kit;
    let c = &kit.c;
    let has_text = !edit.text.is_empty();

    let field = text_input(edit, compact_font(look))
        .single_line()
        .key(key)
        .label(placeholder.to_owned())
        .placeholder(placeholder.to_owned(), c.text_weak)
        .color(c.text_base)
        .caret(c.text_accent, kit.selection())
        .spellcheck(false)
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .on_edit(move |s: &mut SettingsState| get_mut(s));

    let mut box_el = row()
        .h(32.0)
        .px(10.0)
        .gap(8.0)
        .items_center()
        .radius(look.round(8.0))
        .fill(look.fill.muted)
        .border(
            1.0,
            if edit.focused {
                c.border_focus
            } else {
                control_border(look)
            },
        )
        .child(look.icon_el(IconName::Search, 14.0, c.icon_muted))
        .child(field);

    if has_text {
        box_el = box_el.child(
            row()
                .key(format!("{key}-clear"))
                .role("button")
                .label("Clear search")
                .size(20.0, 20.0)
                .center()
                .radius(look.round(4.0))
                .hover(c.hover)
                .cursor(Cursor::Pointer)
                .on_press(move |s: &mut SettingsState| get_mut(s).clear())
                .child(look.icon_el(IconName::Close, 12.0, c.icon_muted)),
        );
    }

    if let Some(w) = width {
        box_el.w(w)
    } else {
        box_el.w_full()
    }
}

pub(super) struct TextField<'a> {
    look: &'a KylverLook,
    key: String,
    label: String,
    placeholder: String,
    width: f32,
}

impl<'a> TextField<'a> {
    pub(super) fn new(
        look: &'a KylverLook,
        field: super::FieldLabel,
        placeholder: String,
        width: f32,
    ) -> Self {
        let super::FieldLabel { key, label } = field;
        Self {
            look,
            key,
            label,
            placeholder,
            width,
        }
    }

    fn input(self, edit: &TextEdit) -> El {
        let look = self.look;
        let kit = &look.kit;
        let c = &kit.c;
        text_input(edit, compact_font(look))
            .single_line()
            .key(format!("settings-text-{}", self.key))
            .label(self.label)
            .placeholder(self.placeholder, c.text_weak)
            .color(c.text_base)
            .caret(c.text_accent, kit.selection())
            .spellcheck(false)
            .grow(1.0)
            .shrink()
            .min_w(0.0)
    }

    fn frame(look: &KylverLook, width: f32, focused: bool, input: El) -> El {
        let c = &look.kit.c;
        row()
            .w(width)
            .h(32.0)
            .px(10.0)
            .items_center()
            .radius(look.round(8.0))
            .fill(look.fill.muted)
            .border(
                1.0,
                if focused {
                    c.border_focus
                } else {
                    control_border(look)
                },
            )
            .child(input)
    }

    pub(super) fn apply(
        self,
        edit: &TextEdit,
        current_value: &str,
        on_commit: impl Fn(&mut SettingsState, String, &mut Tx) + 'static,
    ) -> El {
        let look = self.look;
        let width = self.width;
        let field_key = &self.key;
        let focused = edit.focused;

        let key_edit = field_key.clone();
        let key_submit = field_key.clone();
        let key_apply = field_key.clone();
        let apply_key = format!("settings-text-{field_key}-apply");
        let initial_for_edit = current_value.to_owned();
        let initial_for_apply = current_value.to_owned();
        let on_commit = Rc::new(on_commit);
        let on_commit_enter = Rc::clone(&on_commit);
        let on_commit_apply = Rc::clone(&on_commit);

        let input = self
            .input(edit)
            .on_edit(move |s: &mut SettingsState| {
                s.text_edits
                    .entry(key_edit.clone())
                    .or_insert_with(|| TextEdit::new(&initial_for_edit))
            })
            .on_input_key(move |s: &mut SettingsState, ev: &KeyEvent, tx: &mut Tx| {
                if ev.key == Key::Enter {
                    let val = s
                        .text_edits
                        .get(&key_submit)
                        .map(|ed| ed.text.clone())
                        .unwrap_or_default();
                    on_commit_enter(s, val, tx);
                    return true;
                }
                false
            });

        let box_el = Self::frame(look, width, focused, input);

        let apply_btn = action_button(
            look,
            apply_key,
            "Apply",
            None,
            false,
            false,
            move |s, tx| {
                let val = s
                    .text_edits
                    .get(&key_apply)
                    .map_or_else(|| initial_for_apply.clone(), |ed| ed.text.clone());
                on_commit_apply(s, val, tx);
            },
        );

        row()
            .gap(8.0)
            .flex_wrap()
            .min_w(0.0)
            .max_w_full()
            .items_center()
            .child(box_el)
            .child(apply_btn)
    }

    pub(super) fn live(
        self,
        edit: &TextEdit,
        current_value: &str,
        on_commit: impl Fn(&mut SettingsState, String, &mut Tx) + 'static,
    ) -> El {
        let (look, width) = (self.look, self.width);
        let field_key = &self.key;
        let focused = edit.focused;

        let key_edit = field_key.clone();
        let key_change = field_key.clone();
        let key_submit = field_key.clone();
        let initial_for_edit = current_value.to_owned();
        let initial_for_change = current_value.to_owned();
        let on_commit = Rc::new(on_commit);
        let on_commit_enter = Rc::clone(&on_commit);

        let input = self
            .input(edit)
            .on_edit(move |s: &mut SettingsState| {
                let entry = s
                    .text_edits
                    .entry(key_edit.clone())
                    .or_insert_with(|| TextEdit::new(&initial_for_edit));
                if !entry.focused && entry.text != initial_for_edit {
                    entry.replace_text(initial_for_edit.clone());
                }
                entry
            })
            .on_input_change(move |s: &mut SettingsState, tx: &mut Tx| {
                let text_val = s
                    .text_edits
                    .entry(key_change.clone())
                    .or_insert_with(|| TextEdit::new(&initial_for_change))
                    .text
                    .clone();
                on_commit(s, text_val, tx);
            })
            .on_input_key(move |s: &mut SettingsState, ev: &KeyEvent, tx: &mut Tx| {
                if ev.key == Key::Enter {
                    if let Some(ed) = s.text_edits.get(&key_submit) {
                        let val = ed.text.clone();
                        on_commit_enter(s, val, tx);
                    }
                    return true;
                }
                false
            });

        Self::frame(look, width, focused, input)
    }

    fn draft_input(self, edit: &TextEdit) -> El {
        let key_edit = self.key.clone();
        self.input(edit).on_edit(move |s: &mut SettingsState| {
            s.draft_edits
                .entry(key_edit.clone())
                .or_insert_with(|| TextEdit::new(""))
        })
    }

    pub(super) fn submit(
        self,
        state: &SettingsState,
        on_submit: impl Fn(&mut SettingsState, String, &mut Tx) + 'static,
    ) -> El {
        let fallback = TextEdit::new("");
        let edit = state.draft_edits.get(&self.key).unwrap_or(&fallback);
        let focused = edit.focused;

        let key_submit = self.key.clone();
        let (look, width) = (self.look, self.width);
        let input = self.draft_input(edit).on_input_key(
            move |s: &mut SettingsState, ev: &KeyEvent, tx: &mut Tx| {
                if ev.key == Key::Enter {
                    let text_val = s
                        .draft_edits
                        .get(&key_submit)
                        .map(|ed| ed.text.clone())
                        .unwrap_or_default();
                    on_submit(s, text_val, tx);
                    return true;
                }
                false
            },
        );

        Self::frame(look, width, focused, input)
    }

    pub(super) fn draft(self, state: &SettingsState) -> El {
        let fallback = TextEdit::new("");
        let edit = state.draft_edits.get(&self.key).unwrap_or(&fallback);
        let focused = edit.focused;

        Self::frame(self.look, self.width, focused, self.draft_input(edit))
    }
}
