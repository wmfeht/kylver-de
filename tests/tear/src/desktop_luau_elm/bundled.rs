// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use kylver_core::desktop_widgets::mesh::MeshGrid;
use kylver_luau::desktop::{
    DesktopClock, DesktopContext, DesktopModuleBundle, DesktopNode, DesktopNodeKind, DesktopPaint,
    DesktopThemeSnapshot, DesktopValue, DesktopWidgetInstance, QueuedEvent, SceneTrackState,
};
use kylver_luau::{DesktopPermissionTable, ExtensionManifest, compile_desktop_permissions};
use kylver_tokens::ThemeStore;

use super::scripts::BASE_UNIX;

type CheckRes = Result<(), (String, String)>;

fn fail(name: &str, msg: impl Into<String>) -> CheckRes {
    Err((name.to_owned(), msg.into()))
}

fn err_pair(name: &str, err: impl std::fmt::Display) -> (String, String) {
    (name.to_owned(), err.to_string())
}

fn bundled_dir(plugin_id: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../extensions")
        .join(plugin_id)
}

fn load_bundled(
    plugin_id: &str,
) -> Result<
    (
        ExtensionManifest,
        DesktopPermissionTable,
        DesktopModuleBundle,
    ),
    (String, String),
> {
    let dir = bundled_dir(plugin_id);
    let manifest_path = dir.join("manifest.toml");
    let script_path = dir.join("init.luau");
    let manifest_raw =
        fs::read_to_string(&manifest_path).map_err(|e| err_pair("bundle-manifest-read", e))?;
    let script_raw =
        fs::read_to_string(&script_path).map_err(|e| err_pair("bundle-script-read", e))?;
    let manifest = ExtensionManifest::from_toml_str(&manifest_raw, &manifest_path)
        .map_err(|e| err_pair("bundle-manifest-parse", e))?;
    let perms = compile_desktop_permissions(&manifest).map_err(|e| err_pair("bundle-perms", e))?;
    let bundle = DesktopModuleBundle::compile_from_source(&manifest.id, &script_raw)
        .map_err(|e| err_pair("bundle-compile", e))?;
    Ok((manifest, perms, bundle))
}

fn dark_and_light_themes() -> (DesktopThemeSnapshot, DesktopThemeSnapshot) {
    let mut dark = DesktopThemeSnapshot::from_snapshot(&ThemeStore::default().snapshot());
    dark.name = "Dark".to_owned();
    dark.revision = "rev-dark".to_owned();
    dark.is_light = false;
    dark.typography.sans = "FiraCode Nerd Font".to_owned();
    dark.typography.mono = "FiraCode Nerd Font".to_owned();
    dark.typography.font_scale = 1.0;
    dark.surface.base = "#102331ff".to_owned();
    dark.surface.accent = "#3268e3ff".to_owned();
    dark.text.accent = "#73f5dcff".to_owned();
    dark.text.strong = "#f4faffff".to_owned();
    dark.text.base = "#c0d6e4ff".to_owned();
    dark.motion.animations_enabled = true;

    let mut light = dark.clone();
    light.name = "Light".to_owned();
    light.revision = "rev-light".to_owned();
    light.is_light = true;
    light.surface.base = "#f5f7faff".to_owned();
    light.surface.accent = "#2563ebff".to_owned();
    light.text.accent = "#0a5ec2ff".to_owned();
    light.text.strong = "#111827ff".to_owned();
    light.text.base = "#374151ff".to_owned();
    (dark, light)
}

fn utc_clock(unix_s: i64) -> DesktopClock {
    let secs_in_day = unix_s.rem_euclid(86_400);
    let h = secs_in_day / 3_600;
    let m = (secs_in_day % 3_600) / 60;
    let s = secs_in_day % 60;
    DesktopClock {
        unix_s,
        time: format!("{h:02}:{m:02}:{s:02}"),
        weekday: "Friday".to_owned(),
        date: "1 Jan".to_owned(),
        timezone: Some("UTC".to_owned()),
    }
}

fn base_context(
    unix_s: i64,
    bounds: [f32; 4],
    theme: DesktopThemeSnapshot,
    settings: BTreeMap<String, DesktopValue>,
) -> DesktopContext {
    DesktopContext {
        bounds,
        scale: 1.0,
        locale: "en-US".to_owned(),
        theme,
        settings,
        clock: utc_clock(unix_s),
        snapshots: BTreeMap::new(),
        permissions: BTreeMap::new(),
    }
}

fn scene_children(inst: &DesktopWidgetInstance) -> Result<&[DesktopNode], (String, String)> {
    match &inst.scene().root.kind {
        DesktopNodeKind::Scene { children } => Ok(children.as_slice()),
        other => Err(err_pair(
            "scene-root",
            format!("expected Scene, got {other:?}"),
        )),
    }
}

fn find_child<'a>(
    inst: &'a DesktopWidgetInstance,
    key: &str,
) -> Result<&'a DesktopNode, (String, String)> {
    scene_children(inst)?
        .iter()
        .find(|n| n.key == key)
        .ok_or_else(|| err_pair("scene-child-missing", format!("missing node `{key}`")))
}

fn find_text<'a>(inst: &'a DesktopWidgetInstance, key: &str) -> Result<&'a str, (String, String)> {
    match &find_child(inst, key)?.kind {
        DesktopNodeKind::Text { text, .. } => Ok(text.as_str()),
        other => Err(err_pair("node-not-text", format!("`{key}` is {other:?}"))),
    }
}

fn find_sea_mesh(inst: &DesktopWidgetInstance) -> Result<&MeshGrid, (String, String)> {
    match &find_child(inst, "sea")?.kind {
        DesktopNodeKind::Circle {
            fill: Some(DesktopPaint::Mesh(mesh)),
            ..
        } => Ok(mesh),
        other => Err(err_pair(
            "sea-mesh-missing",
            format!("unexpected sea node: {other:?}"),
        )),
    }
}

fn find_button_label<'a>(
    inst: &'a DesktopWidgetInstance,
    key: &str,
) -> Result<&'a str, (String, String)> {
    match &find_child(inst, key)?.kind {
        DesktopNodeKind::Button { label, .. } => Ok(label.as_str()),
        other => Err(err_pair("node-not-button", format!("`{key}` is {other:?}"))),
    }
}

fn opacity_deadline(tracks: &SceneTrackState, key: &str) -> u64 {
    tracks
        .opacity
        .get(key)
        .map(|t| t.window.start_ms.saturating_add(t.window.duration_ms))
        .unwrap_or(0)
}

fn toggle_tide_calm(
    inst: &mut DesktopWidgetInstance,
    tracks: &mut SceneTrackState,
    at_ms: u64,
) -> CheckRes {
    inst.dispatch_event(
        QueuedEvent::Activate {
            node_key: "mode".to_owned(),
            tag: "Toggle".to_owned(),
        },
        at_ms,
    )
    .map_err(|e| err_pair("tide-toggle", e))?;
    tracks.sync_scene(inst.scene(), at_ms, false);
    Ok(())
}

fn dispatch_tide_tick(
    inst: &mut DesktopWidgetInstance,
    tracks: &mut SceneTrackState,
    sec: u64,
) -> CheckRes {
    let rev = inst
        .subscriptions()
        .get("seconds")
        .ok_or_else(|| err_pair("tide-sub-missing", "missing wall_clock `seconds`"))?
        .revision;
    inst.dispatch_event(
        QueuedEvent::WallClockTick {
            key: "seconds".to_owned(),
            revision: rev,
            clock: utc_clock(BASE_UNIX + sec as i64),
        },
        sec * 1_000,
    )
    .map_err(|e| err_pair("tide-tick", e))?;
    tracks.sync_scene(inst.scene(), sec * 1_000, false);
    Ok(())
}

fn check_tide_replay_sequence(
    bundle: DesktopModuleBundle,
    perms: DesktopPermissionTable,
    dark: DesktopThemeSnapshot,
) -> Result<(Vec<f32>, usize), (String, String)> {
    let settings = BTreeMap::from([("intensity".to_owned(), DesktopValue::Number(1.0))]);
    let ctx = base_context(BASE_UNIX, [0.0, 0.0, 320.0, 320.0], dark, settings);
    let (mut inst, _) =
        DesktopWidgetInstance::mount_with_permissions("tide-replay", (bundle, Some(perms)), ctx, 0)
            .map_err(|e| err_pair("tide-mount", e))?;
    let mut tracks = SceneTrackState::default();
    tracks.sync_scene(inst.scene(), 0, false);

    let mut samples = Vec::new();
    let mut deadline_at_3500 = 0_u64;
    for sec in 1..=10_u64 {
        dispatch_tide_tick(&mut inst, &mut tracks, sec)?;
        match sec {
            3 => {
                toggle_tide_calm(&mut inst, &mut tracks, 3_500)?;
                deadline_at_3500 = opacity_deadline(&tracks, "sea");
            }
            4 => {
                let d4000 = opacity_deadline(&tracks, "sea");
                if d4000 != deadline_at_3500 || d4000 != 4_400 {
                    return Err(err_pair(
                        "tide-deadline-shifted",
                        format!("deadline shifted from {deadline_at_3500} to {d4000}"),
                    ));
                }
                samples.push(tracks.sample_opacity("sea", 4_400, false).unwrap_or(-1.0));
            }
            6 => toggle_tide_calm(&mut inst, &mut tracks, 6_500)?,
            7 => samples.push(tracks.sample_opacity("sea", 7_400, false).unwrap_or(-1.0)),
            _ => {}
        }
    }
    Ok((samples, inst.live_timer_count()))
}

fn check_tide_utf8_truncation(
    bundle: DesktopModuleBundle,
    perms: DesktopPermissionTable,
    mut theme: DesktopThemeSnapshot,
) -> CheckRes {
    theme.typography.font_scale = 1.4;
    let ctx = base_context(
        BASE_UNIX,
        [0.0, 0.0, 320.0, 320.0],
        theme,
        BTreeMap::from([("intensity".to_owned(), DesktopValue::Number(1.0))]),
    );
    let (mut inst, _) =
        DesktopWidgetInstance::mount_with_permissions("tide-utf8", (bundle, Some(perms)), ctx, 0)
            .map_err(|e| err_pair("tide-utf8-mount", e))?;

    let cases = [
        ("Понедельник", "Воскресенье, 27 Января 2027"),
        ("水曜日テスト", "日本語テスト曜日テスト日付データです"),
        ("Sábado", "Sábado, 27 de Janeiro de 2027"),
    ];
    for (idx, (weekday, date)) in cases.into_iter().enumerate() {
        let rev = inst
            .subscriptions()
            .get("seconds")
            .ok_or_else(|| err_pair("tide-utf8-sub", "seconds missing"))?
            .revision;
        inst.dispatch_event(
            QueuedEvent::WallClockTick {
                key: "seconds".to_owned(),
                revision: rev,
                clock: DesktopClock {
                    unix_s: BASE_UNIX + idx as i64 + 1,
                    time: "18:43:01".to_owned(),
                    weekday: weekday.to_owned(),
                    date: date.to_owned(),
                    timezone: Some("UTC".to_owned()),
                },
            },
            (idx as u64 + 1) * 1_000,
        )
        .map_err(|e| err_pair("tide-utf8-tick", e))?;
        verify_truncated_labels(&inst, weekday, date)?;
    }
    Ok(())
}

fn verify_truncated_labels(inst: &DesktopWidgetInstance, weekday: &str, date: &str) -> CheckRes {
    let day_out = find_text(inst, "day")?;
    let date_out = find_text(inst, "date")?;
    if day_out.chars().count() > 3 || !day_out.ends_with('…') {
        return fail(
            "tide-utf8-day-truncate",
            format!("unexpected day truncation `{day_out}` from `{weekday}`"),
        );
    }
    if date_out.chars().count() > 16 || !date_out.ends_with('…') {
        return fail(
            "tide-utf8-date-truncate",
            format!("unexpected date truncation `{date_out}` from `{date}`"),
        );
    }
    Ok(())
}

struct TideBaseline {
    deadline_ms: u64,
    inherited: kylver_core::desktop_widgets::color::Rgba,
    authored: kylver_core::desktop_widgets::color::Rgba,
}

fn verify_tide_after_theme_switch(
    inst: &DesktopWidgetInstance,
    tracks: &SceneTrackState,
    base: TideBaseline,
) -> CheckRes {
    let deadline_after = opacity_deadline(tracks, "sea");
    let calm = inst
        .model()
        .as_record()
        .and_then(|r| r.get("calm"))
        .and_then(DesktopValue::as_bool);
    if calm != Some(true) {
        return fail(
            "tide-theme-lost-calm",
            format!("expected calm=true, got {calm:?}"),
        );
    }
    if base.deadline_ms != 4_400 || deadline_after != base.deadline_ms {
        return fail(
            "tide-theme-reset-deadline",
            format!(
                "opacity deadline changed from {} to {deadline_after}",
                base.deadline_ms
            ),
        );
    }
    if find_sea_mesh(inst)?.point(0, 0).color == base.inherited {
        return fail(
            "tide-theme-inherited-stale",
            "mesh point (0,0) did not follow theme",
        );
    }
    if find_sea_mesh(inst)?.point(0, 2).color != base.authored {
        return fail(
            "tide-theme-authored-changed",
            "mesh point (0,2) changed on theme switch",
        );
    }
    if inst.live_timer_count() != 1 {
        return fail(
            "tide-theme-timer-count",
            format!(
                "expected 1 timer after theme switch, got {}",
                inst.live_timer_count()
            ),
        );
    }
    Ok(())
}

fn check_tide_theme_switch_preserves_calm_and_deadline(
    bundle: DesktopModuleBundle,
    perms: DesktopPermissionTable,
    dark: DesktopThemeSnapshot,
    light: DesktopThemeSnapshot,
) -> CheckRes {
    let settings = BTreeMap::from([("intensity".to_owned(), DesktopValue::Number(1.0))]);
    let ctx = base_context(BASE_UNIX, [0.0, 0.0, 320.0, 320.0], dark, settings);
    let (mut inst, _) =
        DesktopWidgetInstance::mount_with_permissions("tide-theme", (bundle, Some(perms)), ctx, 0)
            .map_err(|e| err_pair("tide-theme-mount", e))?;
    let mut tracks = SceneTrackState::default();
    tracks.sync_scene(inst.scene(), 0, false);

    let inherited = find_sea_mesh(&inst)?.point(0, 0).color;
    let authored = find_sea_mesh(&inst)?.point(0, 2).color;

    toggle_tide_calm(&mut inst, &mut tracks, 3_500)?;
    let deadline_ms = opacity_deadline(&tracks, "sea");

    let mut light_ctx = inst.context().clone();
    light_ctx.theme = light;
    inst.dispatch_event(
        QueuedEvent::ContextRefresh {
            context: Box::new(light_ctx),
        },
        3_800,
    )
    .map_err(|e| err_pair("tide-theme-switch", e))?;
    tracks.sync_scene(inst.scene(), 3_800, false);

    verify_tide_after_theme_switch(
        &inst,
        &tracks,
        TideBaseline {
            deadline_ms,
            inherited,
            authored,
        },
    )
}

fn is_valid_tide_replay(s1: &[f32], s2: &[f32], timers1: usize, timers2: usize) -> bool {
    s1 == s2 && timers1 == 1 && timers2 == 1
}

pub(super) fn check_bundled_tide() -> CheckRes {
    let (manifest, perms, bundle) = load_bundled("kylver.tide")?;
    if manifest.id != "kylver.tide" || manifest.desktop.as_ref().map(|d| d.api) != Some(1) {
        return fail(
            "tide-manifest-api",
            "kylver.tide manifest must declare api = 1",
        );
    }
    let (dark, light) = dark_and_light_themes();
    let (s1, t1) = check_tide_replay_sequence(bundle.clone(), perms.clone(), dark.clone())?;
    let (s2, t2) = check_tide_replay_sequence(bundle.clone(), perms.clone(), dark.clone())?;
    if !is_valid_tide_replay(&s1, &s2, t1, t2) {
        return fail(
            "tide-replay-mismatch",
            format!("replay samples {s1:?} vs {s2:?}, timers {t1}/{t2}"),
        );
    }
    if (s1[0] - 0.35).abs() > 1e-4 || (s1[1] - 1.0).abs() > 1e-4 {
        return fail(
            "tide-replay-opacity",
            format!("expected [0.35, 1.0] at [4.4s, 7.4s], got {s1:?}"),
        );
    }
    check_tide_utf8_truncation(bundle.clone(), perms.clone(), dark.clone())?;
    check_tide_theme_switch_preserves_calm_and_deadline(bundle, perms, dark, light)
}

fn send_cpu_sample(
    inst: &mut DesktopWidgetInstance,
    revision: u64,
    at_ms: u64,
    percent: f64,
) -> CheckRes {
    let value = DesktopValue::Record(BTreeMap::from([
        ("available".to_owned(), DesktopValue::Bool(true)),
        ("percent".to_owned(), DesktopValue::Number(percent)),
        (
            "sample_time_ms".to_owned(),
            DesktopValue::Number(at_ms as f64),
        ),
    ]));
    inst.dispatch_event(
        QueuedEvent::ServiceSample {
            key: "cpu".to_owned(),
            revision,
            source: "system.cpu".to_owned(),
            value,
            available: true,
            sample_ms: at_ms,
        },
        at_ms,
    )
    .map(|_| ())
    .map_err(|e| err_pair("monitor-sample", e))
}

fn verify_monitor_initial(inst: &DesktopWidgetInstance) -> CheckRes {
    let dash_ok = find_text(inst, "value")? == "\u{2014}";
    let unavail_ok = find_text(inst, "unavailable")?.contains("CPU readings unavailable");
    if !dash_ok || !unavail_ok {
        return fail(
            "monitor-initial-unavailable",
            "monitor must show em dash and unavailable notice before samples",
        );
    }
    Ok(())
}

fn verify_monitor_pause_race(inst: &mut DesktopWidgetInstance, rev_before: u64) -> CheckRes {
    let pause = QueuedEvent::Activate {
        node_key: "pause-toggle".to_owned(),
        tag: "Pause".to_owned(),
    };
    inst.dispatch_event(pause, 3_000)
        .map_err(|e| err_pair("monitor-pause", e))?;
    if !inst.subscriptions().is_empty() || find_button_label(inst, "pause-toggle")? != "Resume" {
        return fail(
            "monitor-pause-state",
            "pause did not drop subscription and relabel button",
        );
    }
    send_cpu_sample(inst, rev_before, 4_000, 99.0)?;
    let count = inst
        .model()
        .as_record()
        .and_then(|r| r.get("samples"))
        .and_then(DesktopValue::as_array)
        .map(|a| a.len());
    if find_text(inst, "value")? != "52%" || count != Some(2) {
        return fail(
            "monitor-paused-race-applied",
            format!("paused CpuSample mutated monitor state: samples={count:?}"),
        );
    }
    Ok(())
}

fn verify_monitor_resume_gap(inst: &mut DesktopWidgetInstance, rev_before: u64) -> CheckRes {
    let resume = QueuedEvent::Activate {
        node_key: "pause-toggle".to_owned(),
        tag: "Pause".to_owned(),
    };
    inst.dispatch_event(resume, 5_000)
        .map_err(|e| err_pair("monitor-resume", e))?;
    let rev_after = inst
        .subscriptions()
        .get("cpu")
        .ok_or_else(|| err_pair("monitor-sub-not-restored", "cpu subscription not restored"))?
        .revision;
    if rev_after <= rev_before {
        return fail(
            "monitor-rev-not-bumped",
            "resume reused old subscription revision",
        );
    }
    send_cpu_sample(inst, rev_after, 10_000, 30.0)?;
    send_cpu_sample(inst, rev_after, 11_000, 35.0)?;
    let children = scene_children(inst)?;
    let has_s1 = children.iter().any(|n| n.key == "series-1");
    let has_s2 = children.iter().any(|n| n.key == "series-2");
    if !has_s1 || !has_s2 {
        return fail(
            "monitor-resume-gap-missing",
            format!("expected series-1 and series-2, got s1={has_s1} s2={has_s2}"),
        );
    }
    Ok(())
}

pub(super) fn check_bundled_monitor() -> CheckRes {
    let (manifest, perms, bundle) = load_bundled("kylver.desktop-monitor")?;
    let reads_cpu = manifest
        .permissions
        .as_ref()
        .is_some_and(|p| p.services.read.iter().any(|s| s == "system.cpu"));
    if manifest.desktop.as_ref().map(|d| d.api) != Some(1) || !reads_cpu {
        return fail(
            "monitor-manifest-scope",
            "kylver.desktop-monitor must declare api = 1 and system.cpu read scope",
        );
    }
    let (dark, _) = dark_and_light_themes();
    let ctx = base_context(BASE_UNIX, [0.0, 0.0, 320.0, 140.0], dark, BTreeMap::new());
    let (mut inst, _) =
        DesktopWidgetInstance::mount_with_permissions("mon-1", (bundle, Some(perms)), ctx, 0)
            .map_err(|e| err_pair("monitor-mount", e))?;
    verify_monitor_initial(&inst)?;

    let rev_before = inst
        .subscriptions()
        .get("cpu")
        .ok_or_else(|| err_pair("monitor-sub-missing", "missing cpu subscription"))?
        .revision;
    send_cpu_sample(&mut inst, rev_before, 1_000, 44.0)?;
    send_cpu_sample(&mut inst, rev_before, 2_000, 52.0)?;
    if find_text(&inst, "value")? != "52%" {
        return fail("monitor-value-mismatch", "expected 52% after two samples");
    }
    verify_monitor_pause_race(&mut inst, rev_before)?;
    verify_monitor_resume_gap(&mut inst, rev_before)
}

fn motif_is_idle(inst: &DesktopWidgetInstance) -> bool {
    inst.subscriptions().is_empty() && inst.live_timer_count() == 0
}

fn verify_motif_loop(group: &DesktopNode) -> CheckRes {
    let Some(track) = &group.loop_track else {
        return fail(
            "motif-loop-missing",
            "breath-group missing declarative loop track",
        );
    };
    let ok = [
        track.field == "opacity",
        (track.rest - 0.65).abs() <= 1e-5,
        (track.period_ms - 4_000.0).abs() <= 1e-3,
        track.keyframes.len() == 3,
    ]
    .into_iter()
    .all(|flag| flag);
    if !ok {
        return fail(
            "motif-loop-mismatch",
            format!("unexpected loop track: {track:?}"),
        );
    }
    Ok(())
}

pub(super) fn check_bundled_motif() -> CheckRes {
    let (manifest, perms, bundle) = load_bundled("kylver.desktop-motif")?;
    if manifest.desktop.as_ref().map(|d| d.api) != Some(1) {
        return fail(
            "motif-manifest-api",
            "kylver.desktop-motif must declare api = 1",
        );
    }
    let (dark, light) = dark_and_light_themes();
    let ctx = base_context(BASE_UNIX, [0.0, 0.0, 160.0, 160.0], dark, BTreeMap::new());
    let (mut inst, _) =
        DesktopWidgetInstance::mount_with_permissions("motif-1", (bundle, Some(perms)), ctx, 0)
            .map_err(|e| err_pair("motif-mount", e))?;
    if !motif_is_idle(&inst) {
        return fail(
            "motif-not-idle",
            "kylver.desktop-motif must have zero subscriptions and zero timers",
        );
    }
    verify_motif_loop(find_child(&inst, "breath-group")?)?;

    let mut light_ctx = inst.context().clone();
    light_ctx.theme = light;
    inst.dispatch_event(
        QueuedEvent::ContextRefresh {
            context: Box::new(light_ctx),
        },
        500,
    )
    .map_err(|e| err_pair("motif-theme-refresh", e))?;
    if !motif_is_idle(&inst) {
        return fail(
            "motif-sub-after-theme",
            "kylver.desktop-motif acquired subscriptions or timers on theme refresh",
        );
    }
    Ok(())
}
