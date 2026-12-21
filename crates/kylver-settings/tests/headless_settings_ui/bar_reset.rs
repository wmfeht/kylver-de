// SPDX-License-Identifier: MIT

use super::bar::{drain_layout, tall_bar_panel};
use super::*;
use kylver_services::{BarBackgroundMode, BarPosition};

#[test]
fn bar_reset_all_button_requires_two_step_confirmation() {
    let (host, state) = page_state(SettingsPage::Bar);
    let mut rt = tall_bar_panel(state);
    step_expect_frame(&mut rt, "bar reset-all initial frame");
    drain_layout(&mut rt, "bar reset-all drain layout");

    let _ = rt.update_state(|state, _| {
        state.update_shell_config(|cfg| {
            cfg.bar.floating = true;
            cfg.bar.position = BarPosition::Right;
            cfg.bar.background = BarBackgroundMode::Transparent;
            cfg.bar.floating_margin_x = 16.0;
        });
        true
    });
    drain_layout(&mut rt, "bar reset-all after custom config");

    click_control(&mut rt, "bar-reset-all", "arm reset all bar settings");
    assert!(rt.inspect_state(|s| s.confirm_reset_bar));
    assert!(host.reset_defaults_calls().is_empty());
    assert!(host.shell_config().bar.floating);

    click_control(&mut rt, "bar-reset-all-cancel", "cancel reset all bar");
    assert!(!rt.inspect_state(|s| s.confirm_reset_bar));
    assert!(host.reset_defaults_calls().is_empty());
    assert!(host.shell_config().bar.floating);

    click_control(&mut rt, "bar-reset-all", "re-arm reset all bar settings");
    click_control(&mut rt, "bar-reset-all-confirm", "confirm reset all bar");
    assert!(!rt.inspect_state(|s| s.confirm_reset_bar));
    assert_eq!(host.reset_defaults_calls(), vec![Some("bar".to_owned())]);
    let after = host.shell_config().bar;
    assert!(!after.floating);
    assert_eq!(after.position, BarPosition::Top);
    assert_eq!(after.background, BarBackgroundMode::Opaque);
}
