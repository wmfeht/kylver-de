// SPDX-License-Identifier: MIT

use super::FixtureProfile;
use kylver_protocol::ipc::{
    CaptureAudioMode, CaptureStatusSnapshot, CaptureTarget, CompositorSnapshot, InputSnapshot,
    KeyboardLayoutSnapshot, KeyboardLockState, NightLightSnapshot, OutputModeSummary,
    OutputSummary, WindowSummary, WorkspaceSnapshot, XkbLayoutEntry,
};

/// Builds a deterministic [`CompositorSnapshot`] for `profile`.
#[must_use]
pub fn build_compositor_snapshot(
    profile: FixtureProfile,
    viewport_size: (f32, f32),
    scale: f32,
) -> CompositorSnapshot {
    let primary_output = primary_display(viewport_size, scale);
    let secondary_output = laptop_display(viewport_size.0);
    let layouts = vec![
        "kylver.dwindle".to_owned(),
        "kylver.master".to_owned(),
        "kylver.scroll".to_owned(),
        "kylver.floating".to_owned(),
    ];

    let mut snap = match profile {
        FixtureProfile::Minimal => minimal(primary_output, layouts),
        FixtureProfile::Stress => stress(primary_output, secondary_output, layouts, viewport_size),
        FixtureProfile::Recording => recording(viewport_size, scale),
        FixtureProfile::Rich => rich(primary_output, secondary_output, layouts),
    };
    apply_compositor_extras(&mut snap, profile);
    snap
}

fn primary_display(viewport_size: (f32, f32), scale: f32) -> OutputSummary {
    let scale_120 = ((scale.clamp(0.5, 4.0) * 120.0).round() as u32).max(60);
    let phys_w = (viewport_size.0 * scale).round().max(320.0) as u32;
    let phys_h = (viewport_size.1 * scale).round().max(240.0) as u32;

    OutputSummary {
        name: "DP-1".to_owned(),
        width: phys_w,
        height: phys_h,
        refresh_mhz: 144_000,
        scale_120,
        focused: true,
        x: 0,
        y: 0,
        transform: 0,
        physical_width_mm: 597,
        physical_height_mm: 336,
        internal: false,
        make: "LG Display".to_owned(),
        model: "UltraGear 27GP850".to_owned(),
        description: "LG UltraGear 27\" (DP-1)".to_owned(),
        mirror_of: None,
        available_modes: vec![
            OutputModeSummary {
                width: phys_w,
                height: phys_h,
                refresh_mhz: 144_000,
            },
            OutputModeSummary {
                width: 1920,
                height: 1080,
                refresh_mhz: 120_000,
            },
            OutputModeSummary {
                width: 1920,
                height: 1080,
                refresh_mhz: 60_000,
            },
        ],
        ..OutputSummary::default()
    }
}

fn laptop_display(width: f32) -> OutputSummary {
    OutputSummary {
        name: "eDP-1".to_owned(),
        width: 1920,
        height: 1200,
        refresh_mhz: 60_000,
        scale_120: 150,
        focused: false,
        x: width.round() as i32,
        y: 120,
        transform: 0,
        physical_width_mm: 302,
        physical_height_mm: 189,
        internal: true,
        make: "BOE".to_owned(),
        model: "NV140WUM-N61".to_owned(),
        description: "Built-in Laptop Display (eDP-1)".to_owned(),
        mirror_of: None,
        available_modes: vec![
            OutputModeSummary {
                width: 1920,
                height: 1200,
                refresh_mhz: 60_000,
            },
            OutputModeSummary {
                width: 1920,
                height: 1080,
                refresh_mhz: 60_000,
            },
        ],
        ..OutputSummary::default()
    }
}

fn minimal(mut primary_output: OutputSummary, layouts: Vec<String>) -> CompositorSnapshot {
    primary_output.active_workspace = 1;
    primary_output.active_layout = "kylver.dwindle".to_owned();
    primary_output.workspaces = vec![WorkspaceSnapshot {
        id: 1,
        name: "1".to_owned(),
        layout_id: "kylver.dwindle".to_owned(),
        window_count: 0,
        active: true,
        urgent: false,
    }];
    CompositorSnapshot {
        wayland_display: "kylver-harness-0".to_owned(),
        xwayland_display: None,
        available_layouts: layouts,
        focused_window_id: None,
        shell_connected: true,
        theme_name: "default".to_owned(),
        roundness_percent: 100,
        windows: Vec::new(),
        outputs: vec![primary_output],
        panels: Vec::new(),
        capture: CaptureStatusSnapshot::default(),
        overview: None,
        compositor_fps: 60,
        compositor_cpu_tenths: 6,
        ..CompositorSnapshot::default()
    }
}

fn stress(
    mut primary_output: OutputSummary,
    secondary_output: OutputSummary,
    layouts: Vec<String>,
    viewport_size: (f32, f32),
) -> CompositorSnapshot {
    primary_output.active_workspace = 1;
    primary_output.active_layout = "kylver.dwindle".to_owned();
    primary_output.workspaces = stress_workspaces();
    CompositorSnapshot {
        wayland_display: "kylver-harness-0".to_owned(),
        xwayland_display: None,
        available_layouts: layouts,
        focused_window_id: Some(101),
        shell_connected: true,
        theme_name: "default".to_owned(),
        roundness_percent: 100,
        windows: stress_windows(),
        outputs: vec![primary_output, secondary_output],
        panels: Vec::new(),
        capture: CaptureStatusSnapshot {
            recording: true,
            target: Some(CaptureTarget::FullScreen),
            region: Some([0, 0, viewport_size.0 as i32, viewport_size.1 as i32]),
            audio: CaptureAudioMode::Both,
            fps: 60,
            include_cursor: true,
            output_path: Some("/tmp/kylver-recording.mp4".to_owned()),
            encoder: Some("h264_vaapi".to_owned()),
            started_at_unix_ms: Some(1_796_899_200_000),
            elapsed_ms: 83_400,
            ..CaptureStatusSnapshot::default()
        },
        overview: None,
        compositor_fps: 144,
        compositor_cpu_tenths: 148,
        ..CompositorSnapshot::default()
    }
}

fn stress_workspaces() -> Vec<WorkspaceSnapshot> {
    let mut workspaces = Vec::new();
    for id in 1..=9 {
        workspaces.push(WorkspaceSnapshot {
            id,
            name: id.to_string(),
            layout_id: if id == 2 {
                "kylver.master".to_owned()
            } else if id == 4 {
                "kylver.scroll".to_owned()
            } else {
                "kylver.dwindle".to_owned()
            },
            window_count: usize::from(id % 3 != 0) + usize::from(id == 1) * 3,
            active: id == 1,
            urgent: id == 3 || id == 7,
        });
    }
    workspaces
}

fn stress_windows() -> Vec<WindowSummary> {
    let long_title = "crates/kylver-shell-harness/src/fixtures.rs — extremely long focused window title to verify ellipsis truncation and five-zone status bar spacing without clipping";
    vec![
        WindowSummary {
            id: 101,
            app_id: "org.neovim.nvim".to_owned(),
            title: long_title.to_owned(),
            workspace_id: 1,
            focused: true,
            floating: true,
            fullscreen: false,
            maximized: false,
            urgent: false,
            geometry: [80, 60, 1200, 760],
            ..WindowSummary::default()
        },
        WindowSummary {
            id: 102,
            app_id: "foot".to_owned(),
            title: "cargo test --workspace".to_owned(),
            workspace_id: 1,
            focused: false,
            floating: false,
            fullscreen: false,
            maximized: false,
            urgent: false,
            geometry: [0, 32, 720, 868],
            ..WindowSummary::default()
        },
        WindowSummary {
            id: 103,
            app_id: "firefox".to_owned(),
            title: "Kylver Architecture Docs — Mozilla Firefox".to_owned(),
            workspace_id: 2,
            focused: false,
            floating: false,
            fullscreen: false,
            maximized: false,
            urgent: false,
            geometry: [0, 32, 1440, 868],
            ..WindowSummary::default()
        },
        WindowSummary {
            id: 104,
            app_id: "element".to_owned(),
            title: "Element — #kylver-dev".to_owned(),
            workspace_id: 3,
            focused: false,
            floating: false,
            fullscreen: false,
            maximized: false,
            urgent: false,
            geometry: [0, 32, 1440, 868],
            ..WindowSummary::default()
        },
    ]
}

fn recording(viewport_size: (f32, f32), scale: f32) -> CompositorSnapshot {
    let mut snap = build_compositor_snapshot(FixtureProfile::Rich, viewport_size, scale);
    snap.capture = CaptureStatusSnapshot {
        recording: true,
        target: Some(CaptureTarget::Region {
            x: 120,
            y: 96,
            width: 1120,
            height: 680,
        }),
        region: Some([120, 96, 1120, 680]),
        audio: CaptureAudioMode::Mic,
        fps: 60,
        include_cursor: true,
        output_path: Some("/tmp/kylver-capture-demo.mp4".to_owned()),
        encoder: Some("h264_vaapi".to_owned()),
        started_at_unix_ms: Some(1_796_899_278_000),
        elapsed_ms: 42_000,
        ..CaptureStatusSnapshot::default()
    };
    snap
}

fn rich(
    mut primary_output: OutputSummary,
    secondary_output: OutputSummary,
    layouts: Vec<String>,
) -> CompositorSnapshot {
    primary_output.active_workspace = 1;
    primary_output.active_layout = "kylver.dwindle".to_owned();
    primary_output.workspaces = rich_workspaces();
    CompositorSnapshot {
        wayland_display: "kylver-harness-0".to_owned(),
        xwayland_display: None,
        available_layouts: layouts,
        focused_window_id: Some(101),
        shell_connected: true,
        theme_name: "default".to_owned(),
        roundness_percent: 100,
        windows: rich_windows(),
        outputs: vec![primary_output, secondary_output],
        panels: Vec::new(),
        capture: CaptureStatusSnapshot::default(),
        overview: None,
        compositor_fps: 144,
        compositor_cpu_tenths: 18,
        ..CompositorSnapshot::default()
    }
}

fn rich_workspaces() -> Vec<WorkspaceSnapshot> {
    vec![
        WorkspaceSnapshot {
            id: 1,
            name: "1".to_owned(),
            layout_id: "kylver.dwindle".to_owned(),
            window_count: 3,
            active: true,
            urgent: false,
        },
        WorkspaceSnapshot {
            id: 2,
            name: "2".to_owned(),
            layout_id: "kylver.master".to_owned(),
            window_count: 1,
            active: false,
            urgent: false,
        },
        WorkspaceSnapshot {
            id: 3,
            name: "3".to_owned(),
            layout_id: "kylver.scroll".to_owned(),
            window_count: 1,
            active: false,
            urgent: true,
        },
        WorkspaceSnapshot {
            id: 4,
            name: "4".to_owned(),
            layout_id: "kylver.dwindle".to_owned(),
            window_count: 0,
            active: false,
            urgent: false,
        },
        WorkspaceSnapshot {
            id: 5,
            name: "5".to_owned(),
            layout_id: "kylver.dwindle".to_owned(),
            window_count: 0,
            active: false,
            urgent: false,
        },
    ]
}

fn rich_windows() -> Vec<WindowSummary> {
    vec![
        WindowSummary {
            id: 101,
            app_id: "foot".to_owned(),
            title: "crates/kylver-shell-ui — nvim".to_owned(),
            workspace_id: 1,
            focused: true,
            geometry: [0, 32, 720, 868],
            ..WindowSummary::default()
        },
        WindowSummary {
            id: 102,
            app_id: "firefox".to_owned(),
            title: "Rune UI Framework — Docs".to_owned(),
            workspace_id: 1,
            focused: false,
            geometry: [720, 32, 720, 434],
            ..WindowSummary::default()
        },
        WindowSummary {
            id: 103,
            app_id: "spotify".to_owned(),
            title: "Spotify".to_owned(),
            workspace_id: 1,
            focused: false,
            geometry: [720, 466, 720, 434],
            ..WindowSummary::default()
        },
        WindowSummary {
            id: 104,
            app_id: "Alacritty".to_owned(),
            title: "htop".to_owned(),
            workspace_id: 2,
            focused: false,
            geometry: [0, 32, 1440, 868],
            ..WindowSummary::default()
        },
        WindowSummary {
            id: 105,
            app_id: "signal".to_owned(),
            title: "Signal".to_owned(),
            workspace_id: 3,
            focused: false,
            geometry: [0, 32, 1440, 868],
            ..WindowSummary::default()
        },
    ]
}

fn apply_compositor_extras(snap: &mut CompositorSnapshot, profile: FixtureProfile) {
    snap.night_light = Some(night_light(profile));
    snap.input = keyboard_input(profile);
    snap.keyboard_locks = match profile {
        FixtureProfile::Stress => KeyboardLockState {
            caps_lock: true,
            num_lock: true,
        },
        _ => KeyboardLockState::default(),
    };
}

fn night_light(profile: FixtureProfile) -> NightLightSnapshot {
    match profile {
        FixtureProfile::Minimal => NightLightSnapshot::default(),
        FixtureProfile::Stress => NightLightSnapshot {
            enabled: true,
            active: true,
            mode: "auto-solar".to_owned(),
            effective_kelvin: 3200,
            target_night_kelvin: 3200,
            hardware_ctm_active: true,
            yielded_outputs: vec!["DP-1".to_owned()],
            next_transition_unix: None,
        },
        FixtureProfile::Rich => NightLightSnapshot {
            enabled: false,
            active: false,
            mode: "off".to_owned(),
            effective_kelvin: 6500,
            target_night_kelvin: 4200,
            hardware_ctm_active: false,
            yielded_outputs: Vec::new(),
            next_transition_unix: None,
        },
        FixtureProfile::Recording => NightLightSnapshot {
            enabled: true,
            active: true,
            mode: "manual".to_owned(),
            effective_kelvin: 4200,
            target_night_kelvin: 4200,
            hardware_ctm_active: true,
            yielded_outputs: Vec::new(),
            next_transition_unix: None,
        },
    }
}

fn keyboard_input(profile: FixtureProfile) -> InputSnapshot {
    let us = XkbLayoutEntry {
        index: 0,
        code: "us".to_owned(),
        variant: String::new(),
        name: "English (US)".to_owned(),
        short_code: "US".to_owned(),
    };
    let de = XkbLayoutEntry {
        index: 1,
        code: "de".to_owned(),
        variant: String::new(),
        name: "German".to_owned(),
        short_code: "DE".to_owned(),
    };
    let jp = XkbLayoutEntry {
        index: 2,
        code: "jp".to_owned(),
        variant: String::new(),
        name: "Japanese".to_owned(),
        short_code: "JP".to_owned(),
    };

    match profile {
        FixtureProfile::Minimal => InputSnapshot {
            keyboard: KeyboardLayoutSnapshot {
                active_index: 0,
                active_name: us.name.clone(),
                active_short_code: us.short_code.clone(),
                layouts: vec![us],
                ..KeyboardLayoutSnapshot::default()
            },
            ..InputSnapshot::default()
        },
        FixtureProfile::Stress => InputSnapshot {
            keyboard: KeyboardLayoutSnapshot {
                active_index: 1,
                active_name: de.name.clone(),
                active_short_code: de.short_code.clone(),
                layouts: vec![us, de, jp],
                options: "grp:win_space_toggle".to_owned(),
                ..KeyboardLayoutSnapshot::default()
            },
            ..InputSnapshot::default()
        },
        FixtureProfile::Rich | FixtureProfile::Recording => InputSnapshot {
            keyboard: KeyboardLayoutSnapshot {
                active_index: 0,
                active_name: us.name.clone(),
                active_short_code: us.short_code.clone(),
                layouts: vec![us, de],
                options: "grp:win_space_toggle".to_owned(),
                ..KeyboardLayoutSnapshot::default()
            },
            ..InputSnapshot::default()
        },
    }
}
