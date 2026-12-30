// SPDX-License-Identifier: MIT

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ServiceSlice {
    Compositor,
    Theme,
    Clock,
    Config,
    Launcher,
    Tray,
    Media,
    Network,
    Power,
    PipeWire,
    Idle,
    Fcitx5,
    Bluetooth,
    Clipboard,
    Notifications,
    Capture,
    Monitors,
    Monitor,
    Polkit,
    PortalPicker,
    Updates,
}

// Keep canonical iteration, initialization and both access paths in lockstep.
macro_rules! revisions {
    ($($slice:ident => $field:ident),+ $(,)?) => {
        impl ServiceSlice {
            pub const ALL: [Self; 21] = [$(Self::$slice),+];
        }

        #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
        pub struct SliceRevisions {
            $(
                pub $field: u64,
            )+
        }

        impl SliceRevisions {
            #[must_use]
            pub const fn initial() -> Self {
                Self { $($field: 1),+ }
            }

            pub const fn bump(&mut self, slice: ServiceSlice) {
                let slot = match slice { $(ServiceSlice::$slice => &mut self.$field),+ };
                *slot = slot.saturating_add(1);
            }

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
    Updates => updates,
}

impl SliceRevisions {
    #[must_use]
    pub fn changed_slices(&self, since: &Self) -> Vec<ServiceSlice> {
        ServiceSlice::ALL
            .into_iter()
            .filter(|&slice| self.get(slice) != since.get(slice))
            .collect()
    }

    #[must_use]
    pub fn any_changed(&self, since: &Self, interest: &[ServiceSlice]) -> bool {
        interest
            .iter()
            .any(|&slice| self.get(slice) != since.get(slice))
    }
}
