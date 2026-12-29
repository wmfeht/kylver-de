// SPDX-License-Identifier: MIT

use super::*;
use kylver_settings::{NAV_ENTRIES, NavEntry};
use rune::ElementInfo;

#[test]
fn all_sidebar_subtitles_fit_without_truncation() {
    let mut failures = Vec::new();
    for font_name in ["Inter", "FiraCode Nerd Font"] {
        let mut rt = panel_with_font(font_name);
        step_expect_frame(&mut rt, &format!("sidebar subtitles ({font_name})"));
        let elements = rt.runtime().elements();
        for entry in NAV_ENTRIES {
            if let Some(failure) = check_nav_subtitle(&elements, font_name, &entry) {
                failures.push(failure);
            }
        }
    }
    assert!(
        failures.is_empty(),
        "sidebar subtitles truncated:\n{}",
        failures.join("\n")
    );
}

fn panel_with_font(font_name: &str) -> Panel {
    let (_h, mut state) = page_state(SettingsPage::Appearance);
    state.theme_snapshot.tokens.typography.sans = font_name.to_owned();
    state.theme_snapshot.tokens.typography.mono = "FiraCode Nerd Font".to_owned();
    state.rebuild_look();
    let families = state.look.families.clone();
    let mut rt = CpuPanelRuntime::new(
        kylver_settings::APP_ID,
        state,
        view,
        (SETTINGS_WIDTH, SETTINGS_HEIGHT),
        1.0,
    )
    .expect("create panel");
    let _ = kylver_kit::register_shell_fonts_on_runtime(rt.runtime_mut(), Some(&families));
    rt
}

fn check_nav_subtitle(
    elements: &[ElementInfo],
    font_name: &str,
    entry: &NavEntry,
) -> Option<String> {
    let nav_key = format!("settings-nav-{}", entry.page.key());
    let nav_idx = elements
        .iter()
        .position(|el| el.key.as_deref() == Some(nav_key.as_str()))
        .unwrap_or_else(|| panic!("{font_name}: missing nav entry `{nav_key}`"));
    let subtitle_el = elements
        .iter()
        .find(|el| {
            !el.exiting
                && el.text.as_deref() == Some(entry.subtitle)
                && is_descendant_of(elements, el.parent, nav_idx)
        })
        .unwrap_or_else(|| {
            panic!(
                "{font_name}: missing subtitle `{}` under `{nav_key}`",
                entry.subtitle
            )
        });
    let text_size = subtitle_el.text_size.unwrap_or_else(|| {
        panic!(
            "{font_name}: `{}` subtitle `{}` missing measured text_size",
            entry.label, entry.subtitle
        )
    });
    let line_height = (subtitle_el.rect[3] - text_size[1]).abs();
    let overflows =
        subtitle_el.text_cut || text_size[0] > subtitle_el.rect[2] + 0.5 || line_height > 0.5;
    overflows.then(|| {
        format!(
            "{font_name}: `{}` subtitle `{}` truncated: rect={:?} text_size={text_size:?} text_cut={}",
            entry.label, entry.subtitle, subtitle_el.rect, subtitle_el.text_cut
        )
    })
}

fn is_descendant_of(elements: &[ElementInfo], mut parent: Option<usize>, target: usize) -> bool {
    while let Some(idx) = parent {
        if idx == target {
            return true;
        }
        parent = elements[idx].parent;
    }
    false
}
