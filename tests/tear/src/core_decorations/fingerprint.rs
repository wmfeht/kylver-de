// SPDX-License-Identifier: MIT

use kylver_core::{ChromeMode, WindowDecorationContext, WindowId};

pub(super) fn check() -> Result<(), (String, String)> {
    let base = WindowDecorationContext {
        window_id: WindowId(1),
        app_id: "foot",
        title: "Shell",
        ..WindowDecorationContext::default()
    };
    let base_fp = base.state_fingerprint();

    let mut variants = Vec::new();
    let mut focused = base.clone();
    focused.focused = true;
    variants.push(("focused", focused));

    let mut mode = base.clone();
    mode.chrome_mode = ChromeMode::TabStrip;
    variants.push(("chrome_mode", mode));

    let mut urgent = base.clone();
    urgent.urgent = true;
    variants.push(("urgent", urgent));

    let mut title = base.clone();
    title.title = "Editor";
    variants.push(("title", title));

    let mut app_id = base.clone();
    app_id.app_id = "firefox";
    variants.push(("app_id", app_id));

    for (field, ctx) in variants {
        if ctx.state_fingerprint() == base_fp {
            return Err((
                "fingerprint-collision".to_owned(),
                format!("changing `{field}` did not change state_fingerprint"),
            ));
        }
    }
    Ok(())
}
