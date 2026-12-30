// SPDX-License-Identifier: MIT

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

use kylver_tokens::{Channel, UpdateCheckStatus, UpdateSnapshot};

use super::SettingsState;

pub const UPDATE_COMMAND_COPY_KEY: &str = "updates-command-copy";

pub(crate) struct UpdatesOpsState {
    checking: bool,
    generation: Arc<AtomicU64>,
    tx: Sender<(u64, UpdateSnapshot)>,
    rx: Receiver<(u64, UpdateSnapshot)>,
    #[cfg(test)]
    force_async: bool,
}

impl Default for UpdatesOpsState {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            checking: false,
            generation: Arc::new(AtomicU64::new(0)),
            tx,
            rx,
            #[cfg(test)]
            force_async: false,
        }
    }
}

impl UpdatesOpsState {
    fn bump_generation(&self) -> u64 {
        self.generation
            .fetch_add(1, Ordering::AcqRel)
            .wrapping_add(1)
    }

    fn current_generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }
}

pub(crate) fn normalize_idle_update_snapshot(mut snapshot: UpdateSnapshot) -> UpdateSnapshot {
    if matches!(snapshot.status, UpdateCheckStatus::Checking) {
        snapshot.status = UpdateCheckStatus::Idle;
    }
    snapshot
}

impl SettingsState {
    fn apply_host_update_snapshot(&mut self, snapshot: UpdateSnapshot) {
        self.updates = if self.hardware_ops.updates.checking {
            snapshot
        } else {
            normalize_idle_update_snapshot(snapshot)
        };
    }

    #[must_use]
    pub const fn is_checking_for_updates(&self) -> bool {
        self.hardware_ops.updates.checking
    }

    #[must_use]
    pub fn is_update_command_copied(&self) -> bool {
        self.is_network_detail_copied(UPDATE_COMMAND_COPY_KEY)
    }

    pub fn refresh_updates_snapshot(&mut self) {
        let next = self.host.update_snapshot();
        self.apply_host_update_snapshot(next);
    }

    pub fn check_for_updates_now(&mut self) {
        if self.hardware_ops.updates.checking {
            return;
        }
        self.save_error = None;
        #[cfg(test)]
        let run_async = self.hardware_ops.updates.force_async;
        #[cfg(not(test))]
        let run_async = true;

        if !run_async {
            let next = self.host.check_for_updates(true);
            self.hardware_ops.updates.checking = false;
            self.apply_host_update_snapshot(next);
            return;
        }

        let fallback_snapshot = self.updates.clone();
        let ops = &mut self.hardware_ops.updates;
        let gen_id = ops.bump_generation();
        let shared_gen = Arc::clone(&ops.generation);
        ops.checking = true;
        self.updates.status = UpdateCheckStatus::Checking;
        let tx = ops.tx.clone();
        let host = Arc::clone(&self.host);

        let spawned = thread::Builder::new()
            .name("kylver-settings-updates".to_owned())
            .spawn(move || {
                if shared_gen.load(Ordering::Acquire) != gen_id {
                    return;
                }
                let snapshot = catch_unwind(AssertUnwindSafe(|| host.check_for_updates(true)))
                    .unwrap_or_else(|_| {
                        let mut fallback = fallback_snapshot;
                        fallback.status = UpdateCheckStatus::Failed {
                            message: "Update check worker encountered an unexpected error"
                                .to_owned(),
                        };
                        fallback
                    });
                let _ = tx.send((gen_id, snapshot));
            });

        if let Err(err) = spawned {
            let msg = format!("Failed to start update check: {err}");
            self.hardware_ops.updates.checking = false;
            self.updates.status = UpdateCheckStatus::Failed {
                message: msg.clone(),
            };
            self.save_error = Some(msg);
            self.clear_status_banner();
        }
    }

    pub(crate) fn drain_update_check_completions(&mut self) -> bool {
        let mut changed = false;
        let expected_gen = self.hardware_ops.updates.current_generation();
        while let Ok((gen_id, snapshot)) = self.hardware_ops.updates.rx.try_recv() {
            if gen_id != expected_gen {
                continue;
            }
            self.hardware_ops.updates.checking = false;
            self.apply_host_update_snapshot(snapshot);
            changed = true;
        }
        changed
    }

    pub fn set_updates_auto_check(&mut self, enabled: bool) {
        let prev = self.shell_config.updates.auto_check;
        if prev == enabled {
            return;
        }
        self.update_shell_config(|cfg| {
            cfg.updates.auto_check = enabled;
        });
        let persisted =
            self.save_error.is_none() && self.shell_config.updates.auto_check == enabled;
        if persisted && prev && !enabled {
            let _ = self.hardware_ops.updates.bump_generation();
            self.hardware_ops.updates.checking = false;
        }
        if !self.is_checking_for_updates() {
            self.refresh_updates_snapshot();
        }
    }

    pub fn set_updates_notify(&mut self, enabled: bool) {
        if self.shell_config.updates.notify == enabled {
            return;
        }
        self.update_shell_config(|cfg| {
            cfg.updates.notify = enabled;
        });
        if !self.is_checking_for_updates() {
            self.refresh_updates_snapshot();
        }
    }

    pub fn set_updates_show_indicator(&mut self, enabled: bool) {
        if self.shell_config.updates.show_indicator == enabled {
            return;
        }
        self.update_shell_config(|cfg| {
            cfg.updates.show_indicator = enabled;
        });
        if !self.is_checking_for_updates() {
            self.refresh_updates_snapshot();
        }
    }

    pub fn set_updates_channel(&mut self, channel: Channel) {
        if !self.updates.install_source.allows_channel_selection() {
            return;
        }
        let prev_channel = self.shell_config.updates.channel;
        let prev_effective = self.updates.effective_channel;
        if prev_channel == channel && prev_effective == channel {
            return;
        }
        self.update_shell_config(|cfg| {
            cfg.updates.channel = channel;
        });
        let persisted = self.save_error.is_none() && self.shell_config.updates.channel == channel;
        if persisted && prev_effective != channel {
            let _ = self.hardware_ops.updates.bump_generation();
            self.hardware_ops.updates.checking = false;
        }
        if !self.is_checking_for_updates() {
            self.refresh_updates_snapshot();
        }
    }

    pub fn skip_available_update(&mut self, tag: &str) {
        let next = self.host.skip_update_version(tag);
        self.apply_host_update_snapshot(next);
        self.save_error = None;
        self.set_status_banner(format!("Skipped version {tag}"));
    }

    pub fn clear_skipped_update(&mut self) {
        let next = self.host.clear_skipped_update();
        self.apply_host_update_snapshot(next);
        self.save_error = None;
        self.set_status_banner("Cleared skipped version".to_owned());
    }

    pub fn copy_update_command(&mut self, command: &str) {
        self.copy_network_detail(UPDATE_COMMAND_COPY_KEY, command);
    }

    pub fn launch_update_command(&mut self, command: &str) {
        match self.host.launch_update_command(command) {
            Ok(msg) => {
                self.save_error = None;
                self.set_status_banner(msg);
            }
            Err(err) => {
                self.save_error = Some(err);
                self.clear_status_banner();
            }
        }
    }

    pub fn restart_shell_for_update(&mut self) {
        match self.host.restart_shell_service() {
            Ok(()) => {
                self.save_error = None;
                self.set_status_banner("Restarted kylver-shell.service".to_owned());
            }
            Err(err) => {
                self.save_error = Some(err);
                self.clear_status_banner();
            }
        }
    }

    pub fn open_update_release_url(&mut self, url: &str) {
        if let Err(err) = self.host.open_release_url(url) {
            self.save_error = Some(err);
            self.clear_status_banner();
        }
    }
}
