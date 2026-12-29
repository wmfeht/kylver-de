// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

use super::{SettingsPage, SettingsState};
use crate::host::{KylverSettingsHost, NetworkSettingsSnapshot};

#[derive(Clone, Debug, PartialEq, Eq)]
struct CopiedDetail {
    key: String,
    expires_at: Instant,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NetworkDevicePendingOp {
    Connecting,
    Disconnecting,
}

impl NetworkDevicePendingOp {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Connecting => "Connecting\u{2026}",
            Self::Disconnecting => "Disconnecting\u{2026}",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NetworkDeviceFailure {
    pub op: NetworkDevicePendingOp,
    pub message: String,
}

#[derive(Clone, Copy, Debug)]
struct PendingEntry {
    op: NetworkDevicePendingOp,
    generation: u64,
}

struct DeviceOpOutcome {
    iface: String,
    op: NetworkDevicePendingOp,
    result: Result<(), String>,
    snapshot: NetworkSettingsSnapshot,
}

struct DeviceOpCompletion {
    generation: u64,
    outcome: DeviceOpOutcome,
}

pub(crate) struct NetworkDeviceOpsState {
    next_generation: u64,
    pending: BTreeMap<String, PendingEntry>,
    failures: BTreeMap<String, NetworkDeviceFailure>,
    pending_clipboard_copy: Option<String>,
    copied_detail: Option<CopiedDetail>,
    tx: Sender<DeviceOpCompletion>,
    rx: Receiver<DeviceOpCompletion>,
    #[cfg(test)]
    force_async: bool,
}

impl Default for NetworkDeviceOpsState {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            next_generation: 0,
            pending: BTreeMap::new(),
            failures: BTreeMap::new(),
            pending_clipboard_copy: None,
            copied_detail: None,
            tx,
            rx,
            #[cfg(test)]
            force_async: false,
        }
    }
}

impl NetworkDeviceOpsState {
    fn next_gen(&mut self) -> u64 {
        self.next_generation = self.next_generation.wrapping_add(1);
        self.next_generation
    }

    pub(crate) fn clear_resolved_failures(&mut self, snapshot: &NetworkSettingsSnapshot) {
        self.failures.retain(|iface, failure| {
            let Some(dev) = snapshot.snapshot.devices.iter().find(|d| d.iface == *iface) else {
                return false;
            };
            match failure.op {
                NetworkDevicePendingOp::Connecting => !dev.connected,
                NetworkDevicePendingOp::Disconnecting => dev.connected,
            }
        });
    }
}

fn normalize_iface_key(iface: &str) -> String {
    iface.trim().to_owned()
}

fn run_guarded(label: &str, work: impl FnOnce() -> Result<(), String>) -> Result<(), String> {
    catch_unwind(AssertUnwindSafe(work)).unwrap_or_else(|_| Err(format!("{label} panicked")))
}

impl SettingsState {
    pub(crate) const COPY_FEEDBACK_DURATION: Duration = Duration::from_secs(2);

    #[must_use]
    pub fn network_device_pending_op(&self, iface: &str) -> Option<NetworkDevicePendingOp> {
        let key = normalize_iface_key(iface);
        self.hardware_ops
            .network
            .pending
            .get(&key)
            .map(|entry| entry.op)
    }

    #[must_use]
    pub fn network_device_failure(&self, iface: &str) -> Option<&NetworkDeviceFailure> {
        let key = normalize_iface_key(iface);
        self.hardware_ops.network.failures.get(&key)
    }

    #[must_use]
    pub fn has_pending_network_ops(&self) -> bool {
        !self.hardware_ops.network.pending.is_empty()
    }

    pub fn copy_network_detail(&mut self, key: &str, value: &str) {
        self.copy_network_detail_at(key, value, Instant::now());
    }

    pub(crate) fn copy_network_detail_at(&mut self, key: &str, value: &str, now: Instant) {
        if value.trim().is_empty() {
            return;
        }
        let ops = &mut self.hardware_ops.network;
        ops.pending_clipboard_copy = Some(value.to_owned());
        ops.copied_detail = Some(CopiedDetail {
            key: key.to_owned(),
            expires_at: now + Self::COPY_FEEDBACK_DURATION,
        });
    }

    #[must_use]
    pub fn is_network_detail_copied(&self, key: &str) -> bool {
        self.hardware_ops
            .network
            .copied_detail
            .as_ref()
            .is_some_and(|c| c.key == key)
    }

    pub(crate) fn take_pending_clipboard_copy(&mut self) -> Option<String> {
        self.hardware_ops.network.pending_clipboard_copy.take()
    }

    pub(crate) fn report_clipboard_copy_failed(&mut self) {
        self.hardware_ops.network.copied_detail = None;
        self.save_error = Some("Could not copy value to clipboard.".to_owned());
        self.clear_status_banner();
    }

    pub(crate) fn tick_copied_network_detail(&mut self, now: Instant) -> bool {
        let expired = self
            .hardware_ops
            .network
            .copied_detail
            .as_ref()
            .is_some_and(|c| now >= c.expires_at);
        if expired {
            self.hardware_ops.network.copied_detail = None;
        }
        expired
    }

    fn dispatch_network_async(&self) -> bool {
        #[cfg(test)]
        if self.hardware_ops.network.force_async {
            return true;
        }
        self.host.network_mutations_async()
    }

    #[cfg(test)]
    pub(crate) fn set_force_network_async(&mut self, enabled: bool) {
        self.hardware_ops.network.force_async = enabled;
    }

    pub fn network_connect_device(&mut self, iface: &str) {
        self.run_network_device_op(iface, NetworkDevicePendingOp::Connecting, |host, target| {
            host.network_connect_device(target)
        });
    }

    pub fn network_disconnect_device(&mut self, iface: &str) {
        self.run_network_device_op(
            iface,
            NetworkDevicePendingOp::Disconnecting,
            |host, target| host.network_disconnect(Some(target)),
        );
    }

    pub(crate) fn run_network_device_op(
        &mut self,
        iface: &str,
        op: NetworkDevicePendingOp,
        work: impl FnOnce(&dyn KylverSettingsHost, &str) -> Result<(), String> + Send + 'static,
    ) {
        let key = normalize_iface_key(iface);
        if key.is_empty() {
            return;
        }
        if !self.dispatch_network_async() {
            let result = work(self.host.as_ref(), &key);
            let snapshot = self.host.load_network();
            self.apply_network_device_outcome(DeviceOpOutcome {
                iface: key,
                op,
                result,
                snapshot,
            });
            return;
        }
        if self.hardware_ops.network.pending.contains_key(&key) {
            return;
        }
        self.hardware_ops.network.failures.remove(&key);
        let generation = self.hardware_ops.network.next_gen();
        self.hardware_ops
            .network
            .pending
            .insert(key.clone(), PendingEntry { op, generation });

        let host = Arc::clone(&self.host);
        let tx = self.hardware_ops.network.tx.clone();
        let iface_owned = key.clone();
        let spawned = thread::Builder::new()
            .name("kylver-settings-net".to_owned())
            .spawn(move || {
                let result = run_guarded(op.label(), || work(host.as_ref(), &iface_owned));
                let snapshot = host.load_network();
                let _ = tx.send(DeviceOpCompletion {
                    generation,
                    outcome: DeviceOpOutcome {
                        iface: iface_owned,
                        op,
                        result,
                        snapshot,
                    },
                });
            });
        if let Err(err) = spawned {
            self.hardware_ops.network.pending.remove(&key);
            let msg = format!("failed to start network operation: {err}");
            self.hardware_ops.network.failures.insert(
                key,
                NetworkDeviceFailure {
                    op,
                    message: msg.clone(),
                },
            );
            self.record_host_result_for_page(Err(msg), None, SettingsPage::Network);
        }
    }

    pub(crate) fn drain_network_device_completions(&mut self) -> bool {
        let mut changed = false;
        while let Ok(completion) = self.hardware_ops.network.rx.try_recv() {
            changed = true;
            self.apply_network_device_completion(completion);
        }
        changed
    }

    fn apply_network_device_completion(&mut self, completion: DeviceOpCompletion) {
        let DeviceOpCompletion {
            generation,
            outcome,
        } = completion;
        let Some(entry) = self
            .hardware_ops
            .network
            .pending
            .get(&outcome.iface)
            .copied()
        else {
            return;
        };
        if entry.generation != generation {
            return;
        }
        self.hardware_ops.network.pending.remove(&outcome.iface);
        self.apply_network_device_outcome(outcome);
    }

    fn apply_network_device_outcome(&mut self, outcome: DeviceOpOutcome) {
        let DeviceOpOutcome {
            iface,
            op,
            result,
            snapshot,
        } = outcome;
        self.network = snapshot;
        match result {
            Ok(()) => {
                self.hardware_ops.network.failures.remove(&iface);
                self.record_host_result_for_page(Ok(()), None, SettingsPage::Network);
            }
            Err(message) => {
                self.hardware_ops.network.failures.insert(
                    iface,
                    NetworkDeviceFailure {
                        op,
                        message: message.clone(),
                    },
                );
                self.record_host_result_for_page(Err(message), None, SettingsPage::Network);
            }
        }
        self.hardware_ops
            .network
            .clear_resolved_failures(&self.network);
    }
}
