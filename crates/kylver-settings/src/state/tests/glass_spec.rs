// SPDX-License-Identifier: MIT

use std::sync::Arc;

use kylver_protocol::shm_ring::PanelGlassSpec;
use kylver_tokens::TransparencyOverride;

use crate::host::{InMemorySettingsHost, KylverSettingsHost};
use crate::state::{SettingsPage, SettingsState};

fn make_state() -> SettingsState {
    let host: Arc<dyn KylverSettingsHost> = Arc::new(InMemorySettingsHost::new());
    SettingsState::new(host, SettingsPage::Appearance)
}

#[test]
fn glass_spec_skips_blur_when_opaque_disabled_or_unfrosted() {
    let mut state = make_state();

    state.patch_transparency(TransparencyOverride {
        enabled: Some(true),
        surface_opacity: Some(0.85),
        frosted_glass: Some(true),
        backdrop_blur: Some(20.0),
        ..TransparencyOverride::default()
    });
    assert_eq!(
        state.glass_spec(),
        PanelGlassSpec {
            blur_px: 20,
            opacity_u8: 217,
        }
    );

    state.patch_transparency(TransparencyOverride {
        surface_opacity: Some(1.0),
        ..TransparencyOverride::default()
    });
    assert_eq!(
        state.glass_spec(),
        PanelGlassSpec {
            blur_px: 0,
            opacity_u8: u8::MAX,
        }
    );

    state.patch_transparency(TransparencyOverride {
        surface_opacity: Some(0.85),
        frosted_glass: Some(false),
        ..TransparencyOverride::default()
    });
    assert_eq!(
        state.glass_spec(),
        PanelGlassSpec {
            blur_px: 0,
            opacity_u8: 217,
        }
    );

    state.patch_transparency(TransparencyOverride {
        frosted_glass: Some(true),
        backdrop_blur: Some(0.0),
        ..TransparencyOverride::default()
    });
    assert_eq!(
        state.glass_spec(),
        PanelGlassSpec {
            blur_px: 0,
            opacity_u8: 217,
        }
    );

    state.set_transparency_enabled(false);
    assert_eq!(state.glass_spec(), PanelGlassSpec::default());
}
