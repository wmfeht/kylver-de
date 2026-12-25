// SPDX-License-Identifier: MIT

use super::*;

use std::fs::File;
use std::io::Write as _;
use std::os::fd::AsFd as _;

use kylver_core::{Action, CloseOverviewMode, KeyChord, KeyModifiers, OverviewItemId};
use kylver_protocol::ipc::AppCatalogWireEntry;
use kylver_ssd::OverviewLaunchFailureAction;
use rustix::fs::{MemfdFlags, memfd_create};
use smithay::{backend::input::ButtonState, utils::Point};
use wayland_client::Proxy;

#[derive(Default)]
struct TrackedGhostShellClient {
    manager: Option<ClientManager>,
    tracked_launches: Vec<(u64, String, u32)>,
    legacy_launches: Vec<(String, u32)>,
}

delegate_dispatch!(TrackedGhostShellClient: [wl_registry::WlRegistry: ()] => TestDispatch);

impl HandleEvent<wl_registry::WlRegistry> for TrackedGhostShellClient {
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
            self.manager =
                Some(registry.bind::<ClientManager, _, _>(name, version.min(19), qh, ()));
        }
    }
}

delegate_dispatch!(TrackedGhostShellClient: [ClientManager: ()] => TestDispatch);

impl HandleEvent<ClientManager> for TrackedGhostShellClient {
    fn handle(
        &mut self,
        event: ClientManagerEvent,
        (): &(),
        _: (&ClientManager, &QueueHandle<Self>),
    ) {
        match event {
            ClientManagerEvent::LaunchDesktopAppTracked {
                request_id_lo,
                request_id_hi,
                desktop_id,
                target_workspace,
            } => {
                self.tracked_launches.push((
                    kylver_protocol::wayland::unpack_u64(request_id_lo, request_id_hi),
                    desktop_id,
                    target_workspace,
                ));
            }
            ClientManagerEvent::LaunchDesktopApp {
                desktop_id,
                target_workspace,
            } => {
                self.legacy_launches.push((desktop_id, target_workspace));
            }
            _ => {}
        }
    }
}

fn recovery_catalog() -> Vec<AppCatalogWireEntry> {
    vec![
        AppCatalogWireEntry {
            desktop_id: "org.gimp.GIMP".to_owned(),
            name: "GIMP".to_owned(),
            generic_name: "Image Editor".to_owned(),
            app_id: "gimp".to_owned(),
            keywords: vec!["photo".to_owned()],
            exec_basename: "gimp".to_owned(),
            icon_name: "gimp".to_owned(),
            icon_path: None,
            pinned: true,
            recent_rank: 3,
            exec_argv: vec!["/nonexistent/kylver-issue-456-gimp".to_owned()],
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
            exec_argv: vec!["/bin/true".to_owned()],
            terminal: false,
        },
        AppCatalogWireEntry {
            desktop_id: "org.example.MissingTui".to_owned(),
            name: "Missing TUI".to_owned(),
            generic_name: "Terminal Tool".to_owned(),
            app_id: "missing-tui".to_owned(),
            keywords: vec!["tui".to_owned()],
            exec_basename: "missing-tui".to_owned(),
            icon_name: "utilities-terminal".to_owned(),
            icon_path: None,
            pinned: false,
            recent_rank: 0,
            exec_argv: vec!["/nonexistent/kylver-issue-456-tui".to_owned()],
            terminal: true,
        },
    ]
}

fn setup_tracked_shell() -> (
    Display<KylverState>,
    KylverState,
    Connection,
    wayland_client::EventQueue<TrackedGhostShellClient>,
    TrackedGhostShellClient,
    ClientManager,
) {
    let mut display = Display::<KylverState>::new().expect("create display");
    let mut state = KylverState::new(
        display.handle(),
        "wayland-ghost-recovery-test".to_owned(),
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
    let mut queue = conn.new_event_queue::<TrackedGhostShellClient>();
    let qh = queue.handle();
    let _registry = conn.display().get_registry(&qh, ());
    let mut client = TrackedGhostShellClient::default();

    pump(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        4,
    );
    let manager = client.manager.clone().expect("bound v19 manager");
    assert!(manager.version() >= 19);

    let payload = serde_json::to_vec(&recovery_catalog()).expect("serialize catalog");
    let owned_fd = memfd_create(c"test-recovery-catalog", MemfdFlags::CLOEXEC).expect("memfd");
    let mut mem_file = File::from(owned_fd);
    mem_file.write_all(&payload).expect("write catalog memfd");
    manager.sync_app_catalog_fd(mem_file.as_fd(), payload.len() as u32);
    pump(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        4,
    );
    (display, state, conn, queue, client, manager)
}

fn confirm_ghost(state: &mut KylverState, workspace: u32, query: &str, desktop_id: &str) {
    state.dispatch(Action::SwitchWorkspace(workspace));
    state.dispatch(Action::OpenOverview);
    state.dispatch(Action::OverviewSetFilter(query.to_owned()));
    assert_eq!(
        state.core.overview().selected_item,
        Some(OverviewItemId::GhostApp(desktop_id.to_owned()))
    );
    state.dispatch(Action::CloseOverview {
        mode: CloseOverviewMode::Confirm,
    });
    assert!(!state.core.is_overview_active());
}

fn open_window_on_workspace(state: &mut KylverState, workspace: u32, app_id: &str) -> u32 {
    state.dispatch(Action::SwitchWorkspace(workspace));
    let win = state.core.allocate_window_id();
    state.dispatch(Action::WindowAdded { id: win });
    state.dispatch(Action::WindowMetadataChanged {
        id: win,
        app_id: app_id.to_owned(),
        title: app_id.to_owned(),
    });
    state.core.window(win).expect("window").workspace
}

fn click_button(state: &mut KylverState, rect: kylver_core::Rect, time_msec: u32) {
    let cx = f64::from(rect.x + rect.width * 0.5);
    let cy = f64::from(rect.y + rect.height * 0.5);
    state.apply_pointer_motion(Point::from((cx, cy)), time_msec);
    state.apply_pointer_button(0x110, ButtonState::Pressed, time_msec + 1);
    state.apply_pointer_button(0x110, ButtonState::Released, time_msec + 2);
}

fn assert_gimp_failure_recovery(state: &KylverState) {
    assert!(state.core.is_overview_active());
    assert_eq!(state.state_filter_query(), "gimp");
    assert_eq!(
        state.core.overview().selected_item,
        Some(OverviewItemId::GhostApp("org.gimp.GIMP".to_owned()))
    );
    assert!(state.core.overview().launch_failure.is_some());
}

trait FilterQueryExt {
    fn state_filter_query(&self) -> &str;
}

impl FilterQueryExt for KylverState {
    fn state_filter_query(&self) -> &str {
        &self.core.overview().filter_query
    }
}

fn check_retry_and_edit_search(
    f: &mut Fixture<'_, TrackedGhostShellClient>,
    manager: &ClientManager,
) {
    let retry_rect = f
        .state
        .overview_launch_failure_button_rect(OverviewLaunchFailureAction::Retry)
        .expect("retry button rect");
    click_button(f.state, retry_rect, 100);
    click_button(f.state, retry_rect, 120);
    f.pump();

    assert_eq!(
        f.client.tracked_launches,
        vec![
            (1, "org.gimp.GIMP".to_owned(), 3),
            (2, "org.gimp.GIMP".to_owned(), 3),
        ],
        "double-clicking Retry must dispatch exactly one retry request"
    );

    let (lo2, hi2) = kylver_protocol::wayland::pack_u64(2);
    manager.launch_desktop_app_result(lo2, hi2, 0, "still missing".to_owned());
    f.pump();
    let edit_rect = f
        .state
        .overview_launch_failure_button_rect(OverviewLaunchFailureAction::EditSearch)
        .expect("edit search button rect");
    click_button(f.state, edit_rect, 200);
    assert!(f.state.core.is_overview_active());
    assert!(f.state.core.overview().launch_failure.is_none());
    assert_eq!(f.state.core.overview().filter_query, "gimp");
    assert!(matches!(
        f.state.core.overview().selected_item,
        Some(OverviewItemId::Window(_))
    ));
}

#[test]
fn tracked_missing_entry_discards_affinity_keeps_same_app_on_ws2_and_retries_once() {
    let (mut display, mut state, conn, mut queue, mut client, manager) = setup_tracked_shell();
    let mut f = Fixture {
        display: &mut display,
        state: &mut state,
        conn: &conn,
        queue: &mut queue,
        client: &mut client,
    };

    confirm_ghost(f.state, 3, "gimp", "org.gimp.GIMP");
    f.pump();
    assert_eq!(
        f.client.tracked_launches,
        vec![(1, "org.gimp.GIMP".to_owned(), 3)]
    );
    assert!(f.client.legacy_launches.is_empty());

    let (lo, hi) = kylver_protocol::wayland::pack_u64(1);
    manager.launch_desktop_app_result(lo, hi, 0, "No matching launcher entry".to_owned());
    f.pump();
    assert_gimp_failure_recovery(f.state);

    // Another client with the same ID opening on WS 2 within 15 s must stay on WS 2.
    assert_eq!(open_window_on_workspace(f.state, 2, "gimp"), 2);

    // Duplicate/stale failure reply for request 1 must be ignored.
    manager.launch_desktop_app_result(lo, hi, 0, "stale".to_owned());
    f.pump();
    assert_eq!(
        f.state
            .core
            .overview()
            .launch_failure
            .as_ref()
            .expect("failure")
            .error,
        "No matching launcher entry"
    );

    check_retry_and_edit_search(&mut f, &manager);
}

#[test]
fn shell_disconnect_with_inflight_tracked_launch_discards_affinity_and_reopens_overview() {
    let (mut display, mut state, conn, mut queue, mut client, manager) = setup_tracked_shell();
    let mut f = Fixture {
        display: &mut display,
        state: &mut state,
        conn: &conn,
        queue: &mut queue,
        client: &mut client,
    };

    confirm_ghost(f.state, 3, "gimp", "org.gimp.GIMP");
    f.pump();
    assert_eq!(f.client.tracked_launches.len(), 1);

    manager.destroy();
    f.pump();
    assert!(!f.state.shell.is_connected());
    assert_gimp_failure_recovery(f.state);
    assert_eq!(open_window_on_workspace(f.state, 2, "gimp"), 2);
}

#[test]
fn shell_disconnect_with_two_inflight_launches_fails_deterministically_and_discards_both_affinities()
 {
    let (mut display, mut state, conn, mut queue, mut client, manager) = setup_tracked_shell();
    let mut f = Fixture {
        display: &mut display,
        state: &mut state,
        conn: &conn,
        queue: &mut queue,
        client: &mut client,
    };

    confirm_ghost(f.state, 3, "gimp", "org.gimp.GIMP");
    confirm_ghost(f.state, 4, "firefox", "org.mozilla.firefox");
    f.pump();
    assert_eq!(f.client.tracked_launches.len(), 2);

    manager.destroy();
    f.pump();
    assert!(!f.state.shell.is_connected());
    assert!(f.state.core.overview().pending_launches.is_empty());
    assert_gimp_failure_recovery(f.state);
    assert_eq!(
        f.state
            .core
            .overview()
            .launch_failure
            .as_ref()
            .expect("failure")
            .attempt
            .request_id,
        1
    );
    assert_eq!(open_window_on_workspace(f.state, 2, "gimp"), 2);
    assert_eq!(open_window_on_workspace(f.state, 2, "firefox"), 2);
}

#[test]
fn disconnected_shell_spawn_failure_records_no_affinity_and_offers_recovery() {
    let (mut display, mut state, conn, mut queue, mut client, manager) = setup_tracked_shell();
    let mut f = Fixture {
        display: &mut display,
        state: &mut state,
        conn: &conn,
        queue: &mut queue,
        client: &mut client,
    };

    manager.destroy();
    f.pump();
    assert!(!f.state.shell.is_connected());

    f.state.dispatch(Action::SwitchWorkspace(3));
    f.state.dispatch(Action::OpenOverview);
    f.state
        .dispatch(Action::OverviewSetFilter("gimp".to_owned()));
    f.state.dispatch(Action::CloseOverview {
        mode: CloseOverviewMode::Confirm,
    });

    assert_gimp_failure_recovery(f.state);
    assert_eq!(open_window_on_workspace(f.state, 2, "gimp"), 2);
}

#[test]
fn concurrent_launch_failure_discards_only_failed_request_affinity() {
    let (mut display, mut state, conn, mut queue, mut client, manager) = setup_tracked_shell();
    let mut f = Fixture {
        display: &mut display,
        state: &mut state,
        conn: &conn,
        queue: &mut queue,
        client: &mut client,
    };

    confirm_ghost(f.state, 3, "gimp", "org.gimp.GIMP");
    confirm_ghost(f.state, 4, "firefox", "org.mozilla.firefox");
    f.pump();
    assert_eq!(f.client.tracked_launches.len(), 2);

    let (lo1, hi1) = kylver_protocol::wayland::pack_u64(1);
    manager.launch_desktop_app_result(lo1, hi1, 0, "spawn failed".to_owned());
    f.pump();

    assert_eq!(open_window_on_workspace(f.state, 2, "gimp"), 2);
    assert_eq!(open_window_on_workspace(f.state, 2, "firefox"), 4);
}

#[test]
fn successful_tracked_launch_closes_immediately_and_routes_window() {
    let (mut display, mut state, conn, mut queue, mut client, manager) = setup_tracked_shell();
    let mut f = Fixture {
        display: &mut display,
        state: &mut state,
        conn: &conn,
        queue: &mut queue,
        client: &mut client,
    };

    confirm_ghost(f.state, 3, "firefox", "org.mozilla.firefox");
    f.pump();

    let (lo, hi) = kylver_protocol::wayland::pack_u64(1);
    manager.launch_desktop_app_result(lo, hi, 1, String::new());
    f.pump();

    assert!(!f.state.core.is_overview_active());
    assert_eq!(open_window_on_workspace(f.state, 1, "firefox"), 3);
}

#[test]
fn keyboard_escape_edits_search_and_return_retries_once() {
    let (mut display, mut state, conn, mut queue, mut client, manager) = setup_tracked_shell();
    let mut f = Fixture {
        display: &mut display,
        state: &mut state,
        conn: &conn,
        queue: &mut queue,
        client: &mut client,
    };

    confirm_ghost(f.state, 3, "gimp", "org.gimp.GIMP");
    f.pump();
    let (lo, hi) = kylver_protocol::wayland::pack_u64(1);
    manager.launch_desktop_app_result(lo, hi, 0, "spawn failed".to_owned());
    f.pump();
    assert!(f.state.core.overview().launch_failure.is_some());

    f.state
        .trigger_key_chord(&KeyChord::new(KeyModifiers::default(), "escape"));
    assert!(f.state.core.is_overview_active());
    assert!(f.state.core.overview().launch_failure.is_none());
    assert_eq!(f.state.core.overview().filter_query, "gimp");

    f.state.dispatch(Action::CloseOverview {
        mode: CloseOverviewMode::Confirm,
    });
    f.pump();
    let (lo2, hi2) = kylver_protocol::wayland::pack_u64(2);
    manager.launch_desktop_app_result(lo2, hi2, 0, "spawn failed again".to_owned());
    f.pump();

    f.state
        .trigger_key_chord(&KeyChord::new(KeyModifiers::default(), "return"));
    f.pump();
    assert!(!f.state.core.is_overview_active());
    assert_eq!(
        f.client.tracked_launches,
        vec![
            (1, "org.gimp.GIMP".to_owned(), 3),
            (2, "org.gimp.GIMP".to_owned(), 3),
            (3, "org.gimp.GIMP".to_owned(), 3),
        ]
    );
}

#[test]
fn disconnected_shell_terminal_missing_exec_records_no_affinity_and_offers_recovery() {
    let (mut display, mut state, conn, mut queue, mut client, manager) = setup_tracked_shell();
    let mut f = Fixture {
        display: &mut display,
        state: &mut state,
        conn: &conn,
        queue: &mut queue,
        client: &mut client,
    };

    f.state.terminal_cmd = "/bin/true".to_owned();
    manager.destroy();
    f.pump();
    assert!(!f.state.shell.is_connected());

    f.state.dispatch(Action::SwitchWorkspace(3));
    f.state.dispatch(Action::OpenOverview);
    f.state
        .dispatch(Action::OverviewSetFilter("missing-tui".to_owned()));
    assert_eq!(
        f.state.core.overview().selected_item,
        Some(OverviewItemId::GhostApp(
            "org.example.MissingTui".to_owned()
        ))
    );
    f.state.dispatch(Action::CloseOverview {
        mode: CloseOverviewMode::Confirm,
    });

    assert!(
        f.state.spawned_commands.is_empty(),
        "terminal emulator must not spawn when target executable is missing"
    );
    assert!(f.state.core.is_overview_active());
    assert_eq!(f.state.state_filter_query(), "missing-tui");
    assert_eq!(
        f.state.core.overview().selected_item,
        Some(OverviewItemId::GhostApp(
            "org.example.MissingTui".to_owned()
        ))
    );
    let failure = f
        .state
        .core
        .overview()
        .launch_failure
        .as_ref()
        .expect("launch failure");
    assert!(
        failure.error.contains("/nonexistent/kylver-issue-456-tui"),
        "expected missing target error, got: {}",
        failure.error
    );
    assert_eq!(open_window_on_workspace(f.state, 2, "missing-tui"), 2);
}

#[test]
fn pending_ghost_shell_requests_are_pruned_when_pending_launches_evict() {
    let (mut display, mut state, conn, mut queue, mut client, manager) = setup_tracked_shell();
    let mut f = Fixture {
        display: &mut display,
        state: &mut state,
        conn: &conn,
        queue: &mut queue,
        client: &mut client,
    };

    let cap = kylver_core::overview::MAX_PENDING_OVERVIEW_LAUNCHES;
    let total = cap + 4;
    for _ in 0..total {
        confirm_ghost(f.state, 3, "firefox", "org.mozilla.firefox");
        f.pump();
    }

    assert!(f.state.shell.is_connected());
    let expected: Vec<u64> = ((total - cap + 1) as u64..=total as u64).collect();
    assert_eq!(f.state.pending_ghost_shell_request_ids(), expected);

    // Late reply for an evicted request must be ignored cleanly.
    let (lo1, hi1) = kylver_protocol::wayland::pack_u64(1);
    manager.launch_desktop_app_result(lo1, hi1, 0, "stale evicted reply".to_owned());
    f.pump();
    assert!(f.state.shell.is_connected());
    assert!(!f.state.core.is_overview_active());
    assert!(f.state.core.overview().launch_failure.is_none());
}
