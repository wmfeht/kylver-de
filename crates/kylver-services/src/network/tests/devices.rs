// SPDX-License-Identifier: MIT

use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};

use zbus::fdo::Error as FdoError;
use zbus::interface;
use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue};

use super::super::device_actions::{
    build_nmcli_device_connect_args, choose_wired_connection_path, classify_wired_connect_error,
    validate_iface_name,
};
use super::{
    NM_BUS_NAME, NM_DEVICE_STATE_ACTIVATED, NM_DEVICE_STATE_DISCONNECTED, NM_DEVICE_STATE_FAILED,
    NM_DEVICE_STATE_UNAVAILABLE, NM_DEVICE_STATE_UNMANAGED, NM_OBJECT_PATH, NM_SETTINGS_PATH,
    NetworkDeviceInfo, NetworkKind, NetworkService, ServiceError,
};

fn eth_device(
    iface: &str,
    state: u32,
    connected: bool,
    carrier: Option<bool>,
) -> NetworkDeviceInfo {
    NetworkDeviceInfo {
        object_path: format!("/org/freedesktop/NetworkManager/Devices/{iface}"),
        iface: iface.to_owned(),
        kind: NetworkKind::Ethernet,
        state,
        connected,
        ipv4_address: connected.then(|| "192.168.1.42".to_owned()),
        gateway: connected.then(|| "192.168.1.1".to_owned()),
        speed_mbps: carrier.and_then(|c| c.then_some(1000)),
        carrier,
    }
}

#[test]
fn validate_iface_name_rejects_empty_flags_and_traversal() {
    assert_eq!(validate_iface_name("  enp4s0  ").expect("valid"), "enp4s0");
    for bad in ["", "   ", "-flag", "eth/0", "eth 0", "eth\n0"] {
        assert!(
            matches!(validate_iface_name(bad), Err(ServiceError::InvalidArgs(_))),
            "expected invalid iface error for {bad:?}"
        );
    }
    assert_eq!(
        build_nmcli_device_connect_args("enp4s0").expect("args"),
        vec!["device", "connect", "enp4s0"]
    );
}

#[test]
fn classify_wired_connect_error_handles_unsupported_states() {
    let ready = eth_device("enp4s0", NM_DEVICE_STATE_DISCONNECTED, false, Some(true));
    assert!(classify_wired_connect_error(&ready).is_none());

    let unknown_carrier = eth_device("enp4s0", NM_DEVICE_STATE_DISCONNECTED, false, None);
    assert!(classify_wired_connect_error(&unknown_carrier).is_none());

    let no_cable_state = eth_device("enp5s0", NM_DEVICE_STATE_UNAVAILABLE, false, Some(false));
    assert!(
        classify_wired_connect_error(&no_cable_state)
            .is_some_and(|msg| msg.contains("No Ethernet cable"))
    );

    let no_cable_flag = eth_device("enp5s0", NM_DEVICE_STATE_DISCONNECTED, false, Some(false));
    assert!(
        classify_wired_connect_error(&no_cable_flag)
            .is_some_and(|msg| msg.contains("No Ethernet cable"))
    );

    let unmanaged = eth_device("enp6s0", NM_DEVICE_STATE_UNMANAGED, false, Some(true));
    assert!(classify_wired_connect_error(&unmanaged).is_some_and(|msg| msg.contains("unmanaged")));

    let wifi = NetworkDeviceInfo {
        kind: NetworkKind::Wifi,
        ..ready
    };
    assert!(classify_wired_connect_error(&wifi).is_some_and(|msg| msg.contains("not a wired")));
}

#[test]
fn choose_wired_connection_path_skips_root_placeholder() {
    let paths = vec![
        OwnedObjectPath::try_from("/").expect("root"),
        OwnedObjectPath::try_from("/org/freedesktop/NetworkManager/Settings/1").expect("conn"),
    ];
    assert_eq!(
        choose_wired_connection_path(&paths).as_deref(),
        Some("/org/freedesktop/NetworkManager/Settings/1")
    );
    assert_eq!(choose_wired_connection_path(&[]), None);
}

struct PrivateDbusDaemon {
    child: Child,
    address: String,
}

impl PrivateDbusDaemon {
    fn start() -> Self {
        let mut child = Command::new("dbus-daemon")
            .args([
                "--session",
                "--nofork",
                "--nopidfile",
                "--print-address=1",
                "--address=unix:tmpdir=/tmp",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn private dbus-daemon");
        let stdout = child.stdout.take().expect("dbus-daemon stdout");
        let mut line = String::new();
        BufReader::new(stdout)
            .read_line(&mut line)
            .expect("read dbus address");
        let address = line.trim().to_owned();
        assert!(!address.is_empty(), "empty dbus-daemon address");
        Self { child, address }
    }
}

impl Drop for PrivateDbusDaemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct FakeDeviceData {
    iface: String,
    path: String,
    ip4_path: String,
    state: u32,
    speed: u32,
    carrier: bool,
    ipv4: String,
    gateway: String,
    available_connections: Vec<String>,
    fail_connect: Option<String>,
}

#[derive(Default)]
struct FakeNmState {
    devices: Vec<FakeDeviceData>,
    last_activate: Option<(String, String)>,
}

struct FakeNm {
    state: Arc<Mutex<FakeNmState>>,
}

#[interface(name = "org.freedesktop.NetworkManager")]
impl FakeNm {
    #[zbus(property)]
    fn wireless_enabled(&self) -> bool {
        false
    }

    #[zbus(property)]
    fn connectivity(&self) -> u32 {
        let g = self.state.lock().expect("lock");
        if g.devices
            .iter()
            .any(|d| d.state == NM_DEVICE_STATE_ACTIVATED)
        {
            4
        } else {
            1
        }
    }

    #[zbus(property)]
    fn devices(&self) -> Vec<OwnedObjectPath> {
        self.state
            .lock()
            .expect("lock")
            .devices
            .iter()
            .map(|d| OwnedObjectPath::try_from(d.path.as_str()).expect("path"))
            .collect()
    }

    #[zbus(property)]
    fn active_connections(&self) -> Vec<OwnedObjectPath> {
        Vec::new()
    }

    fn activate_connection(
        &self,
        connection: OwnedObjectPath,
        device: OwnedObjectPath,
        _specific: OwnedObjectPath,
    ) -> zbus::fdo::Result<OwnedObjectPath> {
        let mut g = self.state.lock().expect("lock");
        let dev_path = device.as_str().to_owned();
        let conn_path = connection.as_str().to_owned();
        let Some(dev) = g.devices.iter_mut().find(|d| d.path == dev_path) else {
            return Err(FdoError::Failed(format!("unknown device {dev_path}")));
        };
        if let Some(err) = dev.fail_connect.clone() {
            dev.state = NM_DEVICE_STATE_FAILED;
            return Err(FdoError::Failed(err));
        }
        dev.state = NM_DEVICE_STATE_ACTIVATED;
        dev.speed = 1000;
        dev.ipv4 = "192.168.10.20".to_owned();
        dev.gateway = "192.168.10.1".to_owned();
        g.last_activate = Some((conn_path, dev_path));
        Ok(
            OwnedObjectPath::try_from("/org/freedesktop/NetworkManager/ActiveConnection/1")
                .expect("active path"),
        )
    }

    fn add_and_activate_connection(
        &self,
        _settings: HashMap<String, HashMap<String, OwnedValue>>,
        device: OwnedObjectPath,
        _specific: OwnedObjectPath,
    ) -> zbus::fdo::Result<(OwnedObjectPath, OwnedObjectPath)> {
        let mut g = self.state.lock().expect("lock");
        let dev_path = device.as_str().to_owned();
        let Some(dev) = g.devices.iter_mut().find(|d| d.path == dev_path) else {
            return Err(FdoError::Failed(format!("unknown device {dev_path}")));
        };
        if let Some(err) = dev.fail_connect.clone() {
            dev.state = NM_DEVICE_STATE_FAILED;
            return Err(FdoError::Failed(err));
        }
        dev.state = NM_DEVICE_STATE_ACTIVATED;
        dev.speed = 1000;
        dev.ipv4 = "192.168.10.21".to_owned();
        dev.gateway = "192.168.10.1".to_owned();
        let saved = OwnedObjectPath::try_from("/org/freedesktop/NetworkManager/Settings/99")
            .expect("saved");
        let active =
            OwnedObjectPath::try_from("/org/freedesktop/NetworkManager/ActiveConnection/99")
                .expect("active");
        g.last_activate = Some((saved.as_str().to_owned(), dev_path));
        Ok((saved, active))
    }
}

struct FakeSettings;

#[interface(name = "org.freedesktop.NetworkManager.Settings")]
impl FakeSettings {
    fn list_connections(&self) -> Vec<OwnedObjectPath> {
        Vec::new()
    }
}

fn read_dev_prop<T: Default>(
    state: &Mutex<FakeNmState>,
    iface: &str,
    get: impl FnOnce(&FakeDeviceData) -> T,
) -> T {
    state
        .lock()
        .expect("lock")
        .devices
        .iter()
        .find(|d| d.iface == iface)
        .map(get)
        .unwrap_or_default()
}

struct FakeDevice {
    state: Arc<Mutex<FakeNmState>>,
    iface: String,
}

#[interface(name = "org.freedesktop.NetworkManager.Device")]
impl FakeDevice {
    #[zbus(property)]
    fn device_type(&self) -> u32 {
        1
    }

    #[zbus(property)]
    fn interface(&self) -> String {
        self.iface.clone()
    }

    #[zbus(property)]
    fn state(&self) -> u32 {
        read_dev_prop(&self.state, &self.iface, |d| d.state)
    }

    #[zbus(property)]
    fn ip4_config(&self) -> OwnedObjectPath {
        let g = self.state.lock().expect("lock");
        let path = g
            .devices
            .iter()
            .find(|d| d.iface == self.iface)
            .filter(|d| d.state == NM_DEVICE_STATE_ACTIVATED && !d.ipv4.is_empty())
            .map_or("/", |d| d.ip4_path.as_str());
        OwnedObjectPath::try_from(path).expect("ip4 path")
    }

    #[zbus(property)]
    fn available_connections(&self) -> Vec<OwnedObjectPath> {
        self.state
            .lock()
            .expect("lock")
            .devices
            .iter()
            .find(|d| d.iface == self.iface)
            .map(|d| {
                d.available_connections
                    .iter()
                    .map(|p| OwnedObjectPath::try_from(p.as_str()).expect("conn path"))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn disconnect(&self) -> zbus::fdo::Result<()> {
        let mut g = self.state.lock().expect("lock");
        if let Some(dev) = g.devices.iter_mut().find(|d| d.iface == self.iface) {
            dev.state = NM_DEVICE_STATE_DISCONNECTED;
            dev.ipv4.clear();
            dev.gateway.clear();
        }
        Ok(())
    }
}

struct FakeWired {
    state: Arc<Mutex<FakeNmState>>,
    iface: String,
}

#[interface(name = "org.freedesktop.NetworkManager.Device.Wired")]
impl FakeWired {
    #[zbus(property)]
    fn speed(&self) -> u32 {
        read_dev_prop(&self.state, &self.iface, |d| d.speed)
    }

    #[zbus(property)]
    fn carrier(&self) -> bool {
        read_dev_prop(&self.state, &self.iface, |d| d.carrier)
    }
}

struct FakeIp4 {
    state: Arc<Mutex<FakeNmState>>,
    iface: String,
}

#[interface(name = "org.freedesktop.NetworkManager.IP4Config")]
impl FakeIp4 {
    #[zbus(property)]
    fn gateway(&self) -> String {
        read_dev_prop(&self.state, &self.iface, |d| d.gateway.clone())
    }

    #[zbus(property)]
    fn address_data(&self) -> Vec<HashMap<String, OwnedValue>> {
        let g = self.state.lock().expect("lock");
        let Some(dev) = g
            .devices
            .iter()
            .find(|d| d.iface == self.iface && !d.ipv4.is_empty())
        else {
            return Vec::new();
        };
        let mut entry = HashMap::new();
        entry.insert(
            "address".to_owned(),
            OwnedValue::try_from(zbus::zvariant::Value::from(dev.ipv4.as_str())).expect("addr"),
        );
        vec![entry]
    }
}

fn fixture_state() -> Arc<Mutex<FakeNmState>> {
    Arc::new(Mutex::new(FakeNmState {
        devices: vec![
            FakeDeviceData {
                iface: "enp4s0".to_owned(),
                path: "/org/freedesktop/NetworkManager/Devices/1".to_owned(),
                ip4_path: "/org/freedesktop/NetworkManager/IP4Config/1".to_owned(),
                state: NM_DEVICE_STATE_ACTIVATED,
                speed: 1000,
                carrier: true,
                ipv4: "192.168.10.20".to_owned(),
                gateway: "192.168.10.1".to_owned(),
                available_connections: vec![
                    "/org/freedesktop/NetworkManager/Settings/1".to_owned(),
                ],
                fail_connect: None,
            },
            FakeDeviceData {
                iface: "enp5s0".to_owned(),
                path: "/org/freedesktop/NetworkManager/Devices/2".to_owned(),
                ip4_path: "/org/freedesktop/NetworkManager/IP4Config/2".to_owned(),
                state: NM_DEVICE_STATE_UNAVAILABLE,
                speed: 0,
                carrier: false,
                ipv4: String::new(),
                gateway: String::new(),
                available_connections: Vec::new(),
                fail_connect: None,
            },
            FakeDeviceData {
                iface: "enp6s0".to_owned(),
                path: "/org/freedesktop/NetworkManager/Devices/3".to_owned(),
                ip4_path: "/org/freedesktop/NetworkManager/IP4Config/3".to_owned(),
                state: NM_DEVICE_STATE_DISCONNECTED,
                speed: 1000,
                carrier: true,
                ipv4: String::new(),
                gateway: String::new(),
                available_connections: Vec::new(),
                fail_connect: Some("DHCP lease timed out".to_owned()),
            },
        ],
        last_activate: None,
    }))
}

async fn start_fake_nm_server(address: &str, state: Arc<Mutex<FakeNmState>>) -> zbus::Connection {
    let conn = zbus::connection::Builder::address(address)
        .expect("server address")
        .name(NM_BUS_NAME)
        .expect("well-known name")
        .build()
        .await
        .expect("server conn");
    let server = conn.object_server();
    server
        .at(
            NM_OBJECT_PATH,
            FakeNm {
                state: Arc::clone(&state),
            },
        )
        .await
        .expect("nm object");
    server
        .at(NM_SETTINGS_PATH, FakeSettings)
        .await
        .expect("settings object");

    let devices: Vec<(String, String, String)> = state
        .lock()
        .expect("lock")
        .devices
        .iter()
        .map(|d| (d.iface.clone(), d.path.clone(), d.ip4_path.clone()))
        .collect();
    for (iface, dev_path, ip4_path) in devices {
        let path_obj = ObjectPath::try_from(dev_path.as_str()).expect("dev path");
        server
            .at(
                path_obj.clone(),
                FakeDevice {
                    state: Arc::clone(&state),
                    iface: iface.clone(),
                },
            )
            .await
            .expect("device iface");
        server
            .at(
                path_obj,
                FakeWired {
                    state: Arc::clone(&state),
                    iface: iface.clone(),
                },
            )
            .await
            .expect("wired iface");
        server
            .at(
                ObjectPath::try_from(ip4_path.as_str()).expect("ip4 path"),
                FakeIp4 {
                    state: Arc::clone(&state),
                    iface,
                },
            )
            .await
            .expect("ip4 iface");
    }
    conn
}

#[tokio::test]
async fn isolated_nm_fixture_disconnects_reconnects_and_covers_wired_states() {
    let daemon = PrivateDbusDaemon::start();
    let nm_state = fixture_state();
    let _server = start_fake_nm_server(&daemon.address, Arc::clone(&nm_state)).await;
    let svc = connected_fixture_service(&daemon.address).await;

    assert_no_cable_rejected(&svc).await;
    assert_disconnect_and_reconnect(&svc, &nm_state).await;
    assert_failed_connect_and_retry(&svc, &nm_state).await;
}

async fn connected_fixture_service(address: &str) -> NetworkService {
    let client = zbus::connection::Builder::address(address)
        .expect("client address")
        .build()
        .await
        .expect("client conn");
    let svc = NetworkService::offline();
    *svc.inner.connection.lock().await = Some(client);
    svc.refresh().await.expect("initial refresh");
    let snap = svc.snapshot();
    assert_eq!(snap.devices.len(), 3);
    assert_eq!(snap.active_iface.as_deref(), Some("enp4s0"));
    svc
}

async fn assert_no_cable_rejected(svc: &NetworkService) {
    let snap = svc.snapshot();
    let no_cable = snap
        .devices
        .iter()
        .find(|d| d.iface == "enp5s0")
        .expect("enp5s0");
    assert_eq!(no_cable.carrier, Some(false));
    assert_eq!(no_cable.state, NM_DEVICE_STATE_UNAVAILABLE);
    let err = svc.connect_device("enp5s0").await.expect_err("no cable");
    assert!(err.to_string().contains("No Ethernet cable"), "err: {err}");
}

async fn assert_disconnect_and_reconnect(svc: &NetworkService, nm_state: &Mutex<FakeNmState>) {
    svc.disconnect(Some("enp4s0"))
        .await
        .expect("disconnect enp4s0");
    let after_dc = svc.snapshot();
    assert_eq!(after_dc.active_kind, NetworkKind::Disconnected);
    let enp4_dc = after_dc
        .devices
        .iter()
        .find(|d| d.iface == "enp4s0")
        .expect("enp4s0");
    assert!(!enp4_dc.connected);
    assert_eq!(enp4_dc.state, NM_DEVICE_STATE_DISCONNECTED);

    svc.connect_device("enp4s0")
        .await
        .expect("reconnect enp4s0");
    let after_rc = svc.snapshot();
    assert_eq!(after_rc.active_kind, NetworkKind::Ethernet);
    assert_eq!(after_rc.active_iface.as_deref(), Some("enp4s0"));
    assert_eq!(after_rc.ipv4_address.as_deref(), Some("192.168.10.20"));
    assert_eq!(
        nm_state
            .lock()
            .expect("lock")
            .last_activate
            .as_ref()
            .map(|(c, d)| (c.as_str(), d.as_str())),
        Some((
            "/org/freedesktop/NetworkManager/Settings/1",
            "/org/freedesktop/NetworkManager/Devices/1",
        ))
    );
}

async fn assert_failed_connect_and_retry(svc: &NetworkService, nm_state: &Mutex<FakeNmState>) {
    let fail_err = svc
        .connect_device("enp6s0")
        .await
        .expect_err("dhcp failure");
    assert!(
        fail_err.to_string().contains("DHCP lease timed out"),
        "err: {fail_err}"
    );
    {
        let mut g = nm_state.lock().expect("lock");
        let enp6 = g
            .devices
            .iter_mut()
            .find(|d| d.iface == "enp6s0")
            .expect("enp6s0");
        assert_eq!(enp6.state, NM_DEVICE_STATE_FAILED);
        enp6.fail_connect = None;
    }
    svc.connect_device("enp6s0").await.expect("retry enp6s0");
    let after_retry = svc.snapshot();
    let enp6 = after_retry
        .devices
        .iter()
        .find(|d| d.iface == "enp6s0")
        .expect("enp6s0");
    assert!(enp6.connected);
    assert_eq!(enp6.ipv4_address.as_deref(), Some("192.168.10.21"));
}
