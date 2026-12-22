// SPDX-License-Identifier: MIT

mod application;

use std::time::{Duration, Instant};

use application::{POLL, Session, input};
use base64::prelude::*;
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

fn screenshot(session: &mut Session, window: &Value) -> (u64, image::RgbaImage) {
    let capture = session.send(json!({"op":"ui.screenshot","window":window,"delivery":"handle"}));
    assert_eq!(capture["surface"], *window, "{capture}");
    let image = &capture["image"];
    let mut bytes = Vec::new();
    loop {
        let offset = bytes.len();
        let part =
            session.send(json!({"op":"image.read","handle":image["handle"],"offset":offset}));
        assert_eq!(part["ok"], true, "{part}");
        BASE64_STANDARD
            .decode_vec(part["data"].as_str().expect("base64"), &mut bytes)
            .expect("PNG chunk");
        if part["next_offset"].is_null() {
            break;
        }
        assert!(bytes.len() > offset);
        assert_eq!(part["next_offset"], bytes.len());
    }
    assert_eq!(image["bytes"], bytes.len());
    let pixels = image::load_from_memory_with_format(&bytes, image::ImageFormat::Png)
        .expect("Firefox PNG")
        .into_rgba8();
    (capture["frame_id"].as_u64().expect("frame id"), pixels)
}

fn shows_saved_note(pixels: &image::RgbaImage) -> Option<bool> {
    // The Save button is solid mint. Only a saved note has mint text beneath it.
    let mint: Vec<_> = pixels
        .rows()
        .map(|row| {
            row.filter(|p| {
                let [r, g, b, a] = p.0;
                r < 150 && g > 210 && (160..=215).contains(&b) && a == 255
            })
            .count()
        })
        .collect();
    let button = mint.iter().rposition(|&count| count > 200)?;
    Some(mint.iter().skip(button + 8).sum::<usize>() > 40)
}

fn wait_for_pixels(session: &mut Session, window: &Value, saved: bool) -> u64 {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let (frame, pixels) = screenshot(session, window);
        if shows_saved_note(&pixels) == Some(saved) {
            return frame;
        }
        assert!(
            Instant::now() < deadline,
            "missing Firefox pixels for saved={saved}"
        );
        std::thread::sleep(POLL);
    }
}

#[test]
#[ignore = "requires Firefox and Bubblewrap, run mise run test-firefox"]
fn firefox_submits_an_offline_form() {
    let mut session = Session::with_app(
        &["inspect", "window_manage", "foreground_input", "capture"],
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
    let before = wait_for_pixels(&mut session, window, false);
    let note = "Wayland 42!";
    let mut request = input("submit", window, json!([{"text":note},{"key":"Enter"}]));
    request["expect_focus"] = window.clone();
    request["expected_revision"] = ready["structural_revision"].clone();
    let reply = session.send(request);
    assert_eq!(reply["status"], "accepted", "{reply}");
    assert_eq!(reply["delivered"], true);
    wait_for_title(&mut session, window, &format!("Saved {note}"));
    let after = wait_for_pixels(&mut session, window, true);
    assert_ne!(before, after);
}
