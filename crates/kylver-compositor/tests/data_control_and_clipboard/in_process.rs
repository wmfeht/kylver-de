// SPDX-License-Identifier: MIT

use super::*;
use wlr::InProcessWatcher;

pub(super) struct Server {
    pub(super) state: KylverState,
    display: Display<KylverState>,
    _tmp: Option<tempfile::TempDir>,
}

impl Server {
    pub(super) fn new(name: &str) -> Self {
        let display: Display<KylverState> = Display::new().expect("display");
        let cfg = common::TestConfig::new();
        let (mut state, _tmp) = cfg
            .new_state(display.handle(), name.to_owned(), Size::new(1280, 720))
            .expect("KylverState");
        state.headless_mode = true;

        Self {
            state,
            display,
            _tmp,
        }
    }

    fn connect<C: Default + Dispatch<wl_registry::WlRegistry, ()> + 'static>(
        &mut self,
        pair: &str,
        insert: &str,
        connection: &str,
    ) -> Peer<C> {
        let (srv, cli) = UnixStream::pair().expect(pair);
        self.display
            .handle()
            .insert_client(srv, Arc::new(ClientState::default()))
            .expect(insert);
        let mut peer = Peer::new(Connection::from_socket(cli).expect(connection));
        self.pump(&mut peer);
        peer
    }

    pub(super) fn watcher(&mut self, pair: &str, insert: &str, connection: &str) -> Watcher {
        let mut peer: Watcher = self.connect(pair, insert, connection);
        peer.client.attach_device(&peer.qh);
        self.pump(&mut peer);
        peer
    }

    pub(super) fn wlr_watcher(&mut self) -> InProcessWatcher {
        let peer = self.connect("wlr pair", "insert wlr watcher", "wlr conn");
        let mut watcher = InProcessWatcher::bind(peer);
        self.pump(&mut watcher.peer);
        watcher
    }

    fn pump<C: 'static>(&mut self, peer: &mut Peer<C>) {
        for _ in 0..4 {
            let _ = peer.conn.flush();
            self.display
                .dispatch_clients(&mut self.state)
                .expect("dispatch clients");
            let _ = self.state.poll_clipboard_persistence();
            self.display.flush_clients().expect("flush clients");
            if let Some(guard) = peer.queue.prepare_read() {
                let _ = guard.read();
            }
            peer.queue
                .dispatch_pending(&mut peer.client)
                .expect("dispatch pending");
        }
    }

    pub(super) fn publish_secret(&mut self, ext: &mut Watcher, wlr: &mut InProcessWatcher) {
        let mut owner = self.watcher("client A pair", "insert client A", "A conn");
        owner
            .client
            .payloads
            .insert("text/plain;charset=utf-8".to_owned(), b"s3cr3t".to_vec());
        owner
            .client
            .payloads
            .insert(PASSWORD_MANAGER_HINT_MIME.to_owned(), b"secret".to_vec());
        let src = owner
            .client
            .dc_mgr
            .as_ref()
            .expect("dc_mgr")
            .create_data_source(&owner.qh, ());
        src.offer("text/plain;charset=utf-8".to_owned());
        src.offer(PASSWORD_MANAGER_HINT_MIME.to_owned());
        owner
            .client
            .dc_dev
            .as_ref()
            .expect("dc_dev")
            .set_selection(Some(&src));

        self.pump(&mut owner);
        self.pump(ext);
        self.pump(&mut wlr.peer);
        // Compositor MUST immediately mark selection sensitive, zero prior cache, and NEVER read it.
        assert!(
            self.state
                .clipboard_persistence
                .is_active_source_sensitive(),
            "active selection must be marked sensitive"
        );
        assert_eq!(
            self.state.clipboard_persistence.cached_bytes(),
            0,
            "persistence cache must hold ZERO bytes on sensitive selection"
        );
        assert!(
            self.state.clipboard_persistence.cached_mimes().is_empty(),
            "persistence cache must hold ZERO MIME entries on sensitive selection"
        );
        assert!(
            owner.client.send_requests.is_empty(),
            "compositor must NEVER send eager snapshot read requests for secret selections"
        );

        // Both data-control watchers MUST receive `x-kde-passwordManagerHint` so
        // `ClipboardHistoryService` skips recording.
        let ext_mimes = ext.client.offers.current_mimes();
        assert!(
            ext_mimes.iter().any(|m| m == PASSWORD_MANAGER_HINT_MIME),
            "ext_data_control watcher must observe {PASSWORD_MANAGER_HINT_MIME}, got {ext_mimes:?}"
        );
        wlr.assert_hint();
    }

    pub(super) fn check_secret_disconnect(
        &mut self,
        ext: &mut Watcher,
        wlr: &mut InProcessWatcher,
    ) {
        // Pump compositor + watchers after Client A exits.
        for _ in 0..6 {
            self.display
                .dispatch_clients(&mut self.state)
                .expect("dispatch");
            let _ = self.state.poll_clipboard_persistence();
            self.display.flush_clients().expect("flush");
        }

        self.pump(ext);
        self.pump(&mut wlr.peer);
        assert_eq!(
            self.state.clipboard_persistence.cached_bytes(),
            0,
            "cache must hold zero bytes after password manager disconnects"
        );
        assert!(
            self.state.clipboard_persistence.cached_mimes().is_empty(),
            "cached mimes must remain empty after password manager disconnects"
        );
        assert!(
            ext.client.offers.current.is_none(),
            "clipboard must be cleared (empty) after password manager disconnects (persistence={:?}, ext_events={}, ext_offer={:?})",
            self.state.clipboard_persistence,
            ext.client.offers.events,
            ext.client.offers.current
        );
        wlr.assert_cleared();
    }

    pub(super) fn publish_oversized(&mut self, watcher: &mut Watcher) {
        let mut owner = self.watcher("A pair", "insert A", "A conn");
        let oversized_len = MAX_PERSISTED_MIME_BYTES + 64 * 1024;
        owner
            .client
            .streamed_payloads
            .insert("application/octet-stream".to_owned(), oversized_len);
        let src = owner
            .client
            .dc_mgr
            .as_ref()
            .expect("dc_mgr")
            .create_data_source(&owner.qh, ());
        src.offer("application/octet-stream".to_owned());
        owner
            .client
            .dc_dev
            .as_ref()
            .expect("dc_dev")
            .set_selection(Some(&src));

        let dl = Instant::now() + Duration::from_secs(3);
        while owner.client.send_requests.is_empty() && Instant::now() < dl {
            self.pump(&mut owner);
        }
        assert_eq!(owner.client.send_requests, vec!["application/octet-stream"]);

        // Ensure `watcher` observes Client A's live selection BEFORE Client A disconnects so the
        // post-disconnect `Some -> None` clear transition is genuinely exercised.
        self.pump(watcher);
        assert!(
            watcher.client.offers.current.is_some(),
            "watcher must observe Client A's live oversized selection before disconnect"
        );
        assert!(
            watcher
                .client
                .offers
                .current_mimes()
                .contains(&"application/octet-stream".to_owned()),
            "watcher must observe application/octet-stream MIME, got {:?}",
            watcher.client.offers.current_mimes()
        );

        // Wait deterministically for the writer thread to finish (the snapshot worker closes the
        // pipe immediately upon exceeding `MAX_PERSISTED_MIME_BYTES`).
        for handle in owner.client.stream_threads.drain(..) {
            handle.join().expect("join oversized writer thread");
        }
        // Disconnect A so the compositor immediately clears selection once the oversized snapshot
        // completes (proving zero bytes were cached and no stale offer lingers).
    }

    pub(super) fn check_oversized_disconnect(&mut self, watcher: &mut Watcher) {
        let clear_deadline = Instant::now() + Duration::from_secs(2);
        while watcher.client.offers.current.is_some() && Instant::now() < clear_deadline {
            self.pump(watcher);
            if watcher.client.offers.current.is_some() {
                thread::sleep(Duration::from_millis(5));
            }
        }
        assert_eq!(
            self.state.clipboard_persistence.cached_bytes(),
            0,
            "single MIME payload > 8 MiB must NOT be cached"
        );
        assert!(self.state.clipboard_persistence.cached_mimes().is_empty());
        assert!(
            watcher.client.offers.current.is_none(),
            "disconnecting owner of oversized > 8 MiB payload must leave clipboard empty"
        );
    }

    pub(super) fn check_total_cap(&mut self) {
        let mut owner = self.watcher("B pair", "insert B", "B conn");
        let six_mib = 6 * 1024 * 1024;
        for mime in ["text/plain;charset=utf-8", "text/html", "image/png"] {
            owner
                .client
                .streamed_payloads
                .insert(mime.to_owned(), six_mib);
        }
        let src = owner
            .client
            .dc_mgr
            .as_ref()
            .expect("dc_mgr")
            .create_data_source(&owner.qh, ());
        src.offer("text/plain;charset=utf-8".to_owned());
        src.offer("text/html".to_owned());
        src.offer("image/png".to_owned());
        owner
            .client
            .dc_dev
            .as_ref()
            .expect("dc_dev")
            .set_selection(Some(&src));

        let dl = Instant::now() + Duration::from_secs(3);
        while owner.client.send_requests.len() < 3 && Instant::now() < dl {
            self.pump(&mut owner);
        }
        assert_eq!(owner.client.send_requests.len(), 3);

        for handle in owner.client.stream_threads.drain(..) {
            handle.join().expect("join 6 MiB writer thread");
        }

        let snap_dl = Instant::now() + Duration::from_secs(3);
        while self.state.clipboard_persistence.cached_bytes() == 0 && Instant::now() < snap_dl {
            let _ = self.state.poll_clipboard_persistence();
            thread::sleep(Duration::from_millis(5));
        }

        let cached = self.state.clipboard_persistence.cached_bytes();
        assert!(
            cached > 0 && cached <= MAX_PERSISTED_CLIPBOARD_BYTES,
            "cached clipboard bytes ({cached}) must stay strictly within 1..={MAX_PERSISTED_CLIPBOARD_BYTES}"
        );
        assert!(
            self.state.clipboard_persistence.cached_mimes().len() <= 2,
            "at most two 6 MiB MIMEs fit inside 16 MiB cap, got {:?}",
            self.state.clipboard_persistence.cached_mimes()
        );
    }

    pub(super) fn check_responsive(&mut self) {
        let ping: App = self.connect("ping pair", "insert ping client", "ping conn");
        assert!(
            ping.client.compositor.is_some(),
            "compositor must remain completely responsive after bounded-cap enforcement"
        );
    }
}
