// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn shell_host_event_loop_exits_cleanly_on_calloop_signal_pipe_event() {
    use crate::signals::ReceivedSignal;

    let (mut runtime, records) = new_test_host(DisplayCutouts::empty());
    let bar_spec = SurfaceSpec::bar("bar:DP-1", BarEdge::Top, 30.0);
    runtime
        .mount_panel(build_mock_panel(bar_spec, "DP-1"), None)
        .expect("mount bar panel");
    assert_eq!(runtime.panels.len(), 1);

    let mut event_loop: EventLoop<HostRuntime<MockHostTransport>> =
        EventLoop::try_new().expect("create event loop");
    let (watcher, trigger) = ShutdownSignalWatcher::new_pipe_only().expect("pipe-only watcher");
    register_signal_source(&event_loop.handle(), Arc::new(watcher))
        .expect("register signal source");

    let sender_thread = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(15));
        trigger
            .trigger(ReceivedSignal::Term)
            .expect("trigger SIGTERM on pipe");
    });

    let mut flushes = 0usize;
    let result = run_event_loop(&mut event_loop, &mut runtime, || {
        flushes += 1;
        Ok(())
    });
    sender_thread.join().expect("signal sender thread finished");

    assert!(
        result.is_ok(),
        "ShellHost event loop must exit cleanly with Ok(()) on POSIX signal: {result:?}"
    );
    assert!(runtime.should_quit);
    assert!(
        runtime.panels.is_empty(),
        "runtime.shutdown() must tear down mounted panels on signal exit"
    );
    assert_eq!(
        records.lock().expect("records lock").destroyed_panels,
        vec!["bar:DP-1".to_owned()]
    );
    assert!(
        flushes >= 1,
        "final Wayland flush must execute during signal shutdown"
    );
}

#[test]
fn shell_host_event_loop_exits_cleanly_on_compositor_disconnect_after_quit_session() {
    let (mut runtime, records) = new_test_host(DisplayCutouts::empty());
    let (action_tx, action_rx) = channel::channel::<ShellAction>();
    let mut event_loop: EventLoop<HostRuntime<MockHostTransport>> =
        EventLoop::try_new().expect("create event loop");
    event_loop
        .handle()
        .insert_source(
            action_rx,
            |event, _, rt: &mut HostRuntime<MockHostTransport>| match event {
                ChannelEvent::Msg(action) => rt.handle_action(action),
                ChannelEvent::Closed => rt.should_quit = true,
            },
        )
        .expect("insert action source");

    action_tx
        .send(ShellAction::QuitSession)
        .expect("queue QuitSession");

    let mut flush_calls = 0usize;
    let result = run_event_loop(&mut event_loop, &mut runtime, || {
        flush_calls += 1;
        if flush_calls == 1 {
            // Simulate compositor closing the Wayland socket right after receiving quit_session.
            Err(wayland_client::backend::WaylandError::Io(
                std::io::Error::new(std::io::ErrorKind::BrokenPipe, "compositor exited"),
            ))
        } else {
            Ok(())
        }
    });

    assert!(
        result.is_ok(),
        "compositor disconnect after QuitSession must return Ok(()): {result:?}"
    );
    assert_eq!(records.lock().expect("records lock").quit_session_calls, 1);
    assert!(runtime.session_quit_requested);
    assert!(!runtime.should_quit);
}

#[test]
fn shell_host_event_loop_dispatch_error_after_quit_session_returns_ok_and_shuts_down() {
    use std::io::Write;
    use std::os::unix::net::UnixStream;

    let (mut runtime, records) = new_test_host(DisplayCutouts::empty());
    let bar_spec = SurfaceSpec::bar("bar:DP-1", BarEdge::Top, 30.0);
    runtime
        .mount_panel(build_mock_panel(bar_spec, "DP-1"), None)
        .expect("mount bar panel");
    assert_eq!(runtime.panels.len(), 1);

    let (action_tx, action_rx) = channel::channel::<ShellAction>();
    let (disconnect_read, mut disconnect_write) = UnixStream::pair().expect("socketpair");
    disconnect_read
        .set_nonblocking(true)
        .expect("nonblocking read end");

    let mut event_loop: EventLoop<HostRuntime<MockHostTransport>> =
        EventLoop::try_new().expect("create event loop");
    event_loop
        .handle()
        .insert_source(
            action_rx,
            |event, _, rt: &mut HostRuntime<MockHostTransport>| match event {
                ChannelEvent::Msg(action) => rt.handle_action(action),
                ChannelEvent::Closed => rt.should_quit = true,
            },
        )
        .expect("insert action source");
    event_loop
        .handle()
        .insert_source(
            Generic::new(disconnect_read, Interest::READ, Mode::Level),
            |_, _, _: &mut HostRuntime<MockHostTransport>| -> std::io::Result<PostAction> {
                Err(std::io::Error::new(
                    std::io::ErrorKind::BrokenPipe,
                    "compositor disconnected",
                ))
            },
        )
        .expect("insert failing dispatch source");

    action_tx
        .send(ShellAction::QuitSession)
        .expect("queue QuitSession");

    let mut flush_calls = 0usize;
    let result = run_event_loop(&mut event_loop, &mut runtime, || {
        flush_calls += 1;
        if flush_calls == 1 {
            // Trigger the dispatch BrokenPipe error on the next iteration after QuitSession.
            disconnect_write
                .write_all(b"X")
                .expect("wake failing dispatch source");
        }
        Ok(())
    });

    assert!(
        result.is_ok(),
        "dispatch error after QuitSession must exit cleanly with Ok(()): {result:?}"
    );
    assert!(runtime.session_quit_requested);
    assert!(!runtime.should_quit);
    assert!(
        runtime.panels.is_empty(),
        "runtime.shutdown() must tear down mounted panels on post-QuitSession dispatch error"
    );
    let rec = records.lock().expect("records lock");
    assert_eq!(rec.quit_session_calls, 1);
    assert_eq!(rec.destroyed_panels, vec!["bar:DP-1".to_owned()]);
}

#[test]
fn shell_host_event_loop_dispatch_error_without_quit_session_returns_err_and_shuts_down() {
    use std::io::Write;
    use std::os::unix::net::UnixStream;

    let (mut runtime, records) = new_test_host(DisplayCutouts::empty());
    let bar_spec = SurfaceSpec::bar("bar:DP-1", BarEdge::Top, 30.0);
    runtime
        .mount_panel(build_mock_panel(bar_spec, "DP-1"), None)
        .expect("mount bar panel");
    assert_eq!(runtime.panels.len(), 1);

    let (disconnect_read, mut disconnect_write) = UnixStream::pair().expect("socketpair");
    disconnect_read
        .set_nonblocking(true)
        .expect("nonblocking read end");
    disconnect_write
        .write_all(b"X")
        .expect("wake failing dispatch source");

    let mut event_loop: EventLoop<HostRuntime<MockHostTransport>> =
        EventLoop::try_new().expect("create event loop");
    event_loop
        .handle()
        .insert_source(
            Generic::new(disconnect_read, Interest::READ, Mode::Level),
            |_, _, _: &mut HostRuntime<MockHostTransport>| -> std::io::Result<PostAction> {
                Err(std::io::Error::new(
                    std::io::ErrorKind::BrokenPipe,
                    "compositor disconnected",
                ))
            },
        )
        .expect("insert failing dispatch source");

    let result = run_event_loop(&mut event_loop, &mut runtime, || Ok(()));

    assert!(
        matches!(result, Err(ShellHostError::EventLoop(_))),
        "unexpected dispatch error without QuitSession must return Err(ShellHostError::EventLoop(_)): {result:?}"
    );
    assert!(!runtime.session_quit_requested);
    assert!(!runtime.should_quit);
    assert!(
        runtime.panels.is_empty(),
        "runtime.shutdown() must still tear down mounted panels on dispatch error"
    );
    let rec = records.lock().expect("records lock");
    assert_eq!(rec.quit_session_calls, 0);
    assert_eq!(rec.destroyed_panels, vec!["bar:DP-1".to_owned()]);
}

#[test]
fn shell_host_event_loop_continues_on_wayland_flush_would_block() {
    let (mut runtime, records) = new_test_host(DisplayCutouts::empty());
    let (action_tx, action_rx) = channel::channel::<ShellAction>();
    let mut event_loop: EventLoop<HostRuntime<MockHostTransport>> =
        EventLoop::try_new().expect("create event loop");
    event_loop
        .handle()
        .insert_source(
            action_rx,
            |event, _, rt: &mut HostRuntime<MockHostTransport>| match event {
                ChannelEvent::Msg(action) => rt.handle_action(action),
                ChannelEvent::Closed => rt.should_quit = true,
            },
        )
        .expect("insert action source");

    action_tx
        .send(ShellAction::QuitSession)
        .expect("queue QuitSession");

    let mut flush_calls = 0usize;
    let result = run_event_loop(&mut event_loop, &mut runtime, || {
        flush_calls += 1;
        match flush_calls {
            1 => {
                // Simulate temporary send-buffer backpressure; loop must continue, not exit.
                action_tx
                    .send(ShellAction::RequestRedraw)
                    .expect("queue follow-up action");
                Err(wayland_client::backend::WaylandError::Io(
                    std::io::Error::new(std::io::ErrorKind::WouldBlock, "send buffer full"),
                ))
            }
            2 => Err(wayland_client::backend::WaylandError::Io(
                std::io::Error::new(std::io::ErrorKind::BrokenPipe, "compositor exited"),
            )),
            _ => Ok(()),
        }
    });

    assert!(
        result.is_ok(),
        "WouldBlock followed by post-QuitSession disconnect must return Ok(()): {result:?}"
    );
    assert!(
        flush_calls >= 2,
        "run_event_loop must continue after WouldBlock instead of breaking on first flush"
    );
    assert_eq!(records.lock().expect("records lock").quit_session_calls, 1);
}

#[test]
fn commit_pending_frames_does_not_spuriously_wake_a11y_ping_source() {
    let (mut runtime, _records) = new_test_host(DisplayCutouts::empty());
    let bar_spec = SurfaceSpec::bar("bar:DP-1", BarEdge::Top, 30.0);
    runtime
        .mount_panel(build_mock_panel(bar_spec, "DP-1"), None)
        .expect("mount bar panel");

    let (ping, source) = calloop::ping::make_ping().expect("create a11y ping");
    let wake_cb = super::super::a11y::wake_callback(&ping);
    runtime.a11y_wake = Some(ping);

    let mut event_loop: EventLoop<HostRuntime<MockHostTransport>> =
        EventLoop::try_new().expect("create event loop");
    register_a11y_source(&event_loop.handle(), source).expect("register a11y source");

    runtime.commit_pending_frames();
    runtime.commit_pending_frames();

    let started = Instant::now();
    event_loop
        .dispatch(Some(Duration::from_millis(40)), &mut runtime)
        .expect("dispatch should block without spurious a11y wake");
    let elapsed = started.elapsed();
    assert!(
        elapsed >= Duration::from_millis(25),
        "dispatch returned too early ({elapsed:?}); a11y_wake spuriously woke the event loop"
    );

    let cb_clone = Arc::clone(&wake_cb);
    drop(cb_clone);
    drop(wake_cb);
    let started = Instant::now();
    event_loop
        .dispatch(Some(Duration::from_millis(40)), &mut runtime)
        .expect("dispatch should block after dropping wake callbacks");
    assert!(started.elapsed() >= Duration::from_millis(25));

    let wake_cb = super::super::a11y::wake_callback(runtime.a11y_wake.as_ref().expect("a11y ping"));
    wake_cb();
    let started = Instant::now();
    event_loop
        .dispatch(Some(Duration::from_millis(500)), &mut runtime)
        .expect("dispatch should wake immediately on explicit a11y ping");
    assert!(started.elapsed() < Duration::from_millis(250));
}
