// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn client_state_sandboxing_is_fail_closed_and_tracks_security_context() {
    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut dh = display.handle();

    // Regular client -> not sandboxed.
    let (srv_reg, _cli_reg) = UnixStream::pair().expect("pair");
    let reg_client = dh
        .insert_client(srv_reg, Arc::new(ClientState::default()))
        .expect("insert regular client");
    assert!(!client_is_sandboxed(&reg_client));

    // Trusted shell client -> not sandboxed.
    let (srv_shell, _cli_shell) = UnixStream::pair().expect("pair");
    let shell_client = dh
        .insert_client(srv_shell, Arc::new(ClientState::trusted_shell()))
        .expect("insert trusted shell client");
    assert!(!client_is_sandboxed(&shell_client));

    // Sandboxed client -> sandboxed and never trusted shell.
    let ctx = SecurityContext {
        sandbox_engine: Some("flatpak".to_owned()),
        app_id: Some("org.example.App".to_owned()),
        instance_id: Some("inst-1".to_owned()),
        creator_client_id: reg_client.id(),
    };
    let sandbox_state = ClientState::sandboxed(ctx);
    assert!(sandbox_state.is_sandboxed());
    assert!(!sandbox_state.is_trusted_shell);
    let (srv_sbx, _cli_sbx) = UnixStream::pair().expect("pair");
    let sbx_client = dh
        .insert_client(srv_sbx, Arc::new(sandbox_state))
        .expect("insert sandboxed client");
    assert!(client_is_sandboxed(&sbx_client));

    // Client without ClientState attachment (e.g. XWaylandClientData) -> fail-closed sandboxed.
    struct OtherClientData;
    impl ClientData for OtherClientData {}
    let (srv_other, _cli_other) = UnixStream::pair().expect("pair");
    let other_client = dh
        .insert_client(srv_other, Arc::new(OtherClientData))
        .expect("insert non-ClientState client");
    assert!(client_is_sandboxed(&other_client));

    let _ = display.flush_clients();
}

#[test]
fn settings_socket_path_uses_private_uid_fallback_when_runtime_dir_unset_or_blank() {
    let explicit = Path::new("/run/user/1000");
    assert_eq!(
        settings_socket_path_with_uid(Some(explicit), 1000),
        explicit.join(SETTINGS_SOCKET_NAME)
    );

    let fallback = settings_socket_path_with_uid(None, 4242);
    let expected_fallback = kylver_protocol::ipc::private_fallback_runtime_dir_with_uid(4242)
        .join(SETTINGS_SOCKET_NAME);
    assert_eq!(fallback, expected_fallback);
    assert_ne!(fallback, PathBuf::from("/tmp").join(SETTINGS_SOCKET_NAME));
    assert!(
        fallback
            .parent()
            .and_then(|p| p.file_name())
            .is_some_and(|name| name == "kylver-runtime-4242"),
        "fallback socket must live inside private kylver-runtime-<uid> directory: {}",
        fallback.display()
    );

    // Whitespace-only XDG_RUNTIME_DIR also falls back to private per-UID directory.
    assert_eq!(
        settings_socket_path_with_uid(Some(Path::new("   ")), 4242),
        expected_fallback
    );
    assert_eq!(
        settings_socket_path_with(None),
        kylver_protocol::ipc::private_fallback_runtime_dir().join(SETTINGS_SOCKET_NAME)
    );
}

#[test]
fn spawn_process_effect_redirects_stdio_to_dev_null() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let out_path = tmp.path().join("child_fds.txt");
    let tmp_path = tmp.path().join("child_fds.txt.tmp");

    let (_display, mut state) = test_state("kylver-spawn-stdio-test", Size::new(1280, 720));

    let script = format!(
        "fd0=$(readlink /proc/$$/fd/0); fd1=$(readlink /proc/$$/fd/1); fd2=$(readlink /proc/$$/fd/2); printf '%s\\n%s\\n%s\\n' \"$fd0\" \"$fd1\" \"$fd2\" > '{}' && mv '{}' '{}'",
        tmp_path.display(),
        tmp_path.display(),
        out_path.display()
    );
    state.dispatch(Action::Spawn {
        program: "/bin/sh".to_owned(),
        args: vec!["-c".to_owned(), script],
    });

    let deadline = Instant::now() + Duration::from_secs(5);
    while !out_path.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    let contents =
        std::fs::read_to_string(&out_path).expect("spawned child must record /proc/$$/fd/{0,1,2}");
    let lines: Vec<&str> = contents.lines().collect();
    assert_eq!(
        lines,
        vec!["/dev/null", "/dev/null", "/dev/null"],
        "Effect::SpawnProcess child must have /dev/null for stdin, stdout, and stderr"
    );
}

#[test]
fn scrub_user_app_env_removes_private_socket_and_allocator_tuning() {
    let mut cmd = std::process::Command::new("/bin/true");
    crate::state::effects::scrub_user_app_env(&mut cmd);
    let envs: Vec<_> = cmd.get_envs().collect();
    for key in [
        "WAYLAND_SOCKET",
        "MALLOC_ARENA_MAX",
        "MALLOC_MMAP_THRESHOLD_",
        "__GL_4718a5",
    ] {
        assert!(
            envs.iter()
                .any(|(k, v)| *k == std::ffi::OsStr::new(key) && v.is_none()),
            "user app launch must strip {key}"
        );
    }
}
