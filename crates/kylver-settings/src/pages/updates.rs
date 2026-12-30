// SPDX-License-Identifier: MIT

use std::borrow::Cow;
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

use kylver_kit::{IconName, KylverLook, bounded_scroll_with_bar};
use kylver_tokens::{AvailableReleaseInfo, Channel, UpdateCheckStatus};
use rune::{Color, El, ScrollSpec, col, row, text};

use crate::controls::{
    ActionButton, BadgeTone, RowSpec, SegmentChoice, action_button, badge_pill,
    badge_pill_on_backdrop, card_surface, composite_srgb_over, control_border,
    control_border_on_surface, group_card, mono_font, option_row, readable_body_ink, row_desc_font,
    row_title_font, section_heading, segmented_toggles, settings_bar_look, switch_row,
};
use crate::search::{SearchMeta, SearchQuery};
use crate::search_results::{HitSpec, ParentDependency, SearchResult, on_off};
use crate::state::{SettingsPage, SettingsState};

const UPDATES_STATUS_META: SearchMeta = SearchMeta::new(
    "updates-status",
    "Kylver version",
    "Check for new Kylver releases and review available updates.",
    "updates upgrade version check now release notes github current",
);

const UPDATES_SOURCE_META: SearchMeta = SearchMeta::new(
    "updates-install-source",
    "Install source",
    "Detected installation method and upgrade command.",
    "updates install source package manager pacman omarchy nix rpm dpkg script command",
);

const UPDATES_AUTO_CHECK_META: SearchMeta = SearchMeta::new(
    "updates-auto-check",
    "Check for updates automatically",
    "Off by default. When enabled, checks once a day over HTTPS after startup.",
    "updates automatic background check opt-in network schedule",
);

const UPDATES_NOTIFY_META: SearchMeta = SearchMeta::new(
    "updates-notify",
    "Show update notifications",
    "Send a desktop notification when a new release is found during automatic checks.",
    "updates notifications toast alert desktop",
);

const UPDATES_INDICATOR_META: SearchMeta = SearchMeta::new(
    "updates-indicator",
    "Show update indicator in shell",
    "Show a subtle indicator in the Start Menu when an update or restart is pending.",
    "updates indicator badge start menu launcher shell dot",
);

const UPDATES_CHANNEL_META: SearchMeta = SearchMeta::new(
    "updates-channel",
    "Release channel",
    "Choose which release stream to track: Stable, Preview, or Nightly.",
    "updates release channel stable preview nightly alpha beta rc",
);

#[must_use]
pub fn matches_query(state: &SettingsState, query: &SearchQuery) -> bool {
    if !kylver_tokens::updates::updater_enabled() {
        return false;
    }
    if query.is_empty() {
        return true;
    }
    let source_name = state.updates.install_source.display_name();
    let metas = [
        UPDATES_STATUS_META,
        UPDATES_SOURCE_META,
        UPDATES_AUTO_CHECK_META,
        UPDATES_NOTIFY_META,
        UPDATES_INDICATOR_META,
        UPDATES_CHANNEL_META,
    ];
    metas.iter().any(|meta| meta.matches(query))
        || UPDATES_SOURCE_META.matches_with(query, &[&source_name])
}

#[must_use]
pub fn search_hits(state: &SettingsState, query: &SearchQuery) -> Vec<SearchResult> {
    if !kylver_tokens::updates::updater_enabled() || query.is_empty() {
        return Vec::new();
    }
    let cfg = state.shell_config.updates;
    let source_name = state.updates.install_source.display_name();
    let mut hits = Vec::new();
    if UPDATES_STATUS_META.matches(query) {
        hits.push(SearchResult::from_spec(HitSpec {
            id: UPDATES_STATUS_META.id.to_owned(),
            page: SettingsPage::Updates,
            destination: Cow::Borrowed("Updates \u{00B7} Status"),
            title: UPDATES_STATUS_META.label.to_owned(),
            current_value: format!("v{}", state.updates.build_info.version),
            scroll_key: format!("settings-row-{}", UPDATES_STATUS_META.id),
            focus_key: "updates-check-now-btn".to_owned(),
        }));
    }
    if UPDATES_SOURCE_META.matches_with(query, &[&source_name]) {
        let focus_key = if state.updates.install_source.update_command().is_some() {
            "updates-run-terminal-btn".to_owned()
        } else {
            String::new()
        };
        hits.push(SearchResult::from_spec(HitSpec {
            id: UPDATES_SOURCE_META.id.to_owned(),
            page: SettingsPage::Updates,
            destination: Cow::Borrowed("Updates \u{00B7} Status"),
            title: UPDATES_SOURCE_META.label.to_owned(),
            current_value: source_name,
            scroll_key: format!("settings-row-{}", UPDATES_SOURCE_META.id),
            focus_key,
        }));
    }
    if UPDATES_AUTO_CHECK_META.matches(query) {
        hits.push(SearchResult::from_spec(HitSpec {
            id: UPDATES_AUTO_CHECK_META.id.to_owned(),
            page: SettingsPage::Updates,
            destination: Cow::Borrowed("Updates \u{00B7} Preferences"),
            title: UPDATES_AUTO_CHECK_META.label.to_owned(),
            current_value: on_off(cfg.auto_check).to_owned(),
            scroll_key: format!("settings-row-{}", UPDATES_AUTO_CHECK_META.id),
            focus_key: format!("settings-switch-{}", UPDATES_AUTO_CHECK_META.id),
        }));
    }
    if UPDATES_NOTIFY_META.matches(query) {
        let mut hit = SearchResult::from_spec(HitSpec {
            id: UPDATES_NOTIFY_META.id.to_owned(),
            page: SettingsPage::Updates,
            destination: Cow::Borrowed("Updates \u{00B7} Preferences"),
            title: UPDATES_NOTIFY_META.label.to_owned(),
            current_value: on_off(cfg.notify).to_owned(),
            scroll_key: format!("settings-row-{}", UPDATES_NOTIFY_META.id),
            focus_key: format!("settings-switch-{}", UPDATES_NOTIFY_META.id),
        });
        if !cfg.auto_check {
            hit = hit.with_parent(ParentDependency {
                label: UPDATES_AUTO_CHECK_META.label,
                satisfied: false,
                state_label: Cow::Borrowed("Off"),
                reason: Cow::Borrowed("Enable automatic checks to receive update notifications."),
                scroll_key: format!("settings-row-{}", UPDATES_AUTO_CHECK_META.id),
                focus_key: format!("settings-switch-{}", UPDATES_AUTO_CHECK_META.id),
            });
        }
        hits.push(hit);
    }
    if UPDATES_INDICATOR_META.matches(query) {
        hits.push(SearchResult::from_spec(HitSpec {
            id: UPDATES_INDICATOR_META.id.to_owned(),
            page: SettingsPage::Updates,
            destination: Cow::Borrowed("Updates \u{00B7} Preferences"),
            title: UPDATES_INDICATOR_META.label.to_owned(),
            current_value: on_off(cfg.show_indicator).to_owned(),
            scroll_key: format!("settings-row-{}", UPDATES_INDICATOR_META.id),
            focus_key: format!("settings-switch-{}", UPDATES_INDICATOR_META.id),
        }));
    }
    if UPDATES_CHANNEL_META.matches(query) {
        let selectable = state.updates.install_source.allows_channel_selection();
        let mut hit = SearchResult::from_spec(HitSpec {
            id: UPDATES_CHANNEL_META.id.to_owned(),
            page: SettingsPage::Updates,
            destination: Cow::Borrowed("Updates \u{00B7} Preferences"),
            title: UPDATES_CHANNEL_META.label.to_owned(),
            current_value: state.updates.effective_channel.display_label().to_owned(),
            scroll_key: format!("settings-row-{}", UPDATES_CHANNEL_META.id),
            focus_key: if selectable {
                "updates-channel-0".to_owned()
            } else {
                String::new()
            },
        });
        if !selectable {
            let reason = if state.updates.install_source.pinned_channel().is_some() {
                Cow::Borrowed("Release channel is pinned by your package source.")
            } else {
                Cow::Owned(format!(
                    "Release channel selection is not available for {} installations.",
                    state.updates.install_source.display_name()
                ))
            };
            hit = hit.with_unavailable(reason);
        }
        hits.push(hit);
    }
    hits
}

#[must_use]
pub fn build(state: &SettingsState) -> Vec<El> {
    let look = &state.look;
    if !kylver_tokens::updates::updater_enabled() {
        return vec![disabled_build_card(look)];
    }

    let query = SearchQuery::parse(&state.search_query.text);
    let mut out = Vec::new();
    let mut first = true;

    if let Some(card) = status_section(state, look, &query) {
        out.push(section_heading(look, "STATUS", first));
        first = false;
        out.push(card);
    }

    if let Some(card) = preferences_section(state, look, &query) {
        out.push(section_heading(look, "PREFERENCES", first));
        first = false;
        out.push(card);
    }

    if let Some(card) = release_notes_section(state, look, &query) {
        out.push(section_heading(look, "RELEASE NOTES", first));
        out.push(card);
    }

    out
}

fn disabled_build_card(look: &KylverLook) -> El {
    let row_el = option_row(
        look,
        RowSpec::new(
            "updates-disabled-build",
            "Updates disabled in this build",
            "This Kylver build was compiled with KYLVER_UPDATER=disabled.",
        ),
        badge_pill(look, "Disabled", BadgeTone::Muted),
    );
    group_card(look, vec![Some(row_el)]).unwrap_or_else(col)
}

#[derive(Clone, Copy)]
enum StatusPrimaryCta {
    RestartShell,
    RunInTerminal,
    CheckNow,
}

fn status_primary_cta(state: &SettingsState) -> StatusPrimaryCta {
    if state.updates.binary_replaced_on_disk {
        StatusPrimaryCta::RestartShell
    } else if state.updates.has_visible_update()
        && state.updates.install_source.update_command().is_some()
    {
        StatusPrimaryCta::RunInTerminal
    } else {
        StatusPrimaryCta::CheckNow
    }
}

fn status_section(state: &SettingsState, look: &KylverLook, query: &SearchQuery) -> Option<El> {
    let primary = status_primary_cta(state);
    let mut rows = Vec::new();
    if state.updates.binary_replaced_on_disk
        && (query.is_empty() || UPDATES_STATUS_META.matches(query))
    {
        rows.push(Some(restart_required_row(state, look)));
    }
    if UPDATES_STATUS_META.matches(query) {
        rows.push(Some(version_status_row(
            state,
            look,
            matches!(primary, StatusPrimaryCta::CheckNow),
        )));
    }
    let source_name = state.updates.install_source.display_name();
    if UPDATES_SOURCE_META.matches_with(query, &[&source_name]) {
        rows.push(Some(install_source_row(
            state,
            look,
            matches!(primary, StatusPrimaryCta::RunInTerminal),
        )));
    }
    group_card(look, rows)
}

fn restart_required_row(state: &SettingsState, look: &KylverLook) -> El {
    let c = &look.kit.c;
    let backdrop = card_surface(look);
    let row_fill = look
        .kit
        .alpha(c.warning.fg, if look.kit.dark { 0.14 } else { 0.10 });
    let title_ink = readable_body_ink(look, backdrop, row_fill, c.text_base);
    let desc_ink = readable_body_ink(look, backdrop, row_fill, c.text_muted);

    let restart_btn = ActionButton::new("updates-restart-shell-btn".to_owned(), "Restart shell")
        .icon(IconName::Refresh)
        .accent()
        .backdrop(row_fill)
        .build(look, |s, _| s.restart_shell_for_update());

    row()
        .key("settings-row-updates-restart")
        .w_full()
        .min_w(0.0)
        .px(18.0)
        .py(15.0)
        .flex_wrap()
        .gaps(10.0, look.space.lg)
        .items_center()
        .fill(row_fill)
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(220.0)
                .gap(4.0)
                .child(
                    row()
                        .w_full()
                        .min_w(0.0)
                        .gap(8.0)
                        .flex_wrap()
                        .items_center()
                        .child(badge_pill_on_backdrop(
                            look,
                            "Restart required",
                            BadgeTone::Warning,
                            row_fill,
                        ))
                        .child(
                            text("Kylver was updated on disk")
                                .font(row_title_font(look))
                                .color(title_ink)
                                .wrap(),
                        ),
                )
                .child(
                    text(format!(
                        "Currently running v{}. Restart kylver-shell or log out and back in to use the new compositor.",
                        state.updates.build_info.version
                    ))
                    .font(row_desc_font(look))
                    .color(desc_ink)
                    .wrap(),
                ),
        )
        .child(restart_btn)
}

fn version_status_row(state: &SettingsState, look: &KylverLook, check_is_primary: bool) -> El {
    let c = &look.kit.c;
    let backdrop = card_surface(look);
    let row_key = format!("settings-row-{}", UPDATES_STATUS_META.id);
    let revealed = state.is_row_revealed(&row_key);
    let row_fill = if revealed {
        look.kit.alpha(c.bg_accent, 0.14)
    } else {
        Color::TRANSPARENT
    };
    let title_ink = readable_body_ink(look, backdrop, row_fill, c.text_base);
    let desc_ink = readable_body_ink(look, backdrop, row_fill, c.text_muted);
    let snap = &state.updates;
    let checking =
        state.is_checking_for_updates() || matches!(snap.status, UpdateCheckStatus::Checking);

    let (badge_label, badge_tone, detail) = status_presentation(state);
    let version_label = match snap.build_info.short_commit() {
        Some(commit) => format!("v{} ({commit})", snap.build_info.version),
        None => format!("v{}", snap.build_info.version),
    };

    let mut actions = row().gap(8.0).flex_wrap().items_center();

    if let UpdateCheckStatus::Available { release } = &snap.status {
        let is_skipped = snap.skipped_tag.as_deref() == Some(release.tag.as_str());
        if is_skipped {
            actions = actions.child(
                ActionButton::new("updates-clear-skip-btn".to_owned(), "Un-skip")
                    .disabled(checking)
                    .backdrop(row_fill)
                    .build(look, |s, _| s.clear_skipped_update()),
            );
        } else {
            let tag = release.tag.clone();
            actions = actions.child(
                ActionButton::new("updates-skip-version-btn".to_owned(), "Skip version")
                    .disabled(checking)
                    .backdrop(row_fill)
                    .build(look, move |s, _| s.skip_available_update(&tag)),
            );
        }
        if !release.url.trim().is_empty() {
            let url = release.url.clone();
            actions = actions.child(
                ActionButton::new("updates-open-release-btn".to_owned(), "Open on GitHub")
                    .icon(IconName::ExternalLink)
                    .backdrop(row_fill)
                    .build(look, move |s, _| s.open_update_release_url(&url)),
            );
        }
    }

    let check_label = if checking {
        "Checking\u{2026}"
    } else if matches!(snap.status, UpdateCheckStatus::Failed { .. }) {
        "Retry"
    } else {
        "Check now"
    };
    let mut check_btn = ActionButton::new("updates-check-now-btn".to_owned(), check_label)
        .icon(IconName::Refresh)
        .disabled(checking)
        .backdrop(row_fill);
    if check_is_primary && !checking {
        check_btn = check_btn.accent();
    }
    actions = actions.child(check_btn.build(look, |s, _| s.check_for_updates_now()));

    let mut container = row()
        .key(row_key)
        .w_full()
        .min_w(0.0)
        .px(18.0)
        .py(15.0)
        .flex_wrap()
        .gaps(10.0, look.space.lg)
        .items_center()
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(220.0)
                .gap(4.0)
                .child(
                    row()
                        .gap(8.0)
                        .flex_wrap()
                        .items_center()
                        .child(
                            text(format!("Kylver {version_label}"))
                                .key("updates-current-version")
                                .font(row_title_font(look))
                                .color(title_ink),
                        )
                        .child(badge_pill_on_backdrop(
                            look,
                            badge_label,
                            badge_tone,
                            row_fill,
                        )),
                )
                .child(
                    text(detail)
                        .key("updates-status-detail")
                        .font(row_desc_font(look))
                        .color(desc_ink)
                        .wrap(),
                ),
        )
        .child(actions);

    if revealed {
        container = container.fill(row_fill);
    }
    container
}

fn status_presentation(state: &SettingsState) -> (String, BadgeTone, String) {
    let snap = &state.updates;
    let auto_check = state.shell_config.updates.auto_check;
    if state.is_checking_for_updates() {
        return (
            "Checking".to_owned(),
            BadgeTone::Muted,
            "Contacting release source\u{2026}".to_owned(),
        );
    }
    match &snap.status {
        UpdateCheckStatus::Disabled => (
            "Disabled".to_owned(),
            BadgeTone::Muted,
            "Update checks are disabled in this environment.".to_owned(),
        ),
        UpdateCheckStatus::Idle => {
            let detail = match snap.last_checked_unix_secs {
                Some(ts) => format!("Last checked {}", format_checked_time(ts)),
                None if auto_check => {
                    "Never checked yet. Click Check now to check immediately.".to_owned()
                }
                None => "Automatic checks are off \u{00B7} Never checked".to_owned(),
            };
            ("Idle".to_owned(), BadgeTone::Muted, detail)
        }
        UpdateCheckStatus::Checking => (
            "Checking".to_owned(),
            BadgeTone::Muted,
            "Contacting release source\u{2026}".to_owned(),
        ),
        UpdateCheckStatus::UpToDate => {
            let detail = match snap.last_checked_unix_secs {
                Some(ts) => format!("Last checked {}", format_checked_time(ts)),
                None => "You are running the latest available release.".to_owned(),
            };
            ("Up to date".to_owned(), BadgeTone::Success, detail)
        }
        UpdateCheckStatus::Available { release } => {
            let skipped = snap.skipped_tag.as_deref() == Some(release.tag.as_str());
            let badge = if skipped {
                format!("Skipped {}", release.tag)
            } else {
                format!("{} available", release.tag)
            };
            let tone = if skipped {
                BadgeTone::Muted
            } else {
                BadgeTone::Accent
            };
            let checked = snap
                .last_checked_unix_secs
                .map(|ts| format!(" \u{00B7} Checked {}", format_checked_time(ts)))
                .unwrap_or_default();
            let detail = format!(
                "{} release {} is ready on {}.{checked}",
                release.kind.display_label(),
                release.tag,
                snap.install_source.display_name()
            );
            (badge, tone, detail)
        }
        UpdateCheckStatus::Failed { message } => {
            let suffix = snap
                .last_succeeded_unix_secs
                .or(snap.last_checked_unix_secs)
                .map(|ts| format!(" (Last checked: {})", format_checked_time(ts)))
                .unwrap_or_default();
            (
                "Check failed".to_owned(),
                BadgeTone::Danger,
                format!("{message}{suffix}"),
            )
        }
    }
}

fn install_source_row(state: &SettingsState, look: &KylverLook, run_is_primary: bool) -> El {
    let c = &look.kit.c;
    let backdrop = card_surface(look);
    let row_key = format!("settings-row-{}", UPDATES_SOURCE_META.id);
    let revealed = state.is_row_revealed(&row_key);
    let row_fill = if revealed {
        look.kit.alpha(c.bg_accent, 0.14)
    } else {
        Color::TRANSPARENT
    };
    let title_ink = readable_body_ink(look, backdrop, row_fill, c.text_base);
    let desc_ink = readable_body_ink(look, backdrop, row_fill, c.text_muted);
    let snap = &state.updates;
    let source = &snap.install_source;
    let channel_badge = match source.pinned_channel() {
        Some(ch) => format!("Pinned: {}", ch.display_label()),
        None => format!("Channel: {}", snap.effective_channel.display_label()),
    };

    let upgrade_cmd = source.update_command();

    let mut content = col()
        .key(row_key)
        .w_full()
        .min_w(0.0)
        .px(18.0)
        .py(15.0)
        .gap(10.0)
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .gap(8.0)
                .flex_wrap()
                .items_center()
                .child(
                    text(UPDATES_SOURCE_META.label)
                        .font(row_title_font(look))
                        .color(title_ink),
                )
                .child(badge_pill_on_backdrop(
                    look,
                    source.display_name(),
                    BadgeTone::Accent,
                    row_fill,
                ))
                .child(badge_pill_on_backdrop(
                    look,
                    channel_badge,
                    BadgeTone::Muted,
                    row_fill,
                )),
        )
        .child(
            text(format!(
                "{} {}",
                source.ownership_summary(),
                source.update_instruction()
            ))
            .font(row_desc_font(look))
            .color(desc_ink)
            .wrap(),
        );

    if let Some(cmd) = upgrade_cmd {
        content = content.child(command_handoff_bar(
            state,
            look,
            cmd,
            run_is_primary,
            row_fill,
        ));
    }

    if revealed {
        content = content.fill(row_fill);
    }

    content
}

fn command_handoff_bar(
    state: &SettingsState,
    look: &KylverLook,
    cmd: String,
    run_is_primary: bool,
    row_fill: Color,
) -> El {
    let c = &look.kit.c;
    let backdrop = card_surface(look);
    let base_bg = look.transparency.opaque(c.bg_base);
    let row_surface = composite_srgb_over(row_fill, composite_srgb_over(backdrop, base_bg));
    let well_fill = base_bg;
    let cmd_ink = readable_body_ink(look, backdrop, well_fill, c.text_base);
    let copied = state.is_update_command_copied();
    let (copy_label, copy_icon) = if copied {
        ("Copied", IconName::Check)
    } else {
        ("Copy", IconName::Copy)
    };
    let copy_cmd = cmd.clone();
    let copy_btn = ActionButton::new("updates-copy-command-btn".to_owned(), copy_label)
        .a11y_label("Copy update command")
        .icon(copy_icon)
        .backdrop(well_fill)
        .build(look, move |s, _| s.copy_update_command(&copy_cmd))
        .min_w(88.0);
    let run_cmd = cmd.clone();
    let mut run_btn = ActionButton::new("updates-run-terminal-btn".to_owned(), "Run in terminal")
        .icon(IconName::Terminal)
        .backdrop(well_fill);
    if run_is_primary {
        run_btn = run_btn.accent();
    }
    let run_btn = run_btn.build(look, move |s, _| s.launch_update_command(&run_cmd));

    row()
        .key("updates-command-bar")
        .w_full()
        .min_w(0.0)
        .px(12.0)
        .py(8.0)
        .gap(10.0)
        .flex_wrap()
        .items_center()
        .radius(look.round(8.0))
        .fill(well_fill)
        .border(1.0, control_border_on_surface(look, row_surface))
        .child(
            text(cmd)
                .key("updates-upgrade-command")
                .font(mono_font(look))
                .color(cmd_ink)
                .grow(1.0)
                .shrink()
                .min_w(180.0)
                .wrap(),
        )
        .child(row().gap(6.0).items_center().child(copy_btn).child(run_btn))
}

fn preferences_section(
    state: &SettingsState,
    look: &KylverLook,
    query: &SearchQuery,
) -> Option<El> {
    let cfg = state.shell_config.updates;
    let mut rows = Vec::new();

    if UPDATES_AUTO_CHECK_META.matches(query) {
        let row_key = format!("settings-row-{}", UPDATES_AUTO_CHECK_META.id);
        rows.push(Some(switch_row(
            look,
            UPDATES_AUTO_CHECK_META
                .row_spec()
                .revealed(state.is_row_revealed(&row_key)),
            cfg.auto_check,
            |s, enabled, _| s.set_updates_auto_check(enabled),
        )));
    }

    if UPDATES_NOTIFY_META.matches(query) {
        let row_key = format!("settings-row-{}", UPDATES_NOTIFY_META.id);
        rows.push(Some(switch_row(
            look,
            UPDATES_NOTIFY_META
                .row_spec()
                .indented()
                .disabled(!cfg.auto_check)
                .revealed(state.is_row_revealed(&row_key)),
            cfg.notify,
            |s, enabled, _| s.set_updates_notify(enabled),
        )));
    }

    if UPDATES_INDICATOR_META.matches(query) {
        let row_key = format!("settings-row-{}", UPDATES_INDICATOR_META.id);
        rows.push(Some(switch_row(
            look,
            UPDATES_INDICATOR_META
                .row_spec()
                .revealed(state.is_row_revealed(&row_key)),
            cfg.show_indicator,
            |s, enabled, _| s.set_updates_show_indicator(enabled),
        )));
    }

    if UPDATES_CHANNEL_META.matches(query) {
        rows.push(Some(channel_selector_row(state, look)));
    }

    group_card(look, rows)
}

fn channel_selector_row(state: &SettingsState, look: &KylverLook) -> El {
    let source = &state.updates.install_source;
    let pinned = source.pinned_channel();
    let selectable = source.allows_channel_selection();
    let active = state.updates.effective_channel;
    let row_key = format!("settings-row-{}", UPDATES_CHANNEL_META.id);
    let description = if let Some(pinned_ch) = pinned {
        format!(
            "Pinned to {} by your {} installation.",
            pinned_ch.display_label(),
            source.display_name()
        )
    } else if !selectable {
        format!(
            "Release channel selection is not available for {} installations.",
            source.display_name()
        )
    } else {
        UPDATES_CHANNEL_META.description.to_owned()
    };

    let spec = RowSpec::new(
        UPDATES_CHANNEL_META.id,
        UPDATES_CHANNEL_META.label,
        &description,
    )
    .disabled(!selectable)
    .revealed(state.is_row_revealed(&row_key));

    let control = if !selectable {
        let badge_text = if let Some(pinned_ch) = pinned {
            format!("{} (pinned)", pinned_ch.display_label())
        } else {
            format!("{} (fixed)", active.display_label())
        };
        badge_pill(look, badge_text, BadgeTone::Muted)
    } else {
        let choices: Vec<SegmentChoice> = Channel::ALL
            .iter()
            .map(|&ch| {
                (
                    ch.display_label(),
                    active == ch,
                    Rc::new(move |s: &mut SettingsState, _: &mut rune::Tx| {
                        s.set_updates_channel(ch);
                    }) as crate::controls::PickHandler,
                )
            })
            .collect();
        segmented_toggles(look, "updates-channel", choices)
    };

    option_row(look, spec, control)
}

fn release_notes_section(
    state: &SettingsState,
    look: &KylverLook,
    query: &SearchQuery,
) -> Option<El> {
    if !query.is_empty() && !UPDATES_STATUS_META.matches(query) {
        return None;
    }
    let release = state.updates.available_release()?;
    group_card(look, vec![Some(release_notes_card(state, look, release))])
}

fn release_notes_card(
    state: &SettingsState,
    look: &KylverLook,
    release: &AvailableReleaseInfo,
) -> El {
    let c = &look.kit.c;
    let backdrop = card_surface(look);
    let title_ink = readable_body_ink(look, backdrop, Color::TRANSPARENT, c.text_base);
    let body_ink = readable_body_ink(look, backdrop, look.fill.muted, c.text_base);
    let notes_text = if release.notes.trim().is_empty() {
        "No release notes were included for this release.".to_owned()
    } else {
        release.notes.clone()
    };

    let mut header = row()
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .flex_wrap()
        .items_center()
        .child(
            text(format!("What's new in {}", release.tag))
                .font(row_title_font(look))
                .color(title_ink)
                .grow(1.0)
                .shrink()
                .min_w(160.0)
                .wrap(),
        );

    if !release.url.trim().is_empty() {
        let url = release.url.clone();
        header = header.child(action_button(
            look,
            "updates-notes-open-github-btn".to_owned(),
            "Open on GitHub",
            Some(IconName::ExternalLink),
            false,
            false,
            move |s, _| s.open_update_release_url(&url),
        ));
    }

    let notes_viewport = col()
        .key("updates-release-notes-scroll")
        .w_full()
        .min_w(0.0)
        .max_h(220.0)
        .shrink()
        .min_h(0.0)
        .px(12.0)
        .py(10.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .on_scroll_offset(state.updates_notes_bar.watch())
        .child(
            text(notes_text)
                .key("updates-release-notes-body")
                .font(row_desc_font(look))
                .color(body_ink)
                .wrap(),
        );

    let notes_scroller = bounded_scroll_with_bar::<SettingsState>(
        notes_viewport,
        &state.updates_notes_bar,
        "updates-release-notes-scrollbar",
        "updates-release-notes-scroll",
        settings_bar_look(look, 3.0, 6.0),
    );

    let notes_box = col()
        .w_full()
        .min_w(0.0)
        .radius(look.round(8.0))
        .clip_soft(look.round(8.0))
        .fill(look.fill.muted)
        .border(1.0, control_border(look))
        .child(notes_scroller);

    col()
        .key("updates-release-notes-card")
        .w_full()
        .min_w(0.0)
        .px(18.0)
        .py(15.0)
        .gap(10.0)
        .child(header)
        .child(notes_box)
}

fn format_checked_time(unix_secs: u64) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    if unix_secs == 0 || now < unix_secs {
        return "just now".to_owned();
    }
    let elapsed = now - unix_secs;
    if elapsed < 60 {
        "just now".to_owned()
    } else if elapsed < 3600 {
        let mins = elapsed / 60;
        if mins == 1 {
            "1 minute ago".to_owned()
        } else {
            format!("{mins} minutes ago")
        }
    } else if elapsed < 86_400 {
        let hours = elapsed / 3600;
        if hours == 1 {
            "1 hour ago".to_owned()
        } else {
            format!("{hours} hours ago")
        }
    } else {
        let days = elapsed / 86_400;
        if days == 1 {
            "1 day ago".to_owned()
        } else {
            format!("{days} days ago")
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use kylver_tokens::{
        AvailableReleaseInfo, BuildInfo, BuildKind, Channel, InstallSource, InstallerState,
        ManagedInstall, UpdateCheckStatus, UpdateSnapshot,
    };

    use super::*;
    use crate::host::InMemorySettingsHost;

    #[test]
    fn default_opt_in_state_renders_auto_check_off_copy() {
        let host = Arc::new(InMemorySettingsHost::new());
        let state = SettingsState::new(host, SettingsPage::Updates);
        assert!(!state.shell_config.updates.auto_check);
        let (badge, tone, detail) = status_presentation(&state);
        assert_eq!(tone, BadgeTone::Muted);
        if kylver_tokens::updates::updater_enabled() {
            assert_eq!(badge, "Idle");
            assert!(
                detail.contains("Automatic checks are off"),
                "expected opt-in default copy, got {detail:?}"
            );
            // STATUS + PREFERENCES (heading + card each = 4 elements; no RELEASE NOTES yet).
            assert_eq!(build(&state).len(), 4);
        } else {
            assert_eq!(badge, "Disabled");
            assert_eq!(build(&state).len(), 1);
        }
    }

    #[test]
    fn manual_check_and_skip_flow_updates_snapshot_and_notes() {
        let host = Arc::new(InMemorySettingsHost::new());
        let mut build_info = BuildInfo::current();
        build_info.updater_enabled = true;
        let available = UpdateSnapshot {
            build_info,
            install_source: InstallSource::InstallScript {
                state: InstallerState {
                    origin: Some("release-pkg".to_owned()),
                    channel: Some("stable".to_owned()),
                    ..InstallerState::default()
                },
            },
            binary_replaced_on_disk: true,
            effective_channel: Channel::Stable,
            status: UpdateCheckStatus::Available {
                release: Box::new(AvailableReleaseInfo {
                    version: "0.2.0".to_owned(),
                    tag: "v0.2.0".to_owned(),
                    url: "https://github.com/wmfeht/kylver-de/releases/tag/v0.2.0".to_owned(),
                    kind: BuildKind::Stable,
                    published_at: None,
                    commit: None,
                    asset_name: None,
                    download_url: None,
                    notes: "Highlights for 0.2.0".to_owned(),
                    returns_to_stable: false,
                }),
            },
            last_checked_unix_secs: Some(1_700_000_000),
            last_succeeded_unix_secs: Some(1_700_000_000),
            skipped_tag: None,
            current_release_notes: None,
        };
        host.set_update_check_override(Some(available));

        let mut state = SettingsState::new(host.clone(), SettingsPage::Updates);
        state.check_for_updates_now();
        assert_eq!(host.update_check_calls(), vec![true]);
        assert!(state.updates.has_visible_update());

        if kylver_tokens::updates::updater_enabled() {
            // STATUS + PREFERENCES + RELEASE NOTES (heading + card each = 6 elements).
            assert_eq!(build(&state).len(), 6);
        } else {
            assert_eq!(build(&state).len(), 1);
        }
        let (badge, tone, detail) = status_presentation(&state);
        assert_eq!(badge, "v0.2.0 available");
        assert_eq!(tone, BadgeTone::Accent);
        assert!(detail.contains("v0.2.0"));

        state.skip_available_update("v0.2.0");
        assert!(!state.updates.has_visible_update());
        let (skipped_badge, skipped_tone, _) = status_presentation(&state);
        assert_eq!(skipped_badge, "Skipped v0.2.0");
        assert_eq!(skipped_tone, BadgeTone::Muted);

        state.clear_skipped_update();
        assert!(state.updates.has_visible_update());
    }

    #[test]
    fn pinned_package_channel_blocks_channel_mutation() {
        let host = Arc::new(InMemorySettingsHost::new());
        host.set_update_snapshot(UpdateSnapshot {
            install_source: InstallSource::Managed {
                marker: ManagedInstall {
                    schema: 1,
                    provider: Some("omarchy".to_owned()),
                    manager: Some("Omarchy".to_owned()),
                    package: Some("kylver-de-git".to_owned()),
                    channel: Some("nightly".to_owned()),
                    update_command: Some("omarchy-update".to_owned()),
                    alternate_package: None,
                },
            },
            effective_channel: Channel::Nightly,
            ..UpdateSnapshot::default()
        });

        let mut state = SettingsState::new(host, SettingsPage::Updates);
        state.set_updates_channel(Channel::Stable);
        assert_eq!(state.updates.effective_channel, Channel::Nightly);
    }

    #[test]
    fn search_hits_find_updates_rows() {
        let host = Arc::new(InMemorySettingsHost::new());
        let state = SettingsState::new(host, SettingsPage::Updates);
        let hits = search_hits(&state, &SearchQuery::parse("updates"));
        if kylver_tokens::updates::updater_enabled() {
            assert!(hits.len() >= 5);
        } else {
            assert!(hits.is_empty());
        }
    }
}
