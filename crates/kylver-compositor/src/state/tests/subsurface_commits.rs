// SPDX-License-Identifier: MIT

use std::sync::atomic::{AtomicU8, Ordering};

use smithay::{
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    wayland::compositor::{Blocker, BlockerState, Cacheable, add_blocker, with_states},
};
use wayland_client::protocol::{
    wl_buffer::WlBuffer, wl_region::WlRegion, wl_subcompositor::WlSubcompositor,
    wl_subsurface::WlSubsurface,
};

use super::commits_and_frames::square_buffer;
use super::*;

delegate_noop!(DesktopProtoClient: ignore WlRegion);
delegate_noop!(DesktopProtoClient: ignore WlSubcompositor);
delegate_noop!(DesktopProtoClient: ignore WlSubsurface);

fn server_surface(
    display: &Display<KylverState>,
    client: &DesktopClient,
    surf: &ClientSurface,
) -> WlSurface {
    client
        .server
        .object_from_protocol_id(&display.handle(), surf.id().protocol_id())
        .expect("server wl_surface")
}

fn cached_logical_buffer_size(surface: &WlSurface) -> Option<Size> {
    with_states(surface, |states| {
        states
            .data_map
            .get::<CachedSurfaceBufferSize>()
            .and_then(|c| *c.logical_buffer_size.lock().expect("buffer size mutex"))
    })
}

struct TestBlocker(Arc<AtomicU8>);

impl Blocker for TestBlocker {
    fn state(&self) -> BlockerState {
        match self.0.load(Ordering::Acquire) {
            1 => BlockerState::Released,
            2 => BlockerState::Cancelled,
            _ => BlockerState::Pending,
        }
    }
}

struct SyncSubsurfaceScene {
    display: Display<KylverState>,
    state: KylverState,
    app: DesktopClient,
    parent: ClientWindow,
    child: ClientSurface,
    _sub: WlSubsurface,
    child_srv: WlSurface,
    buf_large: WlBuffer,
    compositor: WlCompositor,
}

impl SyncSubsurfaceScene {
    fn new(name: &str) -> Self {
        let (mut display, mut state, mut app) = desktop(name, Size::new(1280, 720));
        let shell = app.shell(6, 5);
        let subcompositor = app.bind::<WlSubcompositor>(1);
        let qh = app.queue.handle();

        let parent = shell.window();
        let child = shell.compositor.create_surface(&qh, ());
        let sub = subcompositor.get_subsurface(&child, &parent.surface, &qh, ());
        sub.set_sync();

        let buf_small = square_buffer(&app, 64);
        let buf_large = square_buffer(&app, 128);
        parent.surface.attach(Some(&buf_small), 0, 0);
        parent.surface.damage_buffer(0, 0, 64, 64);
        child.attach(Some(&buf_small), 0, 0);
        child.damage_buffer(0, 0, 64, 64);
        child.commit();
        parent.surface.commit();
        app.pump(&mut display, &mut state);

        let child_srv = server_surface(&display, &app, &child);
        assert_eq!(
            cached_logical_buffer_size(&child_srv),
            Some(Size::new(64, 64))
        );
        assert_eq!(surface_content_commit_seq(&child_srv), 1);
        assert!(state.take_needs_redraw());

        Self {
            display,
            state,
            app,
            parent,
            child,
            _sub: sub,
            child_srv,
            buf_large,
            compositor: shell.compositor,
        }
    }

    fn assert_clean_child_frame(&mut self, expected_seq: u64) {
        let _cb = self.child.frame(&self.app.queue.handle(), 1);
        self.child.commit();
        self.parent.surface.commit();
        self.app.pump(&mut self.display, &mut self.state);
        assert_eq!(surface_content_commit_seq(&self.child_srv), expected_seq);
        assert!(!self.state.take_needs_redraw());
    }
}

#[test]
fn pending_commit_info_cacheable_merges_coalesced_transitions() {
    let display: Display<KylverState> = Display::new().expect("display");
    let dh = display.handle();

    let mut pending = PendingCommitInfo {
        kind: PendingBufferCommitKind::NewBuffer,
        visual_dirty: true,
        input_region_changed: false,
    };
    let committed = pending.commit(&dh);
    assert_eq!(pending, PendingCommitInfo::default());
    assert_eq!(committed.kind, PendingBufferCommitKind::NewBuffer);

    let mut current = PendingCommitInfo::default();
    committed.merge_into(&mut current, &dh);
    PendingCommitInfo {
        kind: PendingBufferCommitKind::None,
        visual_dirty: false,
        input_region_changed: true,
    }
    .merge_into(&mut current, &dh);
    assert_eq!(
        current,
        PendingCommitInfo {
            kind: PendingBufferCommitKind::NewBuffer,
            visual_dirty: true,
            input_region_changed: true,
        }
    );

    PendingCommitInfo {
        kind: PendingBufferCommitKind::Removed,
        visual_dirty: true,
        input_region_changed: false,
    }
    .merge_into(&mut current, &dh);
    assert_eq!(current.kind, PendingBufferCommitKind::Removed);

    PendingCommitInfo {
        kind: PendingBufferCommitKind::NewBuffer,
        visual_dirty: true,
        input_region_changed: false,
    }
    .merge_into(&mut current, &dh);
    assert_eq!(current.kind, PendingBufferCommitKind::NewBuffer);

    let mut clean = PendingCommitInfo::default();
    PendingCommitInfo::default().merge_into(&mut clean, &dh);
    assert_eq!(clean, PendingCommitInfo::default());
}

#[test]
fn synchronized_subsurface_coalesces_multiple_commits_without_desync_or_leak() {
    let mut s = SyncSubsurfaceScene::new("kylver-sync-subsurface-commit-test");
    let qh = s.app.queue.handle();

    // N == 0: parent commits without any new child commit; child must not become spuriously dirty.
    let _cb0 = s.parent.surface.frame(&qh, 0);
    s.parent.surface.commit();
    s.app.pump(&mut s.display, &mut s.state);
    assert_eq!(surface_content_commit_seq(&s.child_srv), 1);
    assert!(!s.state.take_needs_redraw());

    // N == 3: coalesce NewBuffer, input-region change, and frame-only commit into one parent apply.
    let region = s.compositor.create_region(&qh, ());
    region.add(0, 0, 32, 32);
    s.child.attach(Some(&s.buf_large), 0, 0);
    s.child.damage_buffer(0, 0, 128, 128);
    s.child.commit();
    s.child.set_input_region(Some(&region));
    s.child.commit();
    let _cb1 = s.child.frame(&qh, 1);
    s.child.commit();
    s.parent.surface.commit();
    s.app.pump(&mut s.display, &mut s.state);

    let seq_after_coalesce = surface_content_commit_seq(&s.child_srv);
    assert_eq!(seq_after_coalesce, 2);
    assert_eq!(
        cached_logical_buffer_size(&s.child_srv),
        Some(Size::new(128, 128))
    );
    assert!(s.state.take_needs_redraw());

    // Subsequent clean child commit must NOT inherit stale metadata from the coalesced batch.
    s.assert_clean_child_frame(seq_after_coalesce);
}

#[test]
fn synchronized_subsurface_new_buffer_then_removed_settles_on_removed() {
    let mut s = SyncSubsurfaceScene::new("kylver-sync-subsurface-removed-test");
    s.child.attach(Some(&s.buf_large), 0, 0);
    s.child.commit();
    s.child.attach(None, 0, 0);
    s.child.commit();
    s.parent.surface.commit();
    s.app.pump(&mut s.display, &mut s.state);

    assert_eq!(cached_logical_buffer_size(&s.child_srv), None);
    assert_eq!(surface_content_commit_seq(&s.child_srv), 2);
    assert!(s.state.take_needs_redraw());

    s.assert_clean_child_frame(2);
}

#[test]
fn cancelled_blocked_transaction_does_not_desync_subsequent_commit() {
    let (mut display, mut state, mut app) =
        desktop("kylver-cancelled-tx-commit-test", Size::new(1280, 720));
    let shell = app.shell(6, 5);
    let qh = app.queue.handle();

    let win = shell.window();
    let buf_a = square_buffer(&app, 64);
    let buf_b = square_buffer(&app, 96);

    win.surface.attach(Some(&buf_a), 0, 0);
    win.surface.damage_buffer(0, 0, 64, 64);
    win.surface.commit();
    app.pump(&mut display, &mut state);

    let srv = server_surface(&display, &app, &win.surface);
    let seq_initial = surface_content_commit_seq(&srv);
    assert_eq!(seq_initial, 1);
    assert_eq!(cached_logical_buffer_size(&srv), Some(Size::new(64, 64)));
    assert!(state.take_needs_redraw());

    // Block commit 1 with a Pending blocker, then cancel it before commit 2 arrives.
    let blocker_state = Arc::new(AtomicU8::new(0));
    add_blocker(&srv, TestBlocker(Arc::clone(&blocker_state)));
    win.surface.attach(Some(&buf_b), 0, 0);
    win.surface.damage_buffer(0, 0, 96, 96);
    win.surface.commit();
    app.pump(&mut display, &mut state);
    assert_eq!(surface_content_commit_seq(&srv), seq_initial);
    assert!(!state.take_needs_redraw());

    blocker_state.store(2, Ordering::Release);
    let _cb1 = win.surface.frame(&qh, 0);
    win.surface.commit();
    app.pump(&mut display, &mut state);

    // Smithay folds the cancelled transaction's cached state into the next valid transaction.
    let seq_after_merge = surface_content_commit_seq(&srv);
    assert_eq!(seq_after_merge, seq_initial + 1);
    assert_eq!(cached_logical_buffer_size(&srv), Some(Size::new(96, 96)));
    assert!(state.take_needs_redraw());

    // Next empty commit must be clean with no leftover metadata.
    let _cb2 = win.surface.frame(&qh, 0);
    win.surface.commit();
    app.pump(&mut display, &mut state);
    assert_eq!(surface_content_commit_seq(&srv), seq_after_merge);
    assert!(!state.take_needs_redraw());

    // Destroying a surface with a pending blocked transaction must complete cleanly.
    let ephemeral = shell.compositor.create_surface(&qh, ());
    ephemeral.commit();
    app.pump(&mut display, &mut state);
    let ephemeral_srv = server_surface(&display, &app, &ephemeral);
    let pending_forever = Arc::new(AtomicU8::new(0));
    add_blocker(&ephemeral_srv, TestBlocker(pending_forever));
    ephemeral.attach(Some(&buf_a), 0, 0);
    ephemeral.commit();
    ephemeral.destroy();
    app.pump(&mut display, &mut state);
}
