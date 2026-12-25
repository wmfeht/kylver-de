// SPDX-License-Identifier: MIT

use kylver_kit::look::KylverLook;
use kylver_kit::panel_ui::{PanelStyle, scale_text_style};
use kylver_protocol::ipc::broker::scene::{PANEL_READ_LIMIT, PANEL_READ_SECONDS};
use kylver_services::ConsentPurpose;
use kylver_shell_core::{ComponentHost, LUAU_MODAL_SURFACE_ID, ShellAction};
use rune::{Cursor, El, col, el, row, spacer, text};

use super::LuauModalSurface;

fn audio_scope() -> String {
    #[cfg(debug_assertions)]
    if kylver_protocol::ipc::broker::scene::audio_demo_requested() {
        let seconds = kylver_protocol::ipc::broker::scene::AUDIO_DEMO_STOP_SECONDS;
        return format!(
            "Allow one read of the default output’s volume and mute state. You have {seconds} seconds to stop the read after STOP appears."
        );
    }
    "Allow one read of the default output’s volume and mute state.".to_owned()
}

fn capability_label(capability: &str) -> &str {
    match capability {
        "inspect" => "Inspect windows and desktop state",
        "capture" => "Capture window screenshots",
        "window_manage" => "Focus, move, float, stash and close windows",
        "desktop_manage" => "Switch layouts, workspaces, overview and launcher",
        "foreground_input" => "Send keyboard and pointer input to focused windows",
        "semantic_act" => "Interact with UI controls",
        "audio.inspect" => "Inspect default audio volume and mute state",
        "audio.set_muted" => "Mute or unmute the default audio output",
        other => other,
    }
}

fn isolation_badge(isolation: &str) -> &'static str {
    match isolation {
        "sandboxed" => "Sandboxed",
        _ => "Local (unconfined)",
    }
}

fn live_session_scope(capabilities: &[String], duration_s: u64) -> String {
    let list = capabilities
        .iter()
        .map(|cap| format!("• {}", capability_label(cap)))
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "Duration: {duration_s}s\nRequested access:\n{list}\nPress Super+Escape or click STOP anytime to revoke."
    )
}

fn read_window_copy(label: &str, scope: &str) -> (String, String, String, String) {
    (
        label.to_owned(),
        "Local, unconfined application via kylver-broker".to_owned(),
        format!("{scope} Allow up to {PANEL_READ_LIMIT} reads in {PANEL_READ_SECONDS} seconds."),
        format!("Allow for {PANEL_READ_SECONDS} seconds"),
    )
}

fn consent_copy(purpose: ConsentPurpose) -> (String, String, String, String) {
    let default_origin = "Local, unconfined application via kylver-broker".to_owned();
    match purpose {
        ConsentPurpose::Audio => (
            "Share audio settings once?".to_owned(),
            default_origin,
            audio_scope(),
            "Allow once".to_owned(),
        ),
        ConsentPurpose::LiveSession {
            isolation,
            capabilities,
            duration_s,
        } => (
            "Allow live agent control?".to_owned(),
            format!(
                "{} application via kylver-broker",
                isolation_badge(&isolation)
            ),
            live_session_scope(&capabilities, duration_s),
            format!("Allow for {duration_s}s"),
        ),
        #[cfg(debug_assertions)]
        ConsentPurpose::FocusedWindow { output } => read_window_copy(
            &format!("Share details of the focused window on {output}?"),
            "Share one fixed snapshot of native window bounds, focus and input routing. No titles, screenshots or input control.",
        ),
        #[cfg(debug_assertions)]
        ConsentPurpose::FocusedWindowUpdates { output } => read_window_copy(
            &format!("Share updates for the focused window on {output}?"),
            "Share changes to the same native window’s bounds, focus and input routing. No titles, screenshots or input control.",
        ),
        #[cfg(debug_assertions)]
        ConsentPurpose::XWaylandWindow { output } => read_window_copy(
            &format!("Share details of the focused XWayland window on {output}?"),
            "Share one fixed snapshot of window bounds, focus and input routing. No titles, labels, screenshots or input control.",
        ),
        #[cfg(debug_assertions)]
        ConsentPurpose::XWaylandWindowUpdates { output } => read_window_copy(
            &format!("Share updates for the focused XWayland window on {output}?"),
            "Share changes to the same window’s bounds, focus and input routing. No titles, labels, screenshots or input control.",
        ),
        #[cfg(debug_assertions)]
        ConsentPurpose::Launcher { output } => read_window_copy(
            &format!("Share launcher selection updates on {output}?"),
            "Share visible option positions, sizes, selection and input routing. No names, search text, images or actions.",
        ),
        ConsentPurpose::StatusBar { output } => read_window_copy(
            &format!("Share the status bar on {output}?"),
            "Reads may reveal private labels, control states and geometry, including updates. No actions or screenshots.",
        ),
    }
}

impl LuauModalSurface {
    pub(super) fn audio_rehearsal(&self) -> bool {
        #[cfg(debug_assertions)]
        if kylver_protocol::ipc::broker::scene::audio_demo_requested() {
            return matches!(
                self.active_modal.agent_consent(),
                Some((_, _, ConsentPurpose::Audio))
            );
        }
        false
    }

    pub(super) fn deny_by_key(&self) -> bool {
        if self.audio_rehearsal()
            && let Some(id) = self.rendered_consent.get()
        {
            return self.active_modal.deny_agent_consent_by_user(id);
        }
        self.active_modal.deny_agent_consent()
    }

    pub(super) fn consent_body(&self, look: &KylverLook, style: PanelStyle) -> Option<El> {
        let (id, caller, purpose) = self.active_modal.agent_consent()?;
        let seconds = purpose.prompt_timeout().as_secs();
        let (title, origin, scope, allow) = consent_copy(purpose);
        self.rendered_consent.set(Some(id));
        let kit = &look.kit;
        let line = |value: String| {
            text(value)
                .font(scale_text_style(kit.ty.small, style.font_scale))
                .color(kit.c.text_base)
                .w_full()
                .wrap()
        };
        let title = text(title)
            .w_full()
            .wrap()
            .font(scale_text_style(kit.ty.ui_medium, style.font_scale))
            .color(kit.c.text_base);
        let choices = row()
            .w_full()
            .items_center()
            .gap(10.0)
            .child(spacer())
            .child(self.decision_button(id, None, (look, style)))
            .child(self.decision_button(id, Some(&allow), (look, style)));
        Some(
            col()
                .key(format!("agent-consent-{id}"))
                .w_full()
                .padding(16.0)
                .gap(10.0)
                .child(title)
                .child(line(caller))
                .child(line(origin))
                .child(line(scope))
                .child(line(format!(
                    "This request expires after {seconds} seconds. Enter or Escape denies it."
                )))
                .child(choices),
        )
    }

    fn decision_button(
        &self,
        id: u64,
        approval: Option<&str>,
        (look, style): (&KylverLook, PanelStyle),
    ) -> El {
        let allow = approval.is_some();
        let label = approval.unwrap_or("Deny");
        let active = self.active_modal.clone();
        let kit = &look.kit;
        el().key(format!("agent-consent-{id}-{allow}"))
            .role("button")
            .label(label)
            .h(34.0)
            .px(14.0)
            .center()
            .radius(look.round(8.0))
            .fill(if allow {
                look.fill.muted
            } else {
                kit.alpha(kit.c.bg_accent, 0.22)
            })
            .border(1.0, kit.c.std_border)
            .hover_fill(kit.c.hover)
            .press_fill(kit.c.pressed)
            .cursor(Cursor::Pointer)
            .child(
                text(label)
                    .font(scale_text_style(kit.ty.small_medium, style.font_scale))
                    .color(kit.c.text_base),
            )
            .on_press(move |host: &mut ComponentHost| {
                // Approval requires a matching pointer press and release on the protected panel.
                if !allow && active.answer_agent_consent(id, false) {
                    host.dispatch(ShellAction::HidePanel(LUAU_MODAL_SURFACE_ID.to_owned()));
                    host.dispatch(ShellAction::RequestRedraw);
                }
            })
    }
}
