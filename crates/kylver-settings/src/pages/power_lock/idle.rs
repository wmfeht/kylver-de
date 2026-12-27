// SPDX-License-Identifier: MIT

use kylver_kit::{IconName, KylverLook};
use rune::{Color, El, col, row, text};

use crate::controls::{
    card_surface, group_card, readable_body_ink, readable_status_ink, row_desc_font,
    row_title_font, section_heading_font, switch_control, switch_row,
};
use crate::search::{SearchMeta, SearchQuery};
use crate::state::SettingsState;

use super::delay_picker::{DelayPickerSpec, stage_delay_picker};
use super::idle_model::{IdleStage, IdleStageItem, ordered_idle_stages, shared_delay_peer_labels};
use super::idle_pipeline_ordering_warnings;
use super::inhibitors;

const STAGE_ICON_SLOT: f32 = 20.0;
const STAGE_ROW_MIN_H: f32 = 58.0;
const COMPACT_ROW_BREAKPOINT: f32 = 560.0;

const STAY_AWAKE_META: SearchMeta = SearchMeta::new(
    "power-stay-awake",
    "Stay awake",
    "Inhibit automatic screen dimming, display power-off, locking, and suspend.",
    "power idle stay awake inhibit inhibitor caffeine sleep",
);
const PIPELINE_META: SearchMeta = SearchMeta::new(
    "power-idle-pipeline",
    "Idle actions",
    "Each delay starts at the last keyboard or pointer input. Dim screen, screensaver, DPMS display off, lock, and suspend.",
    "power idle actions pipeline sequence dim screensaver dpms display off lock suspend sleep timeout absolute",
);
const DIM_META: SearchMeta = SearchMeta::new(
    "power-idle-dim-secs",
    "Dim screen",
    "Dim display brightness after idle timeout seconds from the last input.",
    "power idle pipeline dim screen screensaver timeout seconds",
);
const DPMS_META: SearchMeta = SearchMeta::new(
    "power-idle-dpms-secs",
    "Turn off display (DPMS)",
    "Display power off via DPMS after idle timeout seconds from the last input.",
    "power idle pipeline dpms display power off blank turn off timeout seconds",
);
const LOCK_META: SearchMeta = SearchMeta::new(
    "power-idle-lock-secs",
    "Lock screen",
    "Lock the session automatically after idle timeout seconds from the last input.",
    "power idle pipeline lock screen timeout seconds",
);
const SUSPEND_META: SearchMeta = SearchMeta::new(
    "power-idle-suspend-secs",
    "Auto-suspend",
    "Suspend the system automatically after idle timeout seconds from the last input.",
    "power idle pipeline auto suspend sleep timeout seconds",
);
const SUSPEND_BATTERY_ONLY_META: SearchMeta = SearchMeta::new(
    "power-idle-suspend-battery-only",
    "Auto-suspend only on battery",
    "Skip automatic idle suspend while connected to AC power.",
    "power idle auto suspend battery ac power",
);

const IDLE_METAS: &[SearchMeta] = &[
    STAY_AWAKE_META,
    PIPELINE_META,
    DIM_META,
    DPMS_META,
    LOCK_META,
    SUSPEND_META,
];

const fn stage_meta(stage: IdleStage) -> SearchMeta {
    match stage {
        IdleStage::Dim => DIM_META,
        IdleStage::Dpms => DPMS_META,
        IdleStage::Lock => LOCK_META,
        IdleStage::Suspend => SUSPEND_META,
    }
}

const fn stage_icon(stage: IdleStage) -> IconName {
    match stage {
        IdleStage::Dim => IconName::Sun,
        IdleStage::Dpms => IconName::Monitor,
        IdleStage::Lock => IconName::Lock,
        IdleStage::Suspend => IconName::Moon,
    }
}

fn suspend_battery_matches(state: &SettingsState, query: &SearchQuery) -> bool {
    state.power_lock.power.battery.is_present && SUSPEND_BATTERY_ONLY_META.matches(query)
}

pub(super) fn search_hits(
    state: &SettingsState,
    query: &SearchQuery,
) -> Vec<crate::search_results::SearchResult> {
    use crate::search_results::{HitSpec, ParentDependency, SearchResult, on_off};
    use crate::state::SettingsPage;

    if !suspend_battery_matches(state, query) {
        return Vec::new();
    }
    let enabled = state.shell_config.idle.suspend_secs > 0;
    let value = if enabled {
        on_off(state.shell_config.idle.suspend_on_battery_only)
    } else {
        "Off (Auto-suspend off)"
    };
    vec![
        SearchResult::from_spec(HitSpec {
            id: SUSPEND_BATTERY_ONLY_META.id.to_owned(),
            page: SettingsPage::PowerLock,
            destination: "Power \u{00B7} Idle Actions".into(),
            title: SUSPEND_BATTERY_ONLY_META.label.to_owned(),
            current_value: value.to_owned(),
            scroll_key: "settings-row-power-idle-suspend-battery-only".to_owned(),
            focus_key: "settings-switch-power-idle-suspend-battery-only".to_owned(),
        })
        .with_parent(ParentDependency {
            label: "Auto-suspend",
            satisfied: enabled,
            state_label: on_off(enabled).into(),
            reason: "Enable Auto-suspend to limit suspend to battery.".into(),
            scroll_key: "settings-row-power-idle-suspend-secs".to_owned(),
            focus_key: "settings-switch-power-idle-suspend-secs".to_owned(),
        }),
    ]
}

pub(super) fn matches_query(state: &SettingsState, query: &SearchQuery) -> bool {
    IDLE_METAS.iter().any(|meta| meta.matches(query))
        || suspend_battery_matches(state, query)
        || inhibitors::inhibitor_matches(state, query)
}

pub(super) fn stay_awake_matches(query: &SearchQuery) -> bool {
    STAY_AWAKE_META.matches(query)
}

pub(super) struct IdleLayoutCtx<'a> {
    pub(super) state: &'a SettingsState,
    pub(super) look: &'a KylverLook,
    pub(super) query: &'a SearchQuery,
    pub(super) first: bool,
    pub(super) tight: bool,
}

impl<'a> IdleLayoutCtx<'a> {
    pub(super) fn new(
        state: &'a SettingsState,
        query: &'a SearchQuery,
        content_width: f32,
        compact: bool,
    ) -> Self {
        Self {
            state,
            look: &state.look,
            query,
            first: false,
            tight: compact || content_width < COMPACT_ROW_BREAKPOINT,
        }
    }

    fn shows_stage(&self, item: IdleStageItem, show_suspend_battery: bool) -> bool {
        stage_meta(item.stage).matches(self.query)
            || PIPELINE_META.matches(self.query)
            || (show_suspend_battery && !item.enabled)
    }

    fn shows_ordering_warning(&self, warnings: &[String]) -> bool {
        !warnings.is_empty() && (self.query.is_empty() || PIPELINE_META.matches(self.query))
    }

    fn shows_search_inhibitors(&self) -> bool {
        !self.query.is_empty()
            && inhibitors::inhibitor_matches(self.state, self.query)
            && !self.state.power_lock.active_inhibitors.is_empty()
    }
}

pub(super) fn heading_row(ctx: &IdleLayoutCtx<'_>) -> El {
    let look = ctx.look;
    let c = &look.kit.c;
    let base_bg = look.transparency.opaque(c.bg_base);
    let muted_ink = readable_body_ink(look, base_bg, Color::TRANSPARENT, c.text_muted);

    let copy = col()
        .grow(1.0)
        .shrink()
        .min_w(if ctx.tight { 0.0 } else { 220.0 })
        .gap(2.0)
        .child(
            text("IDLE ACTIONS")
                .key("power-idle-heading")
                .font(section_heading_font(look))
                .color(muted_ink),
        )
        .child(
            text("Each delay starts at the last keyboard or pointer input.")
                .key("power-idle-subtitle")
                .font(row_desc_font(look))
                .color(muted_ink)
                .wrap(),
        );

    let toggle = stay_awake_toggle(ctx.state, look, muted_ink);

    row()
        .key("power-idle-heading-row")
        .w_full()
        .min_w(0.0)
        .pl(4.0)
        .pr(18.0)
        .pt(if ctx.first { 0.0 } else { 24.0 })
        .pb(10.0)
        .flex_wrap()
        .gaps(8.0, 20.0)
        .items_end()
        .child(copy)
        .child(toggle)
}

fn stay_awake_toggle(state: &SettingsState, look: &KylverLook, muted_ink: Color) -> El {
    let stay_awake = state.power_lock.stay_awake;
    let label_text = if stay_awake {
        "Stay awake \u{00B7} paused"
    } else {
        "Stay awake"
    };
    let label_ink = if stay_awake {
        look.kit.c.text_base
    } else {
        muted_ink
    };
    row()
        .key("settings-row-power-stay-awake")
        .gap(10.0)
        .items_center()
        .child(
            text(label_text)
                .font(row_desc_font(look))
                .color(label_ink)
                .a11y_hidden(),
        )
        .child(switch_control(
            look,
            "settings-switch-power-stay-awake".to_owned(),
            "Stay awake",
            stay_awake,
            false,
            |s, on, _| s.power_set_stay_awake(on),
        ))
}

pub(super) fn section(ctx: &IdleLayoutCtx<'_>, menu_layer: &mut Vec<El>) -> Option<El> {
    let idle = &ctx.state.shell_config.idle;
    let items = ordered_idle_stages(idle, ctx.state.hardware_ops.saved_idle_delays);
    let mut rows = Vec::new();
    for item in &items {
        rows.extend(stage_item_rows(ctx, &items, *item, menu_layer));
    }
    let warnings = idle_pipeline_ordering_warnings(idle);
    if ctx.shows_ordering_warning(&warnings) {
        rows.push(Some(ordering_warning_row(ctx.look, &warnings)));
    }
    if ctx.shows_search_inhibitors() {
        rows.push(Some(inhibitors::section_row(
            ctx.state, ctx.look, ctx.query,
        )));
    }
    group_card(ctx.look, rows)
}

fn stage_item_rows(
    ctx: &IdleLayoutCtx<'_>,
    items: &[IdleStageItem],
    item: IdleStageItem,
    menu_layer: &mut Vec<El>,
) -> Vec<Option<El>> {
    let mut out = Vec::new();
    let show_suspend_battery =
        item.stage == IdleStage::Suspend && suspend_battery_matches(ctx.state, ctx.query);
    if ctx.shows_stage(item, show_suspend_battery) {
        let peers = shared_delay_peer_labels(items, item);
        out.push(Some(stage_row(ctx, item, &peers, menu_layer)));
    }
    if show_suspend_battery && item.enabled {
        out.push(Some(switch_row(
            ctx.look,
            SUSPEND_BATTERY_ONLY_META.row_spec().indented(),
            ctx.state.shell_config.idle.suspend_on_battery_only,
            |s, on, _| s.set_suspend_on_battery_only(on),
        )));
    }
    out
}

struct StageRowView {
    item: IdleStageItem,
    picker: El,
    row_ink: Color,
    muted_ink: Color,
}

fn stage_row(
    ctx: &IdleLayoutCtx<'_>,
    item: IdleStageItem,
    shared_peers: &[&'static str],
    menu_layer: &mut Vec<El>,
) -> El {
    let look = ctx.look;
    let c = &look.kit.c;
    let card_bg = card_surface(look);
    let muted_ink = readable_body_ink(look, card_bg, Color::TRANSPARENT, c.text_muted);
    let row_ink = if item.enabled { c.text_base } else { muted_ink };

    let picker_spec = DelayPickerSpec::new(ctx.state, item, shared_peers);
    let picker = stage_delay_picker(look, &picker_spec, menu_layer);
    let view = StageRowView {
        item,
        picker,
        row_ink,
        muted_ink,
    };

    if ctx.tight {
        return stage_row_compact(look, view);
    }
    stage_row_desktop(look, view)
}

fn stage_row_desktop(look: &KylverLook, view: StageRowView) -> El {
    let item = view.item;
    let lead = row()
        .grow(1.0)
        .shrink()
        .min_w(240.0)
        .gap(14.0)
        .items_center()
        .child(view.picker)
        .child(
            row()
                .key(format!("settings-stage-icon-{}", item.stage.key()))
                .w(STAGE_ICON_SLOT)
                .center()
                .child(look.icon_el(stage_icon(item.stage), 16.0, view.row_ink)),
        )
        .child(
            text(item.stage.title())
                .key(format!("settings-row-title-{}", item.stage.key()))
                .font(row_title_font(look))
                .color(view.row_ink)
                .shrink()
                .min_w(0.0)
                .truncate(),
        );

    row()
        .key(format!("settings-row-{}", item.stage.key()))
        .w_full()
        .min_w(0.0)
        .min_h(STAGE_ROW_MIN_H)
        .px(18.0)
        .py(12.0)
        .flex_wrap()
        .gaps(10.0, 16.0)
        .items_center()
        .child(lead)
        .child(stage_trailing(look, item, view.muted_ink))
}

fn stage_row_compact(look: &KylverLook, view: StageRowView) -> El {
    let item = view.item;
    let stage = item.stage;
    let toggle = switch_control(
        look,
        format!("settings-switch-{}", stage.key()),
        stage.title(),
        item.enabled,
        false,
        move |s, on, _| s.set_idle_stage_enabled(stage, on),
    );
    let top_row = row()
        .w_full()
        .min_w(0.0)
        .gap(14.0)
        .items_center()
        .child(
            row()
                .key(format!("settings-stage-icon-{}", stage.key()))
                .w(STAGE_ICON_SLOT)
                .center()
                .child(look.icon_el(stage_icon(stage), 16.0, view.row_ink)),
        )
        .child(
            text(stage.title())
                .key(format!("settings-row-title-{}", stage.key()))
                .font(row_title_font(look))
                .color(view.row_ink)
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .wrap(),
        )
        .child(toggle);

    let mut bottom_row = row()
        .w_full()
        .min_w(0.0)
        .pl(STAGE_ICON_SLOT + 14.0)
        .flex_wrap()
        .gaps(6.0, 12.0)
        .items_center()
        .child(view.picker);
    if !item.enabled {
        bottom_row = bottom_row.child(disabled_note(look, stage, view.muted_ink));
    }

    col()
        .key(format!("settings-row-{}", stage.key()))
        .w_full()
        .min_w(0.0)
        .min_h(STAGE_ROW_MIN_H)
        .px(18.0)
        .py(12.0)
        .gap(10.0)
        .child(top_row)
        .child(bottom_row)
}

fn disabled_note(look: &KylverLook, stage: IdleStage, muted_ink: Color) -> El {
    text("Disabled \u{00B7} delay saved")
        .key(format!("{}-disabled-note", stage.key()))
        .font(row_desc_font(look))
        .color(muted_ink)
}

fn stage_trailing(look: &KylverLook, item: IdleStageItem, muted_ink: Color) -> El {
    let stage = item.stage;
    let toggle = switch_control(
        look,
        format!("settings-switch-{}", stage.key()),
        stage.title(),
        item.enabled,
        false,
        move |s, on, _| s.set_idle_stage_enabled(stage, on),
    );
    let mut trailing = row().gap(14.0).items_center();
    if !item.enabled {
        trailing = trailing.child(disabled_note(look, stage, muted_ink));
    }
    trailing.child(toggle)
}

fn ordering_warning_row(look: &KylverLook, warnings: &[String]) -> El {
    let c = &look.kit.c;
    let warn_ink = readable_status_ink(look, card_surface(look), c.warning.fg);
    row()
        .key("power-idle-order-warning")
        .w_full()
        .px(18.0)
        .py(10.0)
        .gap(8.0)
        .items_center()
        .fill(c.warning.bg)
        .child(look.icon_el(IconName::Warning, 14.0, warn_ink))
        .child(
            text(warnings.join(" "))
                .font(row_desc_font(look))
                .color(warn_ink)
                .wrap()
                .grow(1.0)
                .min_w(0.0),
        )
}

#[cfg(test)]
mod tests {
    use kylver_services::IdleConfig;

    use super::super::delay_picker::delay_accessibility_description;
    use super::*;

    #[test]
    fn delay_accessibility_names_last_input_and_shared_peers() {
        let shared = IdleStageItem {
            stage: IdleStage::Dpms,
            enabled: true,
            active_secs: 300,
            display_secs: 300,
        };
        let desc = delay_accessibility_description(shared, &["Lock screen"]);
        assert!(desc.contains("5 min after the last keyboard or pointer input"));
        assert!(desc.contains("same time as Lock screen"));

        let disabled = IdleStageItem {
            stage: IdleStage::Suspend,
            enabled: false,
            active_secs: 0,
            display_secs: 900,
        };
        let disabled_desc = delay_accessibility_description(disabled, &[]);
        assert!(disabled_desc.contains("Disabled. Saved delay: 15 min"));
        assert!(disabled_desc.contains("last keyboard or pointer input"));

        let ordered = IdleConfig {
            screensaver_secs: 150,
            dpms_secs: 300,
            lock_secs: 300,
            suspend_secs: 0,
            ..IdleConfig::default()
        };
        assert!(idle_pipeline_ordering_warnings(&ordered).is_empty());
    }
}
