// SPDX-License-Identifier: MIT

//! Shared wire contract between `kylver`, `kylver-shell`, and `kylverctl`: `kylver_shell_v1`
//! Wayland protocol bindings (`server`/`client` features), zero-`unsafe` double-buffered `memfd`
//! ring-buffer layout, JSON-line control IPC schemas, and `sd_notify` readiness helpers.

pub mod automation;
pub mod exec;
pub mod ipc;
pub mod shm_ring;
pub mod wayland;

pub use ipc::{ActivitySnapshot, AppCatalogWireEntry, TearingPolicy};
pub use kylver_tokens as tokens;
pub use wayland::{pack_u64, unpack_u64};
