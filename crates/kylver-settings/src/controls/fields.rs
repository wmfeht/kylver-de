// SPDX-License-Identifier: MIT

use super::{action_button, compact_font, control_border};
use crate::state::SettingsState;
use kylver_kit::{IconName, KylverLook};
use rune::{Cursor, El, Key, KeyEvent, TextEdit, Tx, row, text_input};
use std::rc::Rc;

pub struct Search {
    pub key: &'static str,
    pub placeholder: &'static str,
    pub width: Option<f32>,
}

struct SearchBox<'a> {
    look: &'a KylverLook,
    edit: &'a TextEdit,
    spec: Search,
    get_mut: fn(&mut SettingsState) -> &mut TextEdit,
}

impl SearchBox<'_> {
    fn input(&self) -> El {
        let kit = &self.look.kit;
        let c = &kit.c;
        let get_mut = self.get_mut;
        text_input(self.edit, compact_font(self.look))
            .single_line()
            .key(self.spec.key)
            .label(self.spec.placeholder.to_owned())
            .placeholder(self.spec.placeholder.to_owned(), c.text_weak)
            .color(c.text_base)
            .caret(c.text_accent, kit.selection())
            .spellcheck(false)
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .on_edit(move |s: &mut SettingsState| get_mut(s))
    }

    fn wrap(self, field: El) -> El {
        let c = &self.look.kit.c;
        let get_mut = self.get_mut;
        let mut box_el = row()
            .h(32.0)
            .px(10.0)
            .gap(8.0)
            .items_center()
            .radius(self.look.round(8.0))
            .fill(self.look.fill.muted)
            .border(
                1.0,
                if self.edit.focused {
                    c.border_focus
                } else {
                    control_border(self.look)
                },
            )
            .child(self.look.icon_el(IconName::Search, 14.0, c.icon_muted))
            .child(field);

        if !self.edit.text.is_empty() {
            let is_global_search = self.spec.key == "settings-search";
            box_el = box_el.child(
                row()
                    .key(format!("{}-clear", self.spec.key))
                    .role("button")
                    .label("Clear search")
                    .size(20.0, 20.0)
                    .center()
                    .radius(self.look.round(4.0))
                    .hover(c.hover)
                    .cursor(Cursor::Pointer)
                    .on_press(move |s: &mut SettingsState| {
                        get_mut(s).clear();
                        if is_global_search {
                            s.reset_search_selection();
                        }
                    })
                    .child(self.look.icon_el(IconName::Close, 12.0, c.icon_muted)),
            );
        }

        if let Some(w) = self.spec.width {
            box_el.w(w)
        } else {
            box_el.w_full()
        }
    }
}

pub fn global_search_field(state: &SettingsState, look: &KylverLook) -> El {
    let spec = Search {
        key: "settings-search",
        placeholder: "Search all settings",
        width: None,
    };
    let search_box = SearchBox {
        look,
        edit: &state.search_query,
        spec,
        get_mut: |s| &mut s.search_query,
    };
    let field = search_box
        .input()
        .on_input_change(|s: &mut SettingsState, _tx: &mut Tx| {
            s.sync_search_selection();
        })
        .on_input_key(move |s: &mut SettingsState, ev: &KeyEvent, tx: &mut Tx| {
            handle_global_search_key(s, ev, tx)
        });
    search_box.wrap(field)
}

fn has_no_modifiers(ev: &KeyEvent) -> bool {
    !ev.mods.shift && !ev.mods.ctrl && !ev.mods.alt && !ev.mods.logo
}

fn activate_selected_search_result(s: &mut SettingsState, tx: &mut Tx) -> bool {
    let query = crate::search::SearchQuery::parse(&s.search_query.text);
    if query.is_empty() {
        return false;
    }
    if let Some(target) = crate::search_results::selected_result_target(s, &query) {
        s.open_search_result(target, tx);
    }
    true
}

fn handle_global_search_key(s: &mut SettingsState, ev: &KeyEvent, tx: &mut Tx) -> bool {
    match ev.key {
        Key::Down if has_no_modifiers(ev) => s.move_search_selection(1, tx),
        Key::Up if has_no_modifiers(ev) => s.move_search_selection(-1, tx),
        Key::Enter => activate_selected_search_result(s, tx),
        Key::Escape => handle_global_search_escape(s, ev, tx),
        _ => false,
    }
}

fn handle_global_search_escape(s: &mut SettingsState, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if !s.search_query.text.is_empty() {
        s.clear_search_and_refocus(tx);
        return true;
    }
    // Rune's TextEdit consumes Escape to blur before App::on_key runs.
    s.handle_key(ev, tx)
}

pub(super) fn search(
    look: &KylverLook,
    edit: &TextEdit,
    spec: Search,
    get_mut: fn(&mut SettingsState) -> &mut TextEdit,
) -> El {
    let search_box = SearchBox {
        look,
        edit,
        spec,
        get_mut,
    };
    let field = search_box.input();
    search_box.wrap(field)
}

type CommitHandler = Rc<dyn Fn(&mut SettingsState, String, &mut Tx)>;

#[derive(Clone, Copy)]
pub(super) enum FieldWidth {
    Fixed(f32),
    Flex { min: f32 },
}

struct FrameSpec<'a> {
    key: &'a str,
    width: FieldWidth,
    focused: bool,
}

pub(super) struct TextField<'a> {
    look: &'a KylverLook,
    key: String,
    label: String,
    placeholder: String,
    width: FieldWidth,
    trailing: Option<El>,
}

impl<'a> TextField<'a> {
    pub(super) fn new(
        look: &'a KylverLook,
        field: super::FieldLabel,
        placeholder: String,
        width: f32,
    ) -> Self {
        Self::with_width(look, field, placeholder, FieldWidth::Fixed(width))
    }

    pub(super) fn flex(
        look: &'a KylverLook,
        field: super::FieldLabel,
        placeholder: String,
        min_width: f32,
    ) -> Self {
        Self::with_width(
            look,
            field,
            placeholder,
            FieldWidth::Flex { min: min_width },
        )
    }

    fn with_width(
        look: &'a KylverLook,
        field: super::FieldLabel,
        placeholder: String,
        width: FieldWidth,
    ) -> Self {
        let super::FieldLabel { key, label } = field;
        Self {
            look,
            key,
            label,
            placeholder,
            width,
            trailing: None,
        }
    }

    pub(super) fn trailing(mut self, trailing: Option<El>) -> Self {
        self.trailing = trailing;
        self
    }

    fn input(self, edit: &TextEdit) -> El {
        let look = self.look;
        let kit = &look.kit;
        let c = &kit.c;
        let mut el = text_input(edit, compact_font(look))
            .single_line()
            .key(format!("settings-text-{}", self.key))
            .label(self.label)
            .color(c.text_base)
            .caret(c.text_accent, kit.selection())
            .spellcheck(false)
            .grow(1.0)
            .shrink()
            .min_w(0.0);
        if !self.placeholder.is_empty() {
            el = el.placeholder(self.placeholder, c.text_weak);
        }
        el
    }

    fn frame(look: &KylverLook, spec: FrameSpec<'_>, input: El) -> El {
        let c = &look.kit.c;
        let base = row()
            .key(format!("settings-text-{}-frame", spec.key))
            .px(10.0)
            .items_center()
            .radius(look.round(8.0))
            .fill(look.fill.muted)
            .border(
                1.0,
                if spec.focused {
                    c.border_focus
                } else {
                    control_border(look)
                },
            )
            .child(input);
        match spec.width {
            FieldWidth::Fixed(w) => base.w(w).h(32.0),
            FieldWidth::Flex { min } => {
                let framed = base.grow(1.0).shrink().min_w(min).min_h(32.0).py(5.0);
                if spec.focused {
                    framed.outline(2.0, 2.0, c.border_focus)
                } else {
                    framed
                }
            }
        }
    }

    fn apply_input(self, edit: &TextEdit, initial: String, on_commit: CommitHandler) -> El {
        let key_edit = self.key.clone();
        let key_submit = self.key.clone();
        self.input(edit)
            .on_edit(move |s: &mut SettingsState| {
                s.text_edits
                    .entry(key_edit.clone())
                    .or_insert_with(|| TextEdit::new(&initial))
            })
            .on_input_key(move |s: &mut SettingsState, ev: &KeyEvent, tx: &mut Tx| {
                if ev.key == Key::Enter {
                    let val = s
                        .text_edits
                        .get(&key_submit)
                        .map(|ed| ed.text.clone())
                        .unwrap_or_default();
                    on_commit(s, val, tx);
                    return true;
                }
                false
            })
    }

    pub(super) fn apply(
        mut self,
        edit: &TextEdit,
        current_value: &str,
        on_commit: impl Fn(&mut SettingsState, String, &mut Tx) + 'static,
    ) -> El {
        let look = self.look;
        let width = self.width;
        let field_key = self.key.clone();
        let trailing = self.trailing.take();
        let focused = edit.focused;
        let on_commit: CommitHandler = Rc::new(on_commit);

        let input = self.apply_input(edit, current_value.to_owned(), Rc::clone(&on_commit));
        let frame_spec = FrameSpec {
            key: &field_key,
            width,
            focused,
        };
        let box_el = Self::frame(look, frame_spec, input);

        let key_apply = field_key.clone();
        let initial_for_apply = current_value.to_owned();
        let apply_btn = action_button(
            look,
            format!("settings-text-{field_key}-apply"),
            "Apply",
            None,
            false,
            false,
            move |s, tx| {
                let val = s
                    .text_edits
                    .get(&key_apply)
                    .map_or_else(|| initial_for_apply.clone(), |ed| ed.text.clone());
                on_commit(s, val, tx);
            },
        );

        let actions = match trailing {
            Some(extra) => row().gap(8.0).items_center().child(apply_btn).child(extra),
            None => apply_btn,
        };
        let mut container = row()
            .gap(8.0)
            .flex_wrap()
            .min_w(0.0)
            .max_w_full()
            .items_center()
            .child(box_el)
            .child(actions);
        if matches!(width, FieldWidth::Flex { .. }) {
            container = container.w_full();
        }
        container
    }

    pub(super) fn live(
        self,
        edit: &TextEdit,
        current_value: &str,
        on_commit: impl Fn(&mut SettingsState, String, &mut Tx) + 'static,
    ) -> El {
        let (look, width) = (self.look, self.width);
        let field_key = self.key.clone();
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

        Self::frame(
            look,
            FrameSpec {
                key: &field_key,
                width,
                focused,
            },
            input,
        )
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

        let field_key = self.key.clone();
        let key_submit = field_key.clone();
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

        Self::frame(
            look,
            FrameSpec {
                key: &field_key,
                width,
                focused,
            },
            input,
        )
    }

    pub(super) fn draft(self, state: &SettingsState) -> El {
        let fallback = TextEdit::new("");
        let edit = state.draft_edits.get(&self.key).unwrap_or(&fallback);
        let focused = edit.focused;
        let field_key = self.key.clone();

        Self::frame(
            self.look,
            FrameSpec {
                key: &field_key,
                width: self.width,
                focused,
            },
            self.draft_input(edit),
        )
    }
}
