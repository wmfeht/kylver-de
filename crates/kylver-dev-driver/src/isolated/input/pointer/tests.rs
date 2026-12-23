// SPDX-License-Identifier: MIT

use image::RgbaImage;
use serde_json::{Value, json};

use super::super::{Batch, decode};
use super::*;
use crate::session::images::ApplicationControl;

fn capture(images: &mut Store) -> Value {
    let options = serde_json::from_value(json!({
        "delivery":"inline", "region_px":[10,10,80,60], "max_width_px":40,
        "annotate":{"mode":"accessibility","strategy":"raw"}
    }))
    .expect("screenshot options");
    let controls = vec![ApplicationControl {
        role: "button".into(),
        name: "Save".into(),
        bounds_px: [10, 30, 80, 20],
    }];
    let image = images
        .window_image(
            "w4".into(),
            12,
            84,
            RgbaImage::new(100, 80),
            options,
            controls,
        )
        .ok()
        .expect("deliver capture");
    image["capture"].clone()
}

fn rehearse(images: &Store, recipient: Value, event: Value) -> Result<Value, Code> {
    let mut request = recipient;
    request["request_id"] = json!("test");
    request["dry_run"] = json!(true);
    request["events"] = json!([event]);
    let cmd = decode(&request)?;
    let id = request["capture"].as_str().expect("capture");
    let (revision, payload) = prepare(images, id, &cmd.operation)?;
    Ok(json!(Batch {
        window: 4,
        revision,
        dry_run: cmd.dry_run,
        payload
    }))
}

#[test]
fn gestures_use_native_points_and_rehearse_on_the_captured_frame() {
    let mut images = Store::default();
    let id = capture(&mut images);
    for (pixel, mark, pointer) in [
        (
            json!({"hover_px":[20,15]}),
            json!({"hover":true}),
            json!({"hover_px":[51,41]}),
        ),
        (
            json!({"secondary_click_px":[20,15]}),
            json!({"secondary_click":true}),
            json!({"secondary_click_px":[51,41]}),
        ),
        (
            json!({"double_click_px":[20,15]}),
            json!({"double_click":true}),
            json!({"double_click_px":[51,41]}),
        ),
        (
            json!({"scroll_px":{"point":[20,15],"steps":[-1,2]}}),
            json!({"wheel":[-1,2]}),
            json!({"scroll_px":{"point":[51,41],"steps":[-1,2]}}),
        ),
    ] {
        let batch =
            json!({"window":4,"revision":12,"dry_run":true,"frame_id":84,"pointer":pointer});
        assert_eq!(
            rehearse(&images, json!({"capture":id}), pixel),
            Ok(batch.clone())
        );
        assert_eq!(
            rehearse(&images, json!({"capture":id,"mark":1}), mark),
            Ok(batch)
        );
    }
    let click = json!({"window":4,"revision":12,"dry_run":true,"frame_id":84,"point":[51,41]});
    assert_eq!(
        rehearse(&images, json!({"capture":id}), json!({"click_px":[20,15]})),
        Ok(click.clone())
    );
    assert_eq!(
        rehearse(
            &images,
            json!({"capture":id,"mark":1}),
            json!({"click":true})
        ),
        Ok(click)
    );
}

#[test]
fn both_drag_endpoints_must_belong_to_the_current_preview() {
    let mut images = Store::default();
    let id = capture(&mut images);
    let drag =
        |images: &Store, points| rehearse(images, json!({"capture":id}), json!({"drag_px":points}));
    let corners = [[0, 0], [39, 29]];
    assert_eq!(
        drag(&images, corners),
        Ok(
            json!({"window":4,"revision":12,"dry_run":true,"frame_id":84,"pointer":{"drag_px":[[11,11],[89,69]]}})
        )
    );
    for outside in [[[40, 0], [0, 0]], [[0, 0], [0, 30]]] {
        assert_eq!(drag(&images, outside), Err(Code::InvalidArgument));
    }
    assert_eq!(
        rehearse(
            &images,
            json!({"capture":id,"mark":2}),
            json!({"hover":true})
        ),
        Err(Code::NotFound)
    );
    capture(&mut images);
    assert_eq!(drag(&images, corners), Err(Code::StaleCapture));
    assert_eq!(
        rehearse(
            &images,
            json!({"capture":id,"mark":1}),
            json!({"hover":true})
        ),
        Err(Code::StaleCapture)
    );
}
