// SPDX-License-Identifier: MIT

use super::DecoApp;
use kylver_core::{
    DecorationStyle, TabEntrySpec, TabPosition, TabStripSpec, WindowDecorationContext, WindowId,
};
use std::collections::BTreeSet;

pub(super) fn check(app: &mut DecoApp) {
    let base = WindowDecorationContext::default();
    let base_fp = base.state_fingerprint();
    if base_fp != base.state_fingerprint() {
        app.err = Some((
            "fingerprint-deterministic".to_owned(),
            "state_fingerprint not deterministic".to_owned(),
        ));
        return;
    }
    let strip_a = strip(TabPosition::Top);
    let strip_b = strip(TabPosition::Bottom);
    let mut variants = window_variants(&base);
    variants.extend(layout_variants(&base));
    variants.extend(overview_variants(&base, &strip_a, &strip_b));
    let mut seen = BTreeSet::new();
    seen.insert(base_fp);
    for (label, ctx) in &variants {
        let fp = ctx.state_fingerprint();
        if fp == base_fp {
            app.err = Some((
                "fingerprint-mutation-collision".to_owned(),
                format!("mutating {label} produced same fingerprint as default"),
            ));
            return;
        }
        seen.insert(fp);
    }
    if seen.len() != variants.len() + 1 {
        app.err = Some((
            "fingerprint-distinct-variants".to_owned(),
            format!(
                "fingerprint collision among {} variants (unique={})",
                variants.len() + 1,
                seen.len()
            ),
        ));
    }
}

fn strip(position: TabPosition) -> TabStripSpec {
    TabStripSpec {
        position,
        place_within_column: false,
        tabs: vec![TabEntrySpec {
            id: WindowId(1),
            active: true,
            urgent: false,
        }],
    }
}

fn window_variants<'a>(
    base: &WindowDecorationContext<'a>,
) -> Vec<(&'static str, WindowDecorationContext<'a>)> {
    vec![
        (
            "window_id",
            WindowDecorationContext {
                window_id: WindowId(9),
                ..base.clone()
            },
        ),
        (
            "focused",
            WindowDecorationContext {
                focused: true,
                ..base.clone()
            },
        ),
        (
            "grabbed",
            WindowDecorationContext {
                grabbed: true,
                ..base.clone()
            },
        ),
        (
            "drop_target",
            WindowDecorationContext {
                drop_target: true,
                ..base.clone()
            },
        ),
        (
            "floating",
            WindowDecorationContext {
                floating: true,
                ..base.clone()
            },
        ),
        (
            "fullscreen",
            WindowDecorationContext {
                fullscreen: true,
                ..base.clone()
            },
        ),
        (
            "urgent",
            WindowDecorationContext {
                urgent: true,
                ..base.clone()
            },
        ),
        (
            "xwayland",
            WindowDecorationContext {
                xwayland: true,
                ..base.clone()
            },
        ),
    ]
}

fn layout_variants<'a>(
    base: &WindowDecorationContext<'a>,
) -> Vec<(&'static str, WindowDecorationContext<'a>)> {
    vec![
        (
            "is_light",
            WindowDecorationContext {
                is_light: true,
                ..base.clone()
            },
        ),
        (
            "decoration_style",
            WindowDecorationContext {
                decoration_style: DecorationStyle::None,
                ..base.clone()
            },
        ),
        (
            "layout_id",
            WindowDecorationContext {
                layout_id: "kylver.dwindle",
                ..base.clone()
            },
        ),
        (
            "workspace",
            WindowDecorationContext {
                workspace: 2,
                ..base.clone()
            },
        ),
        (
            "window_count",
            WindowDecorationContext {
                window_count: 3,
                ..base.clone()
            },
        ),
        (
            "app_id",
            WindowDecorationContext {
                app_id: "foot",
                ..base.clone()
            },
        ),
        (
            "title",
            WindowDecorationContext {
                title: "Shell",
                ..base.clone()
            },
        ),
    ]
}

fn overview_variants<'a>(
    base: &WindowDecorationContext<'a>,
    strip_a: &'a TabStripSpec,
    strip_b: &'a TabStripSpec,
) -> Vec<(&'static str, WindowDecorationContext<'a>)> {
    vec![
        (
            "in_overview",
            WindowDecorationContext {
                in_overview: true,
                ..base.clone()
            },
        ),
        (
            "overview_selected",
            WindowDecorationContext {
                overview_selected: true,
                ..base.clone()
            },
        ),
        (
            "overview_hovered",
            WindowDecorationContext {
                overview_hovered: true,
                ..base.clone()
            },
        ),
        (
            "scale",
            WindowDecorationContext {
                scale: 0.5,
                ..base.clone()
            },
        ),
        (
            "tab_strip_some",
            WindowDecorationContext {
                tab_strip: Some(strip_a),
                ..base.clone()
            },
        ),
        (
            "tab_strip_pos",
            WindowDecorationContext {
                tab_strip: Some(strip_b),
                ..base.clone()
            },
        ),
    ]
}
