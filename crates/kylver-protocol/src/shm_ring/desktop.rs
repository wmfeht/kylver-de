// SPDX-License-Identifier: MIT

use std::os::unix::fs::FileExt;

use serde::{Deserialize, Serialize};

use super::{
    FrameCommitMeta, PanelGlassSpec, RingLayout, ShmRingError, ShmRingReader, ShmRingWriter,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DesktopCommitMeta {
    pub slot_idx: u32,
    pub frame_seq: u32,
    pub scene_seq: u32,
    pub generation: u32,
    pub resource_epoch: u32,
    pub payload_offset: u32,
    pub payload_bytes: u32,
    pub instance_count: u32,
    pub atlas_dirty_y_start: u32,
    pub atlas_dirty_y_end: u32,
    pub atlas_width: u32,
    pub atlas_height: u32,
}

impl DesktopCommitMeta {
    #[must_use]
    pub const fn as_frame_meta(&self) -> FrameCommitMeta {
        FrameCommitMeta {
            slot_idx: self.slot_idx,
            frame_seq: self.frame_seq,
            instance_count: self.instance_count,
            atlas_dirty_y_start: self.atlas_dirty_y_start,
            atlas_dirty_y_end: self.atlas_dirty_y_end,
            atlas_width: self.atlas_width,
            atlas_height: self.atlas_height,
            glass: PanelGlassSpec {
                blur_px: 0,
                opacity_u8: 0,
            },
            wants_next_frame: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DesktopPayloadRange {
    pub slot_idx: usize,
    pub offset: usize,
    pub len: usize,
}

fn checked_desktop_file_offset(
    layout: &RingLayout,
    range: DesktopPayloadRange,
) -> Result<u64, ShmRingError> {
    let base_offset = layout.slot_desktop_offset(range.slot_idx)?;
    let capacity = layout.desktop_region_bytes();
    let end = range
        .offset
        .checked_add(range.len)
        .ok_or(ShmRingError::Overflow)?;
    if capacity == 0 || end > capacity {
        return Err(ShmRingError::DesktopPayloadOutOfBounds {
            offset: range.offset,
            len: range.len,
            capacity,
        });
    }
    let rel = u64::try_from(range.offset).map_err(|_| ShmRingError::Overflow)?;
    base_offset.checked_add(rel).ok_or(ShmRingError::Overflow)
}

impl RingLayout {
    pub fn slot_desktop_offset(&self, slot_idx: usize) -> Result<u64, ShmRingError> {
        let image_offset = self.slot_image_offset(slot_idx)?;
        let image_bytes =
            u64::try_from(self.image_region_bytes).map_err(|_| ShmRingError::Overflow)?;
        image_offset
            .checked_add(image_bytes)
            .ok_or(ShmRingError::Overflow)
    }

    pub fn validate_desktop_commit(&self, meta: &DesktopCommitMeta) -> Result<(), ShmRingError> {
        self.validate_commit(&meta.as_frame_meta())?;
        let range = DesktopPayloadRange {
            slot_idx: usize::try_from(meta.slot_idx).map_err(|_| ShmRingError::Overflow)?,
            offset: usize::try_from(meta.payload_offset).map_err(|_| ShmRingError::Overflow)?,
            len: usize::try_from(meta.payload_bytes).map_err(|_| ShmRingError::Overflow)?,
        };
        let _ = checked_desktop_file_offset(self, range)?;
        Ok(())
    }
}

impl ShmRingWriter {
    pub fn write_slot_desktop_payload(
        &self,
        slot_idx: usize,
        offset: usize,
        payload: &[u8],
    ) -> Result<(), ShmRingError> {
        let target = checked_desktop_file_offset(
            &self.layout,
            DesktopPayloadRange {
                slot_idx,
                offset,
                len: payload.len(),
            },
        )?;
        if !payload.is_empty() {
            self.file.write_all_at(payload, target)?;
        }
        Ok(())
    }
}

impl ShmRingReader {
    pub fn read_slot_desktop_payload(
        &self,
        range: DesktopPayloadRange,
        dst: &mut Vec<u8>,
    ) -> Result<(), ShmRingError> {
        let src = checked_desktop_file_offset(&self.layout, range)?;
        dst.resize(range.len, 0);
        if range.len > 0 {
            self.file.read_exact_at(dst.as_mut_slice(), src)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shm_ring::{RING_VERSION, RING_VERSION_DESKTOP, RING_VERSION_IMAGES, RingHeader};

    fn make_pattern(len: usize, seed: u8) -> Vec<u8> {
        (0..len)
            .map(|i| seed.wrapping_add((i.wrapping_mul(31) & 0xff) as u8))
            .collect()
    }

    #[test]
    fn desktop_ring_v3_round_trips_with_and_without_image_region() {
        for image_bytes in [0_u32, 4096_u32] {
            let layout = RingLayout::from_region_spec(crate::shm_ring::RingRegionSpec {
                max_instances: 32,
                atlas_width: 64,
                atlas_max_height: 64,
                image_region_bytes: image_bytes,
                desktop_region_bytes: 16_384,
            })
            .expect("v3 ring layout");
            let hdr = layout.to_header();
            assert_eq!(hdr.version, RING_VERSION_DESKTOP);
            assert_eq!(hdr.image_region_bytes, image_bytes);
            assert_eq!(hdr.desktop_region_bytes, 16_384);

            let decoded = RingHeader::from_bytes(&hdr.to_bytes()).expect("decode v3 header");
            assert_eq!(decoded, hdr);
            assert_eq!(RingLayout::from_header(&decoded).expect("rebuild"), layout);

            let writer = ShmRingWriter::create("dw989-v3", layout).expect("create v3 memfd");
            let payload = make_pattern(257, 0x42);
            writer
                .write_slot_desktop_payload(1, 64, &payload)
                .expect("write slot 1 desktop payload");

            let reader = ShmRingReader::from_fd(
                writer.try_clone_fd().expect("clone fd"),
                writer.byte_size(),
            )
            .expect("open v3 reader");
            let mut out = Vec::new();
            reader
                .read_slot_desktop_payload(
                    DesktopPayloadRange {
                        slot_idx: 1,
                        offset: 64,
                        len: payload.len(),
                    },
                    &mut out,
                )
                .expect("read slot 1 desktop payload");
            assert_eq!(out, payload);

            assert!(matches!(
                reader.read_slot_desktop_payload(
                    DesktopPayloadRange {
                        slot_idx: 1,
                        offset: 16_300,
                        len: 128,
                    },
                    &mut out,
                ),
                Err(ShmRingError::DesktopPayloadOutOfBounds { .. })
            ));
        }
    }

    #[test]
    fn desktop_ring_v3_rejects_bad_header_and_preserves_v1_v2() {
        let v1 = RingLayout::new(8, 16, 16).expect("v1");
        assert_eq!(v1.to_header().version, RING_VERSION);
        let v2 = RingLayout::with_image_region(8, 16, 16, 1024).expect("v2");
        assert_eq!(v2.to_header().version, RING_VERSION_IMAGES);

        let v3 = RingLayout::from_region_spec(crate::shm_ring::RingRegionSpec {
            max_instances: 8,
            atlas_width: 16,
            atlas_max_height: 16,
            image_region_bytes: 0,
            desktop_region_bytes: 1024,
        })
        .expect("v3");
        let mut zero_desktop = v3.to_header().to_bytes();
        zero_desktop[52..56].copy_from_slice(&0_u32.to_le_bytes());
        assert!(matches!(
            RingHeader::from_bytes(&zero_desktop),
            Err(ShmRingError::InvalidHeader { .. })
        ));

        let mut bad_reserved = v3.to_header().to_bytes();
        bad_reserved[60] = 1;
        assert!(matches!(
            RingHeader::from_bytes(&bad_reserved),
            Err(ShmRingError::InvalidHeader { .. })
        ));

        let commit = DesktopCommitMeta {
            slot_idx: 0,
            frame_seq: 1,
            payload_offset: 900,
            payload_bytes: 200,
            ..DesktopCommitMeta::default()
        };
        assert!(matches!(
            v3.validate_desktop_commit(&commit),
            Err(ShmRingError::DesktopPayloadOutOfBounds { .. })
        ));
    }
}
