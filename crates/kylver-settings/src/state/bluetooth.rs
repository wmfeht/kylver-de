// SPDX-License-Identifier: MIT

use std::collections::{BTreeMap, BTreeSet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

use kylver_services::{BluetoothDevice, BluetoothSnapshot};

use super::{SettingsPage, SettingsState};
use crate::host::KylverSettingsHost;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BluetoothDevicePendingOp {
    Pairing,
    Connecting,
    Disconnecting,
    Removing,
    Trusting,
    CancellingPairing,
}

impl BluetoothDevicePendingOp {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Pairing => "Pairing\u{2026}",
            Self::Connecting => "Connecting\u{2026}",
            Self::Disconnecting => "Disconnecting\u{2026}",
            Self::Removing => "Removing\u{2026}",
            Self::Trusting => "Updating\u{2026}",
            Self::CancellingPairing => "Cancelling\u{2026}",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum BluetoothAdapterPendingOp {
    Power,
    Discoverable,
    Discovery,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BluetoothDiscoveryFailure {
    pub discovering: bool,
    pub message: String,
}

#[derive(Clone, Copy, Debug)]
struct PendingDeviceEntry {
    op: BluetoothDevicePendingOp,
    generation: u64,
    cancel_requested: bool,
}

struct DeviceOpCompletion {
    address: String,
    generation: u64,
    op: BluetoothDevicePendingOp,
    result: Result<(), String>,
    ok_banner: Option<String>,
    snapshot: Option<BluetoothSnapshot>,
}

enum BluetoothOpEvent {
    Device(DeviceOpCompletion),
    CancelPairing {
        address: String,
        generation: u64,
        result: Result<(), String>,
    },
    Adapter {
        op: BluetoothAdapterPendingOp,
        result: Result<(), String>,
        snapshot: Option<BluetoothSnapshot>,
    },
}

pub(crate) struct BluetoothOpsState {
    next_generation: u64,
    pending_devices: BTreeMap<String, PendingDeviceEntry>,
    pending_adapters: BTreeSet<BluetoothAdapterPendingOp>,
    pending_discovery_target: Option<bool>,
    pending_discovery_retry_focus: bool,
    discovery_failure: Option<BluetoothDiscoveryFailure>,
    pub(crate) remove_confirm_path: Option<String>,
    tx: Sender<BluetoothOpEvent>,
    rx: Receiver<BluetoothOpEvent>,
    #[cfg(test)]
    force_async: bool,
}

impl Default for BluetoothOpsState {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            next_generation: 0,
            pending_devices: BTreeMap::new(),
            pending_adapters: BTreeSet::new(),
            pending_discovery_target: None,
            pending_discovery_retry_focus: false,
            discovery_failure: None,
            remove_confirm_path: None,
            tx,
            rx,
            #[cfg(test)]
            force_async: false,
        }
    }
}

impl BluetoothOpsState {
    fn next_gen(&mut self) -> u64 {
        self.next_generation = self.next_generation.wrapping_add(1);
        self.next_generation
    }

    pub(crate) fn clear_resolved_discovery_failure(&mut self, snapshot: &BluetoothSnapshot) {
        let Some(failure) = &self.discovery_failure else {
            return;
        };
        let resolved = snapshot
            .default_adapter()
            .is_none_or(|adapter| !adapter.powered || adapter.discovering == failure.discovering);
        if resolved {
            self.discovery_failure = None;
        }
    }

    #[cfg(test)]
    pub(crate) fn mark_pending_for_test(&mut self, address: &str, op: BluetoothDevicePendingOp) {
        let generation = self.next_gen();
        self.pending_devices.insert(
            normalize_key(address),
            PendingDeviceEntry {
                op,
                generation,
                cancel_requested: op == BluetoothDevicePendingOp::CancellingPairing,
            },
        );
    }

    #[cfg(test)]
    pub(crate) fn clear_pending_for_test(&mut self, address: &str) {
        self.pending_devices.remove(&normalize_key(address));
    }
}

fn normalize_key(address: &str) -> String {
    address.trim().to_ascii_uppercase()
}

fn is_paired_or_trusted(dev: &BluetoothDevice) -> bool {
    dev.paired || dev.trusted
}

fn matches_device_id(dev: &BluetoothDevice, path: &str, address: &str) -> bool {
    let trimmed_path = path.trim();
    if !trimmed_path.is_empty() {
        return dev.path.trim() == trimmed_path;
    }
    let trimmed_addr = address.trim();
    !trimmed_addr.is_empty() && dev.address.eq_ignore_ascii_case(trimmed_addr)
}

fn run_guarded(label: &str, work: impl FnOnce() -> Result<(), String>) -> Result<(), String> {
    catch_unwind(AssertUnwindSafe(work)).unwrap_or_else(|_| Err(format!("{label} panicked")))
}

fn is_cancelled_pair_failure(
    op: BluetoothDevicePendingOp,
    cancel_requested: bool,
    result: &Result<(), String>,
) -> bool {
    op == BluetoothDevicePendingOp::Pairing && cancel_requested && result.is_err()
}

fn device_ok_banner(op: BluetoothDevicePendingOp, address: &str) -> Option<String> {
    (op == BluetoothDevicePendingOp::Removing)
        .then(|| format!("Removed Bluetooth device `{address}`"))
}

impl SettingsState {
    #[must_use]
    pub fn bluetooth_pending_op(&self, address: &str) -> Option<BluetoothDevicePendingOp> {
        let key = normalize_key(address);
        self.hardware_ops
            .bluetooth
            .pending_devices
            .get(&key)
            .map(|entry| entry.op)
    }

    #[must_use]
    pub fn bluetooth_adapter_pending(&self, op: BluetoothAdapterPendingOp) -> bool {
        self.hardware_ops.bluetooth.pending_adapters.contains(&op)
    }

    #[must_use]
    pub fn bluetooth_discovery_pending_target(&self) -> Option<bool> {
        self.hardware_ops.bluetooth.pending_discovery_target
    }

    #[must_use]
    pub fn bluetooth_discovery_failure(&self) -> Option<&BluetoothDiscoveryFailure> {
        self.hardware_ops.bluetooth.discovery_failure.as_ref()
    }

    pub(crate) fn clear_bluetooth_remove_confirm(&mut self) {
        self.bluetooth_remove_confirm_addr = None;
        self.hardware_ops.bluetooth.remove_confirm_path = None;
    }

    #[must_use]
    pub(crate) fn bluetooth_matches_remove_confirm(&self, dev: &BluetoothDevice) -> bool {
        if let Some(path) = self.hardware_ops.bluetooth.remove_confirm_path.as_deref() {
            let trimmed = path.trim();
            if !trimmed.is_empty() {
                return dev.path.trim() == trimmed;
            }
        }
        self.bluetooth_remove_confirm_addr
            .as_deref()
            .is_some_and(|addr| {
                let trimmed = addr.trim();
                !trimmed.is_empty() && dev.address.eq_ignore_ascii_case(trimmed)
            })
    }

    fn find_confirmed_remove_device(&self) -> Option<&BluetoothDevice> {
        if !self.bluetooth.available || !self.bluetooth_adapter_powered() {
            return None;
        }
        self.bluetooth
            .devices
            .iter()
            .find(|dev| is_paired_or_trusted(dev) && self.bluetooth_matches_remove_confirm(dev))
    }

    pub(crate) fn reconcile_bluetooth_remove_confirm(&mut self) -> bool {
        if self.bluetooth_remove_confirm_addr.is_none()
            && self.hardware_ops.bluetooth.remove_confirm_path.is_none()
        {
            return false;
        }
        let still_valid = self
            .find_confirmed_remove_device()
            .is_some_and(|dev| self.bluetooth_pending_op(&dev.address).is_none());
        if still_valid {
            return false;
        }
        self.clear_bluetooth_remove_confirm();
        true
    }

    pub(crate) fn arm_bluetooth_remove_for(&mut self, path: &str, addr: &str) {
        if !self.bluetooth.available || !self.bluetooth_adapter_powered() {
            self.clear_bluetooth_remove_confirm();
            return;
        }
        let Some(dev) = self
            .bluetooth
            .devices
            .iter()
            .find(|d| is_paired_or_trusted(d) && matches_device_id(d, path, addr))
        else {
            self.clear_bluetooth_remove_confirm();
            return;
        };
        if self.bluetooth_pending_op(&dev.address).is_some() {
            self.clear_bluetooth_remove_confirm();
            return;
        }
        let dev_addr = dev.address.clone();
        let dev_path = dev.path.trim().to_owned();
        let suffix = crate::pages::bluetooth::device_key_suffix(dev);
        self.bluetooth_remove_confirm_addr = Some(dev_addr);
        self.hardware_ops.bluetooth.remove_confirm_path =
            (!dev_path.is_empty()).then_some(dev_path);
        if !self.has_focused_text_input() {
            self.set_bluetooth_pending_focus(format!("bt-remove-cancel-{suffix}"));
        }
    }

    pub(crate) fn cancel_bluetooth_remove_for(&mut self) {
        let prev_addr = self.bluetooth_remove_confirm_addr.take();
        let prev_path = self.hardware_ops.bluetooth.remove_confirm_path.take();
        let had_confirm = prev_addr.is_some() || prev_path.is_some();
        if !had_confirm || self.has_focused_text_input() {
            return;
        }
        if !self.bluetooth.available || !self.bluetooth_adapter_powered() {
            self.set_bluetooth_pending_focus("settings-switch-bluetooth-adapter-powered");
            return;
        }
        let path_ref = prev_path.as_deref().unwrap_or("");
        let addr_ref = prev_addr.as_deref().unwrap_or("");
        let target = self
            .bluetooth
            .devices
            .iter()
            .find(|dev| is_paired_or_trusted(dev) && matches_device_id(dev, path_ref, addr_ref))
            .map(crate::pages::bluetooth::device_key_suffix);
        let focus_key = if let Some(suffix) = target {
            format!("bt-remove-arm-{suffix}")
        } else {
            self.fallback_bluetooth_cancel_focus()
        };
        self.set_bluetooth_pending_focus(focus_key);
    }

    fn fallback_bluetooth_cancel_focus(&self) -> String {
        let paired = crate::pages::bluetooth::paired_devices(&self.bluetooth.devices);
        if let Some(dev) = paired
            .into_iter()
            .find(|d| self.bluetooth_pending_op(&d.address).is_none())
        {
            let suffix = crate::pages::bluetooth::device_key_suffix(dev);
            format!("bt-remove-arm-{suffix}")
        } else {
            "bluetooth-discovery-toggle".to_owned()
        }
    }

    pub(crate) fn confirm_bluetooth_remove_matches(&self, path: &str, address: &str) -> bool {
        if let Some(confirm_path) = self.hardware_ops.bluetooth.remove_confirm_path.as_deref() {
            let trimmed_confirm = confirm_path.trim();
            if !trimmed_confirm.is_empty() {
                let trimmed_path = path.trim();
                return !trimmed_path.is_empty() && trimmed_path == trimmed_confirm;
            }
        }
        self.bluetooth_remove_confirm_addr
            .as_deref()
            .is_some_and(|confirm_addr| {
                let trimmed = address.trim();
                !trimmed.is_empty() && confirm_addr.trim().eq_ignore_ascii_case(trimmed)
            })
    }

    pub(crate) fn set_bluetooth_pending_focus(&mut self, focus_key: impl Into<String>) {
        if self.page == SettingsPage::Bluetooth {
            self.nav.pending_focus_target = Some(focus_key.into());
        }
    }

    #[must_use]
    pub fn has_pending_bluetooth_ops(&self) -> bool {
        !self.hardware_ops.bluetooth.pending_devices.is_empty()
            || !self.hardware_ops.bluetooth.pending_adapters.is_empty()
    }

    fn dispatch_bluetooth_async(&self) -> bool {
        #[cfg(test)]
        if self.hardware_ops.bluetooth.force_async {
            return true;
        }
        self.host.bluetooth_mutations_async()
    }

    #[cfg(test)]
    pub(crate) fn set_force_bluetooth_async(&mut self, enabled: bool) {
        self.hardware_ops.bluetooth.force_async = enabled;
    }

    pub(crate) fn run_bluetooth_device_op(
        &mut self,
        address: &str,
        op: BluetoothDevicePendingOp,
        work: impl FnOnce(&dyn KylverSettingsHost, &str) -> Result<(), String> + Send + 'static,
    ) {
        if !self.dispatch_bluetooth_async() {
            self.run_sync_device_op(address, op, work);
            return;
        }
        let key = normalize_key(address);
        if self
            .hardware_ops
            .bluetooth
            .pending_devices
            .contains_key(&key)
        {
            return;
        }
        self.spawn_device_op(key, op, work);
    }

    fn run_sync_device_op(
        &mut self,
        address: &str,
        op: BluetoothDevicePendingOp,
        work: impl FnOnce(&dyn KylverSettingsHost, &str) -> Result<(), String>,
    ) {
        let ok_banner = device_ok_banner(op, address);
        let result = work(self.host.as_ref(), address);
        let succeeded = result.is_ok();
        self.record_host_result(result, ok_banner);
        self.refresh_bluetooth();
        if op == BluetoothDevicePendingOp::Pairing && succeeded {
            self.focus_paired_device(address, false);
        }
    }

    fn spawn_device_op(
        &mut self,
        key: String,
        op: BluetoothDevicePendingOp,
        work: impl FnOnce(&dyn KylverSettingsHost, &str) -> Result<(), String> + Send + 'static,
    ) {
        let ok_banner = device_ok_banner(op, &key);
        let generation = self.hardware_ops.bluetooth.next_gen();
        self.hardware_ops.bluetooth.pending_devices.insert(
            key.clone(),
            PendingDeviceEntry {
                op,
                generation,
                cancel_requested: false,
            },
        );
        if op == BluetoothDevicePendingOp::Pairing {
            self.focus_nearby_cancel(&key);
        }
        let host = Arc::clone(&self.host);
        let tx = self.hardware_ops.bluetooth.tx.clone();
        let addr_owned = key.clone();
        let spawned = thread::Builder::new()
            .name("kylver-settings-bt".to_owned())
            .spawn(move || {
                let result = run_guarded(op.label(), || work(host.as_ref(), &addr_owned));
                let snapshot = Some(host.load_bluetooth());
                let _ = tx.send(BluetoothOpEvent::Device(DeviceOpCompletion {
                    address: addr_owned,
                    generation,
                    op,
                    result,
                    ok_banner,
                    snapshot,
                }));
            });
        if let Err(err) = spawned {
            self.handle_device_spawn_error(&key, op, &err);
        }
    }

    fn handle_device_spawn_error(
        &mut self,
        key: &str,
        op: BluetoothDevicePendingOp,
        err: &std::io::Error,
    ) {
        self.hardware_ops.bluetooth.pending_devices.remove(key);
        if op == BluetoothDevicePendingOp::Pairing {
            self.focus_nearby_pair(key, true);
        }
        self.record_host_result(
            Err(format!("failed to start Bluetooth operation: {err}")),
            None,
        );
    }

    pub(crate) fn run_bluetooth_discovery_op(&mut self, discovering: bool) {
        self.start_bluetooth_discovery_op(discovering, false);
    }

    fn start_bluetooth_discovery_op(&mut self, discovering: bool, retry_focus: bool) {
        self.hardware_ops.bluetooth.discovery_failure = None;
        if !self.dispatch_bluetooth_async() {
            self.hardware_ops.bluetooth.pending_discovery_retry_focus = false;
            let result = self.host.bluetooth_set_discovery(discovering);
            self.record_discovery_result(discovering, &result);
            self.record_host_result(result, None);
            self.refresh_bluetooth();
            if retry_focus {
                self.apply_discovery_focus();
            }
            return;
        }
        if self
            .hardware_ops
            .bluetooth
            .pending_adapters
            .contains(&BluetoothAdapterPendingOp::Discovery)
        {
            return;
        }
        self.hardware_ops.bluetooth.pending_discovery_retry_focus = retry_focus;
        self.hardware_ops.bluetooth.pending_discovery_target = Some(discovering);
        self.run_bluetooth_adapter_op(BluetoothAdapterPendingOp::Discovery, move |host| {
            host.bluetooth_set_discovery(discovering)
        });
    }

    fn bluetooth_adapter_powered(&self) -> bool {
        self.bluetooth.default_adapter().is_some_and(|a| a.powered)
    }

    pub(crate) fn retry_bluetooth_discovery(&mut self, retry_focus: bool) -> bool {
        if !self.bluetooth_adapter_powered() {
            return false;
        }
        let target = self
            .bluetooth_discovery_failure()
            .is_none_or(|f| f.discovering);
        self.start_bluetooth_discovery_op(target, retry_focus);
        true
    }

    pub(crate) fn bluetooth_set_discovery_and_focus(&mut self, discovering: bool) {
        if !self.bluetooth_adapter_powered() {
            return;
        }
        self.start_bluetooth_discovery_op(discovering, true);
    }

    pub(crate) fn bluetooth_retry_discovery_and_focus(&mut self) {
        self.retry_bluetooth_discovery(true);
    }

    pub(crate) fn run_bluetooth_adapter_op(
        &mut self,
        op: BluetoothAdapterPendingOp,
        work: impl FnOnce(&dyn KylverSettingsHost) -> Result<(), String> + Send + 'static,
    ) {
        if !self.dispatch_bluetooth_async() {
            let result = work(self.host.as_ref());
            self.record_host_result(result, None);
            self.refresh_bluetooth();
            return;
        }
        if !self.hardware_ops.bluetooth.pending_adapters.insert(op) {
            return;
        }
        let host = Arc::clone(&self.host);
        let tx = self.hardware_ops.bluetooth.tx.clone();
        let spawned = thread::Builder::new()
            .name("kylver-settings-bt".to_owned())
            .spawn(move || {
                let result = run_guarded("Bluetooth adapter operation", || work(host.as_ref()));
                let snapshot = Some(host.load_bluetooth());
                let _ = tx.send(BluetoothOpEvent::Adapter {
                    op,
                    result,
                    snapshot,
                });
            });
        if let Err(err) = spawned {
            self.handle_adapter_spawn_error(op, &err);
        }
    }

    fn handle_adapter_spawn_error(&mut self, op: BluetoothAdapterPendingOp, err: &std::io::Error) {
        self.hardware_ops.bluetooth.pending_adapters.remove(&op);
        let msg = format!("failed to start Bluetooth operation: {err}");
        if op == BluetoothAdapterPendingOp::Discovery {
            let target = self
                .hardware_ops
                .bluetooth
                .pending_discovery_target
                .take()
                .unwrap_or(true);
            self.hardware_ops.bluetooth.discovery_failure = Some(BluetoothDiscoveryFailure {
                discovering: target,
                message: msg.clone(),
            });
            self.restore_discovery_retry_focus();
        }
        self.record_host_result(Err(msg), None);
    }

    pub fn bluetooth_cancel_pairing(&mut self, address: &str) {
        if !self.dispatch_bluetooth_async() {
            let result = self.host.bluetooth_cancel_pairing(address);
            self.record_host_result(result, Some(format!("Cancelled pairing with `{address}`")));
            self.refresh_bluetooth();
            return;
        }
        let key = normalize_key(address);
        let Some(entry) = self.hardware_ops.bluetooth.pending_devices.get_mut(&key) else {
            return;
        };
        if entry.op != BluetoothDevicePendingOp::Pairing || entry.cancel_requested {
            return;
        }
        entry.cancel_requested = true;
        entry.op = BluetoothDevicePendingOp::CancellingPairing;
        let generation = entry.generation;
        let host = Arc::clone(&self.host);
        let tx = self.hardware_ops.bluetooth.tx.clone();
        let addr_owned = key.clone();
        let spawned = thread::Builder::new()
            .name("kylver-settings-bt-cancel".to_owned())
            .spawn(move || {
                let result = run_guarded("Bluetooth cancel pairing", || {
                    host.bluetooth_cancel_pairing(&addr_owned)
                });
                let _ = tx.send(BluetoothOpEvent::CancelPairing {
                    address: addr_owned,
                    generation,
                    result,
                });
            });
        if let Err(err) = spawned {
            if let Some(entry) = self.hardware_ops.bluetooth.pending_devices.get_mut(&key)
                && entry.generation == generation
            {
                entry.cancel_requested = false;
                entry.op = BluetoothDevicePendingOp::Pairing;
            }
            self.record_host_result(Err(format!("failed to cancel pairing: {err}")), None);
        }
    }

    pub(crate) fn drain_bluetooth_completions(&mut self) -> bool {
        let mut changed = false;
        while let Ok(event) = self.hardware_ops.bluetooth.rx.try_recv() {
            changed = true;
            match event {
                BluetoothOpEvent::Device(completion) => self.apply_device_completion(completion),
                BluetoothOpEvent::CancelPairing {
                    address,
                    generation,
                    result,
                } => self.apply_cancel_completion(&address, generation, result),
                BluetoothOpEvent::Adapter {
                    op,
                    result,
                    snapshot,
                } => self.apply_adapter_completion(op, result, snapshot),
            }
        }
        changed
    }

    fn apply_adapter_completion(
        &mut self,
        op: BluetoothAdapterPendingOp,
        result: Result<(), String>,
        snapshot: Option<BluetoothSnapshot>,
    ) {
        self.hardware_ops.bluetooth.pending_adapters.remove(&op);
        if op == BluetoothAdapterPendingOp::Discovery {
            let target = self
                .hardware_ops
                .bluetooth
                .pending_discovery_target
                .take()
                .unwrap_or(true);
            self.record_discovery_result(target, &result);
        }
        if let Some(snap) = snapshot {
            self.bluetooth = snap;
        }
        self.hardware_ops
            .bluetooth
            .clear_resolved_discovery_failure(&self.bluetooth);
        self.reconcile_bluetooth_remove_confirm();
        if op == BluetoothAdapterPendingOp::Discovery {
            self.restore_discovery_retry_focus();
        }
        self.record_host_result_for_page(result, None, SettingsPage::Bluetooth);
    }

    fn apply_discovery_focus(&mut self) {
        if self.has_focused_text_input() || !self.bluetooth_adapter_powered() {
            return;
        }
        let target = if self.bluetooth_discovery_failure().is_none() {
            "bluetooth-discovery-toggle"
        } else {
            "bluetooth-discovery-retry"
        };
        self.set_bluetooth_pending_focus(target);
    }

    fn restore_discovery_retry_focus(&mut self) {
        if !std::mem::take(&mut self.hardware_ops.bluetooth.pending_discovery_retry_focus) {
            return;
        }
        self.apply_discovery_focus();
    }

    fn record_discovery_result(&mut self, discovering: bool, result: &Result<(), String>) {
        self.hardware_ops.bluetooth.discovery_failure = match result {
            Ok(()) => None,
            Err(err) => Some(BluetoothDiscoveryFailure {
                discovering,
                message: err.clone(),
            }),
        };
    }

    fn device_key_suffix_for(&self, address: &str) -> Option<String> {
        self.bluetooth
            .devices
            .iter()
            .find(|dev| dev.address.eq_ignore_ascii_case(address))
            .map(crate::pages::bluetooth::device_key_suffix)
    }

    fn focus_nearby_cancel(&mut self, address: &str) {
        if let Some(suffix) = self.device_key_suffix_for(address) {
            self.set_bluetooth_pending_focus(format!("bt-pair-cancel-{suffix}"));
        }
    }

    fn focus_nearby_pair(&mut self, address: &str, respect_text_input: bool) {
        if respect_text_input && self.has_focused_text_input() {
            return;
        }
        if let Some(suffix) = self.device_key_suffix_for(address) {
            self.set_bluetooth_pending_focus(format!("bt-pair-{suffix}"));
        }
    }

    fn focus_paired_device(&mut self, address: &str, respect_text_input: bool) {
        if respect_text_input && self.has_focused_text_input() {
            return;
        }
        let Some(dev) =
            self.bluetooth.devices.iter().find(|dev| {
                dev.address.eq_ignore_ascii_case(address) && (dev.paired || dev.trusted)
            })
        else {
            return;
        };
        let suffix = crate::pages::bluetooth::device_key_suffix(dev);
        let focus_key = if dev.connected {
            format!("bt-disconnect-{suffix}")
        } else {
            format!("bt-connect-{suffix}")
        };
        self.set_bluetooth_pending_focus(focus_key);
    }

    fn apply_device_completion(&mut self, completion: DeviceOpCompletion) {
        let DeviceOpCompletion {
            address,
            generation,
            op,
            result,
            ok_banner,
            snapshot,
        } = completion;
        let Some(entry) = self
            .hardware_ops
            .bluetooth
            .pending_devices
            .get(&address)
            .copied()
        else {
            return;
        };
        if entry.generation != generation {
            return;
        }
        self.hardware_ops.bluetooth.pending_devices.remove(&address);
        if let Some(snap) = snapshot {
            self.bluetooth = snap;
        }
        self.reconcile_bluetooth_remove_confirm();
        let succeeded = result.is_ok();
        if is_cancelled_pair_failure(op, entry.cancel_requested, &result) {
            self.save_error = None;
            self.set_status_banner_for_page(
                format!("Cancelled pairing with `{address}`"),
                SettingsPage::Bluetooth,
            );
        } else {
            self.record_host_result_for_page(result, ok_banner, SettingsPage::Bluetooth);
        }
        if op == BluetoothDevicePendingOp::Pairing {
            if succeeded {
                self.focus_paired_device(&address, true);
            } else {
                self.focus_nearby_pair(&address, true);
            }
        }
    }

    fn apply_cancel_completion(
        &mut self,
        address: &str,
        generation: u64,
        result: Result<(), String>,
    ) {
        let Some(entry) = self.hardware_ops.bluetooth.pending_devices.get_mut(address) else {
            return;
        };
        if entry.generation != generation {
            return;
        }
        if let Err(err) = result {
            entry.cancel_requested = false;
            entry.op = BluetoothDevicePendingOp::Pairing;
            self.record_host_result_for_page(Err(err), None, SettingsPage::Bluetooth);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    use super::*;
    use crate::host::InMemorySettingsHost;
    use crate::state::SettingsPage;

    fn wait_for_completion(state: &mut SettingsState) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while state.has_pending_bluetooth_ops() {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for Bluetooth op completion"
            );
            if !state.drain_bluetooth_completions() {
                thread::sleep(Duration::from_millis(5));
            }
        }
    }

    #[test]
    fn delayed_pair_shows_pending_prevents_duplicate_and_completes_once() {
        let host = Arc::new(InMemorySettingsHost::new());
        let mut state = SettingsState::new(host.clone(), SettingsPage::Bluetooth);
        state.set_force_bluetooth_async(true);

        let addr = "11:22:33:44:55:03";
        let calls = Arc::new(AtomicUsize::new(0));
        let (started_tx, started_rx) = mpsc::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();

        let calls_w = Arc::clone(&calls);
        state.run_bluetooth_device_op(addr, BluetoothDevicePendingOp::Pairing, move |h, a| {
            calls_w.fetch_add(1, Ordering::SeqCst);
            let _ = started_tx.send(());
            let _ = release_rx.recv();
            h.bluetooth_pair(a)
        });
        assert_eq!(
            state.bluetooth_pending_op(addr),
            Some(BluetoothDevicePendingOp::Pairing)
        );
        assert!(state.save_error.is_none());
        started_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("worker started");

        // Second attempt while Pairing is active must be ignored.
        let calls_dup = Arc::clone(&calls);
        state.run_bluetooth_device_op(addr, BluetoothDevicePendingOp::Pairing, move |h, a| {
            calls_dup.fetch_add(1, Ordering::SeqCst);
            h.bluetooth_pair(a)
        });
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        release_tx.send(()).expect("release pair");
        wait_for_completion(&mut state);

        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(state.bluetooth_pending_op(addr), None);
        assert!(state.save_error.is_none());
        assert!(
            state
                .bluetooth
                .devices
                .iter()
                .any(|d| d.address == addr && d.paired)
        );
    }

    #[test]
    fn cancel_pairing_invokes_host_and_timeout_clears_pending_for_retry() {
        let host = Arc::new(InMemorySettingsHost::new());
        let mut state = SettingsState::new(host.clone(), SettingsPage::Bluetooth);
        state.set_force_bluetooth_async(true);

        let addr = "11:22:33:44:55:03";
        let (release_tx, release_rx) = mpsc::channel::<()>();
        state.run_bluetooth_device_op(addr, BluetoothDevicePendingOp::Pairing, move |_h, _a| {
            let _ = release_rx.recv();
            Err("org.bluez.Error.AuthenticationCanceled".to_owned())
        });

        state.bluetooth_cancel_pairing(addr);
        assert_eq!(
            state.bluetooth_pending_op(addr),
            Some(BluetoothDevicePendingOp::CancellingPairing)
        );
        let deadline = Instant::now() + Duration::from_secs(2);
        while host.bluetooth_cancel_pairing_calls().is_empty() {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for cancel call"
            );
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(host.bluetooth_cancel_pairing_calls(), vec![addr.to_owned()]);

        release_tx.send(()).expect("release cancelled pair");
        wait_for_completion(&mut state);
        assert_eq!(state.bluetooth_pending_op(addr), None);
        assert!(state.save_error.is_none());
        assert_eq!(
            state.status_banner.as_deref(),
            Some("Cancelled pairing with `11:22:33:44:55:03`")
        );

        // Actual timeout error surfaces cleanly and clears pending state so retry works.
        state.run_bluetooth_device_op(addr, BluetoothDevicePendingOp::Pairing, |_h, _a| {
            Err("bluetooth-pair timed out after 10000ms".to_owned())
        });
        wait_for_completion(&mut state);
        assert_eq!(state.bluetooth_pending_op(addr), None);
        assert!(
            state
                .save_error
                .as_deref()
                .is_some_and(|e| e.contains("timed out"))
        );

        state.bluetooth_pair(addr);
        wait_for_completion(&mut state);
        assert!(state.save_error.is_none());
        assert!(
            state
                .bluetooth
                .devices
                .iter()
                .any(|d| d.address == addr && d.paired)
        );
    }

    #[test]
    fn failed_cancel_reverts_pending_state_back_to_pairing() {
        let host = Arc::new(InMemorySettingsHost::new());
        let mut state = SettingsState::new(host, SettingsPage::Bluetooth);
        state.set_force_bluetooth_async(true);

        let addr = "11:22:33:44:55:03";
        state.run_bluetooth_device_op(addr, BluetoothDevicePendingOp::Pairing, |_h, _a| Ok(()));
        let generation = state
            .hardware_ops
            .bluetooth
            .pending_devices
            .get(addr)
            .expect("pending entry")
            .generation;
        if let Some(entry) = state.hardware_ops.bluetooth.pending_devices.get_mut(addr) {
            entry.cancel_requested = true;
            entry.op = BluetoothDevicePendingOp::CancellingPairing;
        }
        state.apply_cancel_completion(addr, generation, Err("cancel failed".to_owned()));
        assert_eq!(
            state.bluetooth_pending_op(addr),
            Some(BluetoothDevicePendingOp::Pairing)
        );
        assert_eq!(state.save_error.as_deref(), Some("cancel failed"));

        wait_for_completion(&mut state);
        assert_eq!(state.bluetooth_pending_op(addr), None);
    }

    #[test]
    fn async_completion_banner_does_not_leak_onto_other_page() {
        let host = Arc::new(InMemorySettingsHost::new());
        let mut state = SettingsState::new(host, SettingsPage::Bluetooth);
        state.set_force_bluetooth_async(true);

        let addr = "11:22:33:44:55:03";
        state.run_bluetooth_device_op(addr, BluetoothDevicePendingOp::Removing, |_h, _a| Ok(()));
        state.navigate_to(SettingsPage::Appearance);
        wait_for_completion(&mut state);

        assert_eq!(state.visible_status_banner(), None);
        state.navigate_to(SettingsPage::Bluetooth);
        assert_eq!(state.nav.status_banner_page, Some(SettingsPage::Bluetooth));
        assert_eq!(
            state.visible_status_banner(),
            Some("Removed Bluetooth device `11:22:33:44:55:03`")
        );
    }

    fn assert_off_page_completion_preserves_banner(
        start_op: impl FnOnce(&mut SettingsState, mpsc::Receiver<()>),
    ) -> SettingsState {
        let host = Arc::new(InMemorySettingsHost::new());
        let mut state = SettingsState::new(host, SettingsPage::Bluetooth);
        state.set_force_bluetooth_async(true);

        let (release_tx, release_rx) = mpsc::channel::<()>();
        start_op(&mut state, release_rx);

        state.navigate_to(SettingsPage::Appearance);
        state.set_status_banner("Appearance updated.".to_owned());
        release_tx.send(()).expect("release async bluetooth op");
        wait_for_completion(&mut state);

        assert_eq!(state.nav.status_banner_page, Some(SettingsPage::Appearance));
        assert_eq!(state.visible_status_banner(), Some("Appearance updated."));
        state
    }

    #[test]
    fn async_adapter_completion_preserves_other_page_status_banner() {
        let _state = assert_off_page_completion_preserves_banner(|state, release_rx| {
            state.run_bluetooth_adapter_op(BluetoothAdapterPendingOp::Power, move |_h| {
                let _ = release_rx.recv();
                Ok(())
            });
        });
    }

    #[test]
    fn async_device_completion_preserves_other_page_status_banner() {
        let mut state = assert_off_page_completion_preserves_banner(|state, release_rx| {
            state.run_bluetooth_device_op(
                "11:22:33:44:55:03",
                BluetoothDevicePendingOp::Removing,
                move |_h, _a| {
                    let _ = release_rx.recv();
                    Ok(())
                },
            );
        });
        state.navigate_to(SettingsPage::Bluetooth);
        assert_eq!(state.visible_status_banner(), None);
    }

    #[test]
    fn discovery_failure_tracks_target_retries_and_clears_when_resolved() {
        let host = Arc::new(InMemorySettingsHost::new());
        let mut state = SettingsState::new(host.clone(), SettingsPage::Bluetooth);
        state.set_force_bluetooth_async(true);

        host.set_bluetooth_discovery_error(Some("adapter busy".to_owned()));
        state.bluetooth_set_discovery(true);
        assert_eq!(state.bluetooth_discovery_pending_target(), Some(true));
        wait_for_completion(&mut state);
        assert_eq!(state.bluetooth_discovery_pending_target(), None);
        assert_eq!(
            state.bluetooth_discovery_failure(),
            Some(&BluetoothDiscoveryFailure {
                discovering: true,
                message: "adapter busy".to_owned(),
            })
        );

        host.set_bluetooth_discovery_error(None);
        state.bluetooth_retry_discovery_and_focus();
        wait_for_completion(&mut state);
        assert_eq!(state.bluetooth_discovery_failure(), None);
        assert!(
            state
                .bluetooth
                .default_adapter()
                .expect("adapter")
                .discovering
        );

        host.set_bluetooth_discovery_error(Some("stop failed".to_owned()));
        state.bluetooth_set_discovery(false);
        assert_eq!(state.bluetooth_discovery_pending_target(), Some(false));
        wait_for_completion(&mut state);
        assert_eq!(
            state.bluetooth_discovery_failure(),
            Some(&BluetoothDiscoveryFailure {
                discovering: false,
                message: "stop failed".to_owned(),
            })
        );

        host.set_bluetooth_discovery_error(None);
        host.bluetooth_set_discovery(false)
            .expect("external stop scan");
        state.refresh_bluetooth();
        assert_eq!(state.bluetooth_discovery_failure(), None);

        host.set_bluetooth_discovery_error(Some("start failed".to_owned()));
        state.bluetooth_set_discovery(true);
        wait_for_completion(&mut state);
        assert!(state.bluetooth_discovery_failure().is_some());
        host.set_bluetooth_discovery_error(None);
        state.bluetooth_set_powered(false);
        wait_for_completion(&mut state);
        assert_eq!(state.bluetooth_discovery_failure(), None);
    }

    #[test]
    fn pair_preserves_focus_through_pending_success_and_failure() {
        let host = Arc::new(InMemorySettingsHost::new());
        let mut state = SettingsState::new(host, SettingsPage::Bluetooth);
        let addr = "11:22:33:44:55:03";
        let suffix = "-org-bluez-hci0-dev-11-22-33-44-55-03";

        state.set_force_bluetooth_async(true);
        let (release_tx, release_rx) = mpsc::channel::<()>();
        state.run_bluetooth_device_op(addr, BluetoothDevicePendingOp::Pairing, move |_h, _a| {
            let _ = release_rx.recv();
            Err("pair failed".to_owned())
        });
        assert_eq!(
            state.nav.pending_focus_target.as_deref(),
            Some(format!("bt-pair-cancel-{suffix}").as_str())
        );
        release_tx.send(()).expect("release fail");
        wait_for_completion(&mut state);
        assert_eq!(
            state.nav.pending_focus_target.as_deref(),
            Some(format!("bt-pair-{suffix}").as_str())
        );

        let (ok_tx, ok_rx) = mpsc::channel::<()>();
        state.run_bluetooth_device_op(addr, BluetoothDevicePendingOp::Pairing, move |h, a| {
            let _ = ok_rx.recv();
            h.bluetooth_pair(a)
        });
        state.search_query.focused = true;
        state.nav.pending_focus_target = None;
        ok_tx.send(()).expect("release ok");
        wait_for_completion(&mut state);
        assert_eq!(state.nav.pending_focus_target, None);

        state.search_query.focused = false;
        let mouse_addr = "11:22:33:44:55:02";
        let mouse_suffix = "-org-bluez-hci0-dev-11-22-33-44-55-02";
        state.focus_paired_device(mouse_addr, true);
        assert_eq!(
            state.nav.pending_focus_target.as_deref(),
            Some(format!("bt-connect-{mouse_suffix}").as_str())
        );
        state.focus_paired_device("11:22:33:44:55:01", true);
        assert_eq!(
            state.nav.pending_focus_target.as_deref(),
            Some("bt-disconnect--org-bluez-hci0-dev-11-22-33-44-55-01")
        );
    }

    #[test]
    fn async_pair_completion_focuses_paired_row_without_stealing_off_page_focus() {
        let host = Arc::new(InMemorySettingsHost::new());
        let mut state = SettingsState::new(host, SettingsPage::Bluetooth);
        state.set_force_bluetooth_async(true);
        let addr = "11:22:33:44:55:03";
        let suffix = "-org-bluez-hci0-dev-11-22-33-44-55-03";

        let (release_tx, release_rx) = mpsc::channel::<()>();
        state.run_bluetooth_device_op(addr, BluetoothDevicePendingOp::Pairing, move |h, a| {
            let _ = release_rx.recv();
            h.bluetooth_pair(a)
        });
        state.navigate_to(SettingsPage::Appearance);
        state.nav.pending_focus_target = None;
        release_tx.send(()).expect("release pair");
        wait_for_completion(&mut state);
        assert_eq!(state.nav.pending_focus_target, None);

        let host2 = Arc::new(InMemorySettingsHost::new());
        let mut state2 = SettingsState::new(host2, SettingsPage::Bluetooth);
        state2.set_force_bluetooth_async(true);
        state2.bluetooth_pair(addr);
        wait_for_completion(&mut state2);
        assert_eq!(
            state2.nav.pending_focus_target.as_deref(),
            Some(format!("bt-connect-{suffix}").as_str())
        );
    }

    #[test]
    fn async_discovery_retry_restores_focus_on_success_failure_and_spawn_error() {
        let host = Arc::new(InMemorySettingsHost::new());
        let mut state = SettingsState::new(host.clone(), SettingsPage::Bluetooth);
        state.set_force_bluetooth_async(true);

        host.set_bluetooth_discovery_error(Some("adapter busy".to_owned()));
        state.bluetooth_set_discovery(true);
        wait_for_completion(&mut state);
        assert_eq!(state.nav.pending_focus_target, None);

        state.bluetooth_retry_discovery_and_focus();
        assert!(state.bluetooth_adapter_pending(BluetoothAdapterPendingOp::Discovery));
        assert_eq!(state.bluetooth_discovery_failure(), None);
        assert_eq!(state.nav.pending_focus_target, None);
        wait_for_completion(&mut state);
        assert_eq!(
            state.nav.pending_focus_target.as_deref(),
            Some("bluetooth-discovery-retry")
        );

        state.nav.pending_focus_target = None;
        host.set_bluetooth_discovery_error(None);
        state.bluetooth_retry_discovery_and_focus();
        assert_eq!(state.nav.pending_focus_target, None);
        wait_for_completion(&mut state);
        assert_eq!(
            state.nav.pending_focus_target.as_deref(),
            Some("bluetooth-discovery-toggle")
        );

        state.nav.pending_focus_target = None;
        state.hardware_ops.bluetooth.pending_discovery_retry_focus = true;
        state.bluetooth_set_discovery(false);
        wait_for_completion(&mut state);
        assert_eq!(state.nav.pending_focus_target, None);

        host.set_bluetooth_discovery_error(Some("still busy".to_owned()));
        state.bluetooth_set_discovery(true);
        wait_for_completion(&mut state);
        state.nav.pending_focus_target = None;
        state.search_query.focused = true;
        state.bluetooth_retry_discovery_and_focus();
        wait_for_completion(&mut state);
        assert_eq!(state.nav.pending_focus_target, None);
        assert!(!state.hardware_ops.bluetooth.pending_discovery_retry_focus);

        state.search_query.focused = false;
        state
            .hardware_ops
            .bluetooth
            .pending_adapters
            .insert(BluetoothAdapterPendingOp::Discovery);
        state.hardware_ops.bluetooth.pending_discovery_target = Some(true);
        state.hardware_ops.bluetooth.pending_discovery_retry_focus = true;
        state.handle_adapter_spawn_error(
            BluetoothAdapterPendingOp::Discovery,
            &std::io::Error::other("would block"),
        );
        assert_eq!(
            state.nav.pending_focus_target.as_deref(),
            Some("bluetooth-discovery-retry")
        );
        assert!(!state.hardware_ops.bluetooth.pending_discovery_retry_focus);
    }

    #[test]
    fn async_discovery_retry_skips_focus_when_adapter_powers_off_or_disappears() {
        let host = Arc::new(InMemorySettingsHost::new());
        let mut state = SettingsState::new(host.clone(), SettingsPage::Bluetooth);
        state.set_force_bluetooth_async(true);

        host.set_bluetooth_discovery_error(Some("adapter busy".to_owned()));
        state.bluetooth_set_discovery(true);
        wait_for_completion(&mut state);
        assert!(state.bluetooth_discovery_failure().is_some());

        let (release_tx, release_rx) = mpsc::channel::<()>();
        state.hardware_ops.bluetooth.discovery_failure = None;
        state.hardware_ops.bluetooth.pending_discovery_retry_focus = true;
        state.hardware_ops.bluetooth.pending_discovery_target = Some(true);
        state.run_bluetooth_adapter_op(BluetoothAdapterPendingOp::Discovery, move |_h| {
            let _ = release_rx.recv();
            Err("adapter powered off mid-retry".to_owned())
        });
        host.bluetooth_set_powered(false)
            .expect("power off adapter");
        release_tx.send(()).expect("release retry");
        wait_for_completion(&mut state);
        assert_eq!(state.bluetooth_discovery_failure(), None);
        assert_eq!(state.nav.pending_focus_target, None);
        assert!(!state.hardware_ops.bluetooth.pending_discovery_retry_focus);

        state.bluetooth.adapters.clear();
        state.hardware_ops.bluetooth.pending_discovery_retry_focus = true;
        state.restore_discovery_retry_focus();
        assert_eq!(state.nav.pending_focus_target, None);
        assert!(!state.hardware_ops.bluetooth.pending_discovery_retry_focus);
    }

    #[test]
    fn async_empty_nearby_scan_defers_and_restores_focus() {
        let host = Arc::new(InMemorySettingsHost::new());
        let mut state = SettingsState::new(host.clone(), SettingsPage::Bluetooth);
        state.set_force_bluetooth_async(true);

        host.set_bluetooth_discovery_error(Some("adapter busy".to_owned()));
        state.bluetooth_set_discovery_and_focus(true);
        assert!(state.bluetooth_adapter_pending(BluetoothAdapterPendingOp::Discovery));
        assert_eq!(state.nav.pending_focus_target, None);
        wait_for_completion(&mut state);
        assert_eq!(
            state.nav.pending_focus_target.as_deref(),
            Some("bluetooth-discovery-retry")
        );

        state.nav.pending_focus_target = None;
        host.set_bluetooth_discovery_error(None);
        state.bluetooth_set_discovery_and_focus(true);
        assert!(state.bluetooth_adapter_pending(BluetoothAdapterPendingOp::Discovery));
        assert_eq!(state.nav.pending_focus_target, None);
        wait_for_completion(&mut state);
        assert!(
            state
                .bluetooth
                .default_adapter()
                .expect("adapter")
                .discovering
        );
        assert_eq!(
            state.nav.pending_focus_target.as_deref(),
            Some("bluetooth-discovery-toggle")
        );

        state.bluetooth_set_discovery(false);
        wait_for_completion(&mut state);
        state.nav.pending_focus_target = None;
        state.search_query.focused = true;
        state.bluetooth_set_discovery_and_focus(true);
        assert_eq!(state.nav.pending_focus_target, None);
        wait_for_completion(&mut state);
        assert_eq!(state.nav.pending_focus_target, None);
        assert!(!state.hardware_ops.bluetooth.pending_discovery_retry_focus);

        state.search_query.focused = false;
        state.set_force_bluetooth_async(false);
        state.bluetooth_set_discovery(false);
        host.set_bluetooth_discovery_error(Some("sync busy".to_owned()));
        state.bluetooth_set_discovery_and_focus(true);
        assert_eq!(
            state.nav.pending_focus_target.as_deref(),
            Some("bluetooth-discovery-retry")
        );
        state.nav.pending_focus_target = None;
        host.set_bluetooth_discovery_error(None);
        state.bluetooth_set_discovery_and_focus(true);
        assert_eq!(
            state.nav.pending_focus_target.as_deref(),
            Some("bluetooth-discovery-toggle")
        );
    }
}
