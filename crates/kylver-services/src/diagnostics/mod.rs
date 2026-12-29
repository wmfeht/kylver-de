// SPDX-License-Identifier: MIT

mod checks;
mod env_probes;
mod probe;

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use kylver_protocol::ipc::{DiagnosticCheck, DiagnosticReport, DiagnosticRequirement};
use tokio::task::JoinSet;

pub use probe::{ProbeOutcome, ProbeSpec};

pub const DEFAULT_PROBE_TIMEOUT: Duration = Duration::from_millis(1800);

#[derive(Clone, Debug)]
pub struct DiagnosticsOptions {
    pub probe_timeout: Duration,
    pub path_dirs: Vec<PathBuf>,
    pub xdg_runtime_dir: Option<PathBuf>,
    pub display: Option<String>,
    pub dri_dir: PathBuf,
    pub dev_dir: PathBuf,
    pub sys_dir: PathBuf,
    pub asound_cards_path: PathBuf,
    pub spa_plugin_dirs: Vec<PathBuf>,
    pub alsa_pipewire_confs: Vec<PathBuf>,
    pub bluez_daemon_paths: Vec<PathBuf>,
    pub nm_unit_paths: Vec<PathBuf>,
    pub vulkan_icd_dirs: Vec<PathBuf>,
    pub vk_icd_filenames: Option<String>,
    pub seatd_socket_path: PathBuf,
    pub polkit_helper_override: Option<PathBuf>,
    pub polkit_agent_registered: Option<bool>,
    pub xwayland_display: Option<String>,
    pub shell_connected: Option<bool>,
    pub shell_supervisor_state: Option<String>,
}

impl Default for DiagnosticsOptions {
    fn default() -> Self {
        Self::from_env()
    }
}

impl DiagnosticsOptions {
    #[must_use]
    pub fn from_env() -> Self {
        let path_dirs = std::env::var_os("PATH")
            .map(|raw| {
                std::env::split_paths(&raw)
                    .filter(|dir| !dir.as_os_str().is_empty())
                    .collect()
            })
            .unwrap_or_default();
        let xdg_runtime_dir = read_env_path("XDG_RUNTIME_DIR");
        let display = read_env_string("DISPLAY");
        let vk_icd_filenames = read_env_string("VK_ICD_FILENAMES");
        let polkit_helper_override = read_env_path(crate::polkit::POLKIT_HELPER_ENV_VAR);
        Self {
            probe_timeout: DEFAULT_PROBE_TIMEOUT,
            path_dirs,
            xdg_runtime_dir,
            display,
            dri_dir: PathBuf::from("/dev/dri"),
            dev_dir: PathBuf::from("/dev"),
            sys_dir: PathBuf::from("/sys"),
            asound_cards_path: PathBuf::from("/proc/asound/cards"),
            spa_plugin_dirs: default_spa_plugin_dirs(),
            alsa_pipewire_confs: vec![
                PathBuf::from("/etc/alsa/conf.d/99-pipewire-default.conf"),
                PathBuf::from("/usr/share/alsa/alsa.conf.d/99-pipewire-default.conf"),
            ],
            bluez_daemon_paths: vec![
                PathBuf::from("/usr/lib/bluetooth/bluetoothd"),
                PathBuf::from("/usr/libexec/bluetooth/bluetoothd"),
            ],
            nm_unit_paths: vec![
                PathBuf::from("/usr/lib/systemd/system/NetworkManager.service"),
                PathBuf::from("/lib/systemd/system/NetworkManager.service"),
                PathBuf::from("/etc/systemd/system/NetworkManager.service"),
            ],
            vulkan_icd_dirs: vec![
                PathBuf::from("/etc/vulkan/icd.d"),
                PathBuf::from("/usr/share/vulkan/icd.d"),
            ],
            vk_icd_filenames,
            seatd_socket_path: PathBuf::from("/run/seatd.sock"),
            polkit_helper_override,
            polkit_agent_registered: None,
            xwayland_display: None,
            shell_connected: None,
            shell_supervisor_state: None,
        }
    }

    #[must_use]
    pub fn with_polkit_registered(mut self, registered: bool) -> Self {
        self.polkit_agent_registered = Some(registered);
        self
    }

    #[must_use]
    pub fn with_shell_state(mut self, connected: bool, supervisor_state: Option<String>) -> Self {
        self.shell_connected = Some(connected);
        self.shell_supervisor_state = supervisor_state;
        self
    }
}

pub type BoxedProbeFuture = Pin<Box<dyn Future<Output = ProbeOutcome> + Send>>;

pub struct RegisteredProbe {
    pub spec: ProbeSpec,
    pub future: BoxedProbeFuture,
}

impl RegisteredProbe {
    #[must_use]
    pub fn new(
        spec: ProbeSpec,
        future: impl Future<Output = ProbeOutcome> + Send + 'static,
    ) -> Self {
        Self {
            spec,
            future: Box::pin(future),
        }
    }
}

#[must_use]
pub fn run_diagnostics(options: DiagnosticsOptions) -> DiagnosticReport {
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        return tokio::task::block_in_place(|| handle.block_on(run_diagnostics_async(options)));
    }
    match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
    {
        Ok(rt) => rt.block_on(run_diagnostics_async(options)),
        Err(err) => DiagnosticReport::from_checks(
            vec![DiagnosticCheck {
                id: "diagnostics.runtime".to_owned(),
                category: "shell".to_owned(),
                name: "Diagnostics runtime".to_owned(),
                requirement: DiagnosticRequirement::Required,
                status: kylver_protocol::ipc::DiagnosticStatus::Degraded,
                version: None,
                summary: "Could not initialize async diagnostics runtime".to_owned(),
                detail: Some(err.to_string()),
                remediation: Some("Retry running diagnostics from a live session.".to_owned()),
                duration_ms: 0,
            }],
            0,
        ),
    }
}

pub async fn run_diagnostics_async(options: DiagnosticsOptions) -> DiagnosticReport {
    let timeout = options.probe_timeout;
    let opts = Arc::new(options);
    let probes = checks::build_probes(opts);
    run_probes_concurrently(probes, timeout).await
}

pub async fn run_probes_concurrently(
    probes: Vec<RegisteredProbe>,
    per_probe_timeout: Duration,
) -> DiagnosticReport {
    let started = Instant::now();
    let mut join_set = JoinSet::new();
    for (index, probe) in probes.into_iter().enumerate() {
        join_set.spawn(async move {
            let check =
                probe::execute_with_timeout(probe.spec, per_probe_timeout, probe.future).await;
            (index, check)
        });
    }

    let mut indexed = Vec::new();
    while let Some(res) = join_set.join_next().await {
        if let Ok(pair) = res {
            indexed.push(pair);
        }
    }
    indexed.sort_by_key(|(idx, _)| *idx);
    let checks = indexed.into_iter().map(|(_, check)| check).collect();
    let duration_ms = elapsed_ms(started);
    DiagnosticReport::from_checks(checks, duration_ms)
}

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

fn read_env_path(var: &str) -> Option<PathBuf> {
    std::env::var_os(var)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

fn read_env_string(var: &str) -> Option<String> {
    std::env::var(var).ok().filter(|value| !value.is_empty())
}

fn default_spa_plugin_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(raw) = std::env::var_os("SPA_PLUGIN_DIR") {
        dirs.extend(std::env::split_paths(&raw).filter(|dir| !dir.as_os_str().is_empty()));
    }
    for dir in [
        "/usr/lib/spa-0.2",
        "/usr/lib64/spa-0.2",
        "/usr/lib/x86_64-linux-gnu/spa-0.2",
        "/usr/lib/aarch64-linux-gnu/spa-0.2",
    ] {
        let path = PathBuf::from(dir);
        if !dirs.contains(&path) {
            dirs.push(path);
        }
    }
    dirs
}

#[cfg(test)]
mod env_probes_tests;
#[cfg(test)]
mod tests;
