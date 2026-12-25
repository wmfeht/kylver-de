// SPDX-License-Identifier: MIT

use kylver_protocol::shm_ring::PanelGlassSpec;
use rune::{TextEdit, TextStyle, col, text_input};

use super::super::{CpuPanelRuntime, Cx, El};

struct ImeTestState {
    query: TextEdit,
    password: TextEdit,
}

fn ime_view(state: &ImeTestState, _cx: &mut Cx<ImeTestState>) -> El {
    let style = TextStyle::new(14.0, 400.0);
    col()
        .w_full()
        .h_full()
        .px(8.0)
        .py(8.0)
        .gap(8.0)
        .child(
            text_input(&state.query, style)
                .single_line()
                .key("search-query")
                .w(240.0)
                .h(32.0)
                .on_edit(|s: &mut ImeTestState| &mut s.query),
        )
        .child(
            text_input(&state.password, style)
                .single_line()
                .secure()
                .key("wifi-password")
                .w(240.0)
                .h(32.0)
                .on_edit(|s: &mut ImeTestState| &mut s.password),
        )
}

fn focused_query_panel() -> CpuPanelRuntime<ImeTestState> {
    let mut query = TextEdit::new("");
    query.focused = true;
    let state = ImeTestState {
        query,
        password: TextEdit::new("").secure(),
    };
    let mut rt = CpuPanelRuntime::new("ime-test", state, ime_view, (320.0, 120.0), 1.0)
        .expect("create ime runtime");
    rt.set_keyboard_focus(true);
    let _ = rt
        .step_frame(0.0, PanelGlassSpec::default())
        .expect("initial layout");

    // Focused normal text_input publishes enabled=true, secure=false, and a caret rect.
    let initial_ime = rt.ime_state();
    assert!(initial_ime.enabled, "focused text_input must enable IME");
    assert!(
        !initial_ime.secure,
        "normal search input must not be secure"
    );
    assert!(
        initial_ime.cursor_rect.is_some(),
        "focused text_input must report a caret rectangle"
    );
    rt
}

#[test]
fn cpu_panel_runtime_handles_ime_preedit_commit_delete_finish_and_secure_password_state() {
    let mut rt = focused_query_panel();

    // Preedit (including mid-UTF-8-codepoint offsets safely clamped without panicking).
    rt.ime_focus(true);
    rt.ime_preedit(Some("にほん".to_owned()), 1, 5);
    let _ = rt
        .step_frame(1.0 / 60.0, PanelGlassSpec::default())
        .expect("preedit frame");
    assert!(
        rt.inspect_state(|s| s.query.is_composing()),
        "text_input must show active composition during preedit"
    );

    // Commit replaces preedit with finalized CJK text.
    rt.ime_commit("日本".to_owned());
    let _ = rt
        .step_frame(1.0 / 60.0, PanelGlassSpec::default())
        .expect("commit frame");
    assert_eq!(rt.inspect_state(|s| s.query.text.clone()), "日本");
    assert!(!rt.inspect_state(|s| s.query.is_composing()));

    // Focus leave finishes an open composition cleanly.
    rt.ime_preedit(Some("ご".to_owned()), 0, 3);
    let _ = rt
        .step_frame(1.0 / 60.0, PanelGlassSpec::default())
        .expect("second preedit");
    assert!(rt.inspect_state(|s| s.query.is_composing()));
    rt.ime_focus(false);
    let _ = rt
        .step_frame(1.0 / 60.0, PanelGlassSpec::default())
        .expect("leave finishes composition");
    assert!(!rt.inspect_state(|s| s.query.is_composing()));
    assert_eq!(rt.inspect_state(|s| s.query.text.clone()), "日本ご");

    // delete_surrounding_text clears active preedit safely without panicking or corrupting
    // multi-byte CJK text even for large byte lengths (`u32::MAX`).
    rt.ime_focus(true);
    rt.ime_preedit(Some("かな".to_owned()), 0, 6);
    let _ = rt
        .step_frame(1.0 / 60.0, PanelGlassSpec::default())
        .expect("preedit before delete_surrounding");
    assert!(rt.inspect_state(|s| s.query.is_composing()));
    rt.ime_delete_surrounding(u32::MAX, u32::MAX);
    let _ = rt
        .step_frame(1.0 / 60.0, PanelGlassSpec::default())
        .expect("delete surrounding clears preedit");
    assert!(!rt.inspect_state(|s| s.query.is_composing()));
    assert_eq!(
        rt.inspect_state(|s| s.query.text.clone()),
        "日本ご",
        "multi-byte CJK text must remain intact when set_surrounding_text is not advertised"
    );

    assert_secure_delete_ignored(&mut rt);
    assert_unfocused_delete_ignored(&mut rt);
}

fn assert_secure_delete_ignored(rt: &mut CpuPanelRuntime<ImeTestState>) {
    // Focusing the secure password field reports secure=true so zwp_text_input_v3 emits
    // ContentPurpose::Password + ContentHint::SensitiveData, and delete_surrounding_text is a
    // strict no-op (never deletes password characters or marks dirty).
    let _ = rt.update_state(|s, _tx| {
        s.query.focused = false;
        s.password = TextEdit::new("s3cr3t").secure();
        s.password.focused = true;
        true
    });
    let _ = rt
        .step_frame(1.0 / 60.0, PanelGlassSpec::default())
        .expect("password focus frame");
    while rt.needs_frame() {
        let _ = rt
            .step_frame(1.0 / 60.0, PanelGlassSpec::default())
            .expect("settle password frame");
    }
    let pw_ime = rt.ime_state();
    assert!(pw_ime.enabled, "secure password field must sync text-input");
    assert!(
        pw_ime.secure,
        "secure password field must advertise ContentPurpose::Password"
    );
    rt.ime_delete_surrounding(6, 0);
    assert!(
        !rt.needs_frame(),
        "delete_surrounding_text must be a strict no-op on secure password fields"
    );
    assert_eq!(rt.inspect_state(|s| s.password.text.clone()), "s3cr3t");
}

fn assert_unfocused_delete_ignored(rt: &mut CpuPanelRuntime<ImeTestState>) {
    // When no editable input is focused, delete_surrounding_text must also be a strict no-op
    // without leaking synthetic keys.
    let _ = rt.update_state(|s, _tx| {
        s.query.focused = false;
        s.password.focused = false;
        true
    });
    let _ = rt
        .step_frame(1.0 / 60.0, PanelGlassSpec::default())
        .expect("blur frame");
    while rt.needs_frame() {
        let _ = rt
            .step_frame(1.0 / 60.0, PanelGlassSpec::default())
            .expect("settle blur frame");
    }
    assert!(!rt.ime_state().enabled);
    rt.ime_delete_surrounding(3, 3);
    assert!(
        !rt.needs_frame(),
        "delete_surrounding_text must be a strict no-op when no editable input is focused"
    );
    assert_eq!(rt.inspect_state(|s| s.query.text.clone()), "日本ご");
    assert_eq!(rt.inspect_state(|s| s.password.text.clone()), "s3cr3t");
}

#[test]
fn panel_observation_redacts_rune_inputs_and_author_keys() {
    use crate::{BarEdge, PanelDriver, RunePanelComponent, ShellDispatcher, SurfaceSpec};
    use kylver_protocol::automation::NameStatus;

    let state = ImeTestState {
        query: TextEdit::new("sensitive query"),
        password: TextEdit::new("sensitive secret").secure(),
    };
    let mut panel = RunePanelComponent::new(
        SurfaceSpec::bar("ime-test", BarEdge::Top, 120.),
        state,
        ime_view,
    )
    .expect("create ime panel");
    panel.set_viewport((320., 120.), 1.);
    panel.observe_next_frame(5);
    let frame = panel
        .step_frame(0., &ShellDispatcher::noop())
        .expect("step")
        .expect("commit");
    let tree = panel
        .panel_tree(5, frame.frame_seq)
        .expect("observed frame");
    let inputs = tree
        .nodes
        .iter()
        .filter(|node| node.role.ends_with("input"))
        .collect::<Vec<_>>();
    assert_eq!(inputs.len(), 2);
    assert!(
        inputs
            .iter()
            .all(|node| node.name_status == NameStatus::Redacted
                && node.name.is_none()
                && node.actions.is_empty())
    );
    let exposed = format!("{tree:?}");
    for needle in ["sensitive", "search-query", "wifi-password"] {
        assert!(!exposed.contains(needle));
    }
}
