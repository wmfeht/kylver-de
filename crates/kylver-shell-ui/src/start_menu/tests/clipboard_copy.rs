// SPDX-License-Identifier: MIT

use super::*;

fn ctrl_c(menu: &mut MenuPanel) {
    menu.shortcut(
        "c",
        Mods {
            ctrl: true,
            ..Mods::default()
        },
    );
}

fn send_clipboard_result(
    menu: &mut MenuPanel,
    text: &str,
    feedback: &str,
    outcome: Result<(), &str>,
) -> serde_json::Value {
    let (ok, error) = match outcome {
        Ok(()) => (true, None),
        Err(err) => (false, Some(err)),
    };
    menu.command(
        "clipboard-result",
        &serde_json::json!({
            "text": text,
            "feedback": feedback,
            "ok": ok,
            "error": error,
        })
        .to_string(),
    )
}

#[track_caller]
fn assert_copy_pending(menu: &MenuPanel, value: &str, feedback: &str) {
    assert_eq!(
        menu.actions(),
        vec![ShellAction::CopyToClipboard {
            text: value.to_owned(),
            feedback: feedback.to_owned(),
        }]
    );
    assert_eq!(
        menu.state().status_hint.as_deref(),
        Some(format!("Copying {value}…").as_str())
    );
    assert_eq!(
        menu.state().copy_state,
        ClipboardCopyState::Pending {
            text: value.to_owned(),
            feedback: feedback.to_owned(),
        }
    );
}

#[track_caller]
fn assert_copy_confirmed(menu: &MenuPanel, feedback: &str) {
    assert_eq!(menu.state().status_hint.as_deref(), Some(feedback));
    assert_eq!(menu.state().copy_state, ClipboardCopyState::Idle);
    assert!(
        menu.panel
            .cpu_runtime()
            .runtime()
            .find(COPY_RETRY_BUTTON_KEY)
            .is_none()
    );
}

#[test]
fn calculator_copy_failure_preserves_selection_and_offers_retry() {
    let mut menu = MenuPanel::with_layout(LauncherLayout::StartMenu);
    menu.panel.on_keyboard_enter();
    menu.type_text("6 * 7");
    ctrl_c(&mut menu);
    assert_copy_pending(&menu, "42", "Copied 42");

    let err = "wl-copy failed (exit status: 1)";
    let fail_reply = send_clipboard_result(&mut menu, "42", "Copied 42", Err(err));
    menu.frame(0.0);
    assert_eq!(fail_reply["applied"], true);
    assert!(menu.state().visible);
    assert_eq!(menu.state().query.text, "6 * 7");
    assert_eq!(menu.state().search_selected, 0);
    assert_eq!(
        menu.state().status_hint.as_deref(),
        Some("Copy failed: wl-copy failed (exit status: 1)")
    );
    assert_eq!(
        menu.state().copy_state,
        ClipboardCopyState::Failed {
            text: "42".to_owned(),
            feedback: "Copied 42".to_owned(),
            error: err.to_owned(),
        }
    );

    menu.click(COPY_RETRY_BUTTON_KEY, FRAME);
    assert_copy_pending(&menu, "42", "Copied 42");

    let ok_reply = send_clipboard_result(&mut menu, "42", "Copied 42", Ok(()));
    menu.frame(0.0);
    assert_eq!(ok_reply["applied"], true);
    assert_copy_confirmed(&menu, "Copied 42");
}

#[test]
fn stale_clipboard_result_is_ignored_after_query_change() {
    let mut menu = MenuPanel::with_layout(LauncherLayout::StartMenu);
    menu.panel.on_keyboard_enter();
    menu.type_text("2 + 2");
    ctrl_c(&mut menu);
    let _ = menu.actions();
    assert!(matches!(
        menu.state().copy_state,
        ClipboardCopyState::Pending { .. }
    ));

    menu.type_text(" + 1");
    assert_eq!(menu.state().copy_state, ClipboardCopyState::Idle);
    assert!(menu.state().status_hint.is_none());

    let reply = send_clipboard_result(
        &mut menu,
        "4",
        "Copied 4",
        Err("wl-copy failed (exit status: 1)"),
    );
    assert_eq!(reply["applied"], false);
    assert_eq!(menu.state().copy_state, ClipboardCopyState::Idle);
    assert!(menu.state().status_hint.is_none());
}
