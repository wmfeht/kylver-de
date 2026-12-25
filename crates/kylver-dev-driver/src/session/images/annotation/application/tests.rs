// SPDX-License-Identifier: MIT

use base64::prelude::*;
use kylver_protocol::automation::{ControlMap, command::Screenshot};

use super::*;
use crate::session::images::{Failure, Store};

fn control(role: &str, name: &str, bounds_px: [i32; 4]) -> ApplicationControl {
    ApplicationControl {
        role: role.into(),
        name: name.into(),
        bounds_px,
    }
}

fn overlay(request: Value, controls: Vec<ApplicationControl>) -> Result<Value, Failure> {
    let mut request = request;
    request["delivery"] = json!("inline");
    let options: Screenshot = serde_json::from_value(request).expect("valid options");
    let mut store = Store::default();
    let result = store.window_image(
        "w4".into(),
        12,
        84,
        RgbaImage::new(100, 80),
        options,
        controls,
    )?;
    let current = store.current.as_ref().expect("current");
    assert!(current.native.pixels().all(|pixel| pixel.0 == [0; 4]));
    assert!(current.targets.is_empty());
    assert_eq!(result["frame_id"], 84);
    assert_eq!(result["capture"], result["control_map"]["capture"]);
    let _: ControlMap =
        serde_json::from_value(result["control_map"].clone()).expect("typed control map");
    Ok(result)
}

fn pixels(result: &Value) -> RgbaImage {
    let bytes = BASE64_STANDARD
        .decode(result["image"]["data"].as_str().expect("inline"))
        .expect("png data");
    image::load_from_memory(&bytes)
        .expect("valid png")
        .to_rgba8()
}

#[test]
fn application_overlay_reserves_filtered_controls_and_preserves_ids() {
    let controls = || {
        vec![
            control("frame", "Files", [0, 0, 100, 80]),
            control("button", "Sort.md", [0, 0, 100, 30]),
            control("list item", "Brief.md", [10, 30, 80, 20]),
            control("list item", "Notes.txt", [0, 50, 100, 30]),
        ]
    };
    let mut request = json!({"annotate":{"mode":"accessibility","strategy":"raw"}});
    let full = overlay(request.clone(), controls()).ok().expect("full");
    assert_eq!(
        full["control_map"]["marks"].as_array().expect("all").len(),
        3
    );
    let expected = &full["control_map"]["marks"][1];
    assert_eq!(expected["mark"], 2);
    request["annotate"]["name_suffix"] = json!(".md");
    request["annotate"]["role"] = json!("list item");
    let filtered = overlay(request, controls()).ok().expect("filtered");
    assert_eq!(filtered["control_map"]["marks"], json!([expected]));
    assert!(expected["tag_bounds_px"].is_null());
    assert_eq!(expected["actions"], json!([]));
    let png = pixels(&filtered);
    assert_eq!(png.get_pixel(10, 30).0, [255, 198, 28, 255]);
    assert_eq!(png.get_pixel(0, 50).0, [0; 4]);
    assert_eq!(png.get_pixel(0, 0).0, [0; 4]);
}

#[test]
fn application_overlay_raw_pages_and_deterministic_order_preserve_ids() {
    let controls = || {
        vec![
            control("list item", "Skip.txt", [0, 10, 70, 12]),
            control("list item", "B.md", [0, 55, 70, 12]),
            control("list item", "A.md", [0, 32, 70, 12]),
            control("list item", "A.md", [0, 32, 70, 12]),
        ]
    };
    let request = json!({"annotate":{"mode":"accessibility","name_suffix":".md"}});
    let sorted = overlay(request.clone(), controls()).ok().expect("sorted");
    let marks = sorted["control_map"]["marks"].as_array().expect("marks");
    assert_eq!(marks.len(), 2);
    assert_eq!(marks[0]["mark"], 3);
    assert_eq!(marks[1]["mark"], 2);
    let mut raw = request;
    raw["annotate"]["strategy"] = json!("raw");
    raw["annotate"]["max_marks"] = json!(1);
    for offset in 0..3 {
        raw["annotate"]["offset"] = json!(offset);
        let page = overlay(raw.clone(), controls()).ok().expect("raw");
        let map = &page["control_map"];
        assert_eq!(map["marks"][0]["mark"], offset + 2);
        assert_eq!(
            map["next_offset"],
            json!((offset < 2).then_some(offset + 1))
        );
        let tag = &map["marks"][0]["tag_bounds_px"];
        let [x, y, _, _]: [u32; 4] = serde_json::from_value(tag.clone()).expect("visible tag");
        assert_eq!(pixels(&page).get_pixel(x, y).0, [255, 198, 28, 255]);
    }
}

#[test]
fn application_overlay_clips_signed_bounds_and_scales_rounded_axes() {
    let result = overlay(
        json!({"annotate":{"mode":"accessibility","labels":false},"max_width_px":30,"region_px":[10,20,80,50]}),
        vec![
            control("entry","Input",[-10,25,40,20]),
            control("button","Submit",[80,68,50,10]),
            control("button","Offscreen",[90,25,i32::MAX,20]),
            control("button","Invalid",[i32::MIN,25,i32::MAX,20]),
        ]
    ).ok().expect("cropped");
    assert_eq!(result["size_px"], json!([30, 19]));
    let marks = result["control_map"]["marks"].as_array().expect("marks");
    assert_eq!(marks.len(), 2);
    assert_eq!(marks[0]["bounds_px"], json!([0, 1, 8, 9]));
    assert_eq!(marks[1]["bounds_px"], json!([26, 18, 4, 1]));
    assert!(marks.iter().all(|mark| mark["tag_bounds_px"].is_null()));
}

#[test]
fn application_overlay_rejects_actions_and_remote_ranking() {
    for annotate in [
        json!({"mode":"interactive"}),
        json!({"mode":"accessibility","strategy":"adaptive","send_crop":true}),
        json!({"mode":"accessibility","action":"click"}),
    ] {
        assert!(matches!(
            overlay(json!({"annotate":annotate}), vec![]),
            Err(Failure::Code(Code::Unsupported))
        ));
    }
}

#[test]
fn application_overlay_suffix_is_never_silently_ignored_offline() {
    assert!(
        serde_json::from_value::<super::super::super::Options>(
            json!({"annotate":{"mode":"accessibility","name_suffix":".md"}})
        )
        .is_err()
    );
}

fn deliver(store: &mut Store, options: Value, controls: Vec<ApplicationControl>) -> String {
    let request: Screenshot = serde_json::from_value(options).expect("valid screenshot");
    let result = store
        .window_image(
            "w4".into(),
            12,
            84,
            RgbaImage::new(100, 80),
            request,
            controls,
        )
        .ok()
        .expect("deliver");
    result["capture"].as_str().expect("capture").to_owned()
}

#[test]
fn application_overlay_click_only_accepts_current_sparse_page_and_matching_controls() {
    let mut store = Store::default();
    let controls = || {
        vec![
            control("list item", "Overview.txt", [10, 0, 80, 10]),
            control("list item", "One.md", [10, 10, 80, 20]),
            control("list item", "Two.md", [10, 30, 80, 20]),
            control("list item", "Three.md", [10, 50, 80, 20]),
        ]
    };
    let id = deliver(
        &mut store,
        json!({"delivery":"inline","region_px":[10,0,80,70],"max_width_px":40,
        "annotate":{"mode":"accessibility","strategy":"raw","name_suffix":".md","offset":1,"max_marks":1}}),
        controls(),
    );
    for absent in [1, 2, 4, u32::MAX] {
        assert_eq!(store.mark_pixel(&id, absent), Err(Code::NotFound));
    }
    let pixel = store.mark_pixel(&id, 3).expect("mark");
    assert_eq!(pixel, [20, 20]);
    assert_eq!(store.window_point(&id, pixel), Ok((12, 84, [51, 41])));
    assert_eq!(store.verify_controls(&id, &controls()), Ok(()));
    let mut changed = controls();
    changed[2].name = "Replaced.md".into();
    assert_eq!(store.verify_controls(&id, &changed), Err(Code::StaleTarget));
    let next = deliver(&mut store, json!({"delivery":"inline"}), vec![]);
    assert_eq!(store.mark_pixel(&id, 3), Err(Code::StaleCapture));
    assert_eq!(store.mark_pixel(&next, 3), Err(Code::NotFound));
}

#[test]
fn application_overlay_click_refuses_clipping_rounding_and_hidden_overlaps() {
    let mut store = Store::default();
    let id = deliver(
        &mut store,
        json!({"delivery":"inline","max_width_px":25,
        "annotate":{"mode":"accessibility","role":"list item"}}),
        vec![
            control("list item", "Clipped", [-5, 0, 15, 20]),
            control("list item", "One pixel", [10, 21, 1, 10]),
            control("list item", "Covered", [0, 40, 80, 20]),
            control("button", "Hidden", [20, 40, 40, 20]),
            control("list item", "Duplicate", [0, 60, 80, 20]),
            control("list item", "Duplicate", [0, 60, 80, 20]),
        ],
    );
    for mark in [1, 2] {
        assert_eq!(store.mark_pixel(&id, mark), Err(Code::Blocked));
    }
    for mark in [3, 5] {
        assert_eq!(store.mark_pixel(&id, mark), Err(Code::Ambiguous));
    }
    assert_eq!(store.mark_pixel(&id, 4), Err(Code::NotFound));
    assert_eq!(store.mark_pixel(&id, 6), Err(Code::NotFound));
    store.current.as_mut().expect("capture").created -= std::time::Duration::from_secs(31);
    assert_eq!(store.mark_pixel(&id, 3), Err(Code::StaleCapture));
}
