// SPDX-License-Identifier: MIT

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use anyhow::{Result, ensure};
use kylver_protocol::ipc::CompositorSnapshot;
use tokio::runtime::{Builder, Runtime};
use tokio::time::{sleep, timeout};
use zbus::{Connection, fdo::DBusProxy, names::OwnedUniqueName};

const CONFIG: &str = r#"<busconfig>
  <type>accessibility</type>
  <auth>EXTERNAL</auth>
  <listen>unix:path=/run/user/atspi</listen>
  <policy context="default">
    <allow user="*"/>
    <allow send_destination="*"/>
    <deny send_interface="org.freedesktop.DBus.Peer" send_member="GetMachineId"/>
    <allow receive_sender="*"/>
    <allow own="org.a11y.atspi.Registry"/>
    <allow own="org.a11y.Bus"/>
  </policy>
  <limit name="max_message_size">262144</limit>
  <limit name="max_incoming_bytes">1048576</limit>
  <limit name="max_outgoing_bytes">1048576</limit>
  <limit name="max_completed_connections">32</limit>
</busconfig>"#;

const REGISTRY: &str = "org.a11y.atspi.Registry";
const ADDRESS: &str = "unix:path=/run/user/atspi";

struct Status;

#[zbus::interface(name = "org.a11y.Status")]
impl Status {
    #[zbus(property)]
    fn is_enabled(&self) -> bool {
        true
    }
    #[zbus(property)]
    fn screen_reader_enabled(&self) -> bool {
        true
    }
}

struct Endpoint;

#[zbus::interface(name = "org.a11y.Bus")]
impl Endpoint {
    fn get_address(&self) -> &str {
        ADDRESS
    }
}

struct Service(Child);

impl Drop for Service {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn service(dir: &Path, args: &[&str]) -> Result<Service> {
    let child = Command::new("/usr/bin/bwrap")
        .env_clear()
        .current_dir("/")
        .args([
            "--unshare-all",
            "--unshare-user",
            "--disable-userns",
            "--die-with-parent",
            "--new-session",
            "--clearenv",
        ])
        .args([
            "--ro-bind",
            "/usr",
            "/usr",
            "--symlink",
            "usr/lib",
            "/lib",
            "--symlink",
            "usr/lib64",
            "/lib64",
        ])
        .args([
            "--dev", "/dev", "--proc", "/proc", "--tmpfs", "/tmp", "--chdir", "/tmp",
        ])
        .arg("--bind")
        .arg(dir)
        .arg("/run/user")
        .arg("--ro-bind")
        .arg(dir.join("passwd"))
        .arg("/etc/passwd")
        .args([
            "--setenv",
            "HOME",
            "/tmp",
            "--setenv",
            "XDG_RUNTIME_DIR",
            "/run/user",
        ])
        .args([
            "--setenv",
            "DBUS_SESSION_BUS_ADDRESS",
            ADDRESS,
            "--setenv",
            "AT_SPI_BUS_ADDRESS",
            ADDRESS,
        ])
        .arg("--")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    Ok(Service(child))
}

pub(in crate::isolated) struct Bus {
    path: PathBuf,
    pub(super) fixtures: Vec<u64>,
    pub(super) owner: OwnedUniqueName,
    _status: Connection,
    pub(super) runtime: Runtime,
    _registry: Service,
    _daemon: Service,
}

impl Bus {
    pub(in crate::isolated) fn path(&self) -> &Path {
        &self.path
    }

    pub(in crate::isolated) fn start(root: &Path, before: &CompositorSnapshot) -> Result<Self> {
        let dir = root.join("accessibility");
        fs::create_dir(&dir)?;
        let uid = rustix::process::getuid().as_raw();
        fs::write(
            dir.join("passwd"),
            format!("driver:x:{uid}:{uid}::/tmp:/usr/bin/false\n"),
        )?;
        fs::write(dir.join("bus.conf"), CONFIG)?;
        let path = dir.join("atspi");
        let mut daemon = service(
            &dir,
            &[
                "/usr/bin/dbus-daemon",
                "--nofork",
                "--config-file=/run/user/bus.conf",
            ],
        )?;
        let runtime = Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()?;
        let (registry, owner, status) = runtime.block_on(async {
            timeout(Duration::from_secs(1), register(&dir, &path, &mut daemon)).await
        })??;
        Ok(Self {
            path,
            fixtures: before.windows.iter().map(|w| w.id).collect(),
            owner,
            _status: status,
            runtime,
            _registry: registry,
            _daemon: daemon,
        })
    }
}

pub(super) async fn connect(path: &Path) -> zbus::Result<Connection> {
    let socket = tokio::net::UnixStream::connect(path).await?;
    zbus::connection::Builder::unix_stream(socket).build().await
}

async fn register(
    dir: &Path,
    path: &Path,
    daemon: &mut Service,
) -> Result<(Service, OwnedUniqueName, Connection)> {
    while !path.exists() {
        ensure!(daemon.0.try_wait()?.is_none(), "private bus exited");
        sleep(Duration::from_millis(5)).await;
    }
    let conn = connect(path).await?;

    conn.object_server().at("/org/a11y/bus", Status).await?;
    conn.object_server().at("/org/a11y/bus", Endpoint).await?;
    conn.request_name("org.a11y.Bus").await?;
    let proxy = DBusProxy::new(&conn).await?;
    let mut registry = service(dir, &["/usr/lib/at-spi2-registryd"])?;
    loop {
        ensure!(registry.0.try_wait()?.is_none(), "private registry exited");
        if let Ok(owner) = proxy.get_name_owner(REGISTRY.try_into()?).await {
            return Ok((registry, owner, conn));
        }
        sleep(Duration::from_millis(5)).await;
    }
}
