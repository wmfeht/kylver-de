// SPDX-License-Identifier: MIT

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use kylver_protocol::ipc::{
    CaptureStatusSnapshot, CompositorSnapshot, WindowSummary, WorkspaceSnapshot,
};

use crate::*;

mod brightness;
mod compositor;
mod config;
mod launcher;
mod launcher_cold_start;
mod launcher_hidden;
mod reload;
mod session;
mod sync_tone;

fn count_wakeups(hub: &ServiceHub, slices: &'static [ServiceSlice]) -> Arc<AtomicUsize> {
    let hits = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&hits);
    hub.subscribe_slices(slices, move |_| {
        count.fetch_add(1, Ordering::AcqRel);
    });
    hits
}
