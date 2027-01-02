// SPDX-License-Identifier: MIT

use super::{
    IMAGE_PAYLOAD_HEADER_SIZE, MAX_DESKTOP_REGION_BYTES, MAX_IMAGE_REGION_BYTES, RING_HEADER_SIZE,
    RING_VERSION, RING_VERSION_DESKTOP, RING_VERSION_IMAGES, ShmRingError, read_u32_le,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RingRegionSpec {
    pub max_instances: u32,
    pub atlas_width: u32,
    pub atlas_max_height: u32,
    pub image_region_bytes: u32,
    pub desktop_region_bytes: u32,
}

impl RingRegionSpec {
    #[must_use]
    pub const fn new(
        max_instances: u32,
        atlas_width: u32,
        atlas_max_height: u32,
        image_region_bytes: u32,
    ) -> Self {
        Self {
            max_instances,
            atlas_width,
            atlas_max_height,
            image_region_bytes,
            desktop_region_bytes: 0,
        }
    }
}

pub(super) fn is_supported_ring_version(version: u32) -> bool {
    matches!(
        version,
        RING_VERSION | RING_VERSION_IMAGES | RING_VERSION_DESKTOP
    )
}

pub(super) fn validate_ring_version(version: u32) -> Result<(), ShmRingError> {
    if is_supported_ring_version(version) {
        return Ok(());
    }
    Err(ShmRingError::InvalidHeader {
        reason: format!(
            "unsupported ring version {version}, expected {RING_VERSION}, {RING_VERSION_IMAGES}, or {RING_VERSION_DESKTOP}"
        ),
    })
}

pub(super) fn decode_header_regions(
    buf: &[u8; RING_HEADER_SIZE],
    version: u32,
) -> Result<(u32, u32), ShmRingError> {
    let (image_region_bytes, desktop_region_bytes, reserved_start) = match version {
        RING_VERSION_IMAGES => {
            let image = read_u32_le(buf, 48);
            validate_image_region_field(image, false)?;
            (image, 0, 52)
        }
        RING_VERSION_DESKTOP => {
            let image = read_u32_le(buf, 48);
            let desktop = read_u32_le(buf, 52);
            validate_image_region_field(image, true)?;
            validate_desktop_region_field(desktop)?;
            (image, desktop, 56)
        }
        _ => (0, 0, 48),
    };
    if buf[reserved_start..].iter().any(|&b| b != 0) {
        return Err(ShmRingError::InvalidHeader {
            reason: "non-zero reserved header bytes".to_owned(),
        });
    }
    Ok((image_region_bytes, desktop_region_bytes))
}

fn validate_image_region_field(bytes: u32, allow_zero: bool) -> Result<(), ShmRingError> {
    if allow_zero && bytes == 0 {
        return Ok(());
    }
    if !(IMAGE_PAYLOAD_HEADER_SIZE as u32..=MAX_IMAGE_REGION_BYTES).contains(&bytes) {
        return Err(ShmRingError::InvalidHeader {
            reason: format!(
                "ring image_region_bytes {bytes} must be in {IMAGE_PAYLOAD_HEADER_SIZE}..={MAX_IMAGE_REGION_BYTES}"
            ),
        });
    }
    Ok(())
}

fn validate_desktop_region_field(bytes: u32) -> Result<(), ShmRingError> {
    if !(1..=MAX_DESKTOP_REGION_BYTES).contains(&bytes) {
        return Err(ShmRingError::InvalidHeader {
            reason: format!(
                "v3 ring desktop_region_bytes {bytes} must be in 1..={MAX_DESKTOP_REGION_BYTES}"
            ),
        });
    }
    Ok(())
}

pub(super) fn validate_region_spec(spec: RingRegionSpec) -> Result<(), ShmRingError> {
    validate_core_dims(spec)?;
    validate_optional_regions(spec)
}

fn validate_core_dims(spec: RingRegionSpec) -> Result<(), ShmRingError> {
    if spec.max_instances == 0 {
        return Err(ShmRingError::InvalidDimensions {
            reason: "max_instances must be greater than zero",
        });
    }
    if spec.atlas_width == 0 {
        return Err(ShmRingError::InvalidDimensions {
            reason: "atlas_width must be greater than zero",
        });
    }
    if spec.atlas_max_height == 0 {
        return Err(ShmRingError::InvalidDimensions {
            reason: "atlas_max_height must be greater than zero",
        });
    }
    Ok(())
}

fn validate_optional_regions(spec: RingRegionSpec) -> Result<(), ShmRingError> {
    let img = spec.image_region_bytes;
    if img > 0 && img < IMAGE_PAYLOAD_HEADER_SIZE as u32 {
        return Err(ShmRingError::InvalidDimensions {
            reason: "non-zero image_region_bytes must be at least IMAGE_PAYLOAD_HEADER_SIZE",
        });
    }
    if img > MAX_IMAGE_REGION_BYTES {
        return Err(ShmRingError::InvalidDimensions {
            reason: "image_region_bytes exceeds MAX_IMAGE_REGION_BYTES",
        });
    }
    if spec.desktop_region_bytes > MAX_DESKTOP_REGION_BYTES {
        return Err(ShmRingError::InvalidDimensions {
            reason: "desktop_region_bytes exceeds MAX_DESKTOP_REGION_BYTES",
        });
    }
    Ok(())
}
