// SPDX-License-Identifier: MIT

mod application;

use std::time::{Duration, Instant};

use application::{POLL, Session, input};
use serde_json::{Value, json};

fn wait_for_title(session: &mut Session, window: &Value, expected: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let state = session.send(json!({"op":"desktop.snapshot"}));
        let app = &state["application"];
        assert_eq!(app["window"], *window, "{state}");
        assert_eq!(app["status"], "running", "{app}");
        let title = app["title"].as_str().expect("Firefox title");
        let page = title.split_once(" — ").map_or(title, |(page, _)| page);
        assert!(
            Instant::now() < deadline,
            "expected {expected}, got {title}"
        );
        if page == expected {
            println!("Firefox showed {title}");
            return state;
        }
        std::thread::sleep(POLL);
    }
}

#[test]
#[ignore = "requires Firefox and Bubblewrap, run mise run test-firefox"]
fn firefox_submits_an_offline_form() {
    let mut session = Session::with_app(
        &["inspect", "window_manage", "foreground_input"],
        &[
            "--clients",
            "0",
            "--app-exec",
            "/usr/bin/firefox",
            "--demo-files",
            "--app-arg=--no-remote",
            "--app-arg=--profile",
            "--app-arg=/tmp/profile",
            "--app-arg=--kiosk",
            "--app-arg=file:///tmp/Demo/index.html",
        ],
    );
    let initial = session.send(json!({"op":"desktop.snapshot"}));
    let window = &initial["application"]["window"];
    assert_eq!(initial["windows"][0]["ref"], *window);
    assert_eq!(initial["windows"][0]["app_id"], "firefox");
    session.focus(window);
    let ready = wait_for_title(&mut session, window, "Ready to save");
    let note = "Wayland 42!";
    let mut request = input("submit", window, json!([{"text":note},{"key":"Enter"}]));
    request["expect_focus"] = window.clone();
    request["expected_revision"] = ready["structural_revision"].clone();
    let reply = session.send(request);
    assert_eq!(reply["status"], "accepted", "{reply}");
    assert_eq!(reply["delivered"], true);
    wait_for_title(&mut session, window, &format!("Saved {note}"));
}
