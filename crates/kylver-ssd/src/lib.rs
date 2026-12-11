//! Layout-aware in-compositor Server-Side Decorations (SSD) rendered via CPU-only Rune.
//!
//! `kylver-ssd` is 100% safe Rust (`unsafe_code = "deny"`) with zero Smithay, Vulkan, or `wgpu`
//! dependencies. It provides:
//!
//! - [`policy`]: CSD/SSD negotiation ([`SsdNegotiationMode`], [`SsdNegotiationPolicy`],
//!   [`negotiate_decoration_style`]), semantic chrome sizing ([`SsdMetrics`], [`SsdInsets`]), and
//!   per-window decoration descriptors ([`SsdWindowSpec`], [`SsdWindowState`], [`SsdTabItem`]).
//! - [`hit_test`]: Inverse-transformed [`kylver_core::WindowPose`] coordinate mapping
//!   ([`inverse_transform_point`]), shared titlebar/tab-strip local layout math, and pure
//!   hit-testing ([`hit_test_window`], [`SsdHitZone`], [`ResizeEdge`]).
//! - [`renderer`]: CPU-only Rune instance builder ([`SsdSceneBuilder`], [`SsdFrameOutput`]) using
//!   `rune::Runtime` with `FontSmoothing::Off`, `kylver_kit::KylverLook`, and Lucide `IconName`
//!   vectors, with per-window dirty-signature caching so idle windows incur zero Rune relayout.

pub mod hit_test;
pub mod policy;
pub mod renderer;

pub use hit_test::{
    ResizeEdge, SsdHitZone, TabSlotLayout, TitlebarLayout, compute_tab_strip_layout,
    compute_titlebar_layout, hit_test_window, hit_test_window_local, inverse_transform_point,
};
pub use policy::{
    DEFAULT_FOCUSED_BORDER_PX, DEFAULT_RESIZE_HANDLE_PX, DEFAULT_UNFOCUSED_BORDER_PX, SsdInsets,
    SsdMetrics, SsdNegotiationMode, SsdNegotiationPolicy, SsdTabItem, SsdWindowSpec,
    SsdWindowState, compute_ssd_insets, negotiate_decoration_style,
};
pub use renderer::{SsdFrameOutput, SsdSceneBuilder};
