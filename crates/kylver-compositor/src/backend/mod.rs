//! Compositor execution backends (bare-metal TTY DRM/KMS, nested winit dev, headless tests)
//! plus shared scene rendering helpers.

pub mod drm;
pub mod headless;
pub mod launcher;
pub mod nested;
pub mod render;
