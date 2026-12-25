// SPDX-License-Identifier: MIT

use std::collections::{BTreeMap, BTreeSet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

use kylver_services::BluetoothSnapshot;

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
        let ok_banner = device_ok_banner(op, address);
        if !self.dispatch_bluetooth_async() {
            let result = work(self.host.as_ref(), address);
            self.record_host_result(result, ok_banner);
            self.refresh_bluetooth();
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
        let generation = self.hardware_ops.bluetooth.next_gen();
        self.hardware_ops.bluetooth.pending_devices.insert(
            key.clone(),
            PendingDeviceEntry {
                op,
                generation,
                cancel_requested: false,
            },
        );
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
            self.hardware_ops.bluetooth.pending_devices.remove(&key);
            self.record_host_result(
                Err(format!("failed to start Bluetooth operation: {err}")),
                None,
            );
        }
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
            self.hardware_ops.bluetooth.pending_adapters.remove(&op);
            self.record_host_result(
                Err(format!("failed to start Bluetooth operation: {err}")),
                None,
            );
        }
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
                } => {
                    self.hardware_ops.bluetooth.pending_adapters.remove(&op);
                    if let Some(snap) = snapshot {
                        self.bluetooth = snap;
                    }
                    self.record_host_result_for_page(result, None, SettingsPage::Bluetooth);
                }
            }
        }
        changed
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
        if is_cancelled_pair_failure(op, entry.cancel_requested, &result) {
            self.save_error = None;
            self.set_status_banner_for_page(
                format!("Cancelled pairing with `{address}`"),
                SettingsPage::Bluetooth,
            );
        } else {
            self.record_host_result_for_page(result, ok_banner, SettingsPage::Bluetooth);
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
}
