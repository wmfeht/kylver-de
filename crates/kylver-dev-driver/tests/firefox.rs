// SPDX-License-Identifier: MIT

mod application;
#[path = "firefox/pointer.rs"]
mod pointer;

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

fn screenshot(session: &mut Session, window: &Value) -> (Value, image::RgbaImage) {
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
    (capture, pixels)
}

fn mint_rows(pixels: &image::RgbaImage) -> Vec<usize> {
    // The Save button is solid mint. Only a saved note has mint text beneath it.
    pixels
        .rows()
        .map(|row| {
            row.filter(|p| {
                let [r, g, b, a] = p.0;
                r < 150 && g > 210 && (160..=215).contains(&b) && a == 255
            })
            .count()
        })
        .collect()
}

fn shows_saved_note(pixels: &image::RgbaImage) -> Option<bool> {
    let mint = mint_rows(pixels);
    let button = mint.iter().rposition(|&count| count > 200)?;
    Some(mint.iter().skip(button + 8).sum::<usize>() > 40)
}

fn wait_for_pixels(session: &mut Session, window: &Value, saved: bool) -> u64 {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let (frame, pixels) = screenshot(session, window);
        if shows_saved_note(&pixels) == Some(saved) {
            return frame["frame_id"].as_u64().expect("frame id");
        }
        assert!(
            Instant::now() < deadline,
            "missing Firefox pixels for saved={saved}"
        );
        std::thread::sleep(POLL);
    }
}

fn ready_form() -> (Session, Value, Value) {
    ready_page("index.html", "Ready to save")
}

fn ready_page(file: &str, title: &str) -> (Session, Value, Value) {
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
            &format!("--app-arg=file:///tmp/Demo/{file}"),
        ],
    );
    let initial = session.send(json!({"op":"desktop.snapshot"}));
    let window = &initial["application"]["window"];
    assert_eq!(initial["windows"][0]["ref"], *window);
    assert_eq!(initial["windows"][0]["app_id"], "firefox");
    session.focus(window);
    let ready = wait_for_title(&mut session, window, title);
    (
        session,
        window.clone(),
        ready["structural_revision"].clone(),
    )
}

#[test]
#[ignore = "requires Firefox and Bubblewrap, run mise run test-firefox"]
fn firefox_submits_an_offline_form() {
    let (mut session, target, revision) = ready_form();
    let window = &target;
    let before = wait_for_pixels(&mut session, window, false);
    let note = "Wayland 42!";
    let mut request = input("submit", window, json!([{"text":note},{"key":"Enter"}]));
    request["expect_focus"] = window.clone();
    request["expected_revision"] = revision;
    let reply = session.send(request);
    assert_eq!(reply["status"], "accepted", "{reply}");
    assert_eq!(reply["delivered"], true);
    wait_for_title(&mut session, window, &format!("Saved {note}"));
    let after = wait_for_pixels(&mut session, window, true);
    assert_ne!(before, after);
}

fn refuse_invalid_clicks(
    session: &mut Session,
    click: impl Fn(&str) -> Value,
    point: [u32; 2],
    width: u32,
) {
    for (id, field, value, error) in [
        ("wrong-focus", "expect_focus", json!("other"), "blocked"),
        (
            "wrong-revision",
            "expected_revision",
            json!(u64::MAX),
            "stale_target",
        ),
        (
            "outside",
            "events",
            json!([{"click_px":[width,0]}]),
            "invalid_argument",
        ),
        (
            "tail",
            "events",
            json!([{"click_px":point},{"click_px":point}]),
            "unsupported",
        ),
    ] {
        let mut invalid = click(id);
        invalid[field] = value;
        let reply = session.send(invalid);
        assert_eq!(reply["error"]["code"], error, "{reply}");
    }
}

#[test]
#[ignore = "requires Firefox and Bubblewrap, run mise run test-firefox"]
fn firefox_clicks_save_only_on_the_current_capture() {
    let (mut session, window, revision) = ready_form();
    let before = wait_for_pixels(&mut session, &window, false);
    let typed = session.send(input("type", &window, json!([{"text":"Clicked"}])));
    assert_eq!(typed["status"], "accepted", "{typed}");
    let deadline = Instant::now() + Duration::from_secs(8);
    for attempt in 0.. {
        assert!(Instant::now() < deadline, "no stable Firefox frame");
        let (capture, pixels) = screenshot(&mut session, &window);
        if capture["frame_id"] == before {
            continue;
        }
        let rows = mint_rows(&pixels);
        let button = rows
            .iter()
            .rposition(|&count| count > 200)
            .expect("mint button")
            - 15;
        let point = [pixels.width() / 2, button as u32];
        let click = |id: &str| {
            json!({
                "op":"input.perform","request_id":format!("{id}-{attempt}"),
                "capture":capture["capture"],"expect_focus":window,
                "expected_revision":revision,"events":[{"click_px":point}]
            })
        };
        refuse_invalid_clicks(&mut session, click, point, pixels.width());
        let mut dry = click("rehearse");
        dry["dry_run"] = true.into();
        let result = session.send(dry);
        if result["error"]["code"] == "stale_frame" {
            continue;
        }
        assert_eq!(result["status"], "rehearsed", "{result}");
        assert_eq!(result["delivered"], false);
        let request = click("save");
        let reply = session.send(request.clone());
        if reply["error"]["code"] == "stale_frame" {
            continue;
        }
        assert_eq!(reply["status"], "accepted", "{reply}");
        assert_eq!(reply["delivered"], true);
        wait_for_title(&mut session, &window, "Saved Clicked");
        assert_eq!(session.send(request)["status"], "accepted");
        let wait = session.send(
            json!({"op":"ui.wait","until":{"surface":window,"stable_ms":150},"timeout_ms":5000}),
        );
        assert_eq!(wait["ok"], true, "{wait}");
        let stale = session.send(click("old-frame"));
        assert_eq!(stale["error"]["code"], "stale_frame", "{stale}");
        wait_for_pixels(&mut session, &window, true);
        let replaced = session.send(click("old-capture"));
        assert_eq!(replaced["error"]["code"], "stale_capture", "{replaced}");
        break;
    }
}
