// SPDX-License-Identifier: MIT

use std::os::fd::BorrowedFd;

use kylver_protocol::ipc::broker::scene::{
    ConsentBar, ConsentLauncher, ConsentWindow, ConsentWindowUpdates, InspectPanel, InspectWindow,
    VERSION,
};

use super::{Channel, KylverState, ShellPanelRecord, Target};
use crate::state::window_scene::FocusedWindow;

#[derive(serde::Deserialize)]
#[serde(untagged)]
pub(in crate::ipc::broker::scene) enum Prompt {
    Bar(ConsentBar),
    Launcher(ConsentLauncher),
    Window(ConsentWindow),
    WindowUpdates(ConsentWindowUpdates),
}

pub(super) enum Scope {
    Bar(InspectPanel),
    Launcher(InspectPanel),
    Window {
        scope: InspectWindow,
        target: FocusedWindow,
        updates: bool,
    },
}

impl Prompt {
    pub(in crate::ipc::broker::scene) fn version(&self) -> u32 {
        match self {
            Self::Bar(request) => request.version,
            Self::Launcher(request) => request.version,
            Self::Window(request) => request.version,
            Self::WindowUpdates(request) => request.version,
        }
    }

    pub(super) fn enabled(&self, channel: &Channel) -> bool {
        match self {
            Self::Bar(_) => channel.allow_consent,
            Self::Launcher(_) => channel.allow_launcher_consent,
            Self::Window(_) | Self::WindowUpdates(_) => channel.allow_window_consent,
        }
    }

    pub(super) fn resolve(&self, state: &KylverState, target: &Target) -> Option<Scope> {
        let (grant, updates) = match self {
            Self::Bar(request) => {
                return Some(Scope::Bar(InspectPanel {
                    version: VERSION,
                    panel: target.bar.0.try_into().ok()?,
                    grant: request.status_bar,
                }));
            }
            Self::Launcher(request) => {
                return Some(Scope::Launcher(InspectPanel {
                    version: VERSION,
                    panel: target.launcher.as_ref()?.id.0.try_into().ok()?,
                    grant: request.launcher,
                }));
            }
            Self::Window(request) => (request.focused_window, false),
            Self::WindowUpdates(request) => (request.focused_window_updates, true),
        };
        let window = state.focused_native_window(target.output)?;
        Some(Scope::Window {
            scope: InspectWindow {
                version: VERSION,
                grant,
                window: window.id.0,
            },
            target: window,
            updates,
        })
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
            Self::Launcher(_) => state.shell.request_launcher_consent(bar, client, decision),
            Self::Window { updates, .. } => state
                .shell
                .request_window_consent(bar, client, decision, *updates),
        }
    }

    pub(super) fn committed(&self) {
        match self {
            Self::Bar(_) => tracing::info!("Protected status bar prompt committed"),
            Self::Launcher(_) => tracing::info!("Protected launcher prompt committed"),
            Self::Window { updates: false, .. } => {
                tracing::info!("Protected window prompt committed")
            }
            Self::Window { updates: true, .. } => {
                tracing::info!("Protected window updates prompt committed")
            }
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
        let updates = Prompt::WindowUpdates(ConsentWindowUpdates {
            version: VERSION,
            focused_window_updates: grant,
        });
        let launcher = Prompt::Launcher(ConsentLauncher {
            version: VERSION,
            launcher: grant,
        });
        for (allow_consent, allow_window_consent, allow_launcher_consent) in [
            (false, false, false),
            (true, false, false),
            (false, true, false),
            (false, false, true),
            (true, true, true),
        ] {
            let channel = Channel {
                allow_consent,
                allow_window_consent,
                allow_launcher_consent,
                ..Channel::default()
            };
            assert_eq!(bar.enabled(&channel), allow_consent);
            assert_eq!(launcher.enabled(&channel), allow_launcher_consent);
            assert_eq!(window.enabled(&channel), allow_window_consent);
            assert_eq!(updates.enabled(&channel), allow_window_consent);
        }
    }
}
