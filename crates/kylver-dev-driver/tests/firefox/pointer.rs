// SPDX-License-Identifier: MIT

use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::{Session, ready_page, screenshot, wait_for_title};

type Point = [u32; 2];
type Gesture = fn(Point, Point) -> Value;

fn center(pixels: &image::RgbaImage, color: [u8; 4]) -> Point {
    let mut left = pixels.width();
    let mut top = pixels.height();
    let (mut right, mut bottom) = (0, 0);
    for (x, y, pixel) in pixels.enumerate_pixels() {
        if pixel.0 == color {
            left = left.min(x);
            top = top.min(y);
            right = right.max(x);
            bottom = bottom.max(y);
        }
    }
    assert!(right > left + 50 && bottom > top + 50, "missing {color:?}");
    [(left + right) / 2, (top + bottom) / 2]
}

fn stable(session: &mut Session, window: &Value) -> Value {
    let state = session
        .send(json!({"op":"ui.wait","until":{"surface":window,"stable_ms":150},"timeout_ms":5000}));
    assert_eq!(state["application"]["window"], *window, "{state}");
    state
}

fn perform(session: &mut Session, before: &Value, step: usize, gesture: Gesture) {
    let window = &before["application"]["window"];
    let deadline = Instant::now() + Duration::from_secs(8);
    for attempt in 0.. {
        assert!(Instant::now() < deadline, "no stable frame for step {step}");
        let (capture, pixels) = screenshot(session, window);
        let source = center(&pixels, [0x36, 0xe4, 0xb8, 255]);
        let destination = center(&pixels, [0xff, 0x91, 0x40, 255]);
        let request = |id: &str| {
            json!({
                "op":"input.perform","request_id":format!("{id}-{step}-{attempt}"),
                "capture":capture["capture"],"expect_focus":window,
                "expected_revision":before["structural_revision"],"events":[gesture(source, destination)]
            })
        };
        let mut invalid = request("wrong-focus");
        invalid["expect_focus"] = "other".into();
        let blocked = session.send(invalid);
        assert_eq!(blocked["error"]["code"], "blocked", "{blocked}");
        let mut dry = request("rehearse");
        dry["dry_run"] = true.into();
        let result = session.send(dry);
        if result["error"]["code"] == "stale_frame" {
            continue;
        }
        assert_eq!(result["status"], "rehearsed", "{result}");
        assert_eq!(result["delivered"], false);
        let after = stable(session, window);
        assert_eq!(
            after["application"]["title"],
            before["application"]["title"]
        );
        let reply = session.send(request("perform"));
        if reply["error"]["code"] == "stale_frame" {
            continue;
        }
        assert_eq!(reply["status"], "accepted", "{reply}");
        assert_eq!(reply["delivered"], true);
        return;
    }
}

#[test]
#[ignore = "requires Firefox and Bubblewrap, run mise run test-firefox"]
fn firefox_responds_to_capture_bound_pointer_gestures() {
    let (mut session, window, _) = ready_page("pointer.html", "Ready for pointer input");
    let gestures: [(&str, Gesture); 6] = [
        ("Hovered", |p, _| json!({"hover_px":p})),
        (
            "Context menu requested",
            |p, _| json!({"secondary_click_px":p}),
        ),
        ("Double clicked", |p, _| json!({"double_click_px":p})),
        (
            "Scrolled down",
            |p, _| json!({"scroll_px":{"point":p,"steps":[0,1]}}),
        ),
        (
            "Scrolled right",
            |p, _| json!({"scroll_px":{"point":p,"steps":[1,0]}}),
        ),
        ("Released over destination", |p, q| json!({"drag_px":[p,q]})),
    ];
    let mut state = stable(&mut session, &window);
    for (step, (title, gesture)) in gestures.into_iter().enumerate() {
        perform(&mut session, &state, step, gesture);
        let outcome = wait_for_title(&mut session, &window, title);
        assert_ne!(
            state["application"]["title"],
            outcome["application"]["title"]
        );
        state = stable(&mut session, &window);
        assert_eq!(
            state["application"]["title"],
            outcome["application"]["title"]
        );
    }
}
