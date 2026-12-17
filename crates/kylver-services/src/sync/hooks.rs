// SPDX-License-Identifier: MIT

use kylver_luau::ReloadAction;

use super::execute::Execution;

impl Execution<'_> {
    pub(super) fn fire_hooks(&self, actions: &[ReloadAction]) -> usize {
        actions
            .iter()
            .filter(|action| self.fire_hook(action))
            .count()
    }

    fn fire_hook(&self, action: &ReloadAction) -> bool {
        let target_id = self.target_id;
        let reloader = &self.service.inner.reloader;
        match action {
            ReloadAction::Signal { process, signal } => {
                match reloader.send_signal(process, *signal) {
                    Ok(count) => return count > 0,
                    Err(err) => {
                        tracing::warn!(target: "kylver_services::sync",
                            target_id,
                            process,
                            signal = %signal,
                            error = %err,
                            "sync reload signal failed"
                        );
                    }
                }
            }
            ReloadAction::Command { program, args } => {
                if !self.trusted_exec {
                    tracing::warn!(target: "kylver_services::sync",
                        target_id,
                        program,
                        "skipping command reload hook for untrusted user sync plugin"
                    );
                    return false;
                }
                match reloader.run_command(program, args) {
                    Ok(()) => return true,
                    Err(err) => {
                        tracing::warn!(target: "kylver_services::sync",
                            target_id,
                            program,
                            error = %err,
                            "sync reload command failed"
                        );
                    }
                }
            }
            ReloadAction::Dbus {
                destination,
                path,
                interface,
                method,
                args,
            } => {
                if !self.trusted_exec {
                    tracing::warn!(target: "kylver_services::sync",
                        target_id,
                        destination,
                        "skipping D-Bus reload hook for untrusted user sync plugin"
                    );
                    return false;
                }
                match reloader.invoke_dbus(destination, path, interface, method, args) {
                    Ok(()) => return true,
                    Err(err) => {
                        tracing::warn!(target: "kylver_services::sync",
                            target_id,
                            destination,
                            error = %err,
                            "sync D-Bus reload failed"
                        );
                    }
                }
            }
        }

        false
    }
}
