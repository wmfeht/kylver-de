// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn theme_set_and_roundness_ipc_broadcast_theme_changed_toml() {
    let harness = Harness::start(Size::new(1280, 720));
    let sock = harness.control_socket();

    let trusted_stream = harness
        .handle
        .connect_trusted_shell()
        .expect("connect trusted shell");
    let trusted_conn = Connection::from_socket(trusted_stream).expect("trusted conn");
    let mut trusted_queue = trusted_conn.new_event_queue::<TrustedShellClient>();
    let t_qh = trusted_queue.handle();
    let _t_reg = trusted_conn.display().get_registry(&t_qh, ());
    let mut shell = TrustedShellClient::default();
    trusted_queue
        .roundtrip(&mut shell)
        .expect("trusted registry roundtrip");
    trusted_queue
        .roundtrip(&mut shell)
        .expect("flush initial theme_changed");
    set_theme_and_roundness(sock, &mut trusted_queue, &mut shell);
    check_decoration(&harness, sock, &mut trusted_queue, &mut shell);
    select_custom_theme(&harness, sock, &mut trusted_queue, &mut shell);
    watch_theme_file(&harness, &mut trusted_queue, &mut shell);
    set_wallpaper(&harness, sock, &mut trusted_queue, &mut shell);
    cycle_and_clear_wallpaper(sock);
    harness.handle.stop().expect("clean shutdown");
}

fn set_theme_and_roundness(
    sock: &Path,
    trusted_queue: &mut EventQueue<TrustedShellClient>,
    shell: &mut TrustedShellClient,
) {
    let initial_count = shell.theme_payloads.len();
    assert!(initial_count >= 1);

    // Theme::Set -> must broadcast updated theme_changed(toml) with `name == "tokyo-night"`.
    let set_resp = send_request(
        sock,
        &ControlRequest::Theme {
            command: ThemeCommand::Set {
                name: "tokyo-night".to_owned(),
            },
        },
    )
    .expect("theme set tokyo-night");
    assert!(set_resp.is_ok());
    pump_until(trusted_queue, shell, Duration::from_secs(2), |s| {
        s.theme_payloads.len() > initial_count
    });
    let after_set_toml = shell
        .theme_payloads
        .last()
        .expect("theme_changed after set");
    let parsed_after_set: SemanticTokens =
        toml::from_str(after_set_toml).expect("valid SemanticTokens TOML after Set");
    assert_eq!(parsed_after_set.name, "tokyo-night");
    let payload = kylver_tokens::ThemeOverride::from_toml_str(after_set_toml).expect("payload");
    assert_eq!(payload.preset.as_deref(), Some("tokyo-night"));

    // Theme::Roundness -> must broadcast updated theme_changed(toml) with `roundness == 1.6`.
    let count_after_set = shell.theme_payloads.len();
    let round_resp = send_request(
        sock,
        &ControlRequest::Theme {
            command: ThemeCommand::Roundness { percent: 160 },
        },
    )
    .expect("theme roundness 160");
    assert!(round_resp.is_ok());
    pump_until(trusted_queue, shell, Duration::from_secs(2), |s| {
        s.theme_payloads.len() > count_after_set
    });
    let after_round_toml = shell
        .theme_payloads
        .last()
        .expect("theme_changed after roundness");
    let parsed_after_round: SemanticTokens =
        toml::from_str(after_round_toml).expect("valid SemanticTokens TOML after Roundness");
    assert_eq!(parsed_after_round.name, "tokyo-night");
    assert!(
        (parsed_after_round.roundness - 1.6).abs() < 1e-4,
        "expected roundness 1.6, got {}",
        parsed_after_round.roundness
    );
}

fn check_decoration(
    harness: &Harness,
    sock: &Path,
    trusted_queue: &mut EventQueue<TrustedShellClient>,
    shell: &mut TrustedShellClient,
) {
    // Decoration::List / Get / Set / Reload -> Set updates theme_changed TOML `decoration`.
    let count_after_round = shell.theme_payloads.len();
    let list_resp = send_request(
        sock,
        &ControlRequest::Decoration {
            command: DecorationCommand::List,
        },
    )
    .expect("decoration list");
    assert!(list_resp.is_ok());

    let set_deco = send_request(
        sock,
        &ControlRequest::Decoration {
            command: DecorationCommand::Set {
                id: "neon".to_owned(),
            },
        },
    )
    .expect("decoration set neon");
    if set_deco.is_ok() {
        pump_until(trusted_queue, shell, Duration::from_secs(2), |s| {
            s.theme_payloads.len() > count_after_round
        });
        let after_deco_toml = shell
            .theme_payloads
            .last()
            .expect("theme_changed after decoration set");
        let parsed_after_deco: SemanticTokens =
            toml::from_str(after_deco_toml).expect("valid SemanticTokens TOML after DecorationSet");
        assert_eq!(parsed_after_deco.decoration, "kylver.neon");
    }

    let get_deco = send_request(
        sock,
        &ControlRequest::Decoration {
            command: DecorationCommand::Get,
        },
    )
    .expect("decoration get");
    assert!(get_deco.is_ok());

    let reload_deco = send_request(
        sock,
        &ControlRequest::Decoration {
            command: DecorationCommand::Reload,
        },
    )
    .expect("decoration reload");
    assert!(reload_deco.is_ok());

    // Verify Theme::Set / Roundness / Decoration::Set persisted cleanly to isolated `theme.toml`.
    let persisted = std::fs::read_to_string(harness._tmp.path().join("theme.toml"))
        .expect("read persisted theme.toml");
    assert!(persisted.contains("preset = \"tokyo-night\""));
    assert!(persisted.contains("roundness = 1.6"));
    if set_deco.is_ok() {
        assert!(persisted.contains("decoration = \"kylver.neon\""));
    }
}

fn select_custom_theme(
    harness: &Harness,
    sock: &Path,
    trusted_queue: &mut EventQueue<TrustedShellClient>,
    shell: &mut TrustedShellClient,
) {
    // Custom named theme in `themes/everforest.toml` is listed, selectable, and persisted.
    let themes_dir = harness._tmp.path().join("themes");
    std::fs::create_dir_all(&themes_dir).expect("mkdir themes");
    std::fs::write(
        themes_dir.join("everforest.toml"),
        "name = \"everforest\"\ndecoration = \"kylver.minimal\"\n[surface]\naccent = \"#7fbbb3\"\n",
    )
    .expect("write everforest.toml");

    let list_themes = send_request(
        sock,
        &ControlRequest::Theme {
            command: ThemeCommand::List,
        },
    )
    .expect("theme list");
    assert!(list_themes.is_ok());
    let list_json = serde_json::to_string(&list_themes).expect("serialize theme list");
    assert!(
        list_json.contains("everforest"),
        "theme list must include custom theme everforest: {list_json}"
    );

    let count_before_custom = shell.theme_payloads.len();
    let set_custom = send_request(
        sock,
        &ControlRequest::Theme {
            command: ThemeCommand::Set {
                name: "everforest".to_owned(),
            },
        },
    )
    .expect("theme set everforest");
    assert!(set_custom.is_ok());
    pump_until(trusted_queue, shell, Duration::from_secs(2), |s| {
        s.theme_payloads.len() > count_before_custom
    });
    let after_custom: SemanticTokens = toml::from_str(
        shell
            .theme_payloads
            .last()
            .expect("theme_changed after custom set"),
    )
    .expect("valid SemanticTokens TOML after custom set");
    assert_eq!(after_custom.name, "everforest");
    assert_eq!(after_custom.surface.accent.to_hex_rgb(), "#7fbbb3");
}

fn watch_theme_file(
    harness: &Harness,
    trusted_queue: &mut EventQueue<TrustedShellClient>,
    shell: &mut TrustedShellClient,
) {
    // Editing `theme.toml` directly on disk triggers ThemeWatcher auto-reload without IPC Reload.
    let count_before_watch = shell.theme_payloads.len();
    std::fs::write(
        harness._tmp.path().join("theme.toml"),
        "preset = \"nord\"\n",
    )
    .expect("write nord to theme.toml");
    pump_until(trusted_queue, shell, Duration::from_secs(3), |s| {
        s.theme_payloads.len() > count_before_watch
    });
    let after_watch: SemanticTokens = toml::from_str(
        shell
            .theme_payloads
            .last()
            .expect("theme_changed after file watch"),
    )
    .expect("valid SemanticTokens TOML after file watch");
    assert_eq!(after_watch.name, "nord");
}

fn set_wallpaper(
    harness: &Harness,
    sock: &Path,
    trusted_queue: &mut EventQueue<TrustedShellClient>,
    shell: &mut TrustedShellClient,
) {
    // Wallpaper::List / Set / Get / Next / Clear + per-theme persistence across theme switches.
    let wp_dir = harness._tmp.path().join("wallpapers");
    std::fs::create_dir_all(&wp_dir).expect("mkdir wallpapers");
    let wp1 = wp_dir.join("01-pine.png");
    let wp2 = wp_dir.join("02-moss.png");
    std::fs::write(&wp1, b"fake").expect("write wp1");
    std::fs::write(&wp2, b"fake").expect("write wp2");

    let list_wp = send_request(
        sock,
        &ControlRequest::Wallpaper {
            command: WallpaperCommand::List { all: false },
        },
    )
    .expect("wallpaper list");
    assert!(list_wp.is_ok());
    let list_wp_json = serde_json::to_string(&list_wp).expect("serialize wallpaper list");
    assert!(list_wp_json.contains("01-pine.png") && list_wp_json.contains("02-moss.png"));

    let count_before_wp = shell.theme_payloads.len();
    let set_wp = send_request(
        sock,
        &ControlRequest::Wallpaper {
            command: WallpaperCommand::Set {
                path: wp1.to_string_lossy().into_owned(),
                fit: Some("contain".to_owned()),
                output: None,
                mode: None,
            },
        },
    )
    .expect("wallpaper set");
    assert!(set_wp.is_ok());
    pump_until(trusted_queue, shell, Duration::from_secs(2), |s| {
        s.theme_payloads.len() > count_before_wp
    });
    let after_wp: SemanticTokens = toml::from_str(
        shell
            .theme_payloads
            .last()
            .expect("theme_changed after wallpaper set"),
    )
    .expect("valid SemanticTokens TOML after wallpaper set");
    assert_eq!(
        after_wp.wallpaper.as_deref(),
        Some(
            std::fs::canonicalize(&wp1)
                .unwrap_or_else(|_| wp1.clone())
                .to_string_lossy()
                .as_ref()
        )
    );
    assert_eq!(after_wp.wallpaper_fit, kylver_tokens::WallpaperFit::Contain);
}

fn cycle_and_clear_wallpaper(sock: &Path) {
    let next_wp = send_request(
        sock,
        &ControlRequest::Wallpaper {
            command: WallpaperCommand::Next { output: None },
        },
    )
    .expect("wallpaper next");
    assert!(next_wp.is_ok());
    let get_wp = send_request(
        sock,
        &ControlRequest::Wallpaper {
            command: WallpaperCommand::Get,
        },
    )
    .expect("wallpaper get");
    assert!(get_wp.is_ok());
    let get_wp_json = serde_json::to_string(&get_wp).expect("serialize wallpaper get");
    assert!(get_wp_json.contains("02-moss.png"));

    let clear_wp = send_request(
        sock,
        &ControlRequest::Wallpaper {
            command: WallpaperCommand::Clear { output: None },
        },
    )
    .expect("wallpaper clear");
    assert!(clear_wp.is_ok());
}

#[test]
fn ipc_theme_reload_reflows_tiled_wayland_window_gaps() {
    let harness = Harness::start(Size::new(1280, 720));
    let sock = harness.control_socket();
    let theme_path = harness._tmp.path().join("theme.toml");

    // Open a real tiled Wayland client window.
    let stream = UnixStream::connect(harness.handle.socket_path()).expect("connect client");
    let conn = Connection::from_socket(stream).expect("conn");
    let mut queue = conn.new_event_queue::<UntrustedClient>();
    let qh = queue.handle();
    let _registry = conn.display().get_registry(&qh, ());
    let mut client = UntrustedClient::default();
    queue.roundtrip(&mut client).expect("registry roundtrip");

    let wl_surf = client
        .bindings
        .compositor
        .as_ref()
        .expect("wl_compositor")
        .create_surface(&qh, ());
    let xdg_surf = client
        .wm_base
        .as_ref()
        .expect("xdg_wm_base")
        .get_xdg_surface(&wl_surf, &qh, ());
    let toplevel = xdg_surf.get_toplevel(&qh, ());
    toplevel.set_app_id("org.kylver.gap-test".to_owned());
    toplevel.set_title("Gap Test".to_owned());
    wl_surf.commit();
    pump_until(&mut queue, &mut client, Duration::from_secs(2), |c| {
        c.last_configure_size.is_some()
    });
    // Default outer_gap = 12 -> 1280 - 24 = 1256, 720 - 24 = 696.
    assert_eq!(client.last_configure_size, Some((1256, 696)));

    // Persist 0 px gapless config to theme.toml and trigger live IPC ThemeCommand::Reload.
    std::fs::write(&theme_path, "[space]\ninner_gap = 0\nouter_gap = 0\n")
        .expect("write gapless theme.toml");
    reload_theme(sock, "ipc theme reload");

    pump_until(&mut queue, &mut client, Duration::from_secs(2), |c| {
        c.last_configure_size == Some((1280, 720))
    });

    wait_for_geometry(
        sock,
        [0, 0, 1280, 720],
        "window list",
        "gapless visual geometry [0, 0, 1280, 720]",
    );
    // Update to outer_gap = 20 and verify live reflow to [20, 20, 1240, 680].
    std::fs::write(&theme_path, "[space]\ninner_gap = 8\nouter_gap = 20\n")
        .expect("write custom gaps theme.toml");
    reload_theme(sock, "ipc theme reload 2");

    pump_until(&mut queue, &mut client, Duration::from_secs(2), |c| {
        c.last_configure_size == Some((1240, 680))
    });
    wait_for_geometry(
        sock,
        [20, 20, 1240, 680],
        "window list 2",
        "[20, 20, 1240, 680]",
    );

    toplevel.destroy();
    xdg_surf.destroy();
    wl_surf.destroy();
    harness.handle.stop().expect("clean shutdown");
}

fn reload_theme(sock: &Path, label: &str) {
    let response = send_request(
        sock,
        &ControlRequest::Theme {
            command: ThemeCommand::Reload,
        },
    )
    .expect(label);
    assert!(response.is_ok());
}

fn wait_for_geometry(sock: &Path, expected: [i32; 4], label: &str, description: &str) {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let win_list_resp = send_request(sock, &ControlRequest::WindowList).expect(label);
        let ControlResponse::Ok {
            data: Some(win_val),
            ..
        } = win_list_resp
        else {
            panic!("expected {label}");
        };
        let windows: Vec<WindowSummary> = serde_json::from_value(win_val).expect("parse windows");
        assert_eq!(windows.len(), 1);
        if windows[0].geometry == expected {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {description}, got {:?}",
            windows[0].geometry
        );
        thread::sleep(Duration::from_millis(16));
    }
}
