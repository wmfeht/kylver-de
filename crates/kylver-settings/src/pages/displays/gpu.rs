// SPDX-License-Identifier: MIT

use std::borrow::Cow;
use std::rc::Rc;

use kylver_kit::{IconName, KylverLook};
use kylver_protocol::ipc::{GpuDeviceClass, GpuRole, GpuSummary};
use kylver_tokens::{DEFAULT_PRIMARY_GPU, GpuConfig, SecondaryCopyMode};
use rune::{Color, El, Tx, col, row, text};

use super::SectionContext;
use crate::controls::{
    BadgeTone, ChoiceOption, ChoiceSpec, OwnedSegmentChoice, PickHandler, badge_pill, card_surface,
    choice_menu, group_card, option_row, readable_accent_ink, readable_body_ink, row_desc_font,
    row_title_font, segmented_toggles_owned, switch_row,
};
use crate::search::{SearchMeta, SearchQuery};
use crate::search_results::{HitSpec, SearchResult};
use crate::state::{SettingsPage, SettingsState};

const PRIMARY_GPU_META: SearchMeta = SearchMeta::new(
    "displays-gpu-primary",
    "Primary compositing GPU",
    "GPU used for desktop compositing. Changes take effect on next compositor restart.",
    "gpu graphics multi-gpu optimus hybrid discrete integrated primary render card pci bus restart",
);

const SECONDARY_MODE_META: SearchMeta = SearchMeta::new(
    "displays-gpu-secondary-mode",
    "Secondary presentation mode",
    "Cross-GPU copy path for monitors wired to a secondary GPU.",
    "gpu graphics multi-gpu secondary presentation zero-copy gpu-blit cpu copy mode optimus",
);

const ALLOW_DORMANT_META: SearchMeta = SearchMeta::new(
    "displays-gpu-allow-dormant",
    "Allow dormant secondary GPUs",
    "Keep idle secondary GPUs closed with zero open handles so PCIe RTD3 (D3cold) saves power.",
    "gpu graphics multi-gpu dormant rtd3 d3cold power suspend battery optimus",
);

const GPU_STATUS_META: SearchMeta = SearchMeta::new(
    "displays-gpu-status",
    "Detected GPUs",
    "Active roles, presentation tiers, explicit sync, and connected outputs per GPU.",
    "gpu graphics multi-gpu topology status driver tier explicit sync card render pci",
);

#[must_use]
pub(super) fn is_visible(state: &SettingsState) -> bool {
    state.displays.gpus.len() > 1
}

#[must_use]
pub(super) fn matches_query(state: &SettingsState, query: &SearchQuery) -> bool {
    if !is_visible(state) || query.is_empty() {
        return false;
    }
    let gpu_text = gpu_search_haystacks(&state.displays.gpus);
    let gpu_refs: Vec<&str> = gpu_text.iter().map(String::as_str).collect();
    PRIMARY_GPU_META.matches_with(query, &gpu_refs)
        || SECONDARY_MODE_META.matches(query)
        || ALLOW_DORMANT_META.matches(query)
        || GPU_STATUS_META.matches_with(query, &gpu_refs)
}

fn gpu_search_hit(meta: SearchMeta, focus_key: String, current_value: String) -> SearchResult {
    SearchResult::from_spec(HitSpec {
        id: meta.id.to_owned(),
        page: SettingsPage::Displays,
        destination: "Displays".into(),
        title: meta.label.to_owned(),
        current_value,
        scroll_key: "settings-page-body-displays".to_owned(),
        focus_key,
    })
}

fn status_search_hit(
    gpus: &[GpuSummary],
    gpu_text: &[String],
    gpu_refs: &[&str],
    query: &SearchQuery,
) -> Option<SearchResult> {
    if !GPU_STATUS_META.matches_with(query, gpu_refs) {
        return None;
    }
    let matched_gpu = gpus
        .iter()
        .zip(gpu_text)
        .find(|(_, text)| query.matches_text(text))
        .map(|(gpu, _)| gpu)
        .or_else(|| gpus.first())?;
    Some(gpu_search_hit(
        GPU_STATUS_META,
        format!("displays-gpu-row-{}", matched_gpu.config_identifier()),
        matched_gpu.display_label(),
    ))
}

#[must_use]
pub(super) fn search_hits(state: &SettingsState, query: &SearchQuery) -> Vec<SearchResult> {
    if !is_visible(state) || query.is_empty() {
        return Vec::new();
    }
    let gpus = &state.displays.gpus;
    let config = &state.displays.gpu_config;
    let gpu_text = gpu_search_haystacks(gpus);
    let gpu_refs: Vec<&str> = gpu_text.iter().map(String::as_str).collect();
    let mut hits = Vec::new();
    if PRIMARY_GPU_META.matches_with(query, &gpu_refs) {
        hits.push(gpu_search_hit(
            PRIMARY_GPU_META,
            "settings-choice-displays-gpu-primary-toggle".to_owned(),
            primary_current_label(config, gpus),
        ));
    }
    if SECONDARY_MODE_META.matches(query) {
        hits.push(gpu_search_hit(
            SECONDARY_MODE_META,
            "displays-gpu-secondary-mode-0".to_owned(),
            config.secondary_copy_mode.as_str().to_owned(),
        ));
    }
    if ALLOW_DORMANT_META.matches(query) {
        let value = if config.allow_dormant_secondary {
            "On"
        } else {
            "Off"
        };
        hits.push(gpu_search_hit(
            ALLOW_DORMANT_META,
            "settings-switch-displays-gpu-allow-dormant".to_owned(),
            value.to_owned(),
        ));
    }
    if let Some(status_hit) = status_search_hit(gpus, &gpu_text, &gpu_refs, query) {
        hits.push(status_hit);
    }
    hits
}

fn gpu_search_haystacks(gpus: &[GpuSummary]) -> Vec<String> {
    gpus.iter().map(gpu_search_haystack).collect()
}

fn gpu_search_haystack(gpu: &GpuSummary) -> String {
    format!(
        "{} {} {} {} {}",
        gpu.display_label(),
        gpu.card_path,
        gpu.driver,
        gpu.role.label(),
        gpu.connected_outputs.join(" "),
    )
}

fn is_auto_selector(selector: &str) -> bool {
    let trimmed = selector.trim();
    trimmed.is_empty() || trimmed.eq_ignore_ascii_case(DEFAULT_PRIMARY_GPU)
}

fn is_legacy_integrated_driver(gpu: &GpuSummary) -> bool {
    !gpu.is_nvidia()
        && (gpu.driver.eq_ignore_ascii_case("i915")
            || gpu.driver.eq_ignore_ascii_case("xe")
            || gpu.driver.eq_ignore_ascii_case("amdgpu"))
}

fn matches_role_alias(gpu: &GpuSummary, selector: &str) -> Option<bool> {
    let want_igpu = selector.eq_ignore_ascii_case("igpu");
    let want_dgpu = selector.eq_ignore_ascii_case("dgpu");
    if !want_igpu && !want_dgpu {
        return None;
    }
    Some(match (want_igpu, gpu.device_class) {
        (true, GpuDeviceClass::Integrated) | (false, GpuDeviceClass::Discrete) => true,
        (true, GpuDeviceClass::Unknown) => is_legacy_integrated_driver(gpu),
        (false, GpuDeviceClass::Unknown) => gpu.is_nvidia(),
        _ => false,
    })
}

fn matches_pci_or_card(gpu: &GpuSummary, selector: &str) -> bool {
    if gpu.card_path.eq_ignore_ascii_case(selector) {
        return true;
    }
    gpu.pci_bus_id
        .as_deref()
        .is_some_and(|bus| bus.eq_ignore_ascii_case(selector) || selector.contains(bus))
}

fn gpu_matches_selector(gpu: &GpuSummary, selector: &str) -> bool {
    let trimmed = selector.trim();
    if is_auto_selector(trimmed) {
        return true;
    }
    matches_role_alias(gpu, trimmed).unwrap_or_else(|| matches_pci_or_card(gpu, trimmed))
}

#[must_use]
pub(super) fn primary_change_requires_restart(config: &GpuConfig, gpus: &[GpuSummary]) -> bool {
    if is_auto_selector(&config.primary) {
        return false;
    }
    gpus.iter()
        .find(|gpu| gpu.role == GpuRole::PrimaryRender)
        .is_some_and(|live| !gpu_matches_selector(live, &config.primary))
}

fn auto_primary_label(gpus: &[GpuSummary]) -> String {
    gpus.iter()
        .find(|g| g.role == GpuRole::PrimaryRender)
        .map_or_else(
            || "Auto".to_owned(),
            |primary| format!("Auto \u{00B7} {}", primary.display_label()),
        )
}

fn matched_primary_label(gpu: &GpuSummary) -> String {
    let suffix = if gpu.role == GpuRole::PrimaryRender {
        " \u{00B7} Active"
    } else {
        ""
    };
    format!("{}{suffix}", gpu.display_label())
}

fn primary_current_label(config: &GpuConfig, gpus: &[GpuSummary]) -> String {
    if is_auto_selector(&config.primary) {
        return auto_primary_label(gpus);
    }
    let selector = config.primary.trim();
    gpus.iter()
        .find(|g| gpu_matches_selector(g, selector))
        .map_or_else(|| selector.to_owned(), matched_primary_label)
}

#[derive(Clone, Copy)]
struct GpuRowFilter<'a> {
    show_all: bool,
    gpu_refs: &'a [&'a str],
}

pub(super) fn section(ctx: &SectionContext<'_>, menu_layer: &mut Vec<El>) -> Option<El> {
    if !is_visible(ctx.state) {
        return None;
    }
    let look = &ctx.state.look;
    let config = &ctx.state.displays.gpu_config;
    let gpus = &ctx.state.displays.gpus;
    let gpu_text = gpu_search_haystacks(gpus);
    let gpu_refs: Vec<&str> = gpu_text.iter().map(String::as_str).collect();
    let filter = GpuRowFilter {
        show_all: ctx.query.is_empty() || ctx.output_hit,
        gpu_refs: &gpu_refs,
    };
    let mut rows: Vec<Option<El>> = Vec::new();

    if primary_change_requires_restart(config, gpus) {
        rows.push(Some(restart_notice_row(look)));
    }
    push_control_rows(ctx, filter, menu_layer, &mut rows);
    push_status_rows(ctx, filter, &mut rows);

    let card = group_card(look, rows)?;
    Some(card.key("displays-gpu-section"))
}

fn push_control_rows(
    ctx: &SectionContext<'_>,
    filter: GpuRowFilter<'_>,
    menu_layer: &mut Vec<El>,
    rows: &mut Vec<Option<El>>,
) {
    let look = &ctx.state.look;
    let config = &ctx.state.displays.gpu_config;
    ctx.push_if(
        rows,
        filter.show_all || PRIMARY_GPU_META.matches_with(ctx.query, filter.gpu_refs),
        || primary_gpu_row(ctx, menu_layer),
    );
    ctx.push_if(
        rows,
        filter.show_all || SECONDARY_MODE_META.matches(ctx.query),
        || secondary_mode_row(look, config),
    );
    ctx.push_if(
        rows,
        filter.show_all || ALLOW_DORMANT_META.matches(ctx.query),
        || allow_dormant_row(look, config),
    );
}

fn push_status_rows(
    ctx: &SectionContext<'_>,
    filter: GpuRowFilter<'_>,
    rows: &mut Vec<Option<El>>,
) {
    let show_status = filter.show_all || GPU_STATUS_META.matches_with(ctx.query, filter.gpu_refs);
    if !show_status {
        return;
    }
    rows.extend(
        ctx.state
            .displays
            .gpus
            .iter()
            .map(|gpu| Some(gpu_status_row(&ctx.state.look, gpu))),
    );
}

fn restart_notice_row(look: &KylverLook) -> El {
    let accent = readable_accent_ink(
        look,
        look.kit.c.bg_base,
        look.kit.c.surface_raised,
        look.kit.c.icon_accent,
    );
    let notice =
        "Takes effect on next compositor restart. Select Automatic to recover default selection.";
    row()
        .key("displays-gpu-restart-notice")
        .label(notice)
        .w_full()
        .px(18.0)
        .py(10.0)
        .gap(8.0)
        .items_center()
        .child(look.icon_el(IconName::Info, 14.0, accent))
        .child(
            text(notice)
                .font(row_desc_font(look))
                .color(accent)
                .grow(1.0),
        )
}

fn primary_gpu_row(ctx: &SectionContext<'_>, menu_layer: &mut Vec<El>) -> El {
    let state = ctx.state;
    let look = &state.look;
    let config = &state.displays.gpu_config;
    let gpus = &state.displays.gpus;
    let is_auto = is_auto_selector(&config.primary);
    let mut options = Vec::with_capacity(gpus.len() + 1);
    options.push(auto_gpu_option(is_auto));
    options.extend(
        gpus.iter()
            .filter(|g| g.has_render_node())
            .map(|gpu| concrete_gpu_option(gpu, config, is_auto)),
    );

    let picker = choice_menu(
        state,
        look,
        ChoiceSpec {
            id: Cow::Borrowed("displays-gpu-primary"),
            title: Cow::Borrowed("Primary compositing GPU"),
            current: primary_current_label(config, gpus),
            disabled: false,
            options,
        },
        menu_layer,
    );
    option_row(look, PRIMARY_GPU_META.row_spec(), picker)
}

fn auto_gpu_option(selected: bool) -> ChoiceOption {
    ChoiceOption::new(
        "Automatic (recommended)",
        selected,
        |s: &mut SettingsState, _: &mut Tx| {
            let mut next = s.displays.gpu_config.clone();
            next.primary = DEFAULT_PRIMARY_GPU.to_owned();
            s.set_gpu_config(next);
        },
    )
}

fn concrete_gpu_option(gpu: &GpuSummary, config: &GpuConfig, is_auto: bool) -> ChoiceOption {
    let value = gpu.config_identifier();
    let selected = !is_auto && gpu_matches_selector(gpu, &config.primary);
    ChoiceOption::new(
        matched_primary_label(gpu),
        selected,
        move |s: &mut SettingsState, _: &mut Tx| {
            let mut next = s.displays.gpu_config.clone();
            next.primary = value.clone();
            s.set_gpu_config(next);
        },
    )
}

fn secondary_mode_row(look: &KylverLook, config: &GpuConfig) -> El {
    let modes = [
        (SecondaryCopyMode::Auto, "Auto"),
        (SecondaryCopyMode::ZeroCopy, "Zero-copy"),
        (SecondaryCopyMode::GpuBlit, "GPU blit"),
        (SecondaryCopyMode::Cpu, "CPU"),
    ];
    let choices: Vec<OwnedSegmentChoice> = modes
        .into_iter()
        .map(|(mode, label)| {
            (
                label.to_owned(),
                config.secondary_copy_mode == mode,
                Rc::new(move |s: &mut SettingsState, _: &mut Tx| {
                    let mut next = s.displays.gpu_config.clone();
                    next.secondary_copy_mode = mode;
                    s.set_gpu_config(next);
                }) as PickHandler,
            )
        })
        .collect();
    option_row(
        look,
        SECONDARY_MODE_META.row_spec(),
        segmented_toggles_owned(look, "displays-gpu-secondary-mode", choices),
    )
}

fn allow_dormant_row(look: &KylverLook, config: &GpuConfig) -> El {
    switch_row(
        look,
        ALLOW_DORMANT_META.row_spec(),
        config.allow_dormant_secondary,
        |s, on, _| {
            let mut next = s.displays.gpu_config.clone();
            next.allow_dormant_secondary = on;
            s.set_gpu_config(next);
        },
    )
}

fn gpu_status_row(look: &KylverLook, gpu: &GpuSummary) -> El {
    let mut details = Vec::new();
    let driver = gpu.driver.trim();
    if !driver.is_empty() {
        details.push(driver.to_owned());
    }
    if let Some(tier) = gpu
        .presentation_tier
        .as_deref()
        .filter(|t| !t.trim().is_empty())
    {
        details.push(format!("Tier: {tier}"));
    }
    details.push(if gpu.explicit_sync {
        "Explicit sync".to_owned()
    } else {
        "No explicit sync".to_owned()
    });
    if !gpu.connected_outputs.is_empty() {
        details.push(gpu.connected_outputs.join(", "));
    }
    let tone = match gpu.role {
        GpuRole::PrimaryRender => BadgeTone::Accent,
        GpuRole::SecondaryDisplay | GpuRole::Dormant => BadgeTone::Muted,
    };
    let desc_ink = readable_body_ink(
        look,
        card_surface(look),
        Color::TRANSPARENT,
        look.kit.c.text_base,
    );
    let title = gpu.display_label();
    let summary = details.join(" \u{00B7} ");
    row()
        .key(format!("displays-gpu-row-{}", gpu.config_identifier()))
        .label(format!(
            "{title} \u{00B7} {} \u{00B7} {summary}",
            gpu.role.label()
        ))
        .w_full()
        .px(18.0)
        .py(10.0)
        .gap(12.0)
        .items_center()
        .child(
            col()
                .grow(1.0)
                .gap(2.0)
                .child(
                    text(title)
                        .font(row_title_font(look))
                        .color(look.kit.c.text_strong),
                )
                .child(text(summary).font(row_desc_font(look)).color(desc_ink)),
        )
        .child(badge_pill(look, gpu.role.label(), tone))
}
