// SPDX-License-Identifier: MIT

//! Interface byte counters and throughput sampling.

use super::{IfaceByteCounters, NetworkService, NetworkStats};
use crate::ServiceError;
use std::{fs, path::Path, time::Instant};

pub(super) struct LastSample {
    iface: String,
    counters: IfaceByteCounters,
    at: Instant,
}

fn invalid_iface_name(name: &str) -> bool {
    name.is_empty() || name.contains('/') || name.contains("..")
}

/// Reads cumulative RX/TX byte counters from `<sys_net_root>/<iface>/statistics/{rx,tx}_bytes`.
///
/// # Errors
/// Returns [`ServiceError::Io`] or [`ServiceError::InvalidArgs`] if the interface or stat files
/// cannot be read or parsed.
pub fn read_iface_bytes(
    sys_net_root: &Path,
    iface: &str,
) -> Result<IfaceByteCounters, ServiceError> {
    let trimmed = iface.trim();
    if invalid_iface_name(trimmed) {
        return Err(ServiceError::InvalidArgs(format!(
            "invalid network interface name: {iface}"
        )));
    }
    let stats_dir = sys_net_root.join(trimmed).join("statistics");
    let rx_raw = fs::read_to_string(stats_dir.join("rx_bytes"))?;
    let tx_raw = fs::read_to_string(stats_dir.join("tx_bytes"))?;
    let rx_bytes = rx_raw
        .trim()
        .parse::<u64>()
        .map_err(|e| ServiceError::InvalidArgs(format!("invalid rx_bytes: {e}")))?;
    let tx_bytes = tx_raw
        .trim()
        .parse::<u64>()
        .map_err(|e| ServiceError::InvalidArgs(format!("invalid tx_bytes: {e}")))?;
    Ok(IfaceByteCounters { rx_bytes, tx_bytes })
}

/// Computes live RX/TX byte rates between two counter snapshots taken `elapsed_secs` apart.
#[must_use]
pub fn compute_net_rates(
    iface: &str,
    prev: IfaceByteCounters,
    curr: IfaceByteCounters,
    elapsed_secs: f64,
) -> NetworkStats {
    let (rx_rate, tx_rate) = if elapsed_secs > 0.0 && elapsed_secs.is_finite() {
        let rx_delta = curr.rx_bytes.saturating_sub(prev.rx_bytes);
        let tx_delta = curr.tx_bytes.saturating_sub(prev.tx_bytes);
        (
            rx_delta as f64 / elapsed_secs,
            tx_delta as f64 / elapsed_secs,
        )
    } else {
        (0.0, 0.0)
    };
    NetworkStats {
        iface: iface.to_owned(),
        rx_bytes: curr.rx_bytes,
        tx_bytes: curr.tx_bytes,
        rx_bytes_per_sec: rx_rate,
        tx_bytes_per_sec: tx_rate,
    }
}

impl NetworkService {
    /// Samples `/sys/class/net/<iface>/statistics/{rx,tx}_bytes` for the specified (or currently
    /// active) interface and computes live RX/TX rates since the previous sample.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if no interface is active or the sysfs counters cannot be read.
    pub fn sample_stats(&self, iface_override: Option<&str>) -> Result<NetworkStats, ServiceError> {
        let iface = match iface_override.map(str::trim).filter(|s| !s.is_empty()) {
            Some(name) => name.to_owned(),
            None => self.snapshot().active_iface.ok_or_else(|| {
                ServiceError::InvalidArgs("no active network interface".to_owned())
            })?,
        };
        let curr = read_iface_bytes(&self.inner.sys_net_root, &iface)?;
        let now = Instant::now();
        let stats = {
            let mut guard = self
                .inner
                .last_sample
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let computed = match guard.as_ref() {
                Some(prev) if prev.iface == iface => {
                    let elapsed = now.saturating_duration_since(prev.at).as_secs_f64();
                    compute_net_rates(&iface, prev.counters, curr, elapsed)
                }
                _ => compute_net_rates(&iface, curr, curr, 0.0),
            };
            *guard = Some(LastSample {
                iface,
                counters: curr,
                at: now,
            });
            computed
        };
        self.inner
            .snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .stats = Some(stats.clone());
        Ok(stats)
    }
}
