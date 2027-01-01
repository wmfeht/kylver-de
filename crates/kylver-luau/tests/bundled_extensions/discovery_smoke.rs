// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn all_bundled_extensions_discover_load_render_and_handle_actions_cleanly() {
    let host = Arc::new(RealisticMockHostBridge::default());
    let mut mgr = bundled_manager(host.clone());
    assert_all_loaded(&mut mgr);
    let monitor_ctx = MonitorCtx {
        monitor_name: "DP-1".to_owned(),
        ..MonitorCtx::default()
    };
    let panel_ctx = PanelCtx {
        monitor_name: "DP-1".to_owned(),
        ..PanelCtx::default()
    };
    check_workspaces(&mut mgr, &host, &monitor_ctx);
    check_clock(&mut mgr, &monitor_ctx);
    check_tray(&mut mgr, &monitor_ctx, &panel_ctx);
    check_audio(&mut mgr, &host, &monitor_ctx, &panel_ctx);
    check_network(&mut mgr, &host, &monitor_ctx, &panel_ctx);
    check_power(&mut mgr, &host, &monitor_ctx, &panel_ctx);
    check_notifications(&mut mgr, &host, &monitor_ctx, &panel_ctx);
    assert_all_active(&mgr);
}

fn assert_all_loaded(mgr: &mut ExtensionManager) {
    let load_errors = mgr.discover_and_load();
    assert!(
        load_errors.is_empty(),
        "expected ZERO load errors across all bundled extensions, got: {load_errors:?}"
    );

    let summaries = mgr.list_extensions();
    let loaded_ids: Vec<&str> = summaries.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(loaded_ids, BUNDLED_EXTENSION_IDS);

    for summary in &summaries {
        assert_eq!(summary.source, ManifestSource::Bundled);
        assert_eq!(
            summary.status,
            ExtensionStatus::Active,
            "extension '{}' failed to activate",
            summary.id
        );
    }
}

fn check_workspaces(
    mgr: &mut ExtensionManager,
    host: &RealisticMockHostBridge,
    monitor_ctx: &MonitorCtx,
) {
    assert!(
        mgr.extension_manifest("kylver.workspaces")
            .expect("workspaces manifest")
            .has_kind(ExtensionKind::Bar)
    );
    let ws_bar = mgr
        .render_bar("kylver.workspaces", monitor_ctx)
        .expect("kylver.workspaces must render bar ViewNode");
    assert_not_error_badge("kylver.workspaces", &ws_bar);
    assert!(
        count_nodes(&ws_bar) >= 7,
        "expected >= 5 slots + occupied ws 6 + layout badge"
    );
    let ws_texts = texts_in(&ws_bar);
    assert!(
        ws_texts.contains(&"Master"),
        "expected Master badge, got {ws_texts:?}"
    );

    mgr.dispatch_action("kylver.workspaces", "switch_workspace", json!({ "id": 2 }))
        .expect("switch_workspace action");
    mgr.dispatch_action("kylver.workspaces", "cycle_layout", Value::Null)
        .expect("cycle_layout action");
    let ws_bar_after = mgr
        .render_bar("kylver.workspaces", monitor_ctx)
        .expect("workspaces rerender");
    assert_not_error_badge("kylver.workspaces", &ws_bar_after);
    let ws_texts_after = texts_in(&ws_bar_after);
    assert!(
        ws_texts_after.contains(&"Dwindle"),
        "expected cycled Dwindle badge, got {ws_texts_after:?}"
    );
    assert_eq!(host.lock_state().active_workspace, 2);
    assert_eq!(host.lock_state().active_layout, "dwindle");
}

fn check_clock(mgr: &mut ExtensionManager, monitor_ctx: &MonitorCtx) {
    let clock_bar = mgr
        .render_bar("kylver.clock", monitor_ctx)
        .expect("kylver.clock must render bar ViewNode");
    assert_not_error_badge("kylver.clock", &clock_bar);
    let clock_texts = texts_in(&clock_bar);
    assert!(
        clock_texts.iter().any(|t| t.contains("09:42")),
        "expected formatted clock time, got {clock_texts:?}"
    );

    mgr.dispatch_action("kylver.clock", "toggle_seconds", Value::Null)
        .expect("toggle_seconds action");
    mgr.dispatch_action("kylver.clock", "cycle_mode", Value::Null)
        .expect("cycle_mode action");
    let clock_bar_after = mgr
        .render_bar("kylver.clock", monitor_ctx)
        .expect("clock rerender");
    let clock_texts_after = texts_in(&clock_bar_after);
    assert!(
        clock_texts_after.iter().any(|t| t.contains("09:42:15")),
        "expected seconds after toggle_seconds, got {clock_texts_after:?}"
    );
}

fn check_tray(mgr: &mut ExtensionManager, monitor_ctx: &MonitorCtx, panel_ctx: &PanelCtx) {
    let tray_bar = mgr
        .render_bar("kylver.tray", monitor_ctx)
        .expect("kylver.tray must render bar ViewNode");
    assert_not_error_badge("kylver.tray", &tray_bar);
    assert!(count_nodes(&tray_bar) >= 3);

    let tray_manage = mgr
        .render_panel("kylver.tray", panel_ctx)
        .expect("kylver.tray must render manage panel ViewNode");
    assert_not_error_badge("kylver.tray", &tray_manage);
    let tray_texts = texts_in(&tray_manage);
    assert!(
        tray_texts.contains(&"Discord"),
        "expected Discord tray item in Manage Tray panel, got {tray_texts:?}"
    );
    assert!(
        !tray_texts.contains(&"NetworkManager"),
        "shell-owned nm-applet should be filtered out by default"
    );

    mgr.dispatch_action(
        "kylver.tray",
        "manage_toggle_pin",
        json!({ "id": "discord" }),
    )
    .expect("manage_toggle_pin");
    mgr.dispatch_action(
        "kylver.tray",
        "item_context_menu",
        json!({
            "id": ":1.42/StatusNotifierItem",
            "item_id": "discord",
            "title": "Discord",
            "has_menu": true
        }),
    )
    .expect("item_context_menu");
    let tray_menu = mgr
        .render_panel("kylver.tray", panel_ctx)
        .expect("kylver.tray must render DBusMenu ViewNode");
    assert_not_error_badge("kylver.tray", &tray_menu);
    let menu_texts = texts_in(&tray_menu);
    assert!(
        menu_texts.contains(&"Open Discord") && menu_texts.contains(&"Quit"),
        "expected cleaned DBusMenu entries, got {menu_texts:?}"
    );
    mgr.dispatch_action("kylver.tray", "menu_click_item", json!({ "menu_id": 1 }))
        .expect("menu_click_item");
}

fn check_audio(
    mgr: &mut ExtensionManager,
    host: &RealisticMockHostBridge,
    monitor_ctx: &MonitorCtx,
    panel_ctx: &PanelCtx,
) {
    let audio_bar = mgr
        .render_bar("kylver.audio", monitor_ctx)
        .expect("kylver.audio must render bar ViewNode");
    assert_not_error_badge("kylver.audio", &audio_bar);

    let audio_panel = mgr
        .render_panel("kylver.audio", panel_ctx)
        .expect("kylver.audio must render panel ViewNode");
    assert_not_error_badge("kylver.audio", &audio_panel);
    let audio_texts = texts_in(&audio_panel);
    assert!(
        audio_texts.contains(&"Built-in Speakers")
            && audio_texts.contains(&"Studio Headphones")
            && audio_texts.contains(&"Firefox"),
        "expected sinks and app stream in audio panel, got {audio_texts:?}"
    );

    mgr.dispatch_action("kylver.audio", "toggle_output_mute", Value::Null)
        .expect("toggle_output_mute");
    assert!(host.lock_state().sink_muted);
    mgr.dispatch_action(
        "kylver.audio",
        "output_volume_change",
        json!({ "value": 85 }),
    )
    .expect("output_volume_change");
    assert!((host.lock_state().sink_volume - 0.85).abs() < 1e-6);
    mgr.dispatch_action("kylver.audio", "set_default_sink", json!({ "id": 43 }))
        .expect("set_default_sink");
    assert_eq!(host.lock_state().default_sink_id, 43);

    let collect_prefixed_keys = |node: &ViewNode, prefix: &str| -> Vec<String> {
        let mut out = Vec::new();
        fn walk(n: &ViewNode, prefix: &str, out: &mut Vec<String>) {
            let key = match n {
                ViewNode::Row { props, .. } | ViewNode::Col { props, .. } => {
                    props.events.key.as_deref()
                }
                _ => None,
            };
            if let Some(k) = key
                && k.starts_with(prefix)
            {
                out.push(k.to_owned());
            }
            for child in view_children(n) {
                walk(child, prefix, out);
            }
        }
        walk(node, prefix, &mut out);
        out
    };
    let panel_after_default = mgr
        .render_panel("kylver.audio", panel_ctx)
        .expect("audio panel after default switch");
    assert_eq!(
        collect_prefixed_keys(&panel_after_default, "sink:"),
        vec!["sink:42", "sink:43"]
    );

    let reordered_and_new = json!({
        "available": true,
        "default_sink_id": 43,
        "default_source_id": 88,
        "sinks": [
            {
                "id": 20, "name": "alsa_output.usb", "description": "USB DAC",
                "volume": 0.5, "volume_pct": 50, "muted": false, "is_default": false, "state": "idle"
            },
            {
                "id": 43, "name": "bluez_output.headphones", "description": "Studio Headphones",
                "volume": 0.8, "volume_pct": 80, "muted": false, "is_default": true, "state": "running"
            },
            {
                "id": 42, "name": "alsa_output.pci.analog-stereo", "description": "Built-in Speakers",
                "volume": 0.85, "volume_pct": 85, "muted": true, "is_default": false, "state": "idle"
            }
        ],
        "sources": [
            {
                "id": 88, "name": "alsa_input.pci.analog-stereo", "description": "Internal Microphone",
                "volume": 0.75, "volume_pct": 75, "muted": false, "is_default": true, "state": "idle"
            }
        ],
        "streams": [
            {
                "id": 50, "name": "audacity", "description": "Capture",
                "app_name": "Audacity", "direction": "record",
                "volume": 1.0, "volume_pct": 100, "muted": false, "state": "running"
            },
            {
                "id": 305, "name": "firefox-audio", "description": "YouTube Music",
                "app_name": "Firefox", "direction": "playback",
                "volume": 0.9, "volume_pct": 90, "muted": false, "state": "running"
            }
        ]
    });
    let touched = mgr.deliver_event("pipewire.changed", reordered_and_new);
    assert!(touched.iter().any(|id| id == "kylver.audio"));
    let panel_after_reorder = mgr
        .render_panel("kylver.audio", panel_ctx)
        .expect("audio panel after reorder and stream recreation");
    assert_eq!(
        collect_prefixed_keys(&panel_after_reorder, "sink:"),
        vec!["sink:42", "sink:43", "sink:20"]
    );
    assert_eq!(
        collect_prefixed_keys(&panel_after_reorder, "stream:"),
        vec!["stream:305", "stream:50"]
    );

    // Volume/mute-only update (including flipped input order) preserves order and updates readout.
    let volume_only_flipped = json!({
        "available": true,
        "default_sink_id": 43,
        "default_source_id": 88,
        "sinks": [
            {
                "id": 20, "name": "alsa_output.usb", "description": "USB DAC",
                "volume": 0.5, "volume_pct": 50, "muted": false, "is_default": false, "state": "idle"
            },
            {
                "id": 42, "name": "alsa_output.pci.analog-stereo", "description": "Built-in Speakers",
                "volume": 0.85, "volume_pct": 85, "muted": true, "is_default": false, "state": "idle"
            },
            {
                "id": 43, "name": "bluez_output.headphones", "description": "Studio Headphones",
                "volume": 0.61, "volume_pct": 61, "muted": false, "is_default": true, "state": "running"
            }
        ],
        "sources": [
            {
                "id": 88, "name": "alsa_input.pci.analog-stereo", "description": "Internal Microphone",
                "volume": 0.42, "volume_pct": 42, "muted": false, "is_default": true, "state": "idle"
            }
        ],
        "streams": [
            {
                "id": 50, "name": "audacity", "description": "Capture",
                "app_name": "Audacity", "direction": "record",
                "volume": 0.77, "volume_pct": 77, "muted": false, "state": "running"
            },
            {
                "id": 305, "name": "firefox-audio", "description": "YouTube Music",
                "app_name": "Firefox", "direction": "playback",
                "volume": 0.33, "volume_pct": 33, "muted": false, "state": "running"
            }
        ]
    });
    let vol_touched = mgr.deliver_event("pipewire.changed", volume_only_flipped.clone());
    assert!(vol_touched.iter().any(|id| id == "kylver.audio"));
    let echo_touched = mgr.deliver_event("pipewire.changed", volume_only_flipped);
    assert!(
        !echo_touched.iter().any(|id| id == "kylver.audio"),
        "echoed identical pipewire.changed payload must return false"
    );
    let panel_after_vol = mgr
        .render_panel("kylver.audio", panel_ctx)
        .expect("audio panel after volume-only update");
    assert_eq!(
        collect_prefixed_keys(&panel_after_vol, "sink:"),
        vec!["sink:42", "sink:43", "sink:20"]
    );
    assert_eq!(
        collect_prefixed_keys(&panel_after_vol, "stream:"),
        vec!["stream:305", "stream:50"]
    );
    let vol_texts = texts_in(&panel_after_vol);
    assert!(
        vol_texts.contains(&"61%") && vol_texts.contains(&"42%") && vol_texts.contains(&"33%"),
        "expected updated volume readouts in {vol_texts:?}"
    );

    // Sources keep stabilized order when a lower-ID mic appears and when snapshots flip.
    let with_two_sources = json!({
        "available": true,
        "default_sink_id": 43,
        "default_source_id": 88,
        "sources": [
            {
                "id": 15, "name": "alsa_input.usb_mic", "description": "USB Mic",
                "volume": 0.8, "volume_pct": 80, "muted": false, "is_default": false, "state": "idle"
            },
            {
                "id": 88, "name": "alsa_input.pci.analog-stereo", "description": "Internal Microphone",
                "volume": 0.42, "volume_pct": 42, "muted": false, "is_default": true, "state": "idle"
            }
        ]
    });
    let _ = mgr.deliver_event("pipewire.changed", with_two_sources);
    let panel_sources = mgr
        .render_panel("kylver.audio", panel_ctx)
        .expect("audio panel with two sources");
    assert_eq!(
        collect_prefixed_keys(&panel_sources, "source:"),
        vec!["source:88", "source:15"]
    );

    // Mismatched media_role must not steal an earlier app slot during Pass 3.
    let role_seed = json!({
        "available": true,
        "streams": [
            {
                "id": 401, "name": "browser", "description": "Track",
                "app_name": "Browser", "app_id": "org.example.Browser", "media_role": "music",
                "direction": "playback", "volume": 0.8, "volume_pct": 80, "muted": false, "state": "running"
            },
            {
                "id": 402, "name": "player", "description": "Album",
                "app_name": "Player", "app_id": "org.example.Player", "media_role": "music",
                "direction": "playback", "volume": 0.8, "volume_pct": 80, "muted": false, "state": "running"
            }
        ]
    });
    let _ = mgr.deliver_event("pipewire.changed", role_seed);
    let role_recreated = json!({
        "available": true,
        "streams": [
            {
                "id": 403, "name": "browser", "description": "Voice",
                "app_name": "Browser", "app_id": "org.example.Browser", "media_role": "communication",
                "direction": "playback", "volume": 0.8, "volume_pct": 80, "muted": false, "state": "running"
            },
            {
                "id": 402, "name": "player", "description": "Album",
                "app_name": "Player", "app_id": "org.example.Player", "media_role": "music",
                "direction": "playback", "volume": 0.8, "volume_pct": 80, "muted": false, "state": "running"
            }
        ]
    });
    let _ = mgr.deliver_event("pipewire.changed", role_recreated);
    let panel_roles = mgr
        .render_panel("kylver.audio", panel_ctx)
        .expect("audio panel after mismatched media_role");
    assert_eq!(
        collect_prefixed_keys(&panel_roles, "stream:"),
        vec!["stream:402", "stream:403"]
    );

    // Unnamed device recycling a named device's ID must not steal its slot (#897 L2).
    let named_sinks = json!({
        "available": true,
        "sinks": [
            {
                "id": 91, "name": "sink.named", "description": "Named",
                "volume": 0.5, "volume_pct": 50, "muted": false, "is_default": true, "state": "idle"
            },
            {
                "id": 92, "name": "sink.other", "description": "Other",
                "volume": 0.5, "volume_pct": 50, "muted": false, "is_default": false, "state": "idle"
            }
        ]
    });
    let _ = mgr.deliver_event("pipewire.changed", named_sinks);
    let unnamed_recycled = json!({
        "available": true,
        "sinks": [
            {
                "id": 92, "name": "sink.other", "description": "Other",
                "volume": 0.5, "volume_pct": 50, "muted": false, "is_default": false, "state": "idle"
            },
            {
                "id": 91, "name": "", "description": "Unnamed",
                "volume": 0.5, "volume_pct": 50, "muted": false, "is_default": false, "state": "idle"
            }
        ]
    });
    let _ = mgr.deliver_event("pipewire.changed", unnamed_recycled);
    let panel_unnamed = mgr
        .render_panel("kylver.audio", panel_ctx)
        .expect("audio panel after unnamed recycled id");
    assert_eq!(
        collect_prefixed_keys(&panel_unnamed, "sink:"),
        vec!["sink:92", "sink:91"]
    );

    // Past 128 slots, only the oldest unoccupied slots are evicted (#897 L3).
    let batch_128: Vec<Value> = (1..=128)
        .map(|i| {
            json!({
                "id": 1000 + i, "name": format!("evict.sink.{i}"), "description": format!("Sink {i}"),
                "volume": 0.5, "volume_pct": 50, "muted": false, "is_default": i == 1, "state": "idle"
            })
        })
        .collect();
    let _ = mgr.deliver_event(
        "pipewire.changed",
        json!({ "available": true, "sinks": batch_128 }),
    );
    let _ = mgr.deliver_event(
        "pipewire.changed",
        json!({
            "available": true,
            "sinks": [{
                "id": 2000, "name": "evict.sink.new", "description": "New",
                "volume": 0.5, "volume_pct": 50, "muted": false, "is_default": true, "state": "idle"
            }]
        }),
    );
    let _ = mgr.deliver_event(
        "pipewire.changed",
        json!({
            "available": true,
            "sinks": [
                {
                    "id": 1001, "name": "evict.sink.1", "description": "Oldest",
                    "volume": 0.5, "volume_pct": 50, "muted": false, "is_default": false, "state": "idle"
                },
                {
                    "id": 2000, "name": "evict.sink.new", "description": "New",
                    "volume": 0.5, "volume_pct": 50, "muted": false, "is_default": true, "state": "idle"
                },
                {
                    "id": 1128, "name": "evict.sink.128", "description": "Recent",
                    "volume": 0.5, "volume_pct": 50, "muted": false, "is_default": false, "state": "idle"
                }
            ]
        }),
    );
    let panel_evicted = mgr
        .render_panel("kylver.audio", panel_ctx)
        .expect("audio panel after slot eviction");
    assert_eq!(
        collect_prefixed_keys(&panel_evicted, "sink:"),
        vec!["sink:1128", "sink:2000", "sink:1001"]
    );
}

fn check_network(
    mgr: &mut ExtensionManager,
    host: &RealisticMockHostBridge,
    monitor_ctx: &MonitorCtx,
    panel_ctx: &PanelCtx,
) {
    let net_bar = mgr
        .render_bar("kylver.network", monitor_ctx)
        .expect("kylver.network must render bar ViewNode");
    assert_not_error_badge("kylver.network", &net_bar);

    let net_panel = mgr
        .render_panel("kylver.network", panel_ctx)
        .expect("kylver.network must render panel ViewNode");
    assert_not_error_badge("kylver.network", &net_panel);
    let net_texts = texts_in(&net_panel);
    assert!(
        net_texts.contains(&"KylverLab-5G") && net_texts.contains(&"CoffeeShop-Guest"),
        "expected Wi-Fi SSIDs in network panel, got {net_texts:?}"
    );

    mgr.dispatch_action(
        "kylver.network",
        "select_ap",
        json!({
            "ssid": "CoffeeShop-Guest",
            "bssid": "AA:BB:CC:DD:EE:02",
            "secured": true,
            "known": false
        }),
    )
    .expect("select_ap opens passphrase prompt");
    let net_panel_prompt = mgr
        .render_panel("kylver.network", panel_ctx)
        .expect("network panel with prompt");
    let prompt_texts = texts_in(&net_panel_prompt);
    assert!(
        prompt_texts.contains(&"Password for ") && prompt_texts.contains(&"CoffeeShop-Guest"),
        "expected inline passphrase prompt, got {prompt_texts:?}"
    );
    mgr.dispatch_action(
        "kylver.network",
        "password_submit",
        json!({ "value": "secret-pass" }),
    )
    .expect("password_submit");
    mgr.dispatch_action(
        "kylver.network",
        "toggle_radio",
        json!({ "checked": false }),
    )
    .expect("toggle_radio");
    assert!(!host.lock_state().wireless_enabled);
}

fn check_power(
    mgr: &mut ExtensionManager,
    host: &RealisticMockHostBridge,
    monitor_ctx: &MonitorCtx,
    panel_ctx: &PanelCtx,
) {
    let power_bar = mgr
        .render_bar("kylver.power", monitor_ctx)
        .expect("kylver.power must render bar ViewNode");
    assert_not_error_badge("kylver.power", &power_bar);
    let power_bar_texts = texts_in(&power_bar);
    assert!(
        power_bar_texts.contains(&"78%"),
        "expected battery percentage label, got {power_bar_texts:?}"
    );

    let power_panel = mgr
        .render_panel("kylver.power", panel_ctx)
        .expect("kylver.power must render panel ViewNode");
    assert_not_error_badge("kylver.power", &power_panel);
    assert!(count_nodes(&power_panel) >= 12);

    mgr.dispatch_action(
        "kylver.power",
        "set_power_profile",
        json!({ "value": "performance" }),
    )
    .expect("set_power_profile");
    assert_eq!(host.lock_state().active_profile, "performance");
    mgr.dispatch_action(
        "kylver.power",
        "toggle_charge_limit",
        json!({ "checked": false }),
    )
    .expect("toggle_charge_limit");
    assert!(!host.lock_state().charge_limit_enabled);
}

fn check_notifications(
    mgr: &mut ExtensionManager,
    host: &RealisticMockHostBridge,
    monitor_ctx: &MonitorCtx,
    panel_ctx: &PanelCtx,
) {
    let notif_bar = mgr
        .render_bar("kylver.notifications", monitor_ctx)
        .expect("kylver.notifications must render bar ViewNode");
    assert_not_error_badge("kylver.notifications", &notif_bar);
    let notif_bar_texts = texts_in(&notif_bar);
    assert!(
        notif_bar_texts.contains(&"2"),
        "expected unread badge '2', got {notif_bar_texts:?}"
    );

    let notif_panel = mgr
        .render_panel("kylver.notifications", panel_ctx)
        .expect("kylver.notifications must render panel ViewNode");
    assert_not_error_badge("kylver.notifications", &notif_panel);
    let notif_panel_texts = texts_in(&notif_panel);
    assert!(
        notif_panel_texts.contains(&"Build succeeded")
            && notif_panel_texts.contains(&"Low disk space"),
        "expected notification entries in panel, got {notif_panel_texts:?}"
    );

    mgr.dispatch_action("kylver.notifications", "toggle_dnd", Value::Null)
        .expect("toggle_dnd");
    assert!(host.lock_state().dnd);
    mgr.dispatch_action("kylver.notifications", "clear_history", Value::Null)
        .expect("clear_history");
    assert!(host.lock_state().history.is_empty());
}

fn assert_all_active(mgr: &ExtensionManager) {
    for id in BUNDLED_EXTENSION_IDS {
        assert_eq!(
            mgr.extension_status(id),
            Some(&ExtensionStatus::Active),
            "extension '{id}' entered non-Active status"
        );
        let diag = mgr.diagnostics(id).expect("extension diagnostics");
        assert_eq!(
            diag.errors, 0,
            "extension '{id}' recorded runtime errors: {diag:?}"
        );
    }
}

#[test]
fn all_bundled_extensions_idle_timer_hygiene_and_destroy_lifecycle() {
    let bridge = Arc::new(RealisticMockHostBridge::default());
    let mut mgr = bundled_manager(bridge.clone());
    let load_errors = mgr.discover_and_load();
    assert!(
        load_errors.is_empty(),
        "expected zero load errors across all bundled extensions: {load_errors:?}"
    );
    assert_eq!(BUNDLED_EXTENSION_IDS.len(), 18);

    assert_idle_surfaces(&mut mgr);
    assert_idle_timer_budget(&mut mgr);
    disable_all_and_check_timers(&mut mgr);
}

fn assert_idle_surfaces(mgr: &mut ExtensionManager) {
    let mon_closed = default_test_monitor_ctx(false);
    let overlay_ctx = OverlayCtx {
        monitor_name: "DP-1".to_owned(),
        ..OverlayCtx::default()
    };

    // Render all bar/hud surfaces in idle state and assert zero error badges + deterministic node counts.
    for id in BUNDLED_EXTENSION_IDS {
        let manifest = mgr.extension_manifest(id).expect("manifest").clone();
        if manifest.has_kind(ExtensionKind::Bar)
            && let Some(node1) = mgr.render_bar(id, &mon_closed)
        {
            assert_not_error_badge(id, &node1);
            let node2 = mgr
                .render_bar(id, &mon_closed)
                .expect("deterministic bar rerender");
            assert_not_error_badge(id, &node2);
            assert_eq!(
                count_nodes(&node1),
                count_nodes(&node2),
                "bar node count for '{id}' must be deterministic"
            );
        }
        if manifest.has_kind(ExtensionKind::Hud) {
            assert!(
                mgr.render_hud(id, &overlay_ctx).is_none(),
                "HUD extension '{id}' must stay hidden when idle"
            );
        }
    }
}

fn assert_idle_timer_budget(mgr: &mut ExtensionManager) {
    // Idle timer hygiene budget: across all bundled extensions with panels/modals closed,
    // at most 1 background timer may fire (ONLY `kylver.clock`).
    let mut fired_idle = mgr.tick_timers(Instant::now() + Duration::from_secs(120));
    fired_idle.sort();
    fired_idle.dedup();
    assert!(
        fired_idle.len() <= 1,
        "idle background timers across all extensions must be <= 1 (kylver.clock only), fired: {fired_idle:?}"
    );
    for ext_id in &fired_idle {
        assert_eq!(
            ext_id, "kylver.clock",
            "only kylver.clock may maintain an idle background timer, got: {fired_idle:?}"
        );
    }
}

fn disable_all_and_check_timers(mgr: &mut ExtensionManager) {
    // Verify zero runtime errors and clean destroy lifecycle across all extensions.
    for id in BUNDLED_EXTENSION_IDS {
        let diag = mgr.diagnostics(id).expect("extension diagnostics");
        assert_eq!(diag.errors, 0, "extension '{id}' recorded errors: {diag:?}");
        mgr.set_enabled(id, false)
            .unwrap_or_else(|e| panic!("clean destroy of '{id}' failed: {e}"));
        assert_eq!(mgr.extension_status(id), Some(&ExtensionStatus::Disabled));
    }

    // After disabling all extensions, ZERO timers may remain scheduled.
    let fired_after_destroy = mgr.tick_timers(Instant::now() + Duration::from_secs(300));
    assert!(
        fired_after_destroy.is_empty(),
        "no timers may survive extension destroy, got: {fired_after_destroy:?}"
    );
}

#[test]
fn bundled_manifests_mark_exact_core_set() {
    let core_ids = [
        "kylver.audio",
        "kylver.bluetooth",
        "kylver.capture",
        "kylver.clock",
        "kylver.indicators",
        "kylver.keyboard-layout",
        "kylver.media",
        "kylver.menu-dialog",
        "kylver.monitor",
        "kylver.network",
        "kylver.notifications",
        "kylver.perf",
        "kylver.polkit",
        "kylver.portal-picker",
        "kylver.power",
        "kylver.stay-awake",
        "kylver.tray",
        "kylver.workspaces",
    ];
    let non_core_ids: [&str; 0] = [];
    assert_eq!(core_ids.len(), 18);
    assert_eq!(non_core_ids.len(), 0);

    let root = bundled_extensions_dir();
    for id in BUNDLED_EXTENSION_IDS {
        let manifest =
            kylver_luau::ExtensionManifest::from_file(&root.join(id).join("manifest.toml"))
                .unwrap_or_else(|e| panic!("failed to parse {id}/manifest.toml: {e}"));
        let expected_core = core_ids.contains(id);
        assert_eq!(
            manifest.core, expected_core,
            "unexpected core flag for bundled extension `{id}`"
        );
        assert_eq!(non_core_ids.contains(id), !expected_core);
    }
}
