// SPDX-License-Identifier: MIT

use std::sync::Arc;

use rune::ScrollPos;

use crate::host::{InMemorySettingsHost, KylverSettingsHost};
use crate::state::{PageScrollState, SettingsPage, SettingsState, parse_page_target};

fn scroll_pos(y: f32) -> ScrollPos {
    let mut pos = ScrollPos::default();
    pos.offset = [0.0, y];
    pos.max = [0.0, 1000.0];
    pos.viewport = [700.0, 500.0];
    pos.drawn = [700.0, 500.0];
    pos
}

fn new_state(page: SettingsPage) -> SettingsState {
    let host: Arc<dyn KylverSettingsHost> = Arc::new(InMemorySettingsHost::new());
    SettingsState::new(host, page)
}

#[test]
fn page_scroll_state_ignores_non_finite_and_clamps_non_positive() {
    let mut scroll = PageScrollState::default();
    scroll.save(SettingsPage::Appearance, 420.0);
    assert_eq!(scroll.saved_offset(SettingsPage::Appearance), 420.0);

    scroll.save(SettingsPage::Appearance, f32::NAN);
    scroll.save(SettingsPage::Appearance, f32::INFINITY);
    assert_eq!(scroll.saved_offset(SettingsPage::Appearance), 420.0);

    scroll.save(SettingsPage::Appearance, -12.0);
    assert_eq!(scroll.saved_offset(SettingsPage::Appearance), 0.0);
    assert_eq!(scroll.saved_offset(SettingsPage::Input), 0.0);
}

#[test]
fn double_navigate_before_flush_does_not_leak_stale_offset() {
    let mut state = new_state(SettingsPage::Appearance);
    state.nav.page_scroll.pending_offset = None;
    state.page_bar.follow(scroll_pos(420.0));

    state.navigate_to(SettingsPage::Input);
    assert_eq!(
        state.nav.page_scroll.saved_offset(SettingsPage::Appearance),
        420.0
    );
    assert_eq!(state.nav.page_scroll.pending_offset, Some(0.0));
    assert!(state.nav.rail.pending_scroll);

    // Second navigation before the pending reset flushed must not store 420.0 under Input.
    state.navigate_to(SettingsPage::System);
    assert_eq!(state.nav.page_scroll.saved_offset(SettingsPage::Input), 0.0);
    assert_eq!(state.nav.page_scroll.pending_offset, Some(0.0));

    state.navigate_to(SettingsPage::Appearance);
    assert_eq!(state.nav.page_scroll.pending_offset, Some(420.0));
}

#[test]
fn section_target_and_open_extension_settings_override_pending_restore() {
    let mut state = new_state(SettingsPage::PowerLock);
    state.nav.page_scroll.pending_offset = None;
    state.page_bar.follow(scroll_pos(150.0));
    state.navigate_to(SettingsPage::Keybinds);
    state.nav.page_scroll.pending_offset = None;
    state.nav.rail.pending_scroll = false;

    let target = parse_page_target("power-lock#lock-keys").expect("parse target");
    state.apply_page_target(&target);
    assert_eq!(
        state.pending_scroll_target.as_deref(),
        Some("power-lock-keys-section")
    );
    assert_eq!(state.nav.page_scroll.pending_offset, None);
    assert!(state.nav.rail.pending_scroll);

    state.open_extension_settings("example.ext");
    assert_eq!(state.page, SettingsPage::Extensions);
    assert_eq!(state.nav.page_scroll.pending_offset, None);
    assert!(state.nav.page_scroll.is_awaiting_sync());
    assert!(state.nav.rail.pending_scroll);

    state.open_workspace_behavior(&mut rune::Tx::default());
    assert_eq!(state.page, SettingsPage::Windows);
    assert_eq!(state.nav.page_scroll.pending_offset, None);
    assert!(state.nav.page_scroll.is_awaiting_sync());
    assert_eq!(state.pending_scroll_target, None);
    assert_eq!(state.nav.pending_focus_target, None);
    assert!(!state.nav.rail.pending_scroll);
}

#[test]
fn flushed_but_unsynced_navigation_does_not_leak_stale_offset() {
    let mut state = new_state(SettingsPage::Appearance);
    state.nav.page_scroll.pending_offset = None;
    state.page_bar.follow(scroll_pos(420.0));

    state.navigate_to(SettingsPage::Input);
    let mut tx = rune::Tx::default();
    assert!(state.flush_pending_page_scroll(&mut tx));
    assert_eq!(state.nav.page_scroll.pending_offset, None);
    assert!(state.nav.page_scroll.is_awaiting_sync());

    state.navigate_to(SettingsPage::System);
    assert_eq!(
        state.nav.page_scroll.saved_offset(SettingsPage::Appearance),
        420.0
    );
    assert_eq!(state.nav.page_scroll.saved_offset(SettingsPage::Input), 0.0);

    // Once System's pending scroll flushes and the viewport reports a new offset, saving resumes.
    assert!(state.flush_pending_page_scroll(&mut tx));
    let sync = state.nav.page_scroll.sync_handle();
    state.page_bar.follow(scroll_pos(180.0));
    sync.set(false);
    state.navigate_to(SettingsPage::Audio);
    assert_eq!(
        state.nav.page_scroll.saved_offset(SettingsPage::System),
        180.0
    );
}

#[test]
fn open_extension_settings_and_flushed_section_link_block_stale_save() {
    let mut state = new_state(SettingsPage::Appearance);
    state.nav.page_scroll.pending_offset = None;
    state.page_bar.follow(scroll_pos(420.0));

    state.open_extension_settings("example.ext");
    assert_eq!(state.nav.page_scroll.pending_offset, None);
    assert!(state.nav.page_scroll.is_awaiting_sync());

    state.navigate_to(SettingsPage::System);
    assert_eq!(
        state.nav.page_scroll.saved_offset(SettingsPage::Appearance),
        420.0
    );
    assert_eq!(
        state.nav.page_scroll.saved_offset(SettingsPage::Extensions),
        0.0
    );

    let target = parse_page_target("power-lock#lock-keys").expect("parse target");
    state.apply_page_target(&target);
    let mut tx = rune::Tx::default();
    assert!(state.flush_pending_page_scroll(&mut tx));
    assert_eq!(state.pending_scroll_target, None);
    assert!(state.nav.page_scroll.is_awaiting_sync());

    state.navigate_to(SettingsPage::System);
    assert_eq!(
        state.nav.page_scroll.saved_offset(SettingsPage::PowerLock),
        0.0
    );
}
