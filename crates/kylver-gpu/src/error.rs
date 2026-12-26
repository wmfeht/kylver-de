// SPDX-License-Identifier: MIT

use kylver_protocol::shm_ring::ShmRingError;
use thiserror::Error;

use crate::panel_host::PanelId;

#[derive(Debug, Error)]
pub enum GpuError {
    #[error("failed to initialize GPU host context: {0}")]
    DeviceInit(String),

    #[error("GPU device lost; recreate host context before rendering")]
    DeviceLost,

    #[error("failed to initialize Rune renderer: {0}")]
    RendererInit(String),

    #[error("shm ring error: {0}")]
    ShmRing(#[from] ShmRingError),

    #[error("invalid panel dimensions {width}x{height} (must be at least 1x1)")]
    InvalidDimensions { width: u32, height: u32 },

    #[error("unsupported glyph atlas width {width} (maximum supported is {max})")]
    AtlasWidthUnsupported { width: u32, max: u32 },

    #[error("glyph atlas row bound {rows} exceeds maximum page height {max}")]
    AtlasHeightExceeded { rows: u32, max: u32 },

    #[error("panel {0} is not registered")]
    PanelNotFound(PanelId),

    #[error("panel {0} has no attached memfd shm ring")]
    RingNotAttached(PanelId),

    #[error("DMA-BUF export failed: {0}")]
    DmabufExport(String),

    #[error("DMA-BUF import failed: {0}")]
    DmabufImport(String),

    #[error("explicit sync error: {0}")]
    SyncObj(String),

    #[error("shader compilation failed: {0}")]
    ShaderCompile(String),

    #[error("surface presentation failed: {0}")]
    SurfacePresent(String),

    #[error("DRM scanout target error: {0}")]
    ScanoutTarget(String),

    #[error("GPU poll failed: {0}")]
    Poll(String),
}
