//! Error types for the `kylver-gpu` Vulkan/`wgpu` host bridge and `memfd` panel renderer.

use kylver_protocol::shm_ring::ShmRingError;
use thiserror::Error;

use crate::panel_host::PanelId;

/// Errors returned by [`crate::VulkanHostContext`], [`crate::MirrorAtlas`],
/// [`crate::dmabuf_bridge`], and [`crate::MemfdPanelHost`].
#[derive(Debug, Error)]
pub enum GpuError {
    /// Failed to initialize a Vulkan or fallback `wgpu` GPU context.
    #[error("failed to initialize GPU host context: {0}")]
    DeviceInit(String),

    /// The underlying GPU device has been lost and must be recreated before rendering.
    #[error("GPU device lost; recreate host context before rendering")]
    DeviceLost,

    /// Failed to initialize a Rune `wgpu` renderer pipeline.
    #[error("failed to initialize Rune renderer: {0}")]
    RendererInit(String),

    /// An error occurred while validating or reading a `memfd` shared-memory ring.
    #[error("shm ring error: {0}")]
    ShmRing(#[from] ShmRingError),

    /// Panel dimensions must be non-zero.
    #[error("invalid panel dimensions {width}x{height} (must be at least 1x1)")]
    InvalidDimensions {
        /// Requested width in pixels.
        width: u32,
        /// Requested height in pixels.
        height: u32,
    },

    /// The committed glyph atlas width exceeds Rune's fixed page width (`ATLAS_SIZE`).
    #[error("unsupported glyph atlas width {width} (maximum supported is {max})")]
    AtlasWidthUnsupported {
        /// Width declared by the ring or commit.
        width: u32,
        /// Maximum supported width (`rune::text::ATLAS_SIZE`).
        max: u32,
    },

    /// The committed glyph atlas height or dirty row bound exceeds Rune's page height.
    #[error("glyph atlas row bound {rows} exceeds maximum page height {max}")]
    AtlasHeightExceeded {
        /// Requested row count or exclusive end row.
        rows: u32,
        /// Maximum supported height (`rune::text::ATLAS_SIZE`).
        max: u32,
    },

    /// The requested panel ID is not registered with [`crate::MemfdPanelHost`].
    #[error("panel {0} is not registered")]
    PanelNotFound(PanelId),

    /// A frame commit arrived for a panel that has not yet attached a `memfd` ring.
    #[error("panel {0} has no attached memfd shm ring")]
    RingNotAttached(PanelId),

    /// Failed to allocate, wrap, or export a Vulkan external-memory DMA-BUF render target.
    #[error("DMA-BUF export failed: {0}")]
    DmabufExport(String),

    /// Waiting for GPU submission completion failed.
    #[error("GPU poll failed: {0}")]
    Poll(String),
}
