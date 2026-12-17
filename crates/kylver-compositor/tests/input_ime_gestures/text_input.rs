// SPDX-License-Identifier: MIT

//! Issue #68: exactly one done(serial) for each commit, with and without an IME.
use crate::harness::*;
use std::os::unix::net::UnixStream;

pub(super) fn check_commit_serials(mut server: Server) {
    // 1. Connect Client A WITHOUT any IME connected, bind zwp_text_input_v3, map & focus window.
    let mut editor = TextApp::connect(&mut server, false);
    commits_without_ime(&mut server, &mut editor);
    let (mut im_cli, im_obj_id) = server.connect_mock_ime_raw();
    commits_with_idle_ime(&mut server, &mut editor, &mut im_cli);
    start_preedit(&mut server, &mut editor.app, &mut im_cli, im_obj_id);
    move_caret_during_preedit(&mut server, &mut editor, &mut im_cli);
    commit_composition(&mut server, &mut editor.app, &mut im_cli, im_obj_id);
    move_caret_after_commit(&mut server, &mut editor);
}

fn commits_without_ime(server: &mut Server, editor: &mut TextApp) {
    let app = &mut editor.app;
    let text_input = &editor.input;
    // 2. NO IME connected: enable + set_cursor_rectangle + commit (#1), update rect + commit (#2),
    //    disable + commit (#3) must each produce a single `done(serial)` with matching serial.
    app.events.text_input_log.clear();
    text_input.enable();
    text_input.set_cursor_rectangle(10, 20, 2, 18);
    text_input.commit();
    app.pump(server);
    assert_eq!(
        app.events.text_input_log,
        vec![TextInputLog::Done(1)],
        "commit #1 without IME must emit exactly one done(1)"
    );

    app.events.text_input_log.clear();
    text_input.set_cursor_rectangle(30, 40, 2, 18);
    text_input.commit();
    app.pump(server);
    assert_eq!(
        app.events.text_input_log,
        vec![TextInputLog::Done(2)],
        "commit #2 (set_cursor_rectangle) without IME must emit exactly one done(2)"
    );

    app.events.text_input_log.clear();
    text_input.disable();
    text_input.commit();
    app.pump(server);
    assert_eq!(
        app.events.text_input_log,
        vec![TextInputLog::Done(3)],
        "commit #3 (disable) without IME must emit exactly one done(3)"
    );
}

fn commits_with_idle_ime(server: &mut Server, editor: &mut TextApp, im_cli: &mut UnixStream) {
    let app = &mut editor.app;
    let text_input = &editor.input;
    app.pump(server);
    assert!(
        app.events
            .text_input_log
            .iter()
            .any(|ev| matches!(ev, TextInputLog::Enter)),
        "Client A must receive enter when IME connects"
    );

    // Commit #4: enable + set_cursor_rectangle + commit -> done(4) even when IME sends nothing.
    app.events.text_input_log.clear();
    let _ = drain_raw_events(im_cli);
    text_input.enable();
    text_input.set_cursor_rectangle(100, 200, 2, 18);
    text_input.commit();
    app.pump(server);
    assert_eq!(
        app.events.text_input_log,
        vec![TextInputLog::Done(4)],
        "commit #4 (enable) with idle IME must emit exactly one done(4)"
    );
    let _ = drain_raw_events(im_cli); // im.serial is now 1

    // Commit #5: set_cursor_rectangle + commit with idle IME -> done(5).
    app.events.text_input_log.clear();
    text_input.set_cursor_rectangle(140, 220, 2, 18);
    text_input.commit();
    app.pump(server);
    assert_eq!(
        app.events.text_input_log,
        vec![TextInputLog::Done(5)],
        "commit #5 (set_cursor_rectangle) with idle IME must emit exactly one done(5)"
    );
    let _ = drain_raw_events(im_cli); // im.serial is now 2
}

fn start_preedit(server: &mut Server, app: &mut App, im_cli: &mut UnixStream, im_obj_id: u32) {
    // 4. Active IME sends preedit_string("ん") + commit(im_serial=2) -> single done(5), NO duplicate.
    app.events.text_input_log.clear();
    let mut preedit_msg = Vec::new();
    let mut preedit_words = Vec::new();
    wl_encode_string(&mut preedit_words, "ん");
    preedit_words.push(0);
    preedit_words.push(3);
    preedit_msg.extend_from_slice(&wl_msg_u32s(im_obj_id, 1, &preedit_words)); // set_preedit_string
    preedit_msg.extend_from_slice(&wl_msg_u32s(im_obj_id, 3, &[2])); // commit(serial=2)
    server.send(im_cli, &preedit_msg);
    app.pump(server);
    assert_eq!(
        app.events.text_input_log,
        vec![
            TextInputLog::Preedit {
                text: Some("ん".to_owned()),
                cursor_begin: 0,
                cursor_end: 3,
            },
            TextInputLog::Done(5),
        ],
        "IME preedit commit must emit preedit_string + single done(5)"
    );
}

fn move_caret_during_preedit(server: &mut Server, editor: &mut TextApp, im_cli: &mut UnixStream) {
    let app = &mut editor.app;
    let text_input = &editor.input;
    // 5. Commit #6 while preedit is active: set_cursor_rectangle + commit must preserve preedit
    //    AND advance done serial to 6!
    app.events.text_input_log.clear();
    text_input.set_cursor_rectangle(152, 220, 2, 18);
    text_input.commit();
    app.pump(server);
    assert_eq!(
        app.events.text_input_log,
        vec![
            TextInputLog::Preedit {
                text: Some("ん".to_owned()),
                cursor_begin: 0,
                cursor_end: 3,
            },
            TextInputLog::Done(6),
        ],
        "commit #6 during active preedit must preserve preedit and emit done(6)"
    );
    let _ = drain_raw_events(im_cli); // im.serial is now 3
}

fn commit_composition(server: &mut Server, app: &mut App, im_cli: &mut UnixStream, im_obj_id: u32) {
    // 6. Active IME sends commit_string("日本") + commit(im_serial=3) -> clears preedit, single done(6).
    app.events.text_input_log.clear();
    let mut commit_msg = Vec::new();
    let mut commit_words = Vec::new();
    wl_encode_string(&mut commit_words, "日本");
    commit_msg.extend_from_slice(&wl_msg_u32s(im_obj_id, 0, &commit_words)); // commit_string
    commit_msg.extend_from_slice(&wl_msg_u32s(im_obj_id, 3, &[3])); // commit(serial=3)
    server.send(im_cli, &commit_msg);
    app.pump(server);
    assert_eq!(
        app.events.text_input_log,
        vec![
            TextInputLog::Commit(Some("日本".to_owned())),
            TextInputLog::Done(6),
        ],
        "IME commit_string + commit must emit commit_string + single done(6)"
    );
}

fn move_caret_after_commit(server: &mut Server, editor: &mut TextApp) {
    let app = &mut editor.app;
    let text_input = &editor.input;
    // 7. Commit #7 after preedit cleared: set_cursor_rectangle + commit emits bare done(7).
    app.events.text_input_log.clear();
    text_input.set_cursor_rectangle(164, 220, 2, 18);
    text_input.commit();
    app.pump(server);
    assert_eq!(
        app.events.text_input_log,
        vec![TextInputLog::Done(7)],
        "commit #7 after preedit cleared must emit bare done(7) without stale preedit"
    );
}
