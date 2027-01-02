// SPDX-License-Identifier: MIT

use kylver_compositor::ssd_input::{
    build_ssd_window_spec_with_policy, desired_window_content_insets, floating_window_ssd_insets,
    window_content_insets,
};
use kylver_core::{ChromeMode, WindowId};
use kylver_ssd::SsdInsets;

use super::SsdApp;

pub(super) fn window_error(app: &SsdApp, id: WindowId) -> Option<(String, String)> {
    inset_error(app, id).or_else(|| decoration_error(app, id))
}

fn inset_error(app: &SsdApp, id: WindowId) -> Option<(String, String)> {
    let insets = window_content_insets(&app.state, id, app.policy);
    let desired = desired_window_content_insets(&app.state, id, app.policy);
    let floating = floating_window_ssd_insets(&app.state, id, app.policy);
    if app.state.core.is_overview_active() && insets != SsdInsets::ZERO {
        return Some((
            "overview-zero-insets".to_owned(),
            format!("overview active yet window_content_insets({id:?}) = {insets:?}"),
        ));
    }
    if has_negative_edge(&insets) || negative_top(&desired, &floating) {
        return Some((
            "insets-non-negative".to_owned(),
            format!("negative insets for {id:?}: {insets:?} / {desired:?} / {floating:?}"),
        ));
    }
    None
}

fn has_negative_edge(insets: &SsdInsets) -> bool {
    insets.top < 0.0 || insets.bottom < 0.0 || insets.left < 0.0 || insets.right < 0.0
}

fn negative_top(desired: &SsdInsets, floating: &SsdInsets) -> bool {
    desired.top < 0.0 || floating.top < 0.0
}

fn decoration_error(app: &SsdApp, id: WindowId) -> Option<(String, String)> {
    let spec = build_ssd_window_spec_with_policy(&app.state, id, None, app.policy)?;
    if spec.chrome_mode == ChromeMode::TabStrip && spec.tabs.is_empty() {
        return Some((
            "tabstrip-nonempty-tabs".to_owned(),
            format!("TabStrip window {id:?} has empty tabs"),
        ));
    }
    if app.state.core.window(id).is_some_and(|win| win.fullscreen)
        && spec.chrome_mode != ChromeMode::None
    {
        return Some((
            "fullscreen-no-ssd".to_owned(),
            format!("fullscreen window {id:?} got chrome {:?}", spec.chrome_mode),
        ));
    }
    None
}
