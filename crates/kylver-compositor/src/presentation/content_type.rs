// SPDX-License-Identifier: MIT

use anyhow::Context;
use smithay::{
    reexports::{
        drm::control::{Device as ControlDevice, connector, property},
        wayland_protocols::wp::content_type::v1::server::wp_content_type_v1,
        wayland_server::protocol::wl_surface::WlSurface,
    },
    wayland::{compositor::with_states, content_type::ContentTypeSurfaceCachedState},
};
use tracing::{debug, warn};

#[must_use]
pub fn surface_content_type(surface: &WlSurface) -> wp_content_type_v1::Type {
    with_states(surface, |states| {
        *states
            .cached_state
            .get::<ContentTypeSurfaceCachedState>()
            .current()
            .content_type()
    })
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DrmContentTypeEnumValues {
    pub no_data: Option<u64>,
    pub graphics: Option<u64>,
    pub photo: Option<u64>,
    pub cinema: Option<u64>,
    pub game: Option<u64>,
}

impl DrmContentTypeEnumValues {
    #[must_use]
    pub const fn any_present(self) -> bool {
        self.no_data.is_some()
            || self.graphics.is_some()
            || self.photo.is_some()
            || self.cinema.is_some()
            || self.game.is_some()
    }

    #[must_use]
    pub const fn resolve(self, content_type: wp_content_type_v1::Type) -> Option<u64> {
        let preferred = match content_type {
            wp_content_type_v1::Type::Photo => self.photo,
            wp_content_type_v1::Type::Game => self.game,
            wp_content_type_v1::Type::Video => {
                return match self.cinema {
                    Some(v) => Some(v),
                    None => self.no_data,
                };
            }
            _ => None,
        };
        if preferred.is_some() {
            return preferred;
        }
        match self.graphics {
            Some(v) => Some(v),
            None => self.no_data,
        }
    }

    #[must_use]
    pub const fn reset_value(self) -> Option<u64> {
        match self.no_data {
            Some(v) => Some(v),
            None => self.graphics,
        }
    }
}

#[derive(Debug)]
pub struct DrmContentTypeController {
    property: Option<property::Handle>,
    enum_values: DrmContentTypeEnumValues,
    applied_value: Option<u64>,
}

impl Default for DrmContentTypeController {
    fn default() -> Self {
        Self::unsupported()
    }
}

impl DrmContentTypeController {
    #[must_use]
    pub const fn unsupported() -> Self {
        Self {
            property: None,
            enum_values: DrmContentTypeEnumValues {
                no_data: None,
                graphics: None,
                photo: None,
                cinema: None,
                game: None,
            },
            applied_value: None,
        }
    }

    #[must_use]
    pub fn probe(drm: &impl ControlDevice, connector: connector::Handle) -> Self {
        let Ok(props) = drm.get_properties(connector) else {
            debug!(
                ?connector,
                "failed to query DRM connector properties; connector content type unavailable"
            );
            return Self::unsupported();
        };

        for (&handle, &raw_value) in props.iter() {
            let Ok(info) = drm.get_property(handle) else {
                continue;
            };
            if info.name().to_bytes() != b"content type" {
                continue;
            }
            return Self::from_property(connector, handle, raw_value, &info);
        }

        debug!(
            ?connector,
            "DRM connector does not expose content type property; content type control unavailable"
        );
        Self::unsupported()
    }

    fn from_property(
        connector: connector::Handle,
        handle: property::Handle,
        raw_value: u64,
        info: &property::Info,
    ) -> Self {
        if !info.mutable() {
            debug!(
                ?connector,
                ?handle,
                "DRM connector content type property is immutable; disabling content type control"
            );
            return Self::unsupported();
        }
        let property::ValueType::Enum(enums) = info.value_type() else {
            debug!(
                ?connector,
                ?handle,
                value_type = ?info.value_type(),
                "DRM connector content type property is not an enum; disabling content type control"
            );
            return Self::unsupported();
        };

        let mut resolved = DrmContentTypeEnumValues::default();
        for ev in enums.values().1 {
            match ev.name().to_bytes() {
                b"No Data" => resolved.no_data = Some(ev.value()),
                b"Graphics" => resolved.graphics = Some(ev.value()),
                b"Photo" => resolved.photo = Some(ev.value()),
                b"Cinema" => resolved.cinema = Some(ev.value()),
                b"Game" => resolved.game = Some(ev.value()),
                _ => {}
            }
        }

        if !resolved.any_present() {
            debug!(
                ?connector,
                ?handle,
                "DRM connector content type enum had no recognized entries; disabling"
            );
            return Self::unsupported();
        }

        debug!(
            ?connector,
            ?handle,
            ?resolved,
            initial_value = raw_value,
            "probed DRM connector content type support"
        );
        Self {
            property: Some(handle),
            enum_values: resolved,
            applied_value: Some(raw_value),
        }
    }

    #[must_use]
    pub const fn supported(&self) -> bool {
        self.property.is_some()
    }

    #[must_use]
    pub const fn property(&self) -> Option<property::Handle> {
        self.property
    }

    #[must_use]
    pub const fn enum_values(&self) -> DrmContentTypeEnumValues {
        self.enum_values
    }

    #[must_use]
    pub const fn applied_raw_value(&self) -> Option<u64> {
        self.applied_value
    }

    pub fn apply(
        &mut self,
        drm: &impl ControlDevice,
        connector: connector::Handle,
        content_type: wp_content_type_v1::Type,
    ) -> anyhow::Result<bool> {
        let Some(prop) = self.property else {
            return Ok(false);
        };
        let Some(target) = self.enum_values.resolve(content_type) else {
            return Ok(false);
        };
        if self.applied_value == Some(target) {
            return Ok(true);
        }

        if let Err(err) = drm.set_property(connector, prop, target) {
            self.applied_value = None;
            return Err(err).with_context(|| {
                format!(
                    "failed to set DRM connector content type property on {connector:?} to {target}"
                )
            });
        }

        self.applied_value = Some(target);
        debug!(
            ?connector,
            ?content_type,
            raw_value = target,
            "applied DRM connector content type"
        );
        Ok(true)
    }

    pub fn reset(&mut self, drm: &impl ControlDevice, connector: connector::Handle) {
        let Some(prop) = self.property else {
            return;
        };
        if let Some(default_val) = self.enum_values.reset_value()
            && let Err(err) = drm.set_property(connector, prop, default_val)
        {
            warn!(
                ?connector,
                raw_value = default_val,
                error = %err,
                "failed to reset DRM connector content type property"
            );
        }
        self.applied_value = None;
    }

    #[cfg(test)]
    pub(crate) const fn from_probed_for_test(
        prop: property::Handle,
        enum_values: DrmContentTypeEnumValues,
        initial_raw_value: Option<u64>,
    ) -> Self {
        Self {
            property: Some(prop),
            enum_values,
            applied_value: initial_raw_value,
        }
    }
}
