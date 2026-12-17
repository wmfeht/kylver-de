// SPDX-License-Identifier: MIT

use serde::{Deserialize, Serialize};

/// Identifies a single reactive data domain inside [`crate::ShellSnapshot`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ServiceSlice {
    /// Compositor workspaces, windows, active layout, and outputs.
    Compositor,
    /// Semantic design tokens and active theme preset.
    Theme,
    /// Local wall-clock time and calendar date.
    Clock,
    /// User shell configuration (`shell.toml`).
    Config,
    /// Launcher apps, open windows, recent files, pins, and menu tree.
    Launcher,
    /// SNI / DBusMenu system tray items.
    Tray,
    /// MPRIS2 media players and active playback state.
    Media,
    /// NetworkManager connectivity, devices, and Wi-Fi scan results.
    Network,
    /// UPower battery telemetry and PowerProfilesDaemon state.
    Power,
    /// PipeWire / WirePlumber audio devices, streams, and mic peak.
    PipeWire,
    /// Idle inhibitor / stay-awake status.
    Idle,
    /// Fcitx5 input method indicator state.
    Fcitx5,
    /// BlueZ Bluetooth adapters and devices.
    Bluetooth,
    /// Clipboard history entries.
    Clipboard,
    /// Desktop notifications, active toasts, history, and DND state.
    Notifications,
    /// Native compositor screenshot and screen recording status & recent captures.
    Capture,
    /// Per-connector display brightness (sysfs backlight and external DDC/CI monitors).
    Monitors,
    /// Reactive display/keyboard backlight and Night Light state (`monitor.changed`).
    Monitor,
    /// Native PolicyKit1 authentication agent and LUKS drive unlock prompts.
    Polkit,
    /// Session D-Bus XDG Desktop Portal ScreenCast source picker requests.
    PortalPicker,
}

// Keep canonical iteration, initialization and both access paths in lockstep.
macro_rules! revisions {
    ($($slice:ident => $field:ident),+ $(,)?) => {
        impl ServiceSlice {
            /// All reactive domains in canonical order.
            pub const ALL: [Self; 20] = [$(Self::$slice),+];
        }

        /// Per-domain monotonic revision counters enabling selective wakeups of shell surfaces.
        #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
        pub struct SliceRevisions {
            $(
                #[doc = concat!("Revision counter for [`ServiceSlice::", stringify!($slice), "`].")]
                pub $field: u64,
            )+
        }

        impl SliceRevisions {
            /// Returns initial revision counters (all set to `1`).
            #[must_use]
            pub const fn initial() -> Self {
                Self { $($field: 1),+ }
            }

            /// Increments the revision counter for `slice`.
            pub const fn bump(&mut self, slice: ServiceSlice) {
                let slot = match slice { $(ServiceSlice::$slice => &mut self.$field),+ };
                *slot = slot.saturating_add(1);
            }

            /// Returns the revision counter for `slice`.
            #[must_use]
            pub const fn get(&self, slice: ServiceSlice) -> u64 {
                match slice { $(ServiceSlice::$slice => self.$field),+ }
            }
        }
    };
}

revisions! {
    Compositor => compositor,
    Theme => theme,
    Clock => clock,
    Config => config,
    Launcher => launcher,
    Tray => tray,
    Media => media,
    Network => network,
    Power => power,
    PipeWire => pipewire,
    Idle => idle,
    Fcitx5 => fcitx5,
    Bluetooth => bluetooth,
    Clipboard => clipboard,
    Notifications => notifications,
    Capture => capture,
    Monitors => monitors,
    Monitor => monitor,
    Polkit => polkit,
    PortalPicker => portal_picker,
}

impl SliceRevisions {
    /// Returns every [`ServiceSlice`] whose revision differs from `since`.
    #[must_use]
    pub fn changed_slices(&self, since: &Self) -> Vec<ServiceSlice> {
        ServiceSlice::ALL
            .into_iter()
            .filter(|&slice| self.get(slice) != since.get(slice))
            .collect()
    }

    /// Returns `true` if any slice listed in `interest` changed relative to `since`.
    #[must_use]
    pub fn any_changed(&self, since: &Self, interest: &[ServiceSlice]) -> bool {
        interest
            .iter()
            .any(|&slice| self.get(slice) != since.get(slice))
    }
}
