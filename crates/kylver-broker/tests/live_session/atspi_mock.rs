// SPDX-License-Identifier: MIT

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use kylver_broker::live_session::atspi::is_password_role;
use zbus::{Address, Connection, connection::Builder, zvariant::OwnedObjectPath};

use std::os::unix::net::{UnixListener, UnixStream};

pub const ROOT_PATH: &str = "/org/a11y/atspi/accessible/root";
pub const FRAME_PATH: &str = "/org/example/win/1";
pub const SAVE_PATH: &str = "/org/example/btn/save";
pub const SEARCH_PATH: &str = "/org/example/entry/search";
pub const HIDDEN_PATH: &str = "/org/example/btn/hidden";
pub const ZERO_PATH: &str = "/org/example/btn/zero";
pub const PASSWORD_PATH: &str = "/org/example/entry/password";

const STATE_SHOWING: u32 = 1 << 25;
const STATE_VISIBLE: u32 = 1 << 30;
const VIS_SHOW: u32 = STATE_VISIBLE | STATE_SHOWING;

type Extents = (i32, i32, i32, i32);

const CYCLE_NODE_PATH: &str = "/org/example/node/cycle";
pub const PANEL_PATH: &str = "/org/example/panel/main";
pub const NEW_TAB_PATH: &str = "/org/example/btn/new_tab";
pub const TOGGLE_SIDEBAR_PATH: &str = "/org/example/btn/toggle_sidebar";
pub const SCRATCH_ITEM_PATH: &str = "/org/example/item/scratch";
pub const ROLE_ID_PASSWORD_PATH: &str = "/org/example/entry/pw_id";

const ROLE_FRAME: u32 = 23;
const ROLE_LIST_ITEM: u32 = 32;
const ROLE_PANEL: u32 = 39;
const ROLE_PASSWORD_TEXT: u32 = 40;
const ROLE_PUSH_BUTTON: u32 = 43;
const ROLE_TOGGLE_BUTTON: u32 = 62;
const ROLE_APPLICATION: u32 = 75;

#[derive(Default)]
pub struct AtSpiMetrics {
    pub password_name_reads: AtomicUsize,
    pub get_address_calls: AtomicUsize,
}

struct MockA11yBus {
    address: String,
    metrics: Arc<AtSpiMetrics>,
}

#[zbus::interface(name = "org.a11y.Bus")]
impl MockA11yBus {
    fn get_address(&self) -> String {
        self.metrics
            .get_address_calls
            .fetch_add(1, Ordering::SeqCst);
        self.address.clone()
    }
}

struct MockRegistry {
    app_bus_name: String,
}

#[zbus::interface(name = "org.a11y.atspi.Accessible")]
impl MockRegistry {
    fn get_children(&self) -> Vec<(String, OwnedObjectPath)> {
        vec![(
            self.app_bus_name.clone(),
            OwnedObjectPath::try_from(ROOT_PATH).expect("root path"),
        )]
    }

    #[zbus(property)]
    fn name(&self) -> &str {
        "Registry"
    }
}

#[derive(Clone)]
struct MockNodeSpec {
    role: &'static str,
    role_id: Option<u32>,
    name: &'static str,
    state: Vec<u32>,
    extents: (Extents, Extents),
    children: Vec<&'static str>,
}

impl MockNodeSpec {
    fn leaf(role: &'static str, name: &'static str, extents: (Extents, Extents)) -> Self {
        Self {
            role,
            role_id: None,
            name,
            state: vec![VIS_SHOW, 0],
            extents,
            children: Vec::new(),
        }
    }

    fn leaf_id(role_id: u32, name: &'static str, extents: (Extents, Extents)) -> Self {
        let role = if role_id == ROLE_PASSWORD_TEXT {
            "password text"
        } else {
            ""
        };
        Self {
            role,
            role_id: Some(role_id),
            name,
            state: vec![VIS_SHOW, 0],
            extents,
            children: Vec::new(),
        }
    }

    fn hidden(mut self) -> Self {
        self.state = vec![STATE_VISIBLE, 0];
        self
    }

    fn with_children(mut self, children: Vec<&'static str>) -> Self {
        self.children = children;
        self
    }

    fn child_refs(&self, bus_name: &str) -> Vec<(String, OwnedObjectPath)> {
        self.children
            .iter()
            .map(|path| {
                (
                    bus_name.to_owned(),
                    OwnedObjectPath::try_from(*path).expect("child path"),
                )
            })
            .collect()
    }

    fn read_name(&self, metrics: &AtSpiMetrics) -> &str {
        if is_password_role(self.role) {
            metrics.password_name_reads.fetch_add(1, Ordering::SeqCst);
        }
        self.name
    }
}

struct MockAccessible {
    bus_name: String,
    spec: MockNodeSpec,
    metrics: Arc<AtSpiMetrics>,
}

#[zbus::interface(name = "org.a11y.atspi.Accessible")]
impl MockAccessible {
    fn get_children(&self) -> Vec<(String, OwnedObjectPath)> {
        self.spec.child_refs(&self.bus_name)
    }

    fn get_role_name(&self) -> &str {
        self.spec.role
    }

    fn get_state(&self) -> Vec<u32> {
        self.spec.state.clone()
    }

    #[zbus(property)]
    fn name(&self) -> &str {
        self.spec.read_name(&self.metrics)
    }
}

struct MockRoleIdAccessible(MockAccessible);

#[zbus::interface(name = "org.a11y.atspi.Accessible")]
impl MockRoleIdAccessible {
    fn get_children(&self) -> Vec<(String, OwnedObjectPath)> {
        self.0.get_children()
    }

    fn get_role(&self) -> u32 {
        self.0.spec.role_id.expect("role id")
    }

    fn get_state(&self) -> Vec<u32> {
        self.0.get_state()
    }

    #[zbus(property)]
    fn name(&self) -> &str {
        self.0.name()
    }
}

struct MockComponent {
    extents: (Extents, Extents),
}

#[zbus::interface(name = "org.a11y.atspi.Component")]
impl MockComponent {
    fn get_extents(&self, coord_type: u32) -> Extents {
        if coord_type == 1 {
            self.extents.0
        } else {
            self.extents.1
        }
    }
}

pub struct PrivateSessionBus {
    child: Child,
    pub address: Address,
    pub dir: tempfile::TempDir,
}

impl Drop for PrivateSessionBus {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl PrivateSessionBus {
    fn start() -> Self {
        let dir = tempfile::tempdir().expect("dir");
        let (child, address) = spawn_dbus_daemon(&dir, "bus");
        Self {
            child,
            address,
            dir,
        }
    }

    pub fn client_socket(&self, name: &str) -> (UnixStream, UnixStream) {
        let path = self.dir.path().join(name);
        let listener = UnixListener::bind(&path).expect("bind");
        let peer = UnixStream::connect(&path).expect("connect");
        let (server, _) = listener.accept().expect("accept");
        (server, peer)
    }
}

pub struct AtSpiHarness {
    pub session_bus: PrivateSessionBus,
    pub metrics: Arc<AtSpiMetrics>,
    a11y_daemon: Child,
    _dir: tempfile::TempDir,
    _session_a11y: Connection,
    _registry: Connection,
    _app: Connection,
    _rt: tokio::runtime::Runtime,
}

impl Drop for AtSpiHarness {
    fn drop(&mut self) {
        let _ = self.a11y_daemon.kill();
        let _ = self.a11y_daemon.wait();
    }
}

impl AtSpiHarness {
    pub fn start() -> Self {
        Self::start_with_nodes(demo_nodes())
    }

    pub fn start_cyclic() -> Self {
        Self::start_with_nodes(cyclic_nodes())
    }

    pub fn start_role_id_only() -> Self {
        Self::start_with_nodes(role_id_nodes())
    }

    fn start_with_nodes(nodes: Vec<(&'static str, MockNodeSpec)>) -> Self {
        let metrics = Arc::new(AtSpiMetrics::default());
        let session_bus = PrivateSessionBus::start();
        let dir = tempfile::tempdir().expect("a11y dir");
        let (a11y_daemon, a11y_addr) = spawn_dbus_daemon(&dir, "a11y-bus");
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("rt");
        let (session_a11y, app, registry) = rt.block_on(start_servers(
            &session_bus.address,
            &a11y_addr,
            nodes,
            metrics.clone(),
        ));
        Self {
            session_bus,
            metrics,
            a11y_daemon,
            _dir: dir,
            _session_a11y: session_a11y,
            _registry: registry,
            _app: app,
            _rt: rt,
        }
    }
}

async fn start_servers(
    session_addr: &Address,
    a11y_addr: &Address,
    nodes: Vec<(&'static str, MockNodeSpec)>,
    metrics: Arc<AtSpiMetrics>,
) -> (Connection, Connection, Connection) {
    let session_a11y = Builder::address(session_addr.clone())
        .expect("session builder")
        .serve_at(
            "/org/a11y/bus",
            MockA11yBus {
                address: a11y_addr.to_string(),
                metrics: metrics.clone(),
            },
        )
        .expect("serve bus")
        .name("org.a11y.Bus")
        .expect("bus name")
        .build()
        .await
        .expect("session a11y conn");
    let app = serve_mock_app(a11y_addr, nodes, metrics).await;
    let app_bus_name = app.unique_name().expect("app unique").to_string();
    let registry = Builder::address(a11y_addr.clone())
        .expect("registry builder")
        .serve_at(ROOT_PATH, MockRegistry { app_bus_name })
        .expect("serve registry")
        .name("org.a11y.atspi.Registry")
        .expect("registry name")
        .build()
        .await
        .expect("registry conn");
    (session_a11y, app, registry)
}

fn spawn_dbus_daemon(dir: &tempfile::TempDir, sock_name: &str) -> (Child, Address) {
    let mut child = Command::new("dbus-daemon")
        .args(["--session", "--nofork", "--print-address=1"])
        .arg(format!(
            "--address=unix:path={}/{sock_name}",
            dir.path().display()
        ))
        .stdout(Stdio::piped())
        .spawn()
        .expect("dbus-daemon");
    let raw = BufReader::new(child.stdout.take().expect("stdout"))
        .lines()
        .next()
        .expect("address line")
        .expect("read address");
    (child, raw.parse().expect("parse dbus address"))
}

fn demo_nodes() -> Vec<(&'static str, MockNodeSpec)> {
    let controls = vec![
        SAVE_PATH,
        SEARCH_PATH,
        HIDDEN_PATH,
        ZERO_PATH,
        PASSWORD_PATH,
    ];
    vec![
        (
            ROOT_PATH,
            MockNodeSpec::leaf(
                "application",
                "org.example.AtSpiDemo",
                ((0, 0, 0, 0), (0, 0, 0, 0)),
            )
            .with_children(vec![FRAME_PATH]),
        ),
        (
            FRAME_PATH,
            MockNodeSpec::leaf(
                "frame",
                "Demo Window",
                ((0, 0, 400, 300), (100, 100, 400, 300)),
            )
            .with_children(controls),
        ),
        (
            SAVE_PATH,
            MockNodeSpec::leaf(
                "push button",
                "Save",
                ((20, 30, 100, 32), (120, 130, 100, 32)),
            ),
        ),
        (
            SEARCH_PATH,
            MockNodeSpec::leaf("entry", "Search query", ((0, 0, 0, 0), (120, 180, 200, 28))),
        ),
        (
            HIDDEN_PATH,
            MockNodeSpec::leaf(
                "push button",
                "Hidden",
                ((20, 220, 100, 32), (120, 320, 100, 32)),
            )
            .hidden(),
        ),
        (
            ZERO_PATH,
            MockNodeSpec::leaf(
                "push button",
                "ZeroSize",
                ((20, 260, 0, 20), (120, 360, 0, 20)),
            ),
        ),
        (
            PASSWORD_PATH,
            MockNodeSpec::leaf(
                "password text",
                "super-secret-password",
                ((20, 120, 200, 28), (120, 220, 200, 28)),
            ),
        ),
    ]
}

fn cyclic_nodes() -> Vec<(&'static str, MockNodeSpec)> {
    vec![
        (
            ROOT_PATH,
            MockNodeSpec::leaf(
                "application",
                "org.example.AtSpiCycle",
                ((0, 0, 0, 0), (0, 0, 0, 0)),
            )
            .with_children(vec![FRAME_PATH]),
        ),
        (
            FRAME_PATH,
            MockNodeSpec::leaf(
                "frame",
                "Cycle Window",
                ((0, 0, 400, 300), (100, 100, 400, 300)),
            )
            .with_children(vec![CYCLE_NODE_PATH]),
        ),
        (
            CYCLE_NODE_PATH,
            MockNodeSpec::leaf("panel", "Loop", ((0, 0, 100, 100), (100, 100, 100, 100)))
                .with_children(vec![FRAME_PATH]),
        ),
    ]
}

fn role_id_nodes() -> Vec<(&'static str, MockNodeSpec)> {
    vec![
        (
            ROOT_PATH,
            MockNodeSpec::leaf_id(ROLE_APPLICATION, "strata", ((0, 0, 0, 0), (0, 0, 0, 0)))
                .with_children(vec![FRAME_PATH]),
        ),
        (
            FRAME_PATH,
            MockNodeSpec::leaf_id(
                ROLE_FRAME,
                "Strata Window",
                ((0, 0, 400, 300), (100, 100, 400, 300)),
            )
            .with_children(vec![PANEL_PATH]),
        ),
        (
            PANEL_PATH,
            MockNodeSpec::leaf_id(ROLE_PANEL, "", ((0, 0, 400, 300), (100, 100, 400, 300)))
                .with_children(vec![
                    NEW_TAB_PATH,
                    TOGGLE_SIDEBAR_PATH,
                    SCRATCH_ITEM_PATH,
                    ROLE_ID_PASSWORD_PATH,
                ]),
        ),
        (
            NEW_TAB_PATH,
            MockNodeSpec::leaf_id(
                ROLE_PUSH_BUTTON,
                "New tab",
                ((10, 10, 80, 24), (110, 110, 80, 24)),
            ),
        ),
        (
            TOGGLE_SIDEBAR_PATH,
            MockNodeSpec::leaf_id(
                ROLE_TOGGLE_BUTTON,
                "Toggle sidebar",
                ((100, 10, 100, 24), (200, 110, 100, 24)),
            ),
        ),
        (
            SCRATCH_ITEM_PATH,
            MockNodeSpec::leaf_id(
                ROLE_LIST_ITEM,
                "scratch",
                ((10, 50, 120, 24), (110, 150, 120, 24)),
            ),
        ),
        (
            ROLE_ID_PASSWORD_PATH,
            MockNodeSpec::leaf_id(
                ROLE_PASSWORD_TEXT,
                "super-secret-password",
                ((10, 90, 180, 28), (110, 190, 180, 28)),
            ),
        ),
    ]
}

async fn serve_mock_app(
    a11y_addr: &Address,
    nodes: Vec<(&'static str, MockNodeSpec)>,
    metrics: Arc<AtSpiMetrics>,
) -> Connection {
    let conn = Builder::address(a11y_addr.clone())
        .expect("app builder")
        .build()
        .await
        .expect("app conn");
    let bus_name = conn.unique_name().expect("unique name").to_string();
    let server = conn.object_server();
    for (path, spec) in nodes {
        let comp = MockComponent {
            extents: spec.extents,
        };
        let is_role_id = spec.role_id.is_some();
        let acc = MockAccessible {
            bus_name: bus_name.clone(),
            spec,
            metrics: metrics.clone(),
        };
        if is_role_id {
            server
                .at(path, MockRoleIdAccessible(acc))
                .await
                .expect("serve role-id node");
        } else {
            server.at(path, acc).await.expect("serve accessible");
        }
        server.at(path, comp).await.expect("serve component");
    }
    conn
}
