// SPDX-License-Identifier: MIT

//! Best-effort publication of Xft.dpi without blocking the compositor.

use std::{
    io::Write,
    process::{Child, Stdio},
    time::{Duration, Instant},
};
use tracing::{debug, warn};

/// Maximum duration allowed for a best-effort `xrdb -nocpp -merge` helper before terminating it.
const XRDB_MERGE_TIMEOUT: Duration = Duration::from_secs(2);

/// Poll interval used while waiting for `xrdb -nocpp -merge` to exit within [`XRDB_MERGE_TIMEOUT`].
const XRDB_POLL_INTERVAL: Duration = Duration::from_millis(20);

pub(super) fn publish_xft_dpi_async(x_display: String, dpi: i32) {
    let payload = format!("Xft.dpi: {dpi}\n");
    if let Err(err) = std::thread::Builder::new()
        .name("kylver-xrdb".to_owned())
        .spawn(move || merge_xft_dpi(&x_display, &payload))
    {
        debug!(target: super::LOG_TARGET, error = %err, "failed to spawn background xrdb helper thread");
    }
}

fn merge_xft_dpi(x_display: &str, payload: &str) {
    let mut child = match crate::rlimit::command("xrdb")
        .args(["-nocpp", "-merge"])
        .env("DISPLAY", x_display)
        .env_remove("WAYLAND_SOCKET")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(err) => {
            debug!(target: super::LOG_TARGET, error = %err, x_display = %x_display, "xrdb unavailable; skipped Xft.dpi merge");
            return;
        }
    };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(payload.as_bytes());
    }
    wait_for_merge(&mut child, x_display);
}

fn wait_for_merge(child: &mut Child, x_display: &str) {
    let deadline = Instant::now() + XRDB_MERGE_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(_status)) => break,
            Ok(None) => {
                if Instant::now() >= deadline {
                    warn!(target: super::LOG_TARGET,
                        x_display = %x_display,
                        timeout_ms = XRDB_MERGE_TIMEOUT.as_millis(),
                        "xrdb -nocpp -merge timed out; terminating stalled child"
                    );
                    let _ = child.kill();
                    let _ = child.wait();
                    break;
                }
                std::thread::sleep(XRDB_POLL_INTERVAL);
            }
            Err(err) => {
                debug!(target: super::LOG_TARGET, error = %err, x_display = %x_display, "failed polling xrdb child status");
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
        }
    }
}
