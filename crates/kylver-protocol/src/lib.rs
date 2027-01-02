// SPDX-License-Identifier: MIT

pub mod automation;
pub mod desktop_widgets;
pub mod exec;
pub mod ipc;
pub mod recorder;
pub mod shm_ring;
pub mod wayland;

pub use ipc::{ActivitySnapshot, AppCatalogWireEntry, TearingPolicy};
pub use kylver_tokens as tokens;
pub use wayland::{pack_u64, unpack_u64};
