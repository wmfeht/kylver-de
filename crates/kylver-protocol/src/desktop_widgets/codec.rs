// SPDX-License-Identifier: MIT

use super::records::{
    DesktopCapabilities, DesktopFrameSample, DesktopPresentedAck, DesktopRejectedDiagnostic,
    DesktopVisibilityUpdate, WireRect,
};
use super::{
    DESKTOP_WIRE_MAGIC, DESKTOP_WIRE_VERSION, DesktopWireError, FEATURE_KNOWN_MASK,
    MAX_DESKTOP_PAYLOAD_BYTES, MAX_DIAGNOSTIC_MESSAGE_BYTES, MAX_MESHES_PER_PLANE,
    MAX_TRACKS_PER_PLANE, MAX_WIDGETS_PER_OUTPUT,
};

pub const HEADER_SIZE: usize = 16;
pub const CAPABILITIES_WIRE_SIZE: usize = HEADER_SIZE + 20;
pub const VISIBILITY_UPDATE_WIRE_SIZE: usize = HEADER_SIZE + 14;
pub const FRAME_SAMPLE_WIRE_SIZE: usize = HEADER_SIZE + 28;
pub const PRESENTED_ACK_WIRE_SIZE: usize = HEADER_SIZE + 25;

#[repr(u16)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WireFrameKind {
    Capabilities = 1,
    SceneRevision = 2,
    VisibilityUpdate = 3,
    FrameSample = 4,
    PresentedAck = 5,
    RejectedDiagnostic = 6,
}

pub(crate) const KIND_CAPABILITIES: WireFrameKind = WireFrameKind::Capabilities;
pub(crate) const KIND_SCENE_REVISION: WireFrameKind = WireFrameKind::SceneRevision;
pub(crate) const KIND_VISIBILITY_UPDATE: WireFrameKind = WireFrameKind::VisibilityUpdate;
pub(crate) const KIND_FRAME_SAMPLE: WireFrameKind = WireFrameKind::FrameSample;
pub(crate) const KIND_PRESENTED_ACK: WireFrameKind = WireFrameKind::PresentedAck;
pub(crate) const KIND_REJECTED_DIAGNOSTIC: WireFrameKind = WireFrameKind::RejectedDiagnostic;

pub(crate) struct WireWriter {
    buf: Vec<u8>,
}

impl WireWriter {
    pub(crate) fn with_capacity(cap: usize) -> Self {
        Self {
            buf: Vec::with_capacity(cap),
        }
    }

    pub(crate) fn write_header(&mut self, kind: WireFrameKind) {
        self.buf.extend_from_slice(&DESKTOP_WIRE_MAGIC);
        self.write_u16(DESKTOP_WIRE_VERSION);
        self.write_u16(kind as u16);
        self.write_u32(0);
    }

    pub(crate) fn write_u8(&mut self, v: u8) {
        self.buf.push(v);
    }

    pub(crate) fn write_bool(&mut self, v: bool) {
        self.buf.push(u8::from(v));
    }

    pub(crate) fn write_u16(&mut self, v: u16) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    pub(crate) fn write_u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    pub(crate) fn write_i32(&mut self, v: i32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    pub(crate) fn write_u64(&mut self, v: u64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    pub(crate) fn write_f32(&mut self, v: f32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    pub(crate) fn write_rect(&mut self, r: WireRect) {
        self.write_f32(r.x);
        self.write_f32(r.y);
        self.write_f32(r.width);
        self.write_f32(r.height);
    }

    pub(crate) fn write_bytes(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    pub(crate) fn finish(self) -> Result<Vec<u8>, DesktopWireError> {
        if self.buf.len() > MAX_DESKTOP_PAYLOAD_BYTES {
            return Err(DesktopWireError::LimitExceeded {
                field: "payload_bytes",
                actual: self.buf.len(),
                max: MAX_DESKTOP_PAYLOAD_BYTES,
            });
        }
        Ok(self.buf)
    }
}

pub(crate) struct WireReader<'a> {
    data: &'a [u8],
    offset: usize,
}

impl<'a> WireReader<'a> {
    pub(crate) fn new(data: &'a [u8]) -> Result<Self, DesktopWireError> {
        if data.len() > MAX_DESKTOP_PAYLOAD_BYTES {
            return Err(DesktopWireError::LimitExceeded {
                field: "payload_bytes",
                actual: data.len(),
                max: MAX_DESKTOP_PAYLOAD_BYTES,
            });
        }
        Ok(Self { data, offset: 0 })
    }

    pub(crate) fn read_header(
        &mut self,
        expected_kind: WireFrameKind,
    ) -> Result<(), DesktopWireError> {
        let magic = self.read_bytes(8)?;
        if magic != DESKTOP_WIRE_MAGIC {
            return Err(DesktopWireError::InvalidMagic);
        }
        let version = self.read_u16()?;
        if version != DESKTOP_WIRE_VERSION {
            return Err(DesktopWireError::UnsupportedVersion(version));
        }
        let kind = self.read_u16()?;
        if kind != expected_kind as u16 {
            return Err(DesktopWireError::InvalidFrameKind(kind));
        }
        let reserved = self.read_u32()?;
        if reserved != 0 {
            return Err(DesktopWireError::NonZeroReserved);
        }
        Ok(())
    }

    pub(crate) fn read_bytes(&mut self, len: usize) -> Result<&'a [u8], DesktopWireError> {
        let end = self
            .offset
            .checked_add(len)
            .ok_or(DesktopWireError::Overflow("wire_offset"))?;
        if end > self.data.len() {
            return Err(DesktopWireError::Truncated {
                offset: self.offset,
                needed: len,
                available: self.data.len().saturating_sub(self.offset),
            });
        }
        let slice = &self.data[self.offset..end];
        self.offset = end;
        Ok(slice)
    }

    pub(crate) fn read_u8(&mut self) -> Result<u8, DesktopWireError> {
        Ok(self.read_bytes(1)?[0])
    }

    pub(crate) fn read_bool(&mut self, field: &'static str) -> Result<bool, DesktopWireError> {
        match self.read_u8()? {
            0 => Ok(false),
            1 => Ok(true),
            other => Err(DesktopWireError::InvalidEnumTag {
                field,
                value: other,
            }),
        }
    }

    pub(crate) fn read_u16(&mut self) -> Result<u16, DesktopWireError> {
        let b = self.read_bytes(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    pub(crate) fn read_u32(&mut self) -> Result<u32, DesktopWireError> {
        let b = self.read_bytes(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    pub(crate) fn read_i32(&mut self) -> Result<i32, DesktopWireError> {
        let b = self.read_bytes(4)?;
        Ok(i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    pub(crate) fn read_u64(&mut self) -> Result<u64, DesktopWireError> {
        let b = self.read_bytes(8)?;
        Ok(u64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    pub(crate) fn read_f32(&mut self, field: &'static str) -> Result<f32, DesktopWireError> {
        let b = self.read_bytes(4)?;
        let val = f32::from_le_bytes([b[0], b[1], b[2], b[3]]);
        if !val.is_finite() {
            return Err(DesktopWireError::NonFiniteFloat { field });
        }
        Ok(val)
    }

    pub(crate) fn read_rect(&mut self, field: &'static str) -> Result<WireRect, DesktopWireError> {
        let rect = WireRect::new(
            self.read_f32(field)?,
            self.read_f32(field)?,
            self.read_f32(field)?,
            self.read_f32(field)?,
        );
        validate_rect(rect, field)?;
        Ok(rect)
    }

    pub(crate) fn finish(self) -> Result<(), DesktopWireError> {
        let rem = self.data.len().saturating_sub(self.offset);
        if rem != 0 {
            return Err(DesktopWireError::TrailingBytes(rem));
        }
        Ok(())
    }
}

pub(crate) fn validate_rect(rect: WireRect, field: &'static str) -> Result<(), DesktopWireError> {
    if ![rect.x, rect.y, rect.width, rect.height]
        .into_iter()
        .all(f32::is_finite)
    {
        return Err(DesktopWireError::NonFiniteFloat { field });
    }
    if rect.width < 0.0 || rect.height < 0.0 {
        return Err(DesktopWireError::InvalidRect(field));
    }
    Ok(())
}

pub(crate) fn validate_opacity(val: f32, field: &'static str) -> Result<(), DesktopWireError> {
    if !val.is_finite() {
        return Err(DesktopWireError::NonFiniteFloat { field });
    }
    if !(0.0..=1.0).contains(&val) {
        return Err(DesktopWireError::InvalidOpacity(field));
    }
    Ok(())
}

pub(crate) fn validate_radius(val: f32, field: &'static str) -> Result<(), DesktopWireError> {
    if !val.is_finite() {
        return Err(DesktopWireError::NonFiniteFloat { field });
    }
    if val < 0.0 {
        return Err(DesktopWireError::InvalidRadius(field));
    }
    Ok(())
}

pub fn encode_capabilities(caps: &DesktopCapabilities) -> Result<Vec<u8>, DesktopWireError> {
    validate_capabilities(caps)?;
    let mut w = WireWriter::with_capacity(CAPABILITIES_WIRE_SIZE);
    w.write_header(KIND_CAPABILITIES);
    w.write_u32(caps.feature_bits);
    w.write_u32(caps.max_widgets);
    w.write_u32(caps.max_meshes);
    w.write_u32(caps.max_tracks);
    w.write_u32(caps.max_payload_bytes);
    w.finish()
}

pub fn decode_capabilities(bytes: &[u8]) -> Result<DesktopCapabilities, DesktopWireError> {
    let mut r = WireReader::new(bytes)?;
    r.read_header(KIND_CAPABILITIES)?;
    let caps = DesktopCapabilities {
        feature_bits: r.read_u32()?,
        max_widgets: r.read_u32()?,
        max_meshes: r.read_u32()?,
        max_tracks: r.read_u32()?,
        max_payload_bytes: r.read_u32()?,
    };
    r.finish()?;
    validate_capabilities(&caps)?;
    Ok(caps)
}

fn validate_capabilities(caps: &DesktopCapabilities) -> Result<(), DesktopWireError> {
    if caps.feature_bits & !FEATURE_KNOWN_MASK != 0 {
        return Err(DesktopWireError::UnknownFlags {
            field: "feature_bits",
            value: caps.feature_bits,
        });
    }
    if caps.max_widgets as usize > MAX_WIDGETS_PER_OUTPUT {
        return Err(DesktopWireError::LimitExceeded {
            field: "max_widgets",
            actual: caps.max_widgets as usize,
            max: MAX_WIDGETS_PER_OUTPUT,
        });
    }
    if caps.max_meshes as usize > MAX_MESHES_PER_PLANE {
        return Err(DesktopWireError::LimitExceeded {
            field: "max_meshes",
            actual: caps.max_meshes as usize,
            max: MAX_MESHES_PER_PLANE,
        });
    }
    if caps.max_tracks as usize > MAX_TRACKS_PER_PLANE {
        return Err(DesktopWireError::LimitExceeded {
            field: "max_tracks",
            actual: caps.max_tracks as usize,
            max: MAX_TRACKS_PER_PLANE,
        });
    }
    if caps.max_payload_bytes as usize > MAX_DESKTOP_PAYLOAD_BYTES {
        return Err(DesktopWireError::LimitExceeded {
            field: "max_payload_bytes",
            actual: caps.max_payload_bytes as usize,
            max: MAX_DESKTOP_PAYLOAD_BYTES,
        });
    }
    Ok(())
}

pub fn encode_visibility_update(
    update: &DesktopVisibilityUpdate,
) -> Result<Vec<u8>, DesktopWireError> {
    if update.widget_slot as usize >= MAX_WIDGETS_PER_OUTPUT {
        return Err(DesktopWireError::OutOfRange {
            field: "visibility.widget_slot",
            value: update.widget_slot as usize,
        });
    }
    let mut w = WireWriter::with_capacity(VISIBILITY_UPDATE_WIRE_SIZE);
    w.write_header(KIND_VISIBILITY_UPDATE);
    w.write_u64(update.generation);
    w.write_u16(update.widget_slot);
    w.write_bool(update.visible);
    w.write_bool(update.occluded);
    w.write_bool(update.capture_active);
    w.write_u8(0);
    w.finish()
}

pub fn decode_visibility_update(bytes: &[u8]) -> Result<DesktopVisibilityUpdate, DesktopWireError> {
    let mut r = WireReader::new(bytes)?;
    r.read_header(KIND_VISIBILITY_UPDATE)?;
    let generation = r.read_u64()?;
    let widget_slot = r.read_u16()?;
    if widget_slot as usize >= MAX_WIDGETS_PER_OUTPUT {
        return Err(DesktopWireError::OutOfRange {
            field: "visibility.widget_slot",
            value: widget_slot as usize,
        });
    }
    let visible = r.read_bool("visibility.visible")?;
    let occluded = r.read_bool("visibility.occluded")?;
    let capture_active = r.read_bool("visibility.capture_active")?;
    let pad = r.read_u8()?;
    if pad != 0 {
        return Err(DesktopWireError::NonZeroReserved);
    }
    r.finish()?;
    Ok(DesktopVisibilityUpdate {
        generation,
        widget_slot,
        visible,
        occluded,
        capture_active,
    })
}

pub fn encode_frame_sample(sample: &DesktopFrameSample) -> Result<Vec<u8>, DesktopWireError> {
    let mut w = WireWriter::with_capacity(FRAME_SAMPLE_WIRE_SIZE);
    w.write_header(KIND_FRAME_SAMPLE);
    w.write_u64(sample.generation);
    w.write_u64(sample.output_id_hash);
    w.write_u64(sample.monotonic_ms);
    w.write_u32(sample.refresh_mhz);
    w.finish()
}

pub fn decode_frame_sample(bytes: &[u8]) -> Result<DesktopFrameSample, DesktopWireError> {
    let mut r = WireReader::new(bytes)?;
    r.read_header(KIND_FRAME_SAMPLE)?;
    let sample = DesktopFrameSample {
        generation: r.read_u64()?,
        output_id_hash: r.read_u64()?,
        monotonic_ms: r.read_u64()?,
        refresh_mhz: r.read_u32()?,
    };
    r.finish()?;
    Ok(sample)
}

pub fn encode_presented_ack(ack: &DesktopPresentedAck) -> Result<Vec<u8>, DesktopWireError> {
    let mut w = WireWriter::with_capacity(PRESENTED_ACK_WIRE_SIZE);
    w.write_header(KIND_PRESENTED_ACK);
    w.write_u64(ack.scene_seq);
    w.write_u64(ack.generation);
    w.write_u64(ack.monotonic_ms);
    w.write_bool(ack.input_applied);
    w.finish()
}

pub fn decode_presented_ack(bytes: &[u8]) -> Result<DesktopPresentedAck, DesktopWireError> {
    let mut r = WireReader::new(bytes)?;
    r.read_header(KIND_PRESENTED_ACK)?;
    let ack = DesktopPresentedAck {
        scene_seq: r.read_u64()?,
        generation: r.read_u64()?,
        monotonic_ms: r.read_u64()?,
        input_applied: r.read_bool("ack.input_applied")?,
    };
    r.finish()?;
    Ok(ack)
}

pub fn encode_rejected_diagnostic(
    diag: &DesktopRejectedDiagnostic,
) -> Result<Vec<u8>, DesktopWireError> {
    if diag.message.len() > MAX_DIAGNOSTIC_MESSAGE_BYTES {
        return Err(DesktopWireError::LimitExceeded {
            field: "diagnostic.message",
            actual: diag.message.len(),
            max: MAX_DIAGNOSTIC_MESSAGE_BYTES,
        });
    }
    let mut w = WireWriter::with_capacity(HEADER_SIZE + 28 + diag.message.len());
    w.write_header(KIND_REJECTED_DIAGNOSTIC);
    w.write_u64(diag.scene_seq);
    w.write_u64(diag.generation);
    w.write_u8(diag.record_kind);
    w.write_u32(diag.record_index);
    w.write_u32(diag.error_code);
    let msg_len = u16::try_from(diag.message.len())
        .map_err(|_| DesktopWireError::Overflow("diagnostic.message_len"))?;
    w.write_u16(msg_len);
    w.write_bytes(diag.message.as_bytes());
    w.finish()
}

pub fn decode_rejected_diagnostic(
    bytes: &[u8],
) -> Result<DesktopRejectedDiagnostic, DesktopWireError> {
    let mut r = WireReader::new(bytes)?;
    r.read_header(KIND_REJECTED_DIAGNOSTIC)?;
    let scene_seq = r.read_u64()?;
    let generation = r.read_u64()?;
    let record_kind = r.read_u8()?;
    let record_index = r.read_u32()?;
    let error_code = r.read_u32()?;
    let msg_len = r.read_u16()? as usize;
    if msg_len > MAX_DIAGNOSTIC_MESSAGE_BYTES {
        return Err(DesktopWireError::LimitExceeded {
            field: "diagnostic.message",
            actual: msg_len,
            max: MAX_DIAGNOSTIC_MESSAGE_BYTES,
        });
    }
    let raw = r.read_bytes(msg_len)?;
    let message = std::str::from_utf8(raw)
        .map_err(|_| DesktopWireError::InvalidUtf8)?
        .to_owned();
    r.finish()?;
    Ok(DesktopRejectedDiagnostic {
        scene_seq,
        generation,
        record_kind,
        record_index,
        error_code,
        message,
    })
}
