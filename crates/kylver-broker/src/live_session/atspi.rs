// SPDX-License-Identifier: MIT

mod rules;

pub use self::rules::is_password_role;

use std::collections::{HashSet, VecDeque};
use std::num::NonZeroU32;
use std::time::{Duration, Instant};

use serde::de::DeserializeOwned;
use tokio::time::timeout;
use zbus::{
    Address, Connection, Proxy,
    address::Transport,
    connection::Builder,
    proxy::{CacheProperties, MethodFlags},
    zvariant::{OwnedObjectPath, Type},
};

use crate::binding::{AtSpiControl, AtSpiSnapshot, AtSpiWindow};

use self::rules::{
    ExtentsPair, MAX_APPS, MAX_CONTROLS_PER_WINDOW, MAX_DEPTH, MAX_VISITED_NODES_PER_WINDOW,
    MAX_WINDOWS_PER_APP, NodeRole, is_blank, is_visible_showing, role_name_from_id,
    trim_and_truncate, valid_extents,
};

const ATSPI_TIMEOUT: Duration = Duration::from_millis(1500);
const NODE_CALL_TIMEOUT: Duration = Duration::from_millis(200);
const COORD_TYPE_SCREEN: u32 = 0;
const COORD_TYPE_WINDOW: u32 = 1;
const REGISTRY_NAME: &str = "org.a11y.atspi.Registry";
const ROOT_PATH: &str = "/org/a11y/atspi/accessible/root";
const ACCESSIBLE_IFACE: &str = "org.a11y.atspi.Accessible";
const COMPONENT_IFACE: &str = "org.a11y.atspi.Component";

type NodeRef = (String, OwnedObjectPath);
type NodeKey = (String, String);

pub fn probe_atspi_snapshot() -> AtSpiSnapshot {
    let Ok(session) = Address::session() else {
        return AtSpiSnapshot::unavailable();
    };
    probe_atspi_snapshot_at(&session)
}

pub fn probe_atspi_snapshot_at(session_address: &Address) -> AtSpiSnapshot {
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return AtSpiSnapshot::unavailable();
    };
    runtime
        .block_on(async { timeout(ATSPI_TIMEOUT, probe_async(session_address.clone())).await })
        .ok()
        .flatten()
        .unwrap_or_else(AtSpiSnapshot::unavailable)
}

async fn connect(address: Address) -> Option<Connection> {
    if !matches!(address.transport(), Transport::Unix(_)) {
        return None;
    }
    Builder::address(address).ok()?.build().await.ok()
}

fn step_budget(deadline: Instant) -> Option<Duration> {
    let remaining = deadline.checked_duration_since(Instant::now())?;
    (!remaining.is_zero()).then(|| remaining.min(NODE_CALL_TIMEOUT))
}

async fn probe_async(session_address: Address) -> Option<AtSpiSnapshot> {
    let deadline = Instant::now() + ATSPI_TIMEOUT;
    let atspi = connect_atspi_bus(session_address).await?;
    let dbus = zbus::fdo::DBusProxy::new(&atspi).await.ok()?;
    let registry_name = REGISTRY_NAME.try_into().ok()?;
    let Ok(registry_owner) = dbus.get_name_owner(registry_name).await else {
        return Some(AtSpiSnapshot {
            bus_reachable: true,
            registry_reachable: false,
            windows: Vec::new(),
        });
    };
    let walker = Walker {
        atspi: &atspi,
        dbus: &dbus,
        registry_owner: registry_owner.as_str(),
        deadline,
    };
    Some(AtSpiSnapshot {
        bus_reachable: true,
        registry_reachable: true,
        windows: walker.walk_desktop().await,
    })
}

async fn connect_atspi_bus(session_address: Address) -> Option<Connection> {
    let session = connect(session_address).await?;
    let bus = zbus::proxy::Builder::<Proxy>::new(&session)
        .destination("org.a11y.Bus")
        .ok()?
        .path("/org/a11y/bus")
        .ok()?
        .interface("org.a11y.Bus")
        .ok()?
        .cache_properties(CacheProperties::No)
        .build()
        .await
        .ok()?;
    let address: String = bus
        .call_with_flags("GetAddress", MethodFlags::NoAutoStart.into(), &())
        .await
        .ok()??;
    connect(address.parse().ok()?).await
}

struct NodeTarget<'a> {
    bus_name: &'a str,
    object_path: &'a str,
}

impl<'a> NodeTarget<'a> {
    fn from_key(key: &'a NodeKey) -> Self {
        Self {
            bus_name: &key.0,
            object_path: &key.1,
        }
    }

    fn is_blank(&self) -> bool {
        is_blank(self.bus_name) || is_blank(self.object_path)
    }
}

struct WindowIdentity<'a> {
    target: NodeTarget<'a>,
    pid: NonZeroU32,
    app_id: Option<String>,
}

struct Traversal {
    visited: HashSet<NodeKey>,
    queue: VecDeque<(NodeKey, usize)>,
    has_cycle: bool,
}

fn is_unique_bus_name(name: &str) -> bool {
    name.starts_with(':') && !is_blank(name)
}

impl Traversal {
    fn new(root: &NodeTarget<'_>) -> Self {
        let mut visited = HashSet::new();
        visited.insert((root.bus_name.to_owned(), root.object_path.to_owned()));
        Self {
            visited,
            queue: VecDeque::new(),
            has_cycle: false,
        }
    }

    fn enqueue(&mut self, children: Vec<NodeRef>, next_depth: usize) {
        for (child_bus, child_path) in children {
            let path_str = child_path.as_str().to_owned();
            if !is_unique_bus_name(&child_bus) || is_blank(&path_str) {
                continue;
            }
            let key = (child_bus, path_str);
            if self.visited.contains(&key) {
                self.has_cycle = true;
                continue;
            }
            if self.visited.len() >= MAX_VISITED_NODES_PER_WINDOW {
                break;
            }
            self.visited.insert(key.clone());
            self.queue.push_back((key, next_depth));
        }
    }
}

struct Walker<'a> {
    atspi: &'a Connection,
    dbus: &'a zbus::fdo::DBusProxy<'a>,
    registry_owner: &'a str,
    deadline: Instant,
}

impl<'a> Walker<'a> {
    async fn walk_desktop(&self) -> Vec<AtSpiWindow> {
        let root = NodeTarget {
            bus_name: self.registry_owner,
            object_path: ROOT_PATH,
        };
        let Some(apps) = self.get_children(&root).await else {
            return Vec::new();
        };
        let mut windows = Vec::new();
        for (bus_name, root_path) in apps.into_iter().take(MAX_APPS) {
            if step_budget(self.deadline).is_none() {
                break;
            }
            if !is_unique_bus_name(&bus_name) {
                continue;
            }
            let target = NodeTarget {
                bus_name: &bus_name,
                object_path: root_path.as_str(),
            };
            windows.extend(self.walk_app(&target).await);
        }
        windows
    }

    async fn walk_app(&self, app_root: &NodeTarget<'_>) -> Vec<AtSpiWindow> {
        if app_root.is_blank() {
            return Vec::new();
        }
        let Some(pid) = self.resolve_pid(app_root.bus_name).await else {
            return Vec::new();
        };
        let app_id = self
            .read_name(app_root)
            .await
            .and_then(|raw| trim_and_truncate(&raw));
        let Some(children) = self.get_children(app_root).await else {
            return Vec::new();
        };
        let mut windows = Vec::new();
        for (win_bus, win_path) in children.into_iter().take(MAX_WINDOWS_PER_APP) {
            if step_budget(self.deadline).is_none() {
                break;
            }
            if !is_unique_bus_name(&win_bus) {
                continue;
            }
            let identity = WindowIdentity {
                target: NodeTarget {
                    bus_name: &win_bus,
                    object_path: win_path.as_str(),
                },
                pid,
                app_id: app_id.clone(),
            };
            windows.push(self.walk_window(&identity).await);
        }
        windows
    }

    async fn walk_window(&self, identity: &WindowIdentity<'_>) -> AtSpiWindow {
        if identity.target.is_blank() {
            return ambiguous_window(identity);
        }
        let frame_ext = self.read_extents_pair(&identity.target, true).await;
        let Some(bounds_window_relative) = frame_ext.for_frame() else {
            return ambiguous_window(identity);
        };
        let (controls, has_cycle) = self
            .walk_descendants(&identity.target, frame_ext.screen)
            .await;
        AtSpiWindow {
            bus_name: identity.target.bus_name.to_owned(),
            object_path: identity.target.object_path.to_owned(),
            pid: identity.pid,
            generation: 1,
            app_id: identity.app_id.clone(),
            bounds_window_relative: Some(bounds_window_relative),
            controls,
            ambiguous_subtree: has_cycle,
        }
    }

    async fn walk_descendants(
        &self,
        root: &NodeTarget<'_>,
        frame_screen: Option<[f64; 4]>,
    ) -> (Vec<AtSpiControl>, bool) {
        let mut traversal = Traversal::new(root);
        if let Some(children) = self.get_children(root).await {
            traversal.enqueue(children, 1);
        }
        let mut controls = Vec::new();
        while let Some((key, depth)) = traversal.queue.pop_front() {
            if self.should_stop_walk(controls.len()) {
                break;
            }
            let target = NodeTarget::from_key(&key);
            if let Some(control) = self.inspect_control(&target, frame_screen).await {
                controls.push(control);
            }
            if self.should_descend(depth, controls.len()) {
                self.enqueue_node_children(&target, depth + 1, &mut traversal)
                    .await;
            }
        }
        (controls, traversal.has_cycle)
    }

    fn should_stop_walk(&self, control_count: usize) -> bool {
        control_count >= MAX_CONTROLS_PER_WINDOW || step_budget(self.deadline).is_none()
    }

    fn should_descend(&self, depth: usize, control_count: usize) -> bool {
        depth < MAX_DEPTH && control_count < MAX_CONTROLS_PER_WINDOW
    }

    async fn enqueue_node_children(
        &self,
        target: &NodeTarget<'_>,
        next_depth: usize,
        traversal: &mut Traversal,
    ) {
        if let Some(children) = self.get_children(target).await {
            traversal.enqueue(children, next_depth);
        }
    }

    async fn read_role(&self, target: &NodeTarget<'_>) -> Option<String> {
        if let Some(role_id) = self.call_accessible::<u32>(target, "GetRole").await
            && let Some(mapped) = role_name_from_id(role_id)
        {
            return Some(mapped.to_owned());
        }
        self.call_accessible::<String>(target, "GetRoleName")
            .await
            .and_then(|raw| trim_and_truncate(&raw))
    }

    async fn inspect_control(
        &self,
        target: &NodeTarget<'_>,
        frame_screen: Option<[f64; 4]>,
    ) -> Option<AtSpiControl> {
        let state: Vec<u32> = self.call_accessible(target, "GetState").await?;
        if !is_visible_showing(&state) {
            return None;
        }
        let role = self.read_role(target).await?;
        let role_info = NodeRole(&role);
        if !role_info.is_actionable() {
            return None;
        }
        let extents = self.read_extents_pair(target, false).await;
        let bounds = extents.for_child(frame_screen)?;
        let name = if role_info.is_password() {
            None
        } else {
            let raw_name = self.read_name(target).await;
            role_info.sanitize_name(raw_name.as_deref())
        };
        Some(AtSpiControl {
            object_path: target.object_path.to_owned(),
            actionable: true,
            role,
            name,
            bounds_window_relative: Some(bounds),
        })
    }

    async fn resolve_pid(&self, bus_name: &str) -> Option<NonZeroU32> {
        let budget = step_budget(self.deadline)?;
        let name = bus_name.try_into().ok()?;
        let pid = timeout(budget, self.dbus.get_connection_unix_process_id(name))
            .await
            .ok()?
            .ok()?;
        NonZeroU32::new(pid)
    }

    async fn get_children(&self, target: &NodeTarget<'_>) -> Option<Vec<NodeRef>> {
        self.call_accessible(target, "GetChildren").await
    }

    async fn read_name(&self, target: &NodeTarget<'_>) -> Option<String> {
        let budget = step_budget(self.deadline)?;
        let proxy = build_proxy(self.atspi, target, ACCESSIBLE_IFACE).await?;
        timeout(budget, proxy.get_property("Name")).await.ok()?.ok()
    }

    async fn read_extents_pair(&self, target: &NodeTarget<'_>, always_screen: bool) -> ExtentsPair {
        let window = self.get_extents(target, COORD_TYPE_WINDOW).await;
        let screen = if always_screen || window.is_none() {
            self.get_extents(target, COORD_TYPE_SCREEN).await
        } else {
            None
        };
        ExtentsPair { window, screen }
    }

    async fn get_extents(&self, target: &NodeTarget<'_>, coord_type: u32) -> Option<[f64; 4]> {
        let call = MethodCall {
            interface: COMPONENT_IFACE,
            method: "GetExtents",
        };
        let reply: (i32, i32, i32, i32) = self.call_method(target, call, &(coord_type,)).await?;
        valid_extents(reply)
    }

    async fn call_accessible<T>(&self, target: &NodeTarget<'_>, method: &str) -> Option<T>
    where
        T: DeserializeOwned + Type,
    {
        let call = MethodCall {
            interface: ACCESSIBLE_IFACE,
            method,
        };
        self.call_method(target, call, &()).await
    }

    async fn call_method<B, T>(
        &self,
        target: &NodeTarget<'_>,
        call: MethodCall<'_>,
        body: &B,
    ) -> Option<T>
    where
        B: serde::Serialize + Type,
        T: DeserializeOwned + Type,
    {
        let budget = step_budget(self.deadline)?;
        let proxy = build_proxy(self.atspi, target, call.interface).await?;
        timeout(
            budget,
            proxy.call_with_flags(call.method, MethodFlags::NoAutoStart.into(), body),
        )
        .await
        .ok()?
        .ok()?
    }
}

struct MethodCall<'a> {
    interface: &'a str,
    method: &'a str,
}

fn ambiguous_window(identity: &WindowIdentity<'_>) -> AtSpiWindow {
    AtSpiWindow {
        bus_name: identity.target.bus_name.to_owned(),
        object_path: identity.target.object_path.to_owned(),
        pid: identity.pid,
        generation: 1,
        app_id: identity.app_id.clone(),
        bounds_window_relative: None,
        controls: Vec::new(),
        ambiguous_subtree: true,
    }
}

async fn build_proxy<'a>(
    conn: &'a Connection,
    target: &NodeTarget<'a>,
    interface: &'a str,
) -> Option<Proxy<'a>> {
    zbus::proxy::Builder::<Proxy>::new(conn)
        .destination(target.bus_name)
        .ok()?
        .path(target.object_path)
        .ok()?
        .interface(interface)
        .ok()?
        .cache_properties(CacheProperties::No)
        .build()
        .await
        .ok()
}
