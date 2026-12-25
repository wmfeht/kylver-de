// SPDX-License-Identifier: MIT

use std::cell::Cell;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::rc::Rc;
use std::time::{Duration, Instant};

use kylver_protocol::shm_ring::PanelGlassSpec;
use kylver_shell_core::CpuPanelRuntime;
use kylver_shell_core::a11y::NativeA11yBridge;
use rune::{Cx, El, el};
use tempfile::TempDir;
use tokio::time::{sleep, timeout};
use zbus::fdo::{DBusProxy, Error as FdoError};
use zbus::proxy::{Builder as ProxyBuilder, CacheProperties};
use zbus::zvariant::OwnedObjectPath;
use zbus::{Connection, Proxy};

const REGISTRY_DEST: &str = "org.a11y.atspi.Registry";
const ROOT_PATH: &str = "/org/a11y/atspi/accessible/root";
const ACCESSIBLE_IFACE: &str = "org.a11y.atspi.Accessible";
const ACTION_IFACE: &str = "org.a11y.atspi.Action";
const TEXT_IFACE: &str = "org.a11y.atspi.Text";
const VALUE_IFACE: &str = "org.a11y.atspi.Value";
const SECRET_TOKEN: &str = "super-secret-token";

const CHILD_ENV: &str = "KYLVER_NATIVE_A11Y_CHILD";
const RESULT_ENV: &str = "KYLVER_NATIVE_A11Y_RESULT";
const TEST_NAME: &str =
    "native_atspi_registers_named_controls_redacts_passwords_and_dispatches_actions";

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

struct Endpoint(String);

#[zbus::interface(name = "org.a11y.Bus")]
impl Endpoint {
    fn get_address(&self) -> &str {
        &self.0
    }
}

struct Guard(Child);

impl Drop for Guard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn find_registry_bin() -> Option<PathBuf> {
    [
        "/usr/lib/at-spi2-registryd",
        "/usr/libexec/at-spi2-registryd",
    ]
    .into_iter()
    .map(PathBuf::from)
    .find(|p| p.is_file())
}

fn find_dbus_daemon() -> Option<PathBuf> {
    ["/usr/bin/dbus-daemon", "/bin/dbus-daemon"]
        .into_iter()
        .map(PathBuf::from)
        .find(|p| p.is_file())
}

struct AppState {
    clicks: Rc<Cell<u32>>,
    slider: Rc<Cell<f64>>,
    secret: String,
}

fn app_view(state: &AppState, _cx: &mut Cx<AppState>) -> El {
    let clicks = Rc::clone(&state.clicks);
    let slider_set = Rc::clone(&state.slider);
    let slider_step = Rc::clone(&state.slider);
    let slider_val = state.slider.get();
    el().children([
        el().key("apply-btn")
            .role("button")
            .label("Apply Settings")
            .w(100.0)
            .h(32.0)
            .on_press(move |_: &mut AppState| {
                clicks.set(clicks.get() + 1);
            }),
        el().key("brightness-slider")
            .role("slider")
            .label("Brightness")
            .range_value(slider_val, 0.0, 100.0)
            .range_step(5.0)
            .on_step(move |_: &mut AppState, delta, _| {
                slider_step.set((slider_step.get() + f64::from(delta) * 5.0).clamp(0.0, 100.0));
            })
            .on_set_value(move |_: &mut AppState, next, _| {
                slider_set.set(next.clamp(0.0, 100.0));
            })
            .w(160.0)
            .h(24.0),
        el().key("secret-pw")
            .role("password")
            .label("Passphrase")
            .a11y_value(state.secret.clone())
            .w(160.0)
            .h(28.0),
    ])
}

fn run_child(mode: &str) {
    let result_path = std::env::var_os(RESULT_ENV).map(PathBuf::from);
    let clicks = Rc::new(Cell::new(0));
    let slider = Rc::new(Cell::new(25.0));
    let state = AppState {
        clicks: Rc::clone(&clicks),
        slider: Rc::clone(&slider),
        secret: SECRET_TOKEN.to_owned(),
    };
    let mut runtime = CpuPanelRuntime::new("native-a11y-it", state, app_view, (320.0, 200.0), 1.0)
        .expect("runtime");
    let _ = runtime
        .step_frame(0.0, PanelGlassSpec::default())
        .expect("initial frame");

    let mut bridge = NativeA11yBridge::new(None).expect("bridge enabled when NO_AT_BRIDGE != 1");
    bridge.update(runtime.runtime(), 320, 200);

    if mode == "unavailable" {
        let start = Instant::now();
        std::thread::sleep(Duration::from_millis(120));
        bridge.update(runtime.runtime(), 320, 200);
        let _ = bridge.dispatch_pending(&mut runtime);
        assert!(start.elapsed() < Duration::from_secs(2));
        return;
    }

    let deadline = Instant::now() + Duration::from_secs(8);
    while Instant::now() < deadline {
        if bridge.dispatch_pending(&mut runtime) || bridge.requested() {
            let _ = runtime.step_frame(0.016, PanelGlassSpec::default());
        }
        bridge.update(runtime.runtime(), 320, 200);
        if let Some(path) = &result_path {
            let _ = fs::write(path, format!("{} {}", clicks.get(), slider.get()));
        }
        if clicks.get() >= 1 && (slider.get() - 77.0).abs() < 0.01 {
            return;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    panic!(
        "timed out waiting for AT-SPI actions: clicks={} slider={}",
        clicks.get(),
        slider.get()
    );
}

#[derive(Clone, Debug)]
struct NodeInfo {
    dest: String,
    path: String,
    name: String,
}

struct TreeWalker<'a> {
    conn: &'a Connection,
    nodes: Vec<NodeInfo>,
}

impl TreeWalker<'_> {
    async fn visit(&mut self, dest: &str, path: &str, depth: usize) -> zbus::Result<()> {
        if depth > 8 {
            return Ok(());
        }
        let proxy = ProxyBuilder::<Proxy<'_>>::new(self.conn)
            .destination(dest.to_owned())?
            .path(path.to_owned())?
            .interface(ACCESSIBLE_IFACE)?
            .cache_properties(CacheProperties::No)
            .build()
            .await?;
        let name: String = proxy.get_property("Name").await.unwrap_or_default();
        self.nodes.push(NodeInfo {
            dest: dest.to_owned(),
            path: path.to_owned(),
            name,
        });
        let children: Vec<(String, OwnedObjectPath)> =
            proxy.call("GetChildren", &()).await.unwrap_or_default();
        for (child_dest, child_path) in children {
            let next_dest = if child_dest.is_empty() {
                dest
            } else {
                child_dest.as_str()
            };
            Box::pin(self.visit(next_dest, child_path.as_str(), depth + 1)).await?;
        }
        Ok(())
    }
}

fn write_bus_config(dir: &Path, socket: &Path) -> std::io::Result<PathBuf> {
    let conf = format!(
        r#"<busconfig>
  <type>accessibility</type>
  <auth>EXTERNAL</auth>
  <listen>unix:path={}</listen>
  <policy context="default">
    <allow user="*"/>
    <allow send_destination="*"/>
    <allow receive_sender="*"/>
    <allow own="org.a11y.atspi.Registry"/>
    <allow own="org.a11y.Bus"/>
  </policy>
</busconfig>"#,
        socket.display()
    );
    let path = dir.join("bus.conf");
    fs::write(&path, conf)?;
    Ok(path)
}

async fn setup_private_bus(
    tmp: &Path,
    dbus_bin: &Path,
    registry_bin: &Path,
) -> zbus::Result<(Connection, String, Guard, Guard)> {
    let socket = tmp.join("atspi");
    let address = format!("unix:path={}", socket.display());
    let conf = write_bus_config(tmp, &socket).expect("write bus.conf");
    let mut daemon = Guard(
        Command::new(dbus_bin)
            .args(["--nofork", &format!("--config-file={}", conf.display())])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn dbus-daemon"),
    );
    while !socket.exists() {
        assert!(
            daemon.0.try_wait().expect("wait").is_none(),
            "private dbus-daemon exited early"
        );
        sleep(Duration::from_millis(10)).await;
    }
    let conn = zbus::connection::Builder::address(address.as_str())?
        .build()
        .await?;
    conn.object_server().at("/org/a11y/bus", Status).await?;
    conn.object_server()
        .at("/org/a11y/bus", Endpoint(address.clone()))
        .await?;
    conn.request_name("org.a11y.Bus").await?;
    let mut registry = Guard(
        Command::new(registry_bin)
            .env_clear()
            .env("DBUS_SESSION_BUS_ADDRESS", &address)
            .env("AT_SPI_BUS_ADDRESS", &address)
            .env("XDG_RUNTIME_DIR", tmp)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn at-spi2-registryd"),
    );
    let proxy = DBusProxy::new(&conn).await?;
    while proxy
        .get_name_owner(REGISTRY_DEST.try_into()?)
        .await
        .is_err()
    {
        assert!(
            registry.0.try_wait().expect("wait").is_none(),
            "private at-spi2-registryd exited early"
        );
        sleep(Duration::from_millis(10)).await;
    }
    Ok((conn, address, daemon, registry))
}

fn all_controls_present(nodes: &[NodeInfo]) -> bool {
    ["Apply Settings", "Brightness", "Passphrase"]
        .iter()
        .all(|expected| nodes.iter().any(|n| n.name == *expected))
}

async fn wait_for_controls(conn: &Connection, child: &mut Guard) -> Vec<NodeInfo> {
    loop {
        let mut walker = TreeWalker {
            conn,
            nodes: Vec::new(),
        };
        let _ = walker.visit(REGISTRY_DEST, ROOT_PATH, 0).await;
        if all_controls_present(&walker.nodes) {
            return walker.nodes;
        }
        assert!(
            child.0.try_wait().expect("wait child").is_none(),
            "child exited before publishing controls"
        );
        sleep(Duration::from_millis(25)).await;
    }
}

async fn proxy_for<'a>(
    conn: &'a Connection,
    node: &'a NodeInfo,
    iface: &'static str,
) -> zbus::Result<Proxy<'a>> {
    ProxyBuilder::<Proxy<'a>>::new(conn)
        .destination(node.dest.as_str())?
        .path(node.path.as_str())?
        .interface(iface)?
        .cache_properties(CacheProperties::No)
        .build()
        .await
}

fn is_missing_property_error(err: &zbus::Error) -> bool {
    match err {
        zbus::Error::InterfaceNotFound => true,
        zbus::Error::FDO(fdo) => matches!(
            fdo.as_ref(),
            FdoError::UnknownProperty(_) | FdoError::UnknownInterface(_)
        ),
        _ => false,
    }
}

async fn get_optional_property<T>(proxy: &Proxy<'_>, name: &str) -> zbus::Result<Option<T>>
where
    T: TryFrom<zbus::zvariant::OwnedValue>,
    T::Error: Into<zbus::Error>,
{
    match proxy.get_property(name).await {
        Ok(value) => Ok(Some(value)),
        Err(err) if is_missing_property_error(&err) => Ok(None),
        Err(err) => Err(err),
    }
}

async fn assert_password_redacted(conn: &Connection, password: &NodeInfo) -> zbus::Result<()> {
    let accessible = proxy_for(conn, password, ACCESSIBLE_IFACE).await?;
    let name: String = accessible.get_property("Name").await?;
    let description: String = accessible.get_property("Description").await?;
    assert!(!name.contains(SECRET_TOKEN), "secret leaked in Name");
    assert!(
        !description.contains(SECRET_TOKEN),
        "secret leaked in Description"
    );

    let interfaces: Vec<String> = accessible.call("GetInterfaces", &()).await?;
    if interfaces.iter().any(|i| i == TEXT_IFACE) {
        let text_proxy = proxy_for(conn, password, TEXT_IFACE).await?;
        let text: String = text_proxy.call("GetText", &(0_i32, -1_i32)).await?;
        assert!(!text.contains(SECRET_TOKEN), "secret leaked in Text");
    }
    if interfaces.iter().any(|i| i == VALUE_IFACE) {
        let value_proxy = proxy_for(conn, password, VALUE_IFACE).await?;
        if let Some(text) = get_optional_property::<String>(&value_proxy, "Text").await? {
            assert!(!text.contains(SECRET_TOKEN), "secret leaked in Value.Text");
        }
        if let Some(current) = get_optional_property::<f64>(&value_proxy, "CurrentValue").await? {
            assert!(
                current.is_nan() || current == 0.0,
                "unexpected password value: {current}"
            );
        }
    }
    assert!(
        !interfaces.iter().any(|i| i == ACTION_IFACE),
        "password node must not expose AT-SPI Action interface: {interfaces:?}"
    );
    Ok(())
}

async fn exercise_controls(conn: &Connection, nodes: &[NodeInfo]) -> zbus::Result<()> {
    assert!(
        nodes.iter().all(|n| !n.name.contains(SECRET_TOKEN)),
        "password secret leaked over AT-SPI: {nodes:?}"
    );
    let password = nodes
        .iter()
        .find(|n| n.name == "Passphrase")
        .expect("password node");
    assert_password_redacted(conn, password).await?;

    let button = nodes
        .iter()
        .find(|n| n.name == "Apply Settings")
        .expect("button node");
    let slider = nodes
        .iter()
        .find(|n| n.name == "Brightness")
        .expect("slider node");

    let action_proxy = proxy_for(conn, button, ACTION_IFACE).await?;
    let acted: bool = action_proxy.call("DoAction", &(0_i32,)).await?;
    assert!(acted, "button DoAction(0) should succeed");

    let value_proxy = proxy_for(conn, slider, VALUE_IFACE).await?;
    value_proxy.set_property("CurrentValue", 77.0_f64).await?;
    Ok(())
}

async fn run_private_bus_scenario(
    tmp: &Path,
    dbus_bin: &Path,
    registry_bin: &Path,
) -> zbus::Result<()> {
    let (conn, address, _daemon, _registry) =
        setup_private_bus(tmp, dbus_bin, registry_bin).await?;
    let result_path = tmp.join("result.txt");
    let exe = std::env::current_exe().expect("current_exe");
    let mut child = Guard(
        Command::new(exe)
            .args(["--exact", TEST_NAME, "--nocapture"])
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("WAYLAND_SOCKET")
            .env("XDG_RUNTIME_DIR", tmp)
            .env(CHILD_ENV, "private-bus")
            .env(RESULT_ENV, &result_path)
            .env("DBUS_SESSION_BUS_ADDRESS", &address)
            .env("AT_SPI_BUS_ADDRESS", &address)
            .env("NO_AT_BRIDGE", "0")
            .spawn()
            .expect("spawn child test process"),
    );
    let nodes = wait_for_controls(&conn, &mut child).await;
    exercise_controls(&conn, &nodes).await?;
    while child.0.try_wait().expect("poll child").is_none() {
        sleep(Duration::from_millis(20)).await;
    }
    let status = child.0.wait().expect("wait child");
    assert!(status.success(), "child failed: {status}");
    assert_eq!(
        fs::read_to_string(&result_path).expect("read").trim(),
        "1 77"
    );
    Ok(())
}

#[test]
fn native_atspi_registers_named_controls_redacts_passwords_and_dispatches_actions() {
    if let Ok(mode) = std::env::var(CHILD_ENV) {
        run_child(&mode);
        return;
    }
    let (Some(dbus_bin), Some(registry_bin)) = (find_dbus_daemon(), find_registry_bin()) else {
        eprintln!(
            "skipping native AT-SPI integration test: dbus-daemon or at-spi2-registryd missing"
        );
        return;
    };
    let tmp = TempDir::new().expect("tempdir");
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    rt.block_on(async {
        timeout(
            Duration::from_secs(10),
            run_private_bus_scenario(tmp.path(), &dbus_bin, &registry_bin),
        )
        .await
    })
    .expect("timed out waiting for private AT-SPI flow")
    .expect("AT-SPI flow error");
}

#[test]
fn native_atspi_handles_unavailable_bus_without_blocking_or_panicking() {
    if std::env::var(CHILD_ENV).is_ok() {
        return;
    }
    let tmp = TempDir::new().expect("tempdir");
    let exe = std::env::current_exe().expect("current_exe");
    let mut child = Guard(
        Command::new(exe)
            .args(["--exact", TEST_NAME, "--nocapture"])
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("WAYLAND_SOCKET")
            .env("XDG_RUNTIME_DIR", tmp.path())
            .env(CHILD_ENV, "unavailable")
            .env(
                "DBUS_SESSION_BUS_ADDRESS",
                "unix:path=/nonexistent/kylver-no-bus",
            )
            .env(
                "AT_SPI_BUS_ADDRESS",
                "unix:path=/nonexistent/kylver-no-atspi",
            )
            .env("NO_AT_BRIDGE", "0")
            .spawn()
            .expect("spawn unavailable-bus child"),
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(status) = child.0.try_wait().expect("poll unavailable-bus child") {
            break status;
        }
        assert!(
            Instant::now() < deadline,
            "unavailable bus child did not exit within 10s"
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(status.success(), "unavailable bus child failed: {status}");
}
