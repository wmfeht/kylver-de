// SPDX-License-Identifier: MIT

use std::sync::Arc;

use kylver_settings::{
    InMemorySettingsHost, KylverSettingsHost, MIN_HEIGHT, MIN_WIDTH, SETTINGS_HEIGHT,
    SETTINGS_WIDTH, SettingsPage, SettingsState, view,
};
use kylver_shell_core::CpuPanelRuntime;

use super::{Panel, click_control, open_page_at_size, step_expect_frame};

const EPS: f32 = 2.0;

#[derive(Clone, Copy)]
struct SizeCase {
    label: &'static str,
    size: (f32, f32),
}

const SIZE_CASES: [SizeCase; 2] = [
    SizeCase {
        label: "760x520",
        size: (MIN_WIDTH, MIN_HEIGHT),
    },
    SizeCase {
        label: "960x720",
        size: (SETTINGS_WIDTH, SETTINGS_HEIGHT),
    },
];

#[derive(Clone, Copy)]
enum Viewport {
    Rail,
    Page,
}

impl Viewport {
    const fn key(self) -> &'static str {
        match self {
            Self::Rail => "settings-rail-scroll",
            Self::Page => "settings-page-scroll",
        }
    }
}

fn element_rect(rt: &Panel, key: &str, ctx: &str) -> [f32; 4] {
    rt.runtime()
        .elements()
        .iter()
        .find(|el| !el.exiting && el.key.as_deref() == Some(key))
        .map(|el| el.rect)
        .unwrap_or_else(|| panic!("{ctx}: missing element `{key}`"))
}

fn assert_within_viewport(rt: &Panel, viewport: Viewport, item_key: &str, case: SizeCase) {
    let vp_key = viewport.key();
    let vp = element_rect(rt, vp_key, case.label);
    let item = element_rect(rt, item_key, case.label);
    assert!(
        item[1] >= vp[1] - EPS && item[1] + item[3] <= vp[1] + vp[3] + EPS,
        "{}: `{item_key}` rect {item:?} must be visible inside `{vp_key}` {vp:?}",
        case.label
    );
}

fn assert_nav_visible(rt: &Panel, page: SettingsPage, case: SizeCase) {
    let key = format!("settings-nav-{}", page.key());
    assert_within_viewport(rt, Viewport::Rail, &key, case);
}

fn settle_frame(rt: &mut Panel, case: SizeCase, step: u8) {
    rt.runtime_mut().settle_all();
    rt.mark_dirty();
    step_expect_frame(rt, &format!("{} settled step {step}", case.label));
}

fn scroll_page_to(rt: &mut Panel, y: f32, case: SizeCase, step: u8) {
    let _ = rt.update_state(|_, tx| {
        tx.scroll_to_y(Viewport::Page.key(), y);
        true
    });
    settle_frame(rt, case, step);
}

fn page_offset(rt: &mut Panel) -> f32 {
    rt.inspect_state(|s| s.page_bar.pos().offset[1])
}

fn assert_offset_near(rt: &mut Panel, expected: f32, case: SizeCase) {
    let actual = page_offset(rt);
    assert!(
        (actual - expected).abs() <= EPS,
        "{}: expected page scroll offset {expected}, got {actual}",
        case.label
    );
}

fn assert_no_live_only_warnings(rt: &Panel, case: SizeCase) {
    assert!(
        rt.runtime().live_only_warnings().is_empty(),
        "{}: unexpected live_only warnings: {:?}",
        case.label,
        rt.runtime().live_only_warnings()
    );
}

fn click_nav(rt: &mut Panel, page: SettingsPage, case: SizeCase) {
    let key = format!("settings-nav-{}", page.key());
    let _ = rt.update_state(|_, tx| {
        tx.scroll_into_view_in(Viewport::Rail.key(), &key);
        true
    });
    settle_frame(rt, case, 9);
    click_control(rt, &key, &format!("{} nav {}", case.label, page.key()));
    assert_eq!(
        rt.inspect_state(|s| s.page),
        page,
        "{}: clicking `{key}` must navigate to {page:?}",
        case.label
    );
}

fn fresh_input_header_y(case: SizeCase) -> f32 {
    let (_fresh_host, mut fresh_input) = open_page_at_size(SettingsPage::Input, case.size);
    step_expect_frame(&mut fresh_input, case.label);
    settle_frame(&mut fresh_input, case, 1);
    element_rect(&fresh_input, "input-xkb-layouts-header", case.label)[1]
}

fn verify_switch_and_revisit(case: SizeCase) {
    let expected_input_y = fresh_input_header_y(case);
    let (_host, mut rt) = open_page_at_size(SettingsPage::Appearance, case.size);
    step_expect_frame(&mut rt, case.label);
    settle_frame(&mut rt, case, 1);
    assert_nav_visible(&rt, SettingsPage::Appearance, case);
    assert_within_viewport(&rt, Viewport::Page, "settings-row-current-theme", case);

    scroll_page_to(&mut rt, 420.0, case, 2);
    assert_offset_near(&mut rt, 420.0, case);

    click_nav(&mut rt, SettingsPage::Input, case);
    settle_frame(&mut rt, case, 3);
    assert_offset_near(&mut rt, 0.0, case);
    assert_nav_visible(&rt, SettingsPage::Input, case);
    assert_within_viewport(&rt, Viewport::Page, "input-xkb-layouts-header", case);
    let visited_y = element_rect(&rt, "input-xkb-layouts-header", case.label)[1];
    assert!(
        (visited_y - expected_input_y).abs() <= EPS,
        "{}: first visit Input header y {visited_y} must match fresh Input y {expected_input_y}",
        case.label
    );

    scroll_page_to(&mut rt, 260.0, case, 4);
    assert_offset_near(&mut rt, 260.0, case);

    click_nav(&mut rt, SettingsPage::Appearance, case);
    settle_frame(&mut rt, case, 5);
    assert_offset_near(&mut rt, 420.0, case);
    assert_nav_visible(&rt, SettingsPage::Appearance, case);

    click_nav(&mut rt, SettingsPage::Input, case);
    settle_frame(&mut rt, case, 6);
    assert_offset_near(&mut rt, 260.0, case);
    assert_nav_visible(&rt, SettingsPage::Input, case);
    assert_no_live_only_warnings(&rt, case);
}

#[test]
fn issue_393_page_scroll_resets_first_visit_restores_revisit_and_reveals_nav() {
    for case in SIZE_CASES {
        verify_switch_and_revisit(case);
    }
}

#[test]
fn issue_393_direct_launch_system_reveals_rail_row_and_first_content() {
    for case in SIZE_CASES {
        let (_host, mut rt) = open_page_at_size(SettingsPage::System, case.size);
        step_expect_frame(&mut rt, case.label);
        settle_frame(&mut rt, case, 1);
        assert_offset_near(&mut rt, 0.0, case);
        assert_nav_visible(&rt, SettingsPage::System, case);
        assert_within_viewport(&rt, Viewport::Page, "about-identity-card", case);
        assert_no_live_only_warnings(&rt, case);
    }
}

#[test]
fn issue_393_section_link_overrides_restored_page_scroll_position() {
    for case in SIZE_CASES {
        let (_host, mut rt) = open_page_at_size(SettingsPage::PowerLock, case.size);
        step_expect_frame(&mut rt, case.label);
        settle_frame(&mut rt, case, 1);
        scroll_page_to(&mut rt, 120.0, case, 2);
        assert_offset_near(&mut rt, 120.0, case);

        click_nav(&mut rt, SettingsPage::Keybinds, case);
        settle_frame(&mut rt, case, 3);

        let target = kylver_settings::parse_page_target("power-lock#lock-keys")
            .expect("parse power-lock#lock-keys");
        let _ = rt.update_state(|s, _| {
            s.apply_page_target(&target);
            true
        });
        step_expect_frame(&mut rt, case.label);
        settle_frame(&mut rt, case, 4);

        assert_nav_visible(&rt, SettingsPage::PowerLock, case);
        assert_within_viewport(&rt, Viewport::Page, "power-lock-keys-heading", case);
        assert_within_viewport(&rt, Viewport::Page, "power-lock-keys-card", case);
        let offset = page_offset(&mut rt);
        assert!(
            offset > 120.0 + EPS,
            "{}: section link must override restored offset 120, got {offset}",
            case.label
        );
        assert_no_live_only_warnings(&rt, case);
    }
}

#[test]
fn issue_393_cold_launch_section_link_via_poll_scrolls_to_target() {
    let case = SIZE_CASES[0];
    let host: Arc<dyn KylverSettingsHost> = Arc::new(InMemorySettingsHost::new());
    let target = kylver_settings::parse_page_target("power-lock#lock-keys")
        .expect("parse power-lock#lock-keys");
    let state = SettingsState::new(host, target);
    let mut rt = CpuPanelRuntime::new(kylver_settings::APP_ID, state, view, case.size, 1.0)
        .expect("create compact panel");
    let _ = rt.update_state(SettingsState::poll);
    step_expect_frame(&mut rt, case.label);
    settle_frame(&mut rt, case, 1);
    assert_nav_visible(&rt, SettingsPage::PowerLock, case);
    assert_within_viewport(&rt, Viewport::Page, "power-lock-keys-heading", case);
    assert_within_viewport(&rt, Viewport::Page, "power-lock-keys-card", case);
    assert_no_live_only_warnings(&rt, case);
}
