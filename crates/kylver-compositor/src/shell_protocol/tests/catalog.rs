// SPDX-License-Identifier: MIT

use super::*;

#[path = "catalog_recovery.rs"]
mod recovery;

use std::fs::File;
use std::io::Write as _;
use std::os::fd::AsFd as _;

use kylver_core::{Action, CloseOverviewMode, OverviewItemId};
use kylver_protocol::ipc::AppCatalogWireEntry;
use rustix::fs::{MemfdFlags, memfd_create};
use wayland_client::Proxy;

#[derive(Default)]
struct GhostShellClient {
    manager: Option<ClientManager>,
    launched_apps: Vec<(String, u32)>,
}

delegate_dispatch!(GhostShellClient: [wl_registry::WlRegistry: ()] => TestDispatch);

impl HandleEvent<wl_registry::WlRegistry> for GhostShellClient {
    fn handle(
        &mut self,
        event: wl_registry::Event,
        (): &(),
        (registry, qh): (&wl_registry::WlRegistry, &QueueHandle<Self>),
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
            && interface == "kylver_shell_manager_v1"
        {
            self.manager = Some(registry.bind::<ClientManager, _, _>(name, version.min(6), qh, ()));
        }
    }
}

delegate_dispatch!(GhostShellClient: [ClientManager: ()] => TestDispatch);

impl HandleEvent<ClientManager> for GhostShellClient {
    fn handle(
        &mut self,
        event: ClientManagerEvent,
        (): &(),
        _: (&ClientManager, &QueueHandle<Self>),
    ) {
        if let ClientManagerEvent::LaunchDesktopApp {
            desktop_id,
            target_workspace,
        } = event
        {
            self.launched_apps.push((desktop_id, target_workspace));
        }
    }
}

#[test]
fn sync_app_catalog_fd_drives_empty_desktop_ghost_launch_and_disconnected_fallback() {
    let mut display = Display::<KylverState>::new().expect("create display");
    let mut state = KylverState::new(
        display.handle(),
        "wayland-ghost-launch-test".to_owned(),
        kylver_core::Size::new(1920, 1080),
        false,
        None,
        None,
        None,
    )
    .expect("create state");

    let (server_sock, client_sock) = UnixStream::pair().expect("socket pair");
    let _server_client = display
        .handle()
        .insert_client(server_sock, Arc::new(ClientState::trusted_shell()))
        .expect("insert trusted shell");
    let conn = Connection::from_socket(client_sock).expect("client connection");
    let mut queue = conn.new_event_queue::<GhostShellClient>();
    let qh = queue.handle();
    let _registry = conn.display().get_registry(&qh, ());
    let mut client = GhostShellClient::default();

    pump(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        4,
    );
    let manager = client.manager.clone().expect("bound v6 manager");
    assert!(manager.version() >= 6);

    // 1. Push app catalog over sync_app_catalog_fd (v6).
    let catalog = sample_catalog();
    let payload = serde_json::to_vec(&catalog).expect("serialize catalog");
    let owned_fd = memfd_create(c"test-catalog", MemfdFlags::CLOEXEC).expect("memfd");
    let mut mem_file = File::from(owned_fd);
    mem_file.write_all(&payload).expect("write catalog memfd");
    manager.sync_app_catalog_fd(mem_file.as_fd(), payload.len() as u32);
    pump(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        4,
    );

    check_catalog(&state);
    let mut f = Fixture {
        display: &mut display,
        state: &mut state,
        conn: &conn,
        queue: &mut queue,
        client: &mut client,
    };
    launch_ghost(&mut f);
    check_workspace_affinity(f.state);
    reject_invalid_catalog(&mut f, &manager);
    // 4. Disconnect kylver-shell -> ghost card Enter falls back to spawning cached exec_argv,
    //    and Terminal=true entries wrap exec_argv with `terminal_cmd -e <argv...>`!
    manager.destroy();
    f.pump();
    assert!(!f.state.shell.is_connected());

    check_fallback(f.state);
}

fn sample_catalog() -> Vec<AppCatalogWireEntry> {
    vec![
        AppCatalogWireEntry {
            desktop_id: "org.gimp.GIMP".to_owned(),
            name: "GIMP".to_owned(),
            generic_name: "Image Editor".to_owned(),
            app_id: "gimp".to_owned(),
            keywords: vec!["photo".to_owned(), "draw".to_owned()],
            exec_basename: "gimp".to_owned(),
            icon_name: "gimp".to_owned(),
            icon_path: Some("/usr/share/icons/gimp.png".to_owned()),
            pinned: true,
            recent_rank: 3,
            exec_argv: vec!["/bin/true".to_owned(), "--gimp-fallback".to_owned()],
            terminal: false,
        },
        AppCatalogWireEntry {
            desktop_id: "org.mozilla.firefox".to_owned(),
            name: "Firefox".to_owned(),
            generic_name: "Web Browser".to_owned(),
            app_id: "firefox".to_owned(),
            keywords: vec!["web".to_owned()],
            exec_basename: "firefox".to_owned(),
            icon_name: "firefox".to_owned(),
            icon_path: None,
            pinned: false,
            recent_rank: 1,
            exec_argv: vec!["/bin/true".to_owned(), "--firefox-fallback".to_owned()],
            terminal: false,
        },
        AppCatalogWireEntry {
            desktop_id: "htop".to_owned(),
            name: "htop".to_owned(),
            generic_name: "Process Viewer".to_owned(),
            app_id: "htop".to_owned(),
            keywords: vec!["monitor".to_owned()],
            exec_basename: "htop".to_owned(),
            icon_name: "htop".to_owned(),
            icon_path: None,
            pinned: false,
            recent_rank: 0,
            exec_argv: vec!["/bin/true".to_owned(), "--htop".to_owned()],
            terminal: true,
        },
    ]
}

fn check_catalog(state: &KylverState) {
    assert_eq!(state.core.app_catalog().len(), 3);
    assert_eq!(
        state
            .ghost_app_meta("org.gimp.GIMP")
            .expect("cached gimp meta")
            .exec_argv,
        vec!["/bin/true", "--gimp-fallback"]
    );
    assert!(
        state
            .ghost_app_meta("htop")
            .expect("cached htop meta")
            .terminal
    );
}

fn launch_ghost(f: &mut Fixture<'_, GhostShellClient>) {
    // 2. Switch to workspace 3 on empty desktop (0 windows), open Mod+O, type "gimp",
    //    verify ghost card is auto-selected, and press Enter -> launch_desktop_app(ws=3)!
    f.state.dispatch(Action::SwitchWorkspace(3));
    assert_eq!(f.state.core.active_workspace(), 3);
    f.state.dispatch(Action::OpenOverview);
    assert!(f.state.core.is_overview_active());
    f.state
        .dispatch(Action::OverviewSetFilter("gimp".to_owned()));
    assert_eq!(
        f.state.core.overview().selected_item,
        Some(OverviewItemId::GhostApp("org.gimp.GIMP".to_owned()))
    );
    f.state.dispatch(Action::CloseOverview {
        mode: CloseOverviewMode::Confirm,
    });
    assert!(!f.state.core.is_overview_active());
    f.pump();

    assert_eq!(
        f.client.launched_apps,
        vec![("org.gimp.GIMP".to_owned(), 3)],
        "Confirm on selected ghost card must send launch_desktop_app targeting origin_workspace"
    );
}

fn check_workspace_affinity(state: &mut KylverState) {
    // 2b. Workspace affinity: user switches to WS 1 before GIMP finishes starting up;
    //     when GIMP maps and reports app_id="gimp", it routes to WS 3 automatically!
    state.dispatch(Action::SwitchWorkspace(1));
    assert_eq!(state.core.active_workspace(), 1);
    let slow_win = state.core.allocate_window_id();
    state.dispatch(Action::WindowAdded { id: slow_win });
    assert_eq!(state.core.window(slow_win).expect("slow_win").workspace, 1);
    state.dispatch(Action::WindowMetadataChanged {
        id: slow_win,
        app_id: "gimp".to_owned(),
        title: "GNU Image Manipulation Program".to_owned(),
    });
    assert_eq!(
        state.core.window(slow_win).expect("slow_win").workspace,
        3,
        "slow-starting ghost app must route to the launch target workspace (WS 3)"
    );
}

fn reject_invalid_catalog(f: &mut Fixture<'_, GhostShellClient>, manager: &ClientManager) {
    // 3. Reject oversized (> 2 MiB) and malformed sync_app_catalog_fd payloads without
    //    clobbering the valid synced catalog.
    let bad_fd = memfd_create(c"test-bad-catalog", MemfdFlags::CLOEXEC).expect("bad memfd");
    let mut bad_file = File::from(bad_fd);
    bad_file.write_all(b"not-valid-json").expect("write bad");
    manager.sync_app_catalog_fd(bad_file.as_fd(), 14);
    let huge_fd = memfd_create(c"test-huge-catalog", MemfdFlags::CLOEXEC).expect("huge memfd");
    manager.sync_app_catalog_fd(huge_fd.as_fd(), (super::MAX_APP_CATALOG_BYTES as u32) + 1);
    f.pump();
    assert_eq!(
        f.state.core.app_catalog().len(),
        3,
        "malformed/oversized catalog payloads must not overwrite existing catalog"
    );
}

fn check_fallback(state: &mut KylverState) {
    state.spawned_commands.clear();
    state.dispatch(Action::OpenOverview);
    state.dispatch(Action::OverviewSetFilter("firefox".to_owned()));
    state.dispatch(Action::CloseOverview {
        mode: CloseOverviewMode::Confirm,
    });
    assert_eq!(
        state.spawned_commands,
        vec![(
            "/bin/true".to_owned(),
            vec!["--firefox-fallback".to_owned()]
        )],
        "when kylver-shell is disconnected, ghost launch must fall back to cached exec_argv"
    );

    state.terminal_cmd = "alacritty".to_owned();
    state.spawned_commands.clear();
    state.dispatch(Action::OpenOverview);
    state.dispatch(Action::OverviewSetFilter("htop".to_owned()));
    state.dispatch(Action::CloseOverview {
        mode: CloseOverviewMode::Confirm,
    });
    assert_eq!(
        state.spawned_commands,
        vec![(
            "alacritty".to_owned(),
            vec!["-e".to_owned(), "/bin/true".to_owned(), "--htop".to_owned()]
        )],
        "Terminal=true disconnected fallback must wrap exec_argv with configured terminal `-e`"
    );

    state.terminal_cmd = "foot".to_owned();
    state.spawned_commands.clear();
    state.dispatch(Action::OpenOverview);
    state.dispatch(Action::OverviewSetFilter("htop".to_owned()));
    state.dispatch(Action::CloseOverview {
        mode: CloseOverviewMode::Confirm,
    });
    assert_eq!(
        state.spawned_commands,
        vec![(
            "foot".to_owned(),
            vec!["/bin/true".to_owned(), "--htop".to_owned()]
        )],
        "Terminal=true fallback must use per-terminal exec flags (foot takes none)"
    );

    state.terminal_cmd.clear();
    state.spawned_commands.clear();
    state.dispatch(Action::OpenOverview);
    state.dispatch(Action::OverviewSetFilter("htop".to_owned()));
    state.dispatch(Action::CloseOverview {
        mode: CloseOverviewMode::Confirm,
    });
    assert!(
        state.spawned_commands.is_empty(),
        "Terminal=true fallback must not spawn anything when no terminal is available"
    );
}
