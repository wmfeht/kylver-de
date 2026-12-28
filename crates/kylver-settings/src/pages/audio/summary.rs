// SPDX-License-Identifier: MIT

use kylver_kit::{IconName, KylverLook};
use rune::{El, col, row, text};

use crate::controls::{
    action_button, card_surface, panel_border, row_desc_font, row_title_font, small_medium_font,
    switch_control,
};
use crate::state::{AudioViewMode, PendingMoveStage, SettingsState};

use super::controls::danger_ink;
use super::model::{
    AppRoutingEntry, device_display_label, entry_route_summary, remember_status_for_entry,
};

pub(super) fn summary_footer(
    state: &SettingsState,
    entries: &[AppRoutingEntry<'_>],
    selected: Option<&AppRoutingEntry<'_>>,
) -> El {
    let look = &state.look;
    if entries.is_empty() {
        return system_defaults_bar(state, look);
    }
    let Some(entry) = selected else {
        return invite_selection_bar(look);
    };
    selected_app_bar(state, look, entry)
}

fn summary_shell(look: &KylverLook, key: &'static str, content: El) -> El {
    let r = look.round(10.0);
    row()
        .key(key)
        .w_full()
        .mt(12.0)
        .px(18.0)
        .py(14.0)
        .gap(16.0)
        .items_center()
        .justify_between()
        .flex_wrap()
        .radius(r)
        .fill(card_surface(look))
        .border(1.0, panel_border(look))
        .child(content)
}

fn system_defaults_bar(state: &SettingsState, look: &KylverLook) -> El {
    let in_name = state
        .audio
        .default_source()
        .map(device_display_label)
        .unwrap_or_else(|| "None".to_owned());
    let out_name = state
        .audio
        .default_sink()
        .map(device_display_label)
        .unwrap_or_else(|| "None".to_owned());
    let copy = col()
        .grow(1.0)
        .min_w(180.0)
        .gap(2.0)
        .child(
            text("System defaults")
                .font(row_title_font(look))
                .color(look.kit.c.text_base),
        )
        .child(
            text(format!("Input: {in_name} \u{00B7} Output: {out_name}"))
                .font(row_desc_font(look))
                .color(look.kit.c.text_muted),
        );
    let btn = action_button(
        look,
        "audio-change-defaults-btn".to_owned(),
        "Change defaults",
        None,
        false,
        false,
        |s, _| s.audio_select_view(AudioViewMode::Devices),
    );
    summary_shell(
        look,
        "audio-system-defaults-bar",
        row()
            .w_full()
            .items_center()
            .justify_between()
            .gap(16.0)
            .flex_wrap()
            .child(copy)
            .child(btn),
    )
}

fn invite_selection_bar(look: &KylverLook) -> El {
    summary_shell(
        look,
        "audio-selection-invite",
        text("Select an application above to inspect or change its audio routes.")
            .font(row_desc_font(look))
            .color(look.kit.c.text_muted),
    )
}

fn selected_app_bar(state: &SettingsState, look: &KylverLook, entry: &AppRoutingEntry<'_>) -> El {
    let title_block = build_selected_copy(state, look, entry);
    let undo_control = build_undo_or_retry(state, look, entry);
    let remember_control = build_remember_control(state, look, entry);

    let mut left = row()
        .grow(1.0)
        .min_w(200.0)
        .gap(12.0)
        .items_center()
        .child(title_block);
    if let Some(btn) = undo_control {
        left = left.child(btn);
    }

    summary_shell(
        look,
        "audio-selected-summary",
        row()
            .w_full()
            .items_center()
            .justify_between()
            .gap(16.0)
            .flex_wrap()
            .child(left)
            .child(remember_control),
    )
}

fn build_selected_copy(
    state: &SettingsState,
    look: &KylverLook,
    entry: &AppRoutingEntry<'_>,
) -> El {
    let (heading, detail, detail_color) = resolve_selected_copy(state, look, entry);

    col()
        .shrink()
        .min_w(0.0)
        .gap(2.0)
        .child(
            text(heading)
                .key("audio-selected-summary-title")
                .font(row_title_font(look))
                .color(look.kit.c.text_base),
        )
        .child(
            text(detail)
                .key("audio-selected-summary-detail")
                .font(row_desc_font(look))
                .color(detail_color)
                .wrap(),
        )
}

fn feedback_for_entry<'a>(
    state: &'a SettingsState,
    entry: &AppRoutingEntry<'_>,
) -> Option<&'a crate::state::RoutingFeedback> {
    let fb = state.audio_routing.feedback.as_ref()?;
    let matches = fb
        .stream_id
        .is_none_or(|id| entry.streams().iter().any(|s| s.id == id));
    matches.then_some(fb)
}

fn resolve_selected_copy(
    state: &SettingsState,
    look: &KylverLook,
    entry: &AppRoutingEntry<'_>,
) -> (String, String, rune::Color) {
    if let Some(pending) = active_pending_for_entry(state, entry) {
        return pending_copy(look, &entry.app_name, pending);
    }
    if let Some(fb) = feedback_for_entry(state, entry) {
        return feedback_copy(state, look, entry, fb);
    }
    (
        entry.app_name.clone(),
        entry_route_summary(&state.audio, entry),
        look.kit.c.text_muted,
    )
}

fn active_pending_for_entry<'a>(
    state: &'a SettingsState,
    entry: &AppRoutingEntry<'_>,
) -> Option<&'a crate::state::PendingAudioMove> {
    entry
        .streams()
        .into_iter()
        .find_map(|s| state.audio_routing.pending_moves.get(&s.id))
}

fn pending_copy(
    look: &KylverLook,
    app_name: &str,
    pending: &crate::state::PendingAudioMove,
) -> (String, String, rune::Color) {
    let detail = match pending.stage {
        PendingMoveStage::Connecting => format!(
            "Connecting to {}\u{2026} {} is still active.",
            pending.to_label, pending.from_label
        ),
        PendingMoveStage::UnlinkedHistorical => format!(
            "Connecting to {}\u{2026} Waiting for audio service to link.",
            pending.to_label
        ),
    };
    (
        format!("{app_name} \u{00B7} Connecting\u{2026}"),
        detail,
        look.kit.c.text_accent,
    )
}

fn feedback_copy(
    state: &SettingsState,
    look: &KylverLook,
    entry: &AppRoutingEntry<'_>,
    fb: &crate::state::RoutingFeedback,
) -> (String, String, rune::Color) {
    if fb.is_error {
        return (
            format!("{} \u{00B7} Route unchanged", entry.app_name),
            fb.message.clone(),
            danger_ink(look),
        );
    }
    (
        format!("{} \u{00B7} Route changed", entry.app_name),
        entry_route_summary(&state.audio, entry),
        look.kit.c.text_muted,
    )
}

fn retry_move_intent(
    state: &SettingsState,
    entry: &AppRoutingEntry<'_>,
) -> Option<crate::state::AudioMoveIntent> {
    let fb = feedback_for_entry(state, entry)?;
    fb.is_error.then_some(fb.retry_move).flatten()
}

fn build_undo_or_retry(
    state: &SettingsState,
    look: &KylverLook,
    entry: &AppRoutingEntry<'_>,
) -> Option<El> {
    if let Some(intent) = retry_move_intent(state, entry) {
        return Some(action_button(
            look,
            "audio-retry-move-btn".to_owned(),
            "Retry",
            Some(IconName::Refresh),
            false,
            false,
            move |s, _| s.audio_move_stream(intent),
        ));
    }
    let undo = state.audio_routing.undo_entry.as_ref()?;
    let belongs = entry.streams().iter().any(|s| s.id == undo.stream.node_id);
    if !belongs {
        return None;
    }
    Some(action_button(
        look,
        "audio-undo-route-btn".to_owned(),
        "Undo",
        None,
        false,
        false,
        |s, _| s.audio_undo_last_move(),
    ))
}

fn build_remember_control(
    state: &SettingsState,
    look: &KylverLook,
    entry: &AppRoutingEntry<'_>,
) -> El {
    let status = remember_status_for_entry(&state.audio, entry);
    let mut info = col().items_end().gap(2.0).child(
        text("Remember route")
            .font(small_medium_font(look))
            .color(look.kit.c.text_base),
    );
    if let Some(pref_err) = &state.audio_routing.pref_error {
        info = info.child(
            text(pref_err.message.clone())
                .font(row_desc_font(look))
                .color(danger_ink(look)),
        );
    } else {
        let subtitle = status
            .unavailable_reason
            .as_deref()
            .unwrap_or(&status.scope_label)
            .to_owned();
        info = info.child(
            text(subtitle)
                .key("audio-remember-scope")
                .font(row_desc_font(look))
                .color(look.kit.c.text_muted),
        );
    }

    let req = status.toggle_request.clone();
    let toggle = switch_control(
        look,
        "audio-remember-route-switch".to_owned(),
        "Remember route",
        status.enabled,
        !status.available,
        move |s, _, _| {
            if let Some(request) = req.clone() {
                s.audio_set_remember_routes(request);
            }
        },
    );

    let mut cluster = row().gap(10.0).items_center().child(info).child(toggle);
    if state.audio_routing.pref_error.is_some() {
        cluster = cluster.child(action_button(
            look,
            "audio-retry-remember-btn".to_owned(),
            "Retry saving",
            None,
            false,
            false,
            |s, _| s.audio_retry_remember_routes(),
        ));
    }
    cluster
}
