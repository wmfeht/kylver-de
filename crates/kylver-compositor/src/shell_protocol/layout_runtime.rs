// SPDX-License-Identifier: MIT

use std::process::Child;
use std::time::{Duration, Instant};

use kylver_luau::manifest::LayoutRuntime;
use kylver_protocol::ipc::{CompositorSnapshot, OutputSummary};

use super::{ClientId, KylverShellManagerV1, KylverState, Resource, ShellProtocolState, spawn};

#[derive(Default)]
pub(super) struct RuntimeHost {
    process: Option<RuntimeProcess>,
    session_env: Vec<(String, String)>,
    retry_after: Option<Instant>,
}

struct RuntimeProcess {
    client: ClientId,
    child: Child,
    manager: Option<KylverShellManagerV1>,
}

impl Drop for RuntimeProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl RuntimeHost {
    pub(super) fn owns(&self, client: &ClientId) -> bool {
        self.process.as_ref().is_some_and(|p| &p.client == client)
    }

    pub(super) fn bind(&mut self, client: &ClientId, manager: &KylverShellManagerV1) -> bool {
        let Some(p) = self.process.as_mut().filter(|p| &p.client == client) else {
            return false;
        };
        p.manager = Some(manager.clone());
        true
    }

    pub(super) fn stop(&mut self) {
        self.process = None;
        self.retry_after = None;
    }

    fn needs_start(&mut self, now: Instant) -> bool {
        if self.retry_after.is_some_and(|retry| retry > now) {
            return false;
        }
        self.retry_after = Some(now + Duration::from_secs(3));
        if let Some(process) = &mut self.process {
            if matches!(process.child.try_wait(), Ok(None)) {
                return false;
            }
            self.process = None;
        }
        true
    }
}

impl ShellProtocolState {
    pub(crate) fn set_runtime_environment(&mut self, env: &[(String, String)]) {
        self.runtime.session_env = env.to_vec();
    }

    pub(super) fn render_clients(&self) -> impl Iterator<Item = &KylverShellManagerV1> {
        let runtime = self
            .runtime
            .process
            .as_ref()
            .and_then(|p| p.manager.as_ref())
            .filter(|manager| manager.is_alive());
        self.managers
            .iter()
            .map(|(_, manager)| manager)
            .chain(runtime)
    }

    pub(super) fn invalidate_snapshot(&mut self) {
        self.last_snapshot_json = None;
    }
}

fn requires_dock(snapshot: &CompositorSnapshot) -> bool {
    snapshot
        .outputs
        .iter()
        .any(|out| out.layout_runtime.as_deref() == Some("dock"))
}

impl KylverState {
    pub(crate) fn layout_runtime_for(&self, output: &OutputSummary) -> Option<String> {
        if !output.enabled || output.mirror_of.is_some() {
            return None;
        }
        let manifest = self.layout_registry.manifest_for(&output.active_layout)?;
        match manifest.runtime? {
            LayoutRuntime::Dock => Some("dock".into()),
        }
    }

    pub(crate) fn sync_layout_runtime(&mut self, snapshot: &CompositorSnapshot) {
        if !requires_dock(snapshot) {
            self.shell.runtime.stop();
            return;
        }
        self.ensure_dock(Instant::now());
    }

    pub(crate) fn poll_layout_runtime(&mut self, now: Instant) {
        if self.shell.runtime.retry_after.is_some() && self.shell.is_connected() {
            self.ensure_dock(now);
        }
    }

    fn ensure_dock(&mut self, now: Instant) {
        if !self.shell.runtime.needs_start(now) {
            return;
        }
        match self.start_dock() {
            Ok(process) => self.shell.runtime.process = Some(process),
            Err(err) => tracing::warn!(%err, "cannot start kylver-dock"),
        }
    }

    fn start_dock(&self) -> anyhow::Result<RuntimeProcess> {
        let exe = std::env::current_exe()?;
        let path = kylver_tokens::resolve_companion_binary_with(
            "kylver-dock",
            None,
            Some(&exe),
            None,
            true,
        );
        anyhow::ensure!(
            path.is_absolute(),
            "kylver-dock is missing beside the compositor"
        );
        let mut data = crate::state::ClientState::trusted_shell();
        data.is_layout_runtime = true;
        let launch = spawn::ShellLaunch {
            binary_hint: Some(&path),
            args: &[],
            socket_name: &self.socket_name,
            extra_env: &self.shell.runtime.session_env,
        };
        let (client, child) = spawn::launch(&self.display_handle, launch, data)?;
        Ok(RuntimeProcess {
            client: client.id(),
            child,
            manager: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restart_is_rate_limited_until_dependency_is_released() {
        let mut host = RuntimeHost::default();
        let now = Instant::now();
        assert!(host.needs_start(now));
        assert!(!host.needs_start(now));
        assert!(host.needs_start(now + Duration::from_secs(4)));
        host.stop();
        assert!(host.needs_start(now));
    }

    #[test]
    fn one_dock_serves_all_requesting_outputs() {
        let requesting = OutputSummary {
            layout_runtime: Some("dock".into()),
            ..Default::default()
        };
        let mut snapshot = CompositorSnapshot {
            outputs: vec![requesting.clone(), requesting, OutputSummary::default()],
            ..Default::default()
        };
        assert!(requires_dock(&snapshot));
        snapshot.outputs.remove(0);
        assert!(requires_dock(&snapshot));
        snapshot.outputs.remove(0);
        assert!(!requires_dock(&snapshot));
    }
}
