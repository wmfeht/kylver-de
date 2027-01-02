// SPDX-License-Identifier: MIT

pub mod composite;
pub mod dbus;
mod local_box;
#[cfg(feature = "wayland")]
pub mod portal;
#[cfg(feature = "wayland")]
pub mod wayland;
#[cfg(feature = "wayland")]
pub mod wire;

use std::path::PathBuf;

pub use local_box::LocalBox;

#[cfg(feature = "wayland")]
#[doc(hidden)]
pub use wayland_client as __wayland_client;

pub fn repo_path(relative: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../..")
        .join(relative)
}
