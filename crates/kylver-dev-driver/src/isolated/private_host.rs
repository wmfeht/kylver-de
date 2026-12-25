// SPDX-License-Identifier: MIT

#[cfg(test)]
mod capture_tests;
mod env;
#[cfg(test)]
mod tests;

use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use image::RgbaImage;
use kylver_protocol::automation::{ErrorCode as Code, OutcomeStrength};
#[cfg(test)]
use kylver_protocol::ipc::OutputSummary;
use kylver_protocol::ipc::{
    CaptureAction, CaptureStatusSnapshot, CaptureTarget, CompositorSnapshot, ControlRequest,
    ControlResponse, send_request,
};
use rustix::process::{Pid, Signal, WaitId, WaitIdOptions, getpgid, kill_process_group, waitid};
use serde_json::Value;

#[cfg(test)]
use super::output::{self, Topology};
use crate::scenario::headless::Backend;
#[cfg(test)]
use crate::scenario::headless::OutputSpec;
use crate::scenario::snap;
#[cfg(test)]
pub(crate) use env::SCRUBBED_ENV_KEYS;
pub(crate) use env::{
    PRIVATE_DISPLAY_NAME, ParentDisplay, PrivateDirs, apply_clean_env, broker_env, is_unix_socket,
    nested_compositor_env, shell_env,
};

const STARTUP_TIMEOUT: Duration = Duration::from_secs(10);
const TERM_GRACE: Duration = Duration::from_millis(250);
const POLL_INTERVAL: Duration = Duration::from_millis(15);

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HostComponent {
    Compositor,
    Shell,
    Broker,
}

pub(crate) const fn backend_max_strength(backend: Backend) -> OutcomeStrength {
    match backend {
        Backend::Headless => OutcomeStrength::Committed,
        Backend::Nested => OutcomeStrength::Composited,
    }
}

pub(crate) const fn check_outcome_strength(
    ceiling: OutcomeStrength,
    requested: OutcomeStrength,
) -> Result<(), Code> {
    if ceiling.supports(requested) {
        Ok(())
    } else {
        Err(Code::Unsupported)
    }
}

pub(crate) fn check_require_strength(args: &Value, ceiling: OutcomeStrength) -> Result<(), Code> {
    let Some(raw) = args.get("require_strength") else {
        return Ok(());
    };
    let requested: OutcomeStrength =
        serde_json::from_value(raw.clone()).map_err(|_| Code::InvalidArgument)?;
    check_outcome_strength(ceiling, requested)
}

#[cfg(test)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DualOutputState {
    topology: Topology,
    specs: [OutputSpec; 2],
    workspaces: [u32; 2],
}

#[cfg(test)]
impl DualOutputState {
    pub(crate) fn new(primary: OutputSpec, secondary: OutputSpec) -> Self {
        let topology = Topology::default().change(true).unwrap_or_default();
        Self {
            topology,
            specs: [primary, secondary],
            workspaces: [1, 1],
        }
    }

    pub(crate) fn summaries(&self) -> Vec<OutputSummary> {
        let mut out = vec![self.summary(0, 0)];
        if self.topology.generation(1).is_some() {
            let primary_bounds = output::bounds(&out[0]);
            out.push(self.summary(1, primary_bounds[0] + primary_bounds[2]));
        }
        out
    }

    fn summary(&self, index: usize, x: i32) -> OutputSummary {
        let spec = &self.specs[index];
        let name = if index == 0 { "kylver-0" } else { "kylver-1" };
        OutputSummary {
            name: name.into(),
            x,
            y: 0,
            width: spec.size[0],
            height: spec.size[1],
            scale_120: spec.scale_120,
            transform: spec.transform,
            active_workspace: self.workspaces[index],
            active_layout: "kylver.master".into(),
            ..Default::default()
        }
    }

    pub(crate) fn switch_workspace(&mut self, index: usize, workspace: u32) -> Result<()> {
        ensure!(index < 2, "invalid output index");
        ensure!(
            self.topology.generation(index).is_some(),
            "output is disconnected"
        );
        ensure!(workspace >= 1, "invalid workspace index");
        self.workspaces[index] = workspace;
        Ok(())
    }

    pub(crate) fn set_connected(&mut self, connected: bool) -> Result<()> {
        let next = self
            .topology
            .change(connected)
            .context("invalid output hotplug transition")?;
        self.topology = next;
        Ok(())
    }

    pub(crate) fn reference(&self, session: &str, index: usize) -> Result<String, Code> {
        self.topology.reference(session, index)
    }

    pub(crate) fn resolve(&self, session: &str, target: &str) -> Result<String, Code> {
        self.topology.resolve(session, target, &self.summaries())
    }
}

pub(crate) struct PrivateHostConfig<'a> {
    pub(crate) size: [u32; 2],
    pub(crate) parent: &'a ParentDisplay,
    pub(crate) compositor_bin: Option<&'a Path>,
    pub(crate) shell_bin: Option<&'a Path>,
    pub(crate) broker_bin: Option<&'a Path>,
}

pub(crate) struct PrivateHost {
    dirs: PrivateDirs,
    compositor: Option<Child>,
    shell: Option<Child>,
    broker: Option<Child>,
    max_outcome_strength: OutcomeStrength,
    capture_seq: u64,
    dead: bool,
}

impl Drop for PrivateHost {
    fn drop(&mut self) {
        self.teardown();
    }
}

fn spawn_in_group(cmd: &mut Command) -> std::io::Result<Child> {
    cmd.process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
}

fn spawn_compositor(dirs: &PrivateDirs, config: &PrivateHostConfig<'_>) -> Result<Child> {
    let bin = match config.compositor_bin {
        Some(path) => path.to_path_buf(),
        None => env::sibling_binary("kylver")?,
    };
    let broker_bin = match config.broker_bin {
        Some(path) => Some(path.to_path_buf()),
        None => env::sibling_binary("kylver-broker").ok(),
    };
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut cmd = Command::new(bin);
    let vars = nested_compositor_env(dirs, config.parent)?;
    apply_clean_env(&mut cmd, &vars);
    cmd.args([
        "--backend",
        "nested",
        "--no-shell",
        "--no-systemd",
        "--no-keyring",
        "--no-autostart",
        "--socket",
        PRIVATE_DISPLAY_NAME,
    ])
    .arg("--control-socket")
    .arg(&dirs.control_socket)
    .arg("--ready-file")
    .arg(&dirs.ready_file)
    .arg("--layouts-dir")
    .arg(root.join("layouts"))
    .arg("--workflows-dir")
    .arg(root.join("workflows"));
    cmd.arg("--width")
        .arg(config.size[0].to_string())
        .arg("--height")
        .arg(config.size[1].to_string());
    if let Some(broker) = broker_bin {
        cmd.arg("--broker-bin").arg(broker);
    }
    spawn_in_group(&mut cmd).context("failed to start private nested kylver")
}

fn spawn_shell(dirs: &PrivateDirs, shell_bin: Option<&Path>) -> Result<Child> {
    let bin = match shell_bin {
        Some(path) => path.to_path_buf(),
        None => env::sibling_binary("kylver-shell")?,
    };
    let mut cmd = Command::new(bin);
    apply_clean_env(&mut cmd, &shell_env(dirs, PRIVATE_DISPLAY_NAME));
    cmd.arg("--no-watchers");
    spawn_in_group(&mut cmd).context("failed to start private kylver-shell --no-watchers")
}

fn spawn_broker(dirs: &PrivateDirs, broker_bin: Option<&Path>) -> Result<Child> {
    let bin = match broker_bin {
        Some(path) => path.to_path_buf(),
        None => env::sibling_binary("kylver-broker")?,
    };
    let mut cmd = Command::new(bin);
    apply_clean_env(&mut cmd, &broker_env(dirs));
    spawn_in_group(&mut cmd).context("failed to start private kylver-broker")
}

fn wait_until(deadline: Instant, mut check: impl FnMut() -> Result<bool>, msg: &str) -> Result<()> {
    while !check()? {
        ensure!(Instant::now() < deadline, "{msg}");
        std::thread::sleep(POLL_INTERVAL);
    }
    Ok(())
}

fn signal_own_process_group(raw_pid: u32, signal: Signal) {
    let Ok(pid_i32) = i32::try_from(raw_pid) else {
        return;
    };
    let Some(pid) = Pid::from_raw(pid_i32) else {
        return;
    };
    if getpgid(Some(pid)) == Ok(pid) {
        let _ = kill_process_group(pid, signal);
    }
}

fn poll_child_nowait(raw_pid: u32) -> Option<bool> {
    let pid_i32 = i32::try_from(raw_pid).ok()?;
    let pid = Pid::from_raw(pid_i32)?;
    match waitid(
        WaitId::Pid(pid),
        WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT,
    ) {
        Ok(Some(_)) => Some(true),
        Ok(None) => Some(false),
        Err(_) => None,
    }
}

fn child_exited_nowait(raw_pid: u32) -> bool {
    !matches!(poll_child_nowait(raw_pid), Some(false))
}

fn kill_child(slot: &mut Option<Child>) {
    let Some(mut child) = slot.take() else {
        return;
    };
    let pid = child.id();
    if poll_child_nowait(pid).is_none() {
        let _ = child.wait();
        return;
    }
    signal_own_process_group(pid, Signal::TERM);
    let deadline = Instant::now() + TERM_GRACE;
    while Instant::now() < deadline && !child_exited_nowait(pid) {
        std::thread::sleep(POLL_INTERVAL);
    }
    if poll_child_nowait(pid).is_some() {
        signal_own_process_group(pid, Signal::KILL);
        let _ = child.kill();
    }
    let _ = child.wait();
}

#[cfg(test)]
pub(crate) struct HostChildren {
    pub(crate) compositor: Option<Child>,
    pub(crate) shell: Option<Child>,
    pub(crate) broker: Option<Child>,
}

impl PrivateHost {
    pub(crate) fn spawn_nested(config: PrivateHostConfig<'_>) -> Result<Self> {
        let dirs = PrivateDirs::create()?;
        let mut host = Self {
            dirs,
            compositor: None,
            shell: None,
            broker: None,
            max_outcome_strength: backend_max_strength(Backend::Nested),
            capture_seq: 0,
            dead: false,
        };
        let deadline = Instant::now() + STARTUP_TIMEOUT;
        host.compositor = Some(spawn_compositor(&host.dirs, &config)?);
        wait_until(
            deadline,
            || {
                host.ensure_alive()
                    .map_err(|_| anyhow::anyhow!("private compositor exited"))?;
                Ok(host.dirs.ready_file.is_file() && is_unix_socket(&host.dirs.control_socket))
            },
            "timed out waiting for private nested compositor",
        )?;
        host.shell = Some(spawn_shell(&host.dirs, config.shell_bin)?);
        host.broker = Some(spawn_broker(&host.dirs, config.broker_bin)?);
        wait_until(
            deadline,
            || {
                host.ensure_alive()
                    .map_err(|_| anyhow::anyhow!("private host child exited"))?;
                Ok(is_unix_socket(&host.dirs.broker_socket))
            },
            "timed out waiting for private kylver-broker socket",
        )?;
        Ok(host)
    }

    #[cfg(test)]
    pub(crate) fn from_children(
        dirs: PrivateDirs,
        backend: Backend,
        children: HostChildren,
    ) -> Self {
        Self {
            dirs,
            compositor: children.compositor,
            shell: children.shell,
            broker: children.broker,
            max_outcome_strength: backend_max_strength(backend),
            capture_seq: 0,
            dead: false,
        }
    }

    pub(crate) fn max_outcome_strength(&self) -> OutcomeStrength {
        self.max_outcome_strength
    }

    pub(crate) fn ensure_alive(&mut self) -> Result<(), Code> {
        if self.dead {
            return Err(Code::Revoked);
        }
        let exited = [&self.compositor, &self.shell, &self.broker]
            .into_iter()
            .any(|slot| {
                slot.as_ref()
                    .is_some_and(|child| child_exited_nowait(child.id()))
            });
        if exited {
            self.teardown();
            return Err(Code::Revoked);
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn kill_component(&mut self, component: HostComponent) {
        let slot = match component {
            HostComponent::Compositor => &mut self.compositor,
            HostComponent::Shell => &mut self.shell,
            HostComponent::Broker => &mut self.broker,
        };
        kill_child(slot);
        self.teardown();
    }

    pub(crate) fn teardown(&mut self) {
        self.dead = true;
        kill_child(&mut self.shell);
        kill_child(&mut self.broker);
        kill_child(&mut self.compositor);
        self.dirs.remove_runtime_files();
    }

    pub(crate) fn control(&mut self, request: &ControlRequest) -> Result<Value, Code> {
        self.ensure_alive()?;
        match send_request(&self.dirs.control_socket, request).map_err(|_| Code::Unavailable)? {
            ControlResponse::Ok { data, .. } => Ok(data.unwrap_or(Value::Null)),
            ControlResponse::Err { .. } => Err(Code::Blocked),
        }
    }

    pub(crate) fn snapshot(&mut self) -> Result<CompositorSnapshot, Code> {
        let value = self.control(&ControlRequest::Status)?;
        super::observation::snapshot_for(value, self.max_outcome_strength)
    }

    pub(crate) fn capture_gpu_frame(
        &mut self,
        region: Option<[u32; 4]>,
        timeout: Duration,
    ) -> Result<RgbaImage, Code> {
        check_outcome_strength(self.max_outcome_strength, OutcomeStrength::Composited)?;
        self.ensure_alive()?;
        let target = capture_target(region)?;
        self.capture_seq += 1;
        let path = self
            .dirs
            .runtime
            .join(format!("snap-{}.png", self.capture_seq));
        let path_str = path.to_string_lossy().into_owned();
        let req = ControlRequest::Capture {
            action: CaptureAction::Screenshot {
                target,
                include_cursor: false,
                copy_to_clipboard: false,
                save_path: Some(path_str.clone()),
                annotate: false,
            },
        };
        self.control(&req)?;
        let deadline = Instant::now() + timeout;
        let result = self.await_screenshot_png(&path, &path_str, deadline);
        let _ = std::fs::remove_file(&path);
        let image = result?;
        if region.is_none() && snap::is_headless_placeholder(&image) {
            return Err(Code::Unsupported);
        }
        Ok(image)
    }

    fn await_screenshot_png(
        &mut self,
        path: &Path,
        path_str: &str,
        deadline: Instant,
    ) -> Result<RgbaImage, Code> {
        while Instant::now() < deadline {
            let status_val = self.control(&ControlRequest::Capture {
                action: CaptureAction::Status,
            })?;
            let status: CaptureStatusSnapshot =
                serde_json::from_value(status_val).map_err(|_| Code::Internal)?;
            if let Some(result) = try_load_ready_screenshot(path, path_str, &status) {
                return result;
            }
            std::thread::sleep(POLL_INTERVAL);
        }
        Err(Code::Timeout)
    }

    #[cfg(test)]
    pub(crate) fn is_dead(&self) -> bool {
        self.dead
    }
}

fn capture_target(region: Option<[u32; 4]>) -> Result<CaptureTarget, Code> {
    let Some([x, y, w, h]) = region else {
        return Ok(CaptureTarget::FullScreen);
    };
    if w == 0 || h == 0 {
        return Err(Code::InvalidArgument);
    }
    let right = x.checked_add(w).ok_or(Code::InvalidArgument)?;
    let bottom = y.checked_add(h).ok_or(Code::InvalidArgument)?;
    if i32::try_from(right).is_err() || i32::try_from(bottom).is_err() {
        return Err(Code::InvalidArgument);
    }
    let x = i32::try_from(x).map_err(|_| Code::InvalidArgument)?;
    let y = i32::try_from(y).map_err(|_| Code::InvalidArgument)?;
    Ok(CaptureTarget::Region {
        x,
        y,
        width: w,
        height: h,
    })
}

fn try_load_ready_screenshot(
    path: &Path,
    expected_path: &str,
    status: &CaptureStatusSnapshot,
) -> Option<Result<RgbaImage, Code>> {
    if status.last_screenshot_path.as_deref() != Some(expected_path) {
        return None;
    }
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(_) => return Some(Err(Code::Unavailable)),
    };
    let decoded = match image::load_from_memory(&bytes) {
        Ok(decoded) => decoded,
        Err(_) => return Some(Err(Code::Internal)),
    };
    Some(Ok(decoded.to_rgba8()))
}
