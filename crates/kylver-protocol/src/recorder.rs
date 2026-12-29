// SPDX-License-Identifier: MIT

use std::mem::MaybeUninit;
use std::os::fd::{BorrowedFd, OwnedFd};
use std::os::unix::net::UnixStream;

use rustix::io::Errno;
use rustix::net::{
    RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags, SendAncillaryBuffer,
    SendAncillaryMessage, SendFlags, recvmsg, sendmsg,
};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::ipc::CaptureAudioMode;

pub const MAX_RECORDER_MSG_BYTES: usize = 1024 * 1024;
pub const MAX_RECORDER_FDS: usize = 16;

const HEADER_LEN: usize = 4;

const DRM_FORMAT_NV12: u32 = u32::from_le_bytes(*b"NV12");
const DRM_FORMAT_P010: u32 = u32::from_le_bytes(*b"P010");
const DRM_FORMAT_XRGB8888: u32 = u32::from_le_bytes(*b"XR24");
const DRM_FORMAT_XBGR2101010: u32 = u32::from_le_bytes(*b"XB30");
const DRM_FORMAT_ABGR8888: u32 = u32::from_le_bytes(*b"AB24");

#[derive(Debug, Error)]
pub enum RecorderProtocolError {
    #[error("recorder IPC reached end of stream")]
    Eof,
    #[error("truncated recorder IPC header: expected {HEADER_LEN} bytes, got {got}")]
    TruncatedHeader { got: usize },
    #[error("truncated recorder IPC payload: expected {expected} bytes, got {got}")]
    TruncatedPayload { expected: usize, got: usize },
    #[error("recorder IPC payload size {len} exceeds maximum {max} bytes")]
    PayloadTooLarge { len: usize, max: usize },
    #[error("recorder IPC payload length must be non-zero")]
    EmptyPayload,
    #[error("recorder IPC file descriptor count {count} exceeds maximum {max}")]
    TooManyFds { count: usize, max: usize },
    #[error("recorder IPC ancillary file descriptors were truncated")]
    FdTruncated,
    #[error("recorder IPC JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("recorder IPC I/O error: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RecordingRingFormat {
    #[default]
    Auto,
    Nv12,
    P010,
    Xrgb8888,
    Xbgr2101010,
    MemFdAbgr8888,
    MemFdXbgr2101010,
}

impl RecordingRingFormat {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Nv12 => "nv12",
            Self::P010 => "p010",
            Self::Xrgb8888 => "xrgb8888",
            Self::Xbgr2101010 => "xbgr2101010",
            Self::MemFdAbgr8888 => "memfd-abgr8888",
            Self::MemFdXbgr2101010 => "memfd-xbgr2101010",
        }
    }

    #[must_use]
    pub const fn is_memfd(self) -> bool {
        matches!(self, Self::MemFdAbgr8888 | Self::MemFdXbgr2101010)
    }

    #[must_use]
    pub const fn is_hdr10(self) -> bool {
        matches!(
            self,
            Self::P010 | Self::Xbgr2101010 | Self::MemFdXbgr2101010
        )
    }

    #[must_use]
    pub const fn is_planar(self) -> bool {
        matches!(self, Self::Nv12 | Self::P010)
    }

    #[must_use]
    pub const fn plane_count(self) -> usize {
        match self {
            Self::Auto => 0,
            Self::Nv12 | Self::P010 => 2,
            Self::Xrgb8888 | Self::Xbgr2101010 | Self::MemFdAbgr8888 | Self::MemFdXbgr2101010 => 1,
        }
    }

    #[must_use]
    pub const fn drm_fourcc(self) -> Option<u32> {
        match self {
            Self::Auto => None,
            Self::Nv12 => Some(DRM_FORMAT_NV12),
            Self::P010 => Some(DRM_FORMAT_P010),
            Self::Xrgb8888 => Some(DRM_FORMAT_XRGB8888),
            Self::Xbgr2101010 | Self::MemFdXbgr2101010 => Some(DRM_FORMAT_XBGR2101010),
            Self::MemFdAbgr8888 => Some(DRM_FORMAT_ABGR8888),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaneLayout {
    pub offset: u32,
    pub stride: u32,
    pub size: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlotLayout {
    pub planes: Vec<PlaneLayout>,
    pub modifier: u64,
}

impl SlotLayout {
    #[must_use]
    pub fn total_mapped_bytes(&self) -> Option<usize> {
        let mut end = 0usize;
        for plane in &self.planes {
            let plane_end = usize::try_from(plane.offset)
                .ok()?
                .checked_add(usize::try_from(plane.size).ok()?)?;
            end = end.max(plane_end);
        }
        Some(end)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Hdr10Metadata {
    pub display_peak_nits: f32,
    pub display_min_nits: f32,
    pub max_fall_nits: f32,
    // CIE 1931 xy chromaticities ordered [R, G, B] to match AVMasteringDisplayMetadata.
    pub primaries: [[f32; 2]; 3],
    pub white_point: [f32; 2],
}

impl Default for Hdr10Metadata {
    fn default() -> Self {
        Self {
            display_peak_nits: 1000.0,
            display_min_nits: 0.005,
            max_fall_nits: 400.0,
            primaries: [[0.7080, 0.2920], [0.1700, 0.7970], [0.1310, 0.0460]],
            white_point: [0.3127, 0.3290],
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecorderGpuInfo {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub render_node_path: Option<String>,
    #[serde(default)]
    pub is_nvidia: bool,
    #[serde(default)]
    pub is_software: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RecorderStartConfig {
    pub output_path: String,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    #[serde(default)]
    pub audio: CaptureAudioMode,
    #[serde(default)]
    pub is_hdr10: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hdr_metadata: Option<Hdr10Metadata>,
    #[serde(default)]
    pub ring_format: RecordingRingFormat,
    #[serde(default)]
    pub slots: Vec<SlotLayout>,
    #[serde(default)]
    pub gpu: RecorderGpuInfo,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_encoder: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecorderProbeResult {
    pub sdr_encoder: String,
    pub sdr_backend: String,
    pub sdr_zero_copy: bool,
    pub sdr_ring_format: RecordingRingFormat,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hdr10_encoder: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hdr10_backend: Option<String>,
    #[serde(default)]
    pub hdr10_zero_copy: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hdr10_ring_format: Option<RecordingRingFormat>,
    #[serde(default)]
    pub vulkan_video_supported: bool,
    #[serde(default)]
    pub vaapi_supported: bool,
    #[serde(default)]
    pub libav_available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_notice: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "kebab-case")]
pub enum RecorderCommand {
    Start(RecorderStartConfig),
    AttachSlots {
        ring_format: RecordingRingFormat,
        slots: Vec<SlotLayout>,
    },
    Frame {
        slot_idx: u32,
        pts_ns: u64,
        seq: u64,
    },
    Stop {
        final_pts_ns: u64,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "kebab-case")]
pub enum RecorderEvent {
    Ready {
        encoder: String,
        backend: String,
        zero_copy: bool,
        ring_format: RecordingRingFormat,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fallback_notice: Option<String>,
    },
    SlotReleased {
        slot_idx: u32,
        frames_written: u64,
    },
    Finished {
        frames: u64,
        duration_ms: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    Error {
        message: String,
    },
}

pub fn send_recorder_msg<T: Serialize>(
    stream: &UnixStream,
    msg: &T,
    fds: &[BorrowedFd<'_>],
) -> Result<(), RecorderProtocolError> {
    if fds.len() > MAX_RECORDER_FDS {
        return Err(RecorderProtocolError::TooManyFds {
            count: fds.len(),
            max: MAX_RECORDER_FDS,
        });
    }
    let payload = serde_json::to_vec(msg)?;
    if payload.is_empty() {
        return Err(RecorderProtocolError::EmptyPayload);
    }
    if payload.len() > MAX_RECORDER_MSG_BYTES {
        return Err(RecorderProtocolError::PayloadTooLarge {
            len: payload.len(),
            max: MAX_RECORDER_MSG_BYTES,
        });
    }
    let len_u32 =
        u32::try_from(payload.len()).map_err(|_| RecorderProtocolError::PayloadTooLarge {
            len: payload.len(),
            max: MAX_RECORDER_MSG_BYTES,
        })?;
    let mut frame = Vec::with_capacity(HEADER_LEN + payload.len());
    frame.extend_from_slice(&len_u32.to_le_bytes());
    frame.extend_from_slice(&payload);

    let mut written = 0usize;
    let mut fds_pending = !fds.is_empty();
    let mut control_space =
        vec![MaybeUninit::<u8>::uninit(); rustix::cmsg_space!(ScmRights(MAX_RECORDER_FDS))];

    while written < frame.len() {
        let iov = [std::io::IoSlice::new(&frame[written..])];
        let res = if fds_pending {
            let mut cmsg = SendAncillaryBuffer::new(&mut control_space);
            if !cmsg.push(SendAncillaryMessage::ScmRights(fds)) {
                return Err(RecorderProtocolError::TooManyFds {
                    count: fds.len(),
                    max: MAX_RECORDER_FDS,
                });
            }
            sendmsg(stream, &iov, &mut cmsg, SendFlags::NOSIGNAL)
        } else {
            let mut empty = SendAncillaryBuffer::default();
            sendmsg(stream, &iov, &mut empty, SendFlags::NOSIGNAL)
        };
        match res {
            Ok(0) => {
                return Err(RecorderProtocolError::Io(std::io::Error::from(
                    std::io::ErrorKind::WriteZero,
                )));
            }
            Ok(n) => {
                written += n;
                fds_pending = false;
            }
            Err(Errno::INTR) => continue,
            Err(err) => return Err(RecorderProtocolError::Io(std::io::Error::from(err))),
        }
    }
    Ok(())
}

pub fn recv_recorder_msg<T: DeserializeOwned>(
    stream: &UnixStream,
) -> Result<(T, Vec<OwnedFd>), RecorderProtocolError> {
    let mut fds = Vec::new();
    let mut header = [0u8; HEADER_LEN];
    let mut got_header = 0usize;

    while got_header < HEADER_LEN {
        let n = recv_chunk(stream, &mut header[got_header..], &mut fds)?;
        if n == 0 {
            return if got_header == 0 {
                Err(RecorderProtocolError::Eof)
            } else {
                Err(RecorderProtocolError::TruncatedHeader { got: got_header })
            };
        }
        got_header += n;
    }

    let len = u32::from_le_bytes(header) as usize;
    if len == 0 {
        return Err(RecorderProtocolError::EmptyPayload);
    }
    if len > MAX_RECORDER_MSG_BYTES {
        return Err(RecorderProtocolError::PayloadTooLarge {
            len,
            max: MAX_RECORDER_MSG_BYTES,
        });
    }

    let mut payload = vec![0u8; len];
    let mut got_payload = 0usize;
    while got_payload < len {
        let n = recv_chunk(stream, &mut payload[got_payload..], &mut fds)?;
        if n == 0 {
            return Err(RecorderProtocolError::TruncatedPayload {
                expected: len,
                got: got_payload,
            });
        }
        got_payload += n;
    }

    let msg = serde_json::from_slice(&payload)?;
    Ok((msg, fds))
}

fn recv_chunk(
    stream: &UnixStream,
    buf: &mut [u8],
    fds: &mut Vec<OwnedFd>,
) -> Result<usize, RecorderProtocolError> {
    let mut control_space =
        vec![MaybeUninit::<u8>::uninit(); rustix::cmsg_space!(ScmRights(MAX_RECORDER_FDS))];
    loop {
        let mut iov = [std::io::IoSliceMut::new(buf)];
        let mut cmsg = RecvAncillaryBuffer::new(&mut control_space);
        match recvmsg(stream, &mut iov, &mut cmsg, RecvFlags::CMSG_CLOEXEC) {
            Ok(result) => {
                if result.flags.contains(ReturnFlags::CTRUNC) {
                    return Err(RecorderProtocolError::FdTruncated);
                }
                for item in cmsg.drain() {
                    if let RecvAncillaryMessage::ScmRights(iter) = item {
                        for fd in iter {
                            if fds.len() >= MAX_RECORDER_FDS {
                                return Err(RecorderProtocolError::TooManyFds {
                                    count: fds.len() + 1,
                                    max: MAX_RECORDER_FDS,
                                });
                            }
                            fds.push(fd);
                        }
                    }
                }
                return Ok(result.bytes);
            }
            Err(Errno::INTR) => continue,
            Err(err) => return Err(RecorderProtocolError::Io(std::io::Error::from(err))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::os::fd::AsFd;
    use std::os::unix::fs::FileExt;
    use std::os::unix::net::UnixStream;

    #[test]
    fn round_trip_start_with_multiple_scm_rights_fds() {
        let (tx, rx) = UnixStream::pair().expect("pair");
        let f0 = tempfile::tempfile().expect("f0");
        let f1 = tempfile::tempfile().expect("f1");
        let f2 = tempfile::tempfile().expect("f2");
        f0.write_all_at(b"slot-0", 0).expect("write f0");
        f1.write_all_at(b"slot-1", 0).expect("write f1");
        f2.write_all_at(b"slot-2", 0).expect("write f2");

        let cfg = RecorderStartConfig {
            output_path: "/tmp/out.mp4".to_owned(),
            width: 1920,
            height: 1080,
            fps: 60,
            audio: CaptureAudioMode::Both,
            is_hdr10: true,
            hdr_metadata: Some(Hdr10Metadata::default()),
            ring_format: RecordingRingFormat::P010,
            slots: vec![
                SlotLayout {
                    planes: vec![
                        PlaneLayout {
                            offset: 0,
                            stride: 3840,
                            size: 3840 * 1080,
                        },
                        PlaneLayout {
                            offset: 3840 * 1080,
                            stride: 3840,
                            size: 3840 * 540,
                        },
                    ],
                    modifier: 0x100,
                };
                3
            ],
            gpu: RecorderGpuInfo {
                render_node_path: Some("/dev/dri/renderD128".to_owned()),
                is_nvidia: false,
                is_software: false,
            },
            preferred_encoder: Some("hevc_vaapi".to_owned()),
        };

        let fds = [f0.as_fd(), f1.as_fd(), f2.as_fd()];
        send_recorder_msg(&tx, &RecorderCommand::Start(cfg.clone()), &fds).expect("send");
        let (msg, recv_fds): (RecorderCommand, Vec<OwnedFd>) =
            recv_recorder_msg(&rx).expect("recv");
        assert_eq!(msg, RecorderCommand::Start(cfg));
        assert_eq!(recv_fds.len(), 3);

        for (idx, fd) in recv_fds.into_iter().enumerate() {
            let file = std::fs::File::from(fd);
            let mut buf = [0u8; 6];
            file.read_exact_at(&mut buf, 0).expect("read back");
            assert_eq!(&buf, format!("slot-{idx}").as_bytes());
        }
    }

    #[test]
    fn round_trip_events_and_commands_without_fds() {
        let (tx, rx) = UnixStream::pair().expect("pair");
        let ready = RecorderEvent::Ready {
            encoder: "libx265".to_owned(),
            backend: "software".to_owned(),
            zero_copy: false,
            ring_format: RecordingRingFormat::MemFdXbgr2101010,
            fallback_notice: Some("using software fallback".to_owned()),
        };
        send_recorder_msg(&tx, &ready, &[]).expect("send ready");
        let (got, fds): (RecorderEvent, Vec<OwnedFd>) = recv_recorder_msg(&rx).expect("recv ready");
        assert_eq!(got, ready);
        assert!(fds.is_empty());

        let frame = RecorderCommand::Frame {
            slot_idx: 2,
            pts_ns: 16_666_667,
            seq: 42,
        };
        send_recorder_msg(&tx, &frame, &[]).expect("send frame");
        let (got_cmd, _): (RecorderCommand, Vec<OwnedFd>) =
            recv_recorder_msg(&rx).expect("recv frame");
        assert_eq!(got_cmd, frame);
    }

    #[test]
    fn handles_eof_truncated_header_and_truncated_payload() {
        let (tx, rx) = UnixStream::pair().expect("pair");
        drop(tx);
        let err = recv_recorder_msg::<RecorderCommand>(&rx).expect_err("eof");
        assert!(matches!(err, RecorderProtocolError::Eof));

        let (mut tx, rx) = UnixStream::pair().expect("pair");
        tx.write_all(&[1, 2]).expect("partial header");
        drop(tx);
        let err = recv_recorder_msg::<RecorderCommand>(&rx).expect_err("trunc header");
        assert!(matches!(
            err,
            RecorderProtocolError::TruncatedHeader { got: 2 }
        ));

        let (mut tx, rx) = UnixStream::pair().expect("pair");
        tx.write_all(&20u32.to_le_bytes()).expect("len");
        tx.write_all(b"{\"cmd\":").expect("partial payload");
        drop(tx);
        let err = recv_recorder_msg::<RecorderCommand>(&rx).expect_err("trunc payload");
        assert!(matches!(
            err,
            RecorderProtocolError::TruncatedPayload {
                expected: 20,
                got: 7
            }
        ));
    }

    #[test]
    fn rejects_oversize_empty_and_too_many_fds() {
        let (mut tx, rx) = UnixStream::pair().expect("pair");
        tx.write_all(&(MAX_RECORDER_MSG_BYTES as u32 + 1).to_le_bytes())
            .expect("oversize header");
        let err = recv_recorder_msg::<RecorderCommand>(&rx).expect_err("oversize");
        assert!(matches!(err, RecorderProtocolError::PayloadTooLarge { .. }));

        let (mut tx, rx) = UnixStream::pair().expect("pair");
        tx.write_all(&0u32.to_le_bytes()).expect("empty header");
        let err = recv_recorder_msg::<RecorderCommand>(&rx).expect_err("empty");
        assert!(matches!(err, RecorderProtocolError::EmptyPayload));

        let (tx, _rx) = UnixStream::pair().expect("pair");
        let oversized_json = "x".repeat(MAX_RECORDER_MSG_BYTES);
        let err = send_recorder_msg(
            &tx,
            &RecorderEvent::Error {
                message: oversized_json,
            },
            &[],
        )
        .expect_err("send oversize");
        assert!(matches!(err, RecorderProtocolError::PayloadTooLarge { .. }));

        let files: Vec<std::fs::File> = (0..=MAX_RECORDER_FDS)
            .map(|_| tempfile::tempfile().expect("tmp"))
            .collect();
        let fds: Vec<BorrowedFd<'_>> = files.iter().map(AsFd::as_fd).collect();
        let err = send_recorder_msg(&tx, &RecorderCommand::Stop { final_pts_ns: 0 }, &fds)
            .expect_err("too many fds");
        assert!(matches!(err, RecorderProtocolError::TooManyFds { .. }));
    }

    #[test]
    fn ring_format_helpers_match_drm_and_plane_layouts() {
        assert_eq!(RecordingRingFormat::Nv12.plane_count(), 2);
        assert_eq!(RecordingRingFormat::P010.plane_count(), 2);
        assert!(RecordingRingFormat::P010.is_hdr10());
        assert!(RecordingRingFormat::MemFdXbgr2101010.is_memfd());
        assert!(RecordingRingFormat::MemFdXbgr2101010.is_hdr10());
        assert_eq!(
            RecordingRingFormat::MemFdAbgr8888.drm_fourcc(),
            Some(DRM_FORMAT_ABGR8888)
        );
        assert_eq!(RecordingRingFormat::Auto.drm_fourcc(), None);
        assert!(!RecordingRingFormat::Xrgb8888.is_planar());
    }
}
