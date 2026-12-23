// SPDX-License-Identifier: MIT

use std::os::fd::BorrowedFd;

use kylver_protocol::ipc::broker::scene::{
    ConsentBar, ConsentWindow, InspectPanel, InspectWindow, VERSION,
};

use super::{Channel, KylverState, ShellPanelRecord, Target};
use crate::state::window_scene::FocusedWindow;

#[derive(serde::Deserialize)]
#[serde(untagged)]
pub(in crate::ipc::broker::scene) enum Prompt {
    Bar(ConsentBar),
    Window(ConsentWindow),
}

pub(super) enum Scope {
    Bar(InspectPanel),
    Window(InspectWindow, FocusedWindow),
}

impl Prompt {
    pub(in crate::ipc::broker::scene) fn version(&self) -> u32 {
        match self {
            Self::Bar(request) => request.version,
            Self::Window(request) => request.version,
        }
    }

    pub(super) fn enabled(&self, channel: &Channel) -> bool {
        match self {
            Self::Bar(_) => channel.allow_consent,
            Self::Window(_) => channel.allow_window_consent,
        }
    }

    pub(super) fn resolve(&self, state: &KylverState, target: &Target) -> Option<Scope> {
        match self {
            Self::Bar(request) => Some(Scope::Bar(InspectPanel {
                version: VERSION,
                panel: target.bar.0.try_into().ok()?,
                grant: request.status_bar,
            })),
            Self::Window(request) => {
                let window = state.focused_native_window(target.output)?;
                let scope = InspectWindow {
                    version: VERSION,
                    grant: request.focused_window,
                    window: window.id.0,
                };
                Some(Scope::Window(scope, window))
            }
        }
    }
}

impl Scope {
    pub(super) fn request(
        &self,
        state: &KylverState,
        bar: &ShellPanelRecord,
        client: BorrowedFd<'_>,
        decision: BorrowedFd<'_>,
    ) -> bool {
        match self {
            Self::Bar(_) => state.shell.request_panel_consent(bar, client, decision),
            Self::Window(..) => state.shell.request_window_consent(bar, client, decision),
        }
    }

    pub(super) fn committed(&self) {
        match self {
            Self::Bar(_) => tracing::info!("Protected status bar prompt committed"),
            Self::Window(..) => tracing::info!("Protected window prompt committed"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn broker_scene_consent_gates_are_independent() {
        let grant = 10.try_into().expect("grant");
        let bar = Prompt::Bar(ConsentBar {
            version: VERSION,
            status_bar: grant,
        });
        let window = Prompt::Window(ConsentWindow {
            version: VERSION,
            focused_window: grant,
        });
        for (allow_consent, allow_window_consent) in [(false, false), (true, false), (false, true)]
        {
            let channel = Channel {
                allow_consent,
                allow_window_consent,
                ..Channel::default()
            };
            assert_eq!(bar.enabled(&channel), allow_consent);
            assert_eq!(window.enabled(&channel), allow_window_consent);
        }
    }
}
