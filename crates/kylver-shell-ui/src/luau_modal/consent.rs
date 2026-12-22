// SPDX-License-Identifier: MIT

use kylver_kit::look::KylverLook;
use kylver_kit::panel_ui::{PanelStyle, scale_text_style};
use kylver_services::ConsentPurpose;
use kylver_shell_core::{ComponentHost, LUAU_MODAL_SURFACE_ID, ShellAction};
use rune::{Cursor, El, col, el, row, spacer, text};

use super::LuauModalSurface;

impl LuauModalSurface {
    pub(super) fn consent_body(&self, look: &KylverLook, style: PanelStyle) -> Option<El> {
        let (id, caller, purpose) = self.active_modal.agent_consent()?;
        let (title, scope, allow) = match purpose {
            ConsentPurpose::Audio => (
                "Share audio settings once?".to_owned(),
                "Allow one read of the default output’s volume and mute state.",
                "Allow once",
            ),
            ConsentPurpose::StatusBar { output } => (
                format!("Share the status bar on {output}?"),
                "Allow up to 8 reads in 10 seconds from one frame. This includes potentially private labels, control states and geometry. No actions or screenshots.",
                "Allow for 10 seconds",
            ),
        };
        self.rendered_consent.set(Some(id));
        let kit = &look.kit;
        let line = |value: &str| {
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
            .child(self.decision_button(id, None, look, style))
            .child(self.decision_button(id, Some(allow), look, style));
        Some(
            col()
                .key(format!("agent-consent-{id}"))
                .w_full()
                .padding(16.0)
                .gap(10.0)
                .child(title)
                .child(line(&caller))
                .child(line("Local, unconfined application via kylver-broker"))
                .child(line(scope))
                .child(line(
                    "This request expires after 15 seconds. Enter or Escape denies it.",
                ))
                .child(choices),
        )
    }

    fn decision_button(
        &self,
        id: u64,
        approval: Option<&'static str>,
        look: &KylverLook,
        style: PanelStyle,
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
