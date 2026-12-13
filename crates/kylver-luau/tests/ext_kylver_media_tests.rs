//! Integration tests for the bundled `kylver.media` `--!strict` Luau extension
//! (bar marquee & pause rules, 64x64 album-art popup panel, interactive seek slider,
//! live elapsed interpolation, strict 1s timer lifecycle, multi-player switcher, and IPC).

use std::{
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use kylver_luau::{
    ButtonVariant, ExtensionCapability, ExtensionKind, ExtensionManager, ExtensionStatus,
    HostBridge, HostError, HostResult, ImageFit, ManifestSource, MonitorCtx, PanelCtx,
    ServiceDomain, SettingFieldKind, UiCommand, ViewNode,
};
use serde_json::{Value, json};

const EXT_ID: &str = "kylver.media";

#[derive(Debug, Clone)]
struct MockPlayer {
    key: String,
    bus_name: String,
    identity: String,
    playback_status: String,
    title: String,
    artist: String,
    album: String,
    art_url: Option<String>,
    track_id: Option<String>,
    length_us: Option<u64>,
    position_us: Option<u64>,
    position_updated_at_ms: Option<u64>,
    can_play: bool,
    can_pause: bool,
    can_go_next: bool,
    can_go_previous: bool,
    can_seek: bool,
    can_control: bool,
}

impl MockPlayer {
    fn spotify_playing(now_ms: u64) -> Self {
        Self {
            key: "spotify".to_owned(),
            bus_name: "org.mpris.MediaPlayer2.spotify".to_owned(),
            identity: "Spotify".to_owned(),
            playback_status: "playing".to_owned(),
            title: "Midnight City".to_owned(),
            artist: "M83".to_owned(),
            album: "Hurry Up, We're Dreaming".to_owned(),
            art_url: Some("file:///tmp/my%20album.jpg".to_owned()),
            track_id: Some("/org/mpris/MediaPlayer2/Track/1".to_owned()),
            length_us: Some(243_000_000),
            position_us: Some(65_000_000),
            position_updated_at_ms: Some(now_ms),
            can_play: true,
            can_pause: true,
            can_go_next: true,
            can_go_previous: true,
            can_seek: true,
            can_control: true,
        }
    }

    fn mpv_paused() -> Self {
        Self {
            key: "mpv".to_owned(),
            bus_name: "org.mpris.MediaPlayer2.mpv".to_owned(),
            identity: "mpv".to_owned(),
            playback_status: "paused".to_owned(),
            title: "Symphony No. 9".to_owned(),
            artist: "Beethoven".to_owned(),
            album: "Complete Works".to_owned(),
            art_url: None,
            track_id: Some("/org/mpris/MediaPlayer2/Track/2".to_owned()),
            length_us: Some(7_200_000_000),
            position_us: Some(3_665_000_000),
            position_updated_at_ms: None,
            can_play: true,
            can_pause: true,
            can_go_next: true,
            can_go_previous: true,
            can_seek: true,
            can_control: true,
        }
    }

    fn to_json(&self) -> Value {
        let mut obj = json!({
            "key": self.key,
            "bus_name": self.bus_name,
            "identity": self.identity,
            "playback_status": self.playback_status,
            "title": self.title,
            "artist": self.artist,
            "album": self.album,
            "can_play": self.can_play,
            "can_pause": self.can_pause,
            "can_go_next": self.can_go_next,
            "can_go_previous": self.can_go_previous,
            "can_seek": self.can_seek,
            "can_control": self.can_control,
            "is_proxy": false,
            "has_active_audio_stream": self.playback_status == "playing",
        });
        if let Some(map) = obj.as_object_mut() {
            if let Some(art) = &self.art_url {
                map.insert("art_url".to_owned(), Value::String(art.clone()));
            }
            if let Some(tid) = &self.track_id {
                map.insert("track_id".to_owned(), Value::String(tid.clone()));
            }
            if let Some(len) = self.length_us {
                map.insert("length_us".to_owned(), json!(len));
            }
            if let Some(pos) = self.position_us {
                map.insert("position_us".to_owned(), json!(pos));
            }
            if let Some(ts) = self.position_updated_at_ms {
                map.insert("position_updated_at_ms".to_owned(), json!(ts));
            }
        }
        obj
    }
}

#[derive(Debug)]
struct MediaMockState {
    players: Vec<MockPlayer>,
    active_key: Option<String>,
    config: Value,
    panel_visible: bool,
    fail_ui_panel: bool,
    refresh_position_ok: bool,
    calls: Vec<(ServiceDomain, String, Value)>,
    ui_commands: Vec<UiCommand>,
    ipc_targets: Vec<String>,
}

impl Default for MediaMockState {
    fn default() -> Self {
        Self {
            players: Vec::new(),
            active_key: None,
            config: json!({}),
            panel_visible: false,
            fail_ui_panel: false,
            refresh_position_ok: true,
            calls: Vec::new(),
            ui_commands: Vec::new(),
            ipc_targets: Vec::new(),
        }
    }
}

impl MediaMockState {
    fn active_player(&self) -> Option<&MockPlayer> {
        if let Some(key) = &self.active_key
            && let Some(p) = self
                .players
                .iter()
                .find(|p| &p.key == key || &p.bus_name == key)
        {
            return Some(p);
        }
        self.players.first()
    }

    fn active_player_mut(&mut self) -> Option<&mut MockPlayer> {
        let key = self.active_key.clone();
        if let Some(k) = key
            && let Some(idx) = self
                .players
                .iter()
                .position(|p| p.key == k || p.bus_name == k)
        {
            return self.players.get_mut(idx);
        }
        self.players.first_mut()
    }

    fn snapshot(&self) -> Value {
        let active = self.active_player().map(MockPlayer::to_json);
        let active_key = self.active_player().map(|p| p.key.clone());
        json!({
            "available": true,
            "active_key": active_key,
            "active": active,
            "players": self.players.iter().map(MockPlayer::to_json).collect::<Vec<_>>(),
        })
    }
}

#[derive(Default)]
struct MediaMockBridge {
    state: Mutex<MediaMockState>,
}

impl MediaMockBridge {
    fn lock_state(&self) -> MutexGuard<'_, MediaMockState> {
        match self.state.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    fn snapshot(&self) -> Value {
        self.lock_state().snapshot()
    }

    fn clear_calls(&self) {
        let mut s = self.lock_state();
        s.calls.clear();
        s.ui_commands.clear();
    }

    fn media_calls(&self) -> Vec<(String, Value)> {
        self.lock_state()
            .calls
            .iter()
            .filter(|(domain, _, _)| *domain == ServiceDomain::Media)
            .map(|(_, method, params)| (method.clone(), params.clone()))
            .collect()
    }

    fn count_media_call(&self, method: &str) -> usize {
        self.media_calls()
            .iter()
            .filter(|(m, _)| m == method)
            .count()
    }
}

impl HostBridge for MediaMockBridge {
    fn config_get(&self, _ext_id: &str) -> HostResult<Value> {
        Ok(self.lock_state().config.clone())
    }

    fn ui_command(&self, ext_id: &str, command: UiCommand) -> HostResult<Value> {
        let mut s = self.lock_state();
        s.ui_commands.push(command.clone());
        match command {
            UiCommand::TogglePanel { panel_id, .. }
            | UiCommand::TogglePopup {
                popup_id: panel_id, ..
            } => {
                if s.fail_ui_panel {
                    return Err(HostError::OperationFailed(
                        "mock toggle_panel failed".to_owned(),
                    ));
                }
                let owner = panel_id
                    .filter(|id| !id.trim().is_empty())
                    .unwrap_or_else(|| ext_id.to_owned());
                s.panel_visible = !s.panel_visible;
                Ok(json!({
                    "panel_id": owner,
                    "visible": s.panel_visible,
                }))
            }
            UiCommand::OpenPanel { panel_id, .. }
            | UiCommand::OpenPopup {
                popup_id: panel_id, ..
            } => {
                if s.fail_ui_panel {
                    return Err(HostError::OperationFailed(
                        "mock open_panel failed".to_owned(),
                    ));
                }
                let owner = panel_id
                    .filter(|id| !id.trim().is_empty())
                    .unwrap_or_else(|| ext_id.to_owned());
                s.panel_visible = true;
                Ok(json!({
                    "panel_id": owner,
                    "visible": true,
                }))
            }
            UiCommand::ClosePanel { .. } | UiCommand::ClosePopup { .. } => {
                let closed = s.panel_visible;
                s.panel_visible = false;
                Ok(json!({ "closed": closed }))
            }
            _ => Ok(json!({ "ok": true })),
        }
    }

    fn ipc_register(&self, _ext_id: &str, target: &str) -> HostResult<()> {
        self.lock_state().ipc_targets.push(target.to_owned());
        Ok(())
    }

    fn service_call(
        &self,
        _ext_id: &str,
        domain: ServiceDomain,
        method: &str,
        params: Value,
    ) -> HostResult<Value> {
        let mut s = self.lock_state();
        s.calls.push((domain, method.to_owned(), params.clone()));

        if domain != ServiceDomain::Media {
            return Ok(json!({ "ok": true }));
        }

        match method {
            "snapshot" | "status" | "read" => Ok(s.snapshot()),
            "players" => Ok(Value::Array(
                s.players.iter().map(MockPlayer::to_json).collect(),
            )),
            "active" => Ok(s.active_player().map_or(Value::Null, MockPlayer::to_json)),
            "select" => {
                let key = params
                    .as_str()
                    .map(str::to_owned)
                    .or_else(|| params.get("key").and_then(Value::as_str).map(str::to_owned))
                    .ok_or_else(|| {
                        HostError::InvalidArgument("media.select requires player key".to_owned())
                    })?;
                if let Some(found) = s
                    .players
                    .iter()
                    .find(|p| p.key == key || p.bus_name == key)
                    .cloned()
                {
                    s.active_key = Some(found.key.clone());
                    Ok(s.snapshot())
                } else {
                    Err(HostError::OperationFailed(format!(
                        "unknown player '{key}'"
                    )))
                }
            }
            "play_pause" => {
                if let Some(p) = s.active_player_mut() {
                    p.playback_status = if p.playback_status == "playing" {
                        "paused".to_owned()
                    } else {
                        "playing".to_owned()
                    };
                }
                Ok(json!({ "ok": true }))
            }
            "play" => {
                if let Some(p) = s.active_player_mut() {
                    p.playback_status = "playing".to_owned();
                }
                Ok(json!({ "ok": true }))
            }
            "pause" => {
                if let Some(p) = s.active_player_mut() {
                    p.playback_status = "paused".to_owned();
                }
                Ok(json!({ "ok": true }))
            }
            "next" | "previous" => Ok(json!({ "ok": true })),
            "set_position" => {
                let pos = params
                    .get("position_us")
                    .and_then(Value::as_i64)
                    .ok_or_else(|| {
                        HostError::InvalidArgument("set_position requires position_us".to_owned())
                    })?;
                if pos < 0 {
                    return Err(HostError::InvalidArgument(
                        "position_us must be non-negative".to_owned(),
                    ));
                }
                let pos_u64 = pos as u64;
                if let Some(p) = s.active_player_mut() {
                    let clamped = match p.length_us {
                        Some(len) => pos_u64.min(len),
                        None => pos_u64,
                    };
                    p.position_us = Some(clamped);
                    p.position_updated_at_ms = Some(now_epoch_ms());
                }
                Ok(json!({ "ok": true, "position_us": pos_u64 }))
            }
            "seek" => {
                let offset = params
                    .get("offset_us")
                    .and_then(Value::as_i64)
                    .ok_or_else(|| {
                        HostError::InvalidArgument("seek requires offset_us".to_owned())
                    })?;
                let mut next_pos = 0_u64;
                if let Some(p) = s.active_player_mut() {
                    let cur = p.position_us.unwrap_or(0);
                    let raw = if offset >= 0 {
                        cur.saturating_add(offset as u64)
                    } else {
                        cur.saturating_sub(offset.unsigned_abs())
                    };
                    next_pos = match p.length_us {
                        Some(len) => raw.min(len),
                        None => raw,
                    };
                    p.position_us = Some(next_pos);
                    p.position_updated_at_ms = Some(now_epoch_ms());
                }
                Ok(json!({ "ok": true, "offset_us": offset, "position_us": next_pos }))
            }
            "refresh_position" => {
                if !s.refresh_position_ok {
                    return Ok(json!({ "ok": false, "position_us": 199_000_000_u64 }));
                }
                let pos = s.active_player().and_then(|p| p.position_us);
                Ok(json!({ "ok": true, "position_us": pos }))
            }
            other => Err(HostError::Unsupported(format!("media.{other}"))),
        }
    }
}

fn now_epoch_ms() -> u64 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_millis() as u64,
        Err(_) => 1_765_359_735_000,
    }
}

fn media_extension_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../extensions/kylver.media")
}

fn load_media_extension(bridge: Arc<MediaMockBridge>) -> ExtensionManager {
    let mut mgr = ExtensionManager::new(bridge);
    match mgr.load_extension_dir(&media_extension_dir(), ManifestSource::Bundled) {
        Ok(id) => assert_eq!(id, EXT_ID),
        Err(err) => panic!("failed to load {EXT_ID}: {err}"),
    }
    assert_eq!(mgr.extension_status(EXT_ID), Some(&ExtensionStatus::Active));
    mgr
}

fn assert_clean(mgr: &ExtensionManager) {
    assert_eq!(mgr.extension_status(EXT_ID), Some(&ExtensionStatus::Active));
    let Some(diag) = mgr.diagnostics(EXT_ID) else {
        panic!("missing diagnostics for {EXT_ID}");
    };
    assert_eq!(
        diag.errors, 0,
        "expected zero runtime errors for {EXT_ID}, got: {diag:?}"
    );
}

fn dispatch_ok(mgr: &mut ExtensionManager, action: &str, payload: Value) {
    if let Err(err) = mgr.dispatch_action(EXT_ID, action, payload) {
        panic!("action '{action}' failed: {err}");
    }
}

fn ipc_ok(mgr: &mut ExtensionManager, target: &str, action: &str, args: Vec<Value>) -> Value {
    match mgr.on_ipc(target, action, args) {
        Ok(v) => v,
        Err(err) => panic!("IPC {target}.{action} failed: {err}"),
    }
}

fn find_node<'a>(
    node: &'a ViewNode,
    predicate: &dyn Fn(&ViewNode) -> bool,
) -> Option<&'a ViewNode> {
    if predicate(node) {
        return Some(node);
    }
    match node {
        ViewNode::Row { children, .. }
        | ViewNode::Col { children, .. }
        | ViewNode::Stack { children, .. }
        | ViewNode::Scroll { children, .. }
        | ViewNode::Grid { children, .. }
        | ViewNode::Box { children, .. } => {
            for child in children {
                if let Some(found) = find_node(child, predicate) {
                    return Some(found);
                }
            }
        }
        ViewNode::PanelHero { trailing, .. } | ViewNode::SectionHeader { trailing, .. } => {
            if let Some(t) = trailing
                && let Some(found) = find_node(t, predicate)
            {
                return Some(found);
            }
        }
        _ => {}
    }
    None
}

fn find_by_key<'a>(node: &'a ViewNode, target_key: &str) -> Option<&'a ViewNode> {
    find_node(node, &|n| node_key(n) == Some(target_key))
}

fn node_key(node: &ViewNode) -> Option<&str> {
    let props = match node {
        ViewNode::Row { props, .. }
        | ViewNode::Col { props, .. }
        | ViewNode::Stack { props, .. }
        | ViewNode::Scroll { props, .. }
        | ViewNode::Grid { props, .. }
        | ViewNode::Box { props, .. }
        | ViewNode::Spacer { props, .. }
        | ViewNode::BarIconButton { props, .. }
        | ViewNode::Text { props, .. }
        | ViewNode::Icon { props, .. }
        | ViewNode::Marquee { props, .. }
        | ViewNode::Image { props, .. }
        | ViewNode::Dot { props, .. }
        | ViewNode::Button { props, .. }
        | ViewNode::Toggle { props, .. }
        | ViewNode::Slider { props, .. }
        | ViewNode::Dropdown { props, .. }
        | ViewNode::Segmented { props, .. }
        | ViewNode::TextField { props, .. }
        | ViewNode::NumberField { props, .. }
        | ViewNode::Progress { props, .. }
        | ViewNode::PanelHero { props, .. }
        | ViewNode::SectionHeader { props, .. }
        | ViewNode::Separator { props, .. }
        | ViewNode::MenuRow { props, .. }
        | ViewNode::Canvas { props, .. } => props,
    };
    props.events.key.as_deref()
}

fn collect_texts<'a>(node: &'a ViewNode, out: &mut Vec<&'a str>) {
    match node {
        ViewNode::Text { text, .. } => out.push(text.as_str()),
        ViewNode::Marquee { text, .. } => out.push(text.as_str()),
        ViewNode::Button { label, .. } => {
            if !label.is_empty() {
                out.push(label.as_str());
            }
        }
        ViewNode::SectionHeader { title, .. } => out.push(title.as_str()),
        ViewNode::MenuRow {
            label,
            subtitle,
            trailing_text,
            ..
        } => {
            out.push(label.as_str());
            if let Some(sub) = subtitle {
                out.push(sub.as_str());
            }
            if let Some(tr) = trailing_text {
                out.push(tr.as_str());
            }
        }
        ViewNode::Row { children, .. }
        | ViewNode::Col { children, .. }
        | ViewNode::Stack { children, .. }
        | ViewNode::Scroll { children, .. }
        | ViewNode::Grid { children, .. }
        | ViewNode::Box { children, .. } => {
            for child in children {
                collect_texts(child, out);
            }
        }
        _ => {}
    }
}

fn dp1_monitor() -> MonitorCtx {
    MonitorCtx {
        monitor_name: "DP-1".to_owned(),
        ..MonitorCtx::default()
    }
}

fn dp1_panel() -> PanelCtx {
    PanelCtx {
        monitor_name: "DP-1".to_owned(),
        panel_id: Some(EXT_ID.to_owned()),
        width: 320.0,
        max_height: 460.0,
        font_scale: 1.0,
        reduce_motion: false,
    }
}

#[test]
fn manifest_schema_ipc_registration_and_zero_idle_timers() {
    let bridge = Arc::new(MediaMockBridge::default());
    {
        let mut s = bridge.lock_state();
        s.players = vec![MockPlayer::spotify_playing(now_epoch_ms())];
        s.active_key = Some("spotify".to_owned());
    }

    let mut mgr = load_media_extension(bridge.clone());
    let Some(manifest) = mgr.extension_manifest(EXT_ID) else {
        panic!("missing manifest for {EXT_ID}");
    };

    assert_eq!(manifest.id, EXT_ID);
    assert_eq!(manifest.name, "Media Player");
    assert_eq!(manifest.version, "1.0.0");
    assert!(manifest.has_kind(ExtensionKind::Bar));
    assert!(manifest.has_kind(ExtensionKind::Panel));
    assert!(manifest.has_capability(ExtensionCapability::Media));
    assert!(manifest.has_capability(ExtensionCapability::Ui));
    assert!(manifest.has_capability(ExtensionCapability::Timer));
    assert!(manifest.has_capability(ExtensionCapability::Ipc));
    assert_eq!(
        manifest.defaults.get("section"),
        Some(&json!("center-begin"))
    );
    assert_eq!(manifest.defaults.get("priority"), Some(&json!(0)));
    assert_eq!(manifest.defaults.get("marquee_enabled"), Some(&json!(true)));
    assert_eq!(manifest.defaults.get("max_label_width"), Some(&json!(180)));
    assert_eq!(manifest.settings_schema.len(), 2);
    assert_eq!(manifest.settings_schema[0].key, "marquee_enabled");
    assert_eq!(manifest.settings_schema[0].kind, SettingFieldKind::Bool);
    assert_eq!(manifest.settings_schema[1].key, "max_label_width");
    assert_eq!(
        manifest.settings_schema[1].kind,
        SettingFieldKind::Int {
            min: Some(80),
            max: Some(360),
            step: Some(10),
            unit: Some("px".to_owned()),
        }
    );

    // Both primary and alias IPC targets are registered.
    let targets = bridge.lock_state().ipc_targets.clone();
    assert!(targets.iter().any(|t| t == "kylver.media"));
    assert!(targets.iter().any(|t| t == "media"));

    // Playing track while panel is closed MUST NOT schedule any background timers.
    let fired = mgr.tick_timers(Instant::now() + Duration::from_secs(60));
    assert!(
        fired.is_empty(),
        "expected ZERO idle timers while panel is closed, got {fired:?}"
    );
    assert_clean(&mgr);
}

#[test]
fn bar_autohides_when_empty_and_pauses_marquee_under_all_conditions() {
    let bridge = Arc::new(MediaMockBridge::default());
    let mut mgr = load_media_extension(bridge.clone());

    // 1. No players -> render_bar returns None.
    assert!(
        mgr.render_bar(EXT_ID, &dp1_monitor()).is_none(),
        "expected render_bar to return None when no players exist"
    );

    // 2. Player with blank title & artist -> render_bar returns None.
    let mut empty_player = MockPlayer::spotify_playing(now_epoch_ms());
    empty_player.title = "   ".to_owned();
    empty_player.artist = String::new();
    empty_player.playback_status = "stopped".to_owned();
    {
        let mut s = bridge.lock_state();
        s.players = vec![empty_player];
        s.active_key = Some("spotify".to_owned());
    }
    let _ = mgr.deliver_event("media.changed", bridge.snapshot());
    assert!(
        mgr.render_bar(EXT_ID, &dp1_monitor()).is_none(),
        "expected render_bar to return None when title and artist are blank"
    );

    // 3. Active playing track -> renders Row pill with running marquee (paused = false).
    {
        let mut s = bridge.lock_state();
        s.players = vec![MockPlayer::spotify_playing(now_epoch_ms())];
        s.active_key = Some("spotify".to_owned());
    }
    let _ = mgr.deliver_event("media.changed", bridge.snapshot());
    let Some(bar) = mgr.render_bar(EXT_ID, &dp1_monitor()) else {
        panic!("expected bar ViewNode for active playing track");
    };
    let ViewNode::Row { props, .. } = &bar else {
        panic!("expected horizontal Row container, got {bar:?}");
    };
    assert_eq!(
        props.events.on_press.as_ref().map(|a| a.handler.as_str()),
        Some("toggle_panel")
    );
    assert_eq!(
        props
            .events
            .on_middle_press
            .as_ref()
            .map(|a| a.handler.as_str()),
        Some("play_pause")
    );
    assert_eq!(
        props.events.on_wheel.as_ref().map(|a| a.handler.as_str()),
        Some("wheel")
    );
    let Some(ViewNode::Marquee {
        text,
        paused,
        max_width,
        ..
    }) = find_by_key(&bar, "media-marquee")
    else {
        panic!("expected media-marquee node in bar: {bar:?}");
    };
    assert_eq!(text, "Midnight City  ·  M83");
    assert!(!paused, "marquee should run while playing normally");
    assert_eq!(*max_width, Some(180.0));

    // 4. Hover pauses marquee, unhover resumes.
    dispatch_ok(&mut mgr, "hover_change", json!({ "hovered": true }));
    let Some(bar_hovered) = mgr.render_bar(EXT_ID, &dp1_monitor()) else {
        panic!("expected bar ViewNode while hovered");
    };
    let Some(ViewNode::Marquee { paused, .. }) = find_by_key(&bar_hovered, "media-marquee") else {
        panic!("missing marquee while hovered");
    };
    assert!(*paused, "marquee must pause on hover");
    dispatch_ok(&mut mgr, "hover_change", json!({ "hovered": false }));

    // 5. reduce_motion pauses marquee.
    let mut reduced = dp1_monitor();
    reduced.reduce_motion = true;
    let Some(bar_rm) = mgr.render_bar(EXT_ID, &reduced) else {
        panic!("expected bar ViewNode under reduce_motion");
    };
    let Some(ViewNode::Marquee { paused, .. }) = find_by_key(&bar_rm, "media-marquee") else {
        panic!("missing marquee under reduce_motion");
    };
    assert!(*paused, "marquee must pause under reduce_motion");

    // 6. Vertical bar uses Col container and pauses marquee.
    let mut vert = dp1_monitor();
    vert.vertical = true;
    let Some(bar_vert) = mgr.render_bar(EXT_ID, &vert) else {
        panic!("expected bar ViewNode in vertical bar");
    };
    assert!(
        matches!(bar_vert, ViewNode::Col { .. }),
        "vertical bar should render Col container"
    );
    let Some(ViewNode::Marquee { paused, .. }) = find_by_key(&bar_vert, "media-marquee") else {
        panic!("missing marquee in vertical bar");
    };
    assert!(*paused, "marquee must pause in vertical bar");

    // 7. Fullscreen pauses marquee.
    let mut fs_ctx = dp1_monitor();
    fs_ctx.fullscreen = true;
    let Some(bar_fs) = mgr.render_bar(EXT_ID, &fs_ctx) else {
        panic!("expected bar ViewNode under fullscreen");
    };
    let Some(ViewNode::Marquee { paused, .. }) = find_by_key(&bar_fs, "media-marquee") else {
        panic!("missing marquee under fullscreen");
    };
    assert!(*paused, "marquee must pause under fullscreen");

    // 8. Hidden bar (`bar.visibility`) pauses marquee.
    let _ = mgr.deliver_event("bar.visibility", json!({ "hidden": true }));
    let Some(bar_hidden) = mgr.render_bar(EXT_ID, &dp1_monitor()) else {
        panic!("expected bar ViewNode when bar_hidden");
    };
    let Some(ViewNode::Marquee { paused, .. }) = find_by_key(&bar_hidden, "media-marquee") else {
        panic!("missing marquee when bar_hidden");
    };
    assert!(*paused, "marquee must pause when bar is hidden");
    let _ = mgr.deliver_event("bar.visibility", json!({ "hidden": false }));

    // 9. Config `marquee_enabled = false` pauses marquee, and `max_label_width` clamps to 80..=360.
    if let Err(err) = mgr.on_config_changed(
        EXT_ID,
        json!({ "marquee_enabled": false, "max_label_width": 500 }),
    ) {
        panic!("on_config_changed failed: {err}");
    }
    let Some(bar_cfg) = mgr.render_bar(EXT_ID, &dp1_monitor()) else {
        panic!("expected bar ViewNode after config change");
    };
    let Some(ViewNode::Marquee {
        paused, max_width, ..
    }) = find_by_key(&bar_cfg, "media-marquee")
    else {
        panic!("missing marquee after config change");
    };
    assert!(*paused, "marquee must pause when marquee_enabled = false");
    assert_eq!(*max_width, Some(360.0));

    // 10. Re-enable marquee, then verify middle-click play_pause and wheel player cycling.
    if let Err(err) = mgr.on_config_changed(
        EXT_ID,
        json!({ "marquee_enabled": true, "max_label_width": 120 }),
    ) {
        panic!("on_config_changed restore failed: {err}");
    }
    {
        let mut s = bridge.lock_state();
        s.players = vec![
            MockPlayer::spotify_playing(now_epoch_ms()),
            MockPlayer::mpv_paused(),
        ];
        s.active_key = Some("spotify".to_owned());
    }
    let _ = mgr.deliver_event("media.changed", bridge.snapshot());
    bridge.clear_calls();

    // Middle click -> play_pause.
    dispatch_ok(&mut mgr, "play_pause", Value::Null);
    assert_eq!(bridge.count_media_call("play_pause"), 1);
    assert_eq!(
        bridge.lock_state().players[0].playback_status,
        "paused",
        "middle-click play_pause should toggle playback"
    );

    // Wheel down -> cycles from spotify to mpv via shell.media.select("mpv").
    dispatch_ok(
        &mut mgr,
        "wheel",
        json!({ "direction": "down", "step_y": -1 }),
    );
    assert!(
        bridge
            .media_calls()
            .iter()
            .any(|(m, p)| m == "select" && *p == json!("mpv")),
        "expected wheel down to select mpv, calls: {:?}",
        bridge.media_calls()
    );
    assert_eq!(bridge.lock_state().active_key.as_deref(), Some("mpv"));

    // Wheel up -> cycles back from mpv to spotify.
    dispatch_ok(&mut mgr, "wheel", json!({ "direction": "up", "step_y": 1 }));
    assert_eq!(bridge.lock_state().active_key.as_deref(), Some("spotify"));

    assert_clean(&mgr);
}

#[test]
fn panel_renders_album_art_fallback_seek_slider_interpolation_transport_gating_and_sources() {
    let bridge = Arc::new(MediaMockBridge::default());
    // Set position_updated_at_ms to 10 seconds in the past to verify live elapsed interpolation.
    let ten_secs_ago_ms = now_epoch_ms().saturating_sub(10_000);
    {
        let mut s = bridge.lock_state();
        s.players = vec![
            MockPlayer::spotify_playing(ten_secs_ago_ms),
            MockPlayer::mpv_paused(),
        ];
        s.active_key = Some("spotify".to_owned());
    }

    let mut mgr = load_media_extension(bridge.clone());
    // Open the panel first (which calls refresh_position), then push a snapshot whose
    // position_updated_at_ms is 10s in the past to verify live elapsed interpolation.
    let _ = mgr.render_panel(EXT_ID, &dp1_panel());
    let _ = mgr.deliver_event("media.changed", bridge.snapshot());
    let Some(panel) = mgr.render_panel(EXT_ID, &dp1_panel()) else {
        panic!("expected panel ViewNode");
    };

    // 1. 64x64 rounded album art with sanitized file:// path and 128x128 decode bounds.
    let Some(ViewNode::Image {
        source,
        width,
        height,
        fit,
        decode_width,
        decode_height,
        placeholder_bg,
        ..
    }) = find_by_key(&panel, "media-album-art")
    else {
        panic!("expected media-album-art ViewNode::Image in panel");
    };
    assert_eq!(source, "/tmp/my album.jpg");
    assert_eq!(*width, Some(64.0));
    assert_eq!(*height, Some(64.0));
    assert_eq!(*fit, ImageFit::Cover);
    assert_eq!(*decode_width, Some(128.0));
    assert_eq!(*decode_height, Some(128.0));
    assert_eq!(placeholder_bg.as_deref(), Some("surface.raised"));

    // 2. Seek slider with live elapsed interpolation (65s + ~10s = ~75s -> "01:14".."01:16") and total "04:03".
    let Some(ViewNode::Slider {
        min,
        max,
        step,
        value,
        disabled,
        on_change,
        on_commit,
        ..
    }) = find_by_key(&panel, "media-seek-slider")
    else {
        panic!("expected media-seek-slider");
    };
    assert_eq!(*min, 0.0);
    assert_eq!(*max, 243.0);
    assert_eq!(*step, Some(1.0));
    assert!(
        *value >= 74.0 && *value <= 77.0,
        "expected interpolated elapsed seconds around 75s, got {value}"
    );
    assert!(!disabled);
    assert_eq!(
        on_change.as_ref().map(|a| a.handler.as_str()),
        Some("seek_preview")
    );
    assert_eq!(
        on_commit.as_ref().map(|a| a.handler.as_str()),
        Some("seek_commit")
    );

    let Some(ViewNode::Text {
        text: total_txt, ..
    }) = find_by_key(&panel, "media-seek-total")
    else {
        panic!("expected media-seek-total text");
    };
    assert_eq!(total_txt, "04:03");

    // 3. Scrub preview updates elapsed display without calling set_position; commit invokes exact integer us.
    bridge.clear_calls();
    dispatch_ok(
        &mut mgr,
        "seek_preview",
        json!({ "value": 125.4, "phase": "move" }),
    );
    assert_eq!(
        bridge.count_media_call("set_position"),
        0,
        "seek_preview must NOT call shell.media.set_position while dragging"
    );
    let Some(panel_scrub) = mgr.render_panel(EXT_ID, &dp1_panel()) else {
        panic!("expected panel during scrub");
    };
    let Some(ViewNode::Text {
        text: scrub_txt, ..
    }) = find_by_key(&panel_scrub, "media-seek-elapsed")
    else {
        panic!("expected elapsed text during scrub");
    };
    assert_eq!(scrub_txt, "02:05");

    dispatch_ok(
        &mut mgr,
        "seek_commit",
        json!({ "value": 125.6, "phase": "up" }),
    );
    assert!(
        bridge
            .media_calls()
            .iter()
            .any(|(m, p)| m == "set_position" && *p == json!({ "position_us": 126_000_000 })),
        "expected seek_commit to invoke set_position(126_000_000), got {:?}",
        bridge.media_calls()
    );

    // 4. Multi-player Sources section lists both Spotify (checked, Playing) and mpv (unchecked, Paused).
    let Some(ViewNode::MenuRow {
        label: sp_lbl,
        checked: sp_chk,
        trailing_text: sp_tr,
        ..
    }) = find_by_key(&panel, "media-source:spotify")
    else {
        panic!("expected media-source:spotify row");
    };
    assert_eq!(sp_lbl, "Spotify");
    assert!(*sp_chk);
    assert_eq!(sp_tr.as_deref(), Some("Playing"));

    let Some(ViewNode::MenuRow {
        label: mpv_lbl,
        checked: mpv_chk,
        trailing_text: mpv_tr,
        ..
    }) = find_by_key(&panel, "media-source:mpv")
    else {
        panic!("expected media-source:mpv row");
    };
    assert_eq!(mpv_lbl, "mpv");
    assert!(!*mpv_chk);
    assert_eq!(mpv_tr.as_deref(), Some("Paused"));

    // 5. Switch to mpv (no art_url -> fallback box, >= 3600s -> h:mm:ss timestamps!).
    dispatch_ok(&mut mgr, "select_source", json!({ "key": "mpv" }));
    let Some(mpv_panel) = mgr.render_panel(EXT_ID, &dp1_panel()) else {
        panic!("expected mpv panel");
    };
    assert!(
        find_by_key(&mpv_panel, "media-album-art").is_none(),
        "mpv has no art_url and must not render ui.image"
    );
    assert!(
        find_by_key(&mpv_panel, "media-album-art-fallback").is_some(),
        "expected fallback music-note box when art_url is absent"
    );
    let Some(ViewNode::Text {
        text: mpv_elapsed, ..
    }) = find_by_key(&mpv_panel, "media-seek-elapsed")
    else {
        panic!("expected mpv elapsed text");
    };
    let Some(ViewNode::Text {
        text: mpv_total, ..
    }) = find_by_key(&mpv_panel, "media-seek-total")
    else {
        panic!("expected mpv total text");
    };
    assert_eq!(mpv_elapsed, "1:01:05");
    assert_eq!(mpv_total, "2:00:00");

    // 6. Transport capability gating & no-length stream hides seek slider & single-player hides Sources.
    let mut restricted = MockPlayer::spotify_playing(now_epoch_ms());
    restricted.art_url = Some("https://cdn.example.com/uncached.jpg".to_owned());
    restricted.length_us = None;
    restricted.can_seek = false;
    restricted.can_go_previous = false;
    restricted.can_pause = false;
    restricted.can_go_next = false;
    {
        let mut s = bridge.lock_state();
        s.players = vec![restricted];
        s.active_key = Some("spotify".to_owned());
    }
    let _ = mgr.deliver_event("media.changed", bridge.snapshot());

    let Some(restricted_panel) = mgr.render_panel(EXT_ID, &dp1_panel()) else {
        panic!("expected restricted panel");
    };
    assert!(
        find_by_key(&restricted_panel, "media-album-art-fallback").is_some(),
        "uncached remote https:// art_url must fall back to music-note box"
    );
    assert!(
        find_by_key(&restricted_panel, "media-seek-slider").is_none(),
        "live stream without length_us must omit seek slider"
    );
    assert!(
        find_by_key(&restricted_panel, "media-sources").is_none(),
        "single-player panel must hide Sources section"
    );

    let Some(ViewNode::Button {
        disabled: prev_dis,
        props: prev_props,
        ..
    }) = find_by_key(&restricted_panel, "media-btn-previous")
    else {
        panic!("missing previous button");
    };
    assert!(*prev_dis);
    assert!(prev_props.events.on_press.is_none());

    let Some(ViewNode::Button {
        disabled: pp_dis,
        variant: pp_var,
        props: pp_props,
        ..
    }) = find_by_key(&restricted_panel, "media-btn-play-pause")
    else {
        panic!("missing play-pause button");
    };
    assert_eq!(*pp_var, ButtonVariant::Primary);
    assert!(*pp_dis);
    assert!(pp_props.events.on_press.is_none());

    let Some(ViewNode::Button {
        disabled: next_dis,
        props: next_props,
        ..
    }) = find_by_key(&restricted_panel, "media-btn-next")
    else {
        panic!("missing next button");
    };
    assert!(*next_dis);
    assert!(next_props.events.on_press.is_none());

    // 7. Track with length_us > 0 but can_seek = false renders disabled slider and ignores seek_commit.
    {
        let mut s = bridge.lock_state();
        s.players[0].length_us = Some(180_000_000);
        s.players[0].can_seek = false;
    }
    let _ = mgr.deliver_event("media.changed", bridge.snapshot());
    let Some(noseek_panel) = mgr.render_panel(EXT_ID, &dp1_panel()) else {
        panic!("expected non-seekable panel");
    };
    let Some(ViewNode::Slider { disabled, .. }) = find_by_key(&noseek_panel, "media-seek-slider")
    else {
        panic!("expected disabled seek slider");
    };
    assert!(*disabled, "slider must be disabled when can_seek is false");
    bridge.clear_calls();
    dispatch_ok(&mut mgr, "seek_commit", json!({ "value": 42 }));
    assert_eq!(bridge.count_media_call("set_position"), 0);

    // Verify metadata texts rendered cleanly.
    let mut texts = Vec::new();
    collect_texts(&noseek_panel, &mut texts);
    assert!(texts.contains(&"Midnight City"));
    assert!(texts.contains(&"M83"));

    assert_clean(&mgr);
}

#[test]
fn timer_lifecycle_strictly_starts_on_playing_open_and_cancels_on_all_close_and_pause_paths() {
    let bridge = Arc::new(MediaMockBridge::default());
    {
        let mut s = bridge.lock_state();
        s.players = vec![MockPlayer::spotify_playing(now_epoch_ms())];
        s.active_key = Some("spotify".to_owned());
    }

    let mut mgr = load_media_extension(bridge.clone());
    bridge.clear_calls();

    // 1. Direct render_panel open calls refresh_position() and starts 1s interpolation timer.
    let _ = mgr.render_panel(EXT_ID, &dp1_panel());
    assert_eq!(
        bridge.count_media_call("refresh_position"),
        1,
        "opening panel via direct render_panel must call shell.media.refresh_position()"
    );
    let t1 = Instant::now() + Duration::from_millis(1_100);
    let fired = mgr.tick_timers(t1);
    assert_eq!(
        fired,
        vec![EXT_ID.to_owned()],
        "expected 1s interpolation timer to fire while panel is open & playing"
    );

    // 2. Multi-monitor safety: rendering DP-2 (panel_open = false) MUST NOT stop DP-1's timer.
    let dp2_closed = MonitorCtx {
        monitor_name: "DP-2".to_owned(),
        panel_open: false,
        ..MonitorCtx::default()
    };
    let _ = mgr.render_bar(EXT_ID, &dp2_closed);
    let t2 = t1 + Duration::from_millis(1_100);
    assert_eq!(
        mgr.tick_timers(t2),
        vec![EXT_ID.to_owned()],
        "other monitor bar render must NOT cancel open panel timer"
    );

    // 3. Backdrop / external close on DP-1 (render_bar("DP-1", panel_open = false)) cancels timer!
    //    Verifies NO synthetic "primary" key leaked into panel_open_by_monitor.
    let dp1_closed = MonitorCtx {
        monitor_name: "DP-1".to_owned(),
        panel_open: false,
        ..MonitorCtx::default()
    };
    let _ = mgr.render_bar(EXT_ID, &dp1_closed);
    let t3 = t2 + Duration::from_secs(10);
    assert!(
        mgr.tick_timers(t3).is_empty(),
        "backdrop close on DP-1 must cancel interpolation timer immediately"
    );
    assert_eq!(
        ipc_ok(&mut mgr, "media", "status", vec![])["panel_open"],
        json!(false)
    );

    // 4. Open via toggle_panel (no monitor arg), render_panel on DP-1, then close via panel_key Escape.
    bridge.clear_calls();
    dispatch_ok(&mut mgr, "toggle_panel", json!({}));
    assert_eq!(bridge.count_media_call("refresh_position"), 1);
    let _ = mgr.render_panel(EXT_ID, &dp1_panel());
    assert_eq!(
        mgr.tick_timers(t3 + Duration::from_millis(1_100)),
        vec![EXT_ID.to_owned()]
    );
    dispatch_ok(&mut mgr, "panel_key", json!({ "key": "Escape" }));
    assert!(
        mgr.tick_timers(t3 + Duration::from_secs(10)).is_empty(),
        "Escape key must cancel interpolation timer immediately"
    );

    // 5. Open via toggle_panel -> close via toggle_panel (`visible: false`).
    //    First sync host mock panel_visible = false (since Escape called close_panel).
    assert!(!bridge.lock_state().panel_visible);
    dispatch_ok(&mut mgr, "toggle_panel", json!({ "monitor": "DP-1" }));
    assert!(bridge.lock_state().panel_visible);
    let t4 = t3 + Duration::from_secs(12);
    assert_eq!(mgr.tick_timers(t4), vec![EXT_ID.to_owned()]);
    dispatch_ok(&mut mgr, "toggle_panel", json!({ "monitor": "DP-1" }));
    assert!(!bridge.lock_state().panel_visible);
    assert!(
        mgr.tick_timers(t4 + Duration::from_secs(10)).is_empty(),
        "toggle_panel close must cancel interpolation timer immediately"
    );

    // 6. Open panel on playing track, then pause -> timer MUST cancel immediately!
    dispatch_ok(&mut mgr, "toggle_panel", json!({ "monitor": "DP-1" }));
    let t5 = t4 + Duration::from_secs(12);
    assert_eq!(mgr.tick_timers(t5), vec![EXT_ID.to_owned()]);
    {
        let mut s = bridge.lock_state();
        s.players[0].playback_status = "paused".to_owned();
    }
    let _ = mgr.deliver_event("media.changed", bridge.snapshot());
    assert!(
        mgr.tick_timers(t5 + Duration::from_secs(10)).is_empty(),
        "pausing playback must cancel interpolation timer immediately"
    );

    // Stale timer tick delivered after cancel is ignored cleanly (returns empty notified list).
    let stale_notified = mgr.deliver_event(
        "media.position_tick",
        json!({ "timer_id": "stale-timer-999" }),
    );
    assert!(
        stale_notified.is_empty(),
        "stale timer tick must be ignored, got {stale_notified:?}"
    );

    // 7. Resuming playback while panel is still open restarts timer; switching to no-length stream cancels it!
    {
        let mut s = bridge.lock_state();
        s.players[0].playback_status = "playing".to_owned();
    }
    let _ = mgr.deliver_event("media.changed", bridge.snapshot());
    let t6 = t5 + Duration::from_secs(12);
    assert_eq!(mgr.tick_timers(t6), vec![EXT_ID.to_owned()]);

    {
        let mut s = bridge.lock_state();
        s.players[0].length_us = None;
    }
    let _ = mgr.deliver_event("media.changed", bridge.snapshot());
    assert!(
        mgr.tick_timers(t6 + Duration::from_secs(10)).is_empty(),
        "no-length track must cancel interpolation timer immediately"
    );

    // 8. Restore length_us and test IPC close & destroy (`set_enabled(false)`) timer cancellation.
    {
        let mut s = bridge.lock_state();
        s.players[0].length_us = Some(243_000_000);
    }
    let _ = mgr.deliver_event("media.changed", bridge.snapshot());
    let t7 = t6 + Duration::from_secs(12);
    assert_eq!(mgr.tick_timers(t7), vec![EXT_ID.to_owned()]);

    let close_res = ipc_ok(&mut mgr, "media", "close", vec![]);
    assert_eq!(close_res["open"], json!(false));
    assert!(
        mgr.tick_timers(t7 + Duration::from_secs(10)).is_empty(),
        "IPC close must cancel interpolation timer immediately"
    );

    let open_res = ipc_ok(&mut mgr, "kylver.media", "open", vec![]);
    assert_eq!(open_res["open"], json!(true));
    let t8 = t7 + Duration::from_secs(12);
    assert_eq!(mgr.tick_timers(t8), vec![EXT_ID.to_owned()]);

    if let Err(err) = mgr.set_enabled(EXT_ID, false) {
        panic!("set_enabled(false) failed: {err}");
    }
    assert!(
        mgr.tick_timers(t8 + Duration::from_secs(10)).is_empty(),
        "destroy via set_enabled(false) must cancel interpolation timer immediately"
    );
}

#[test]
fn ipc_commands_cover_status_transport_select_seek_validation_and_panel_toggle() {
    let bridge = Arc::new(MediaMockBridge::default());
    {
        let mut s = bridge.lock_state();
        s.players = vec![
            MockPlayer::spotify_playing(now_epoch_ms()),
            MockPlayer::mpv_paused(),
        ];
        s.active_key = Some("spotify".to_owned());
    }

    let mut mgr = load_media_extension(bridge.clone());
    bridge.clear_calls();

    // 1. status via alias "media" and primary "kylver.media".
    let status = ipc_ok(&mut mgr, "media", "status", vec![]);
    assert_eq!(status["ok"], json!(true));
    assert_eq!(status["available"], json!(true));
    assert_eq!(status["active_key"], json!("spotify"));
    assert_eq!(status["title"], json!("Midnight City"));
    assert_eq!(status["playing"], json!(true));
    assert_eq!(status["player_count"], json!(2));

    // 2. play-pause, play, pause, next, previous.
    let pp = ipc_ok(&mut mgr, "media", "play-pause", vec![]);
    assert_eq!(pp["ok"], json!(true));
    assert_eq!(pp["status"]["playing"], json!(false));

    let pl = ipc_ok(&mut mgr, "kylver.media", "play", vec![]);
    assert_eq!(pl["ok"], json!(true));
    assert_eq!(pl["status"]["playing"], json!(true));

    let pa = ipc_ok(&mut mgr, "media", "pause", vec![]);
    assert_eq!(pa["ok"], json!(true));
    assert_eq!(pa["status"]["playing"], json!(false));

    let nx = ipc_ok(&mut mgr, "media", "next", vec![]);
    assert_eq!(nx["ok"], json!(true));
    let pv = ipc_ok(&mut mgr, "media", "previous", vec![]);
    assert_eq!(pv["ok"], json!(true));

    assert_eq!(bridge.count_media_call("play_pause"), 1);
    assert_eq!(bridge.count_media_call("play"), 1);
    assert_eq!(bridge.count_media_call("pause"), 1);
    assert_eq!(bridge.count_media_call("next"), 1);
    assert_eq!(bridge.count_media_call("previous"), 1);

    // 3. select <key> + invalid empty select.
    let bad_sel = ipc_ok(&mut mgr, "media", "select", vec![json!("")]);
    assert_eq!(bad_sel["ok"], json!(false));
    let sel = ipc_ok(&mut mgr, "media", "select", vec![json!("mpv")]);
    assert_eq!(sel["ok"], json!(true));
    assert_eq!(sel["status"]["active_key"], json!("mpv"));

    // 4. seek <seconds>: absolute integer, signed relative integer, and strict rejection of non-integers.
    bridge.clear_calls();
    for invalid in [
        json!(1.5),
        json!("2.5"),
        json!("abc"),
        json!(""),
        Value::Null,
    ] {
        let res = ipc_ok(&mut mgr, "media", "seek", vec![invalid.clone()]);
        assert_eq!(
            res["ok"],
            json!(false),
            "seek must reject non-integer input {invalid:?}, got {res:?}"
        );
    }
    assert_eq!(bridge.count_media_call("set_position"), 0);
    assert_eq!(bridge.count_media_call("seek"), 0);

    let abs_seek = ipc_ok(&mut mgr, "media", "seek", vec![json!(90)]);
    assert_eq!(abs_seek["ok"], json!(true));
    assert_eq!(abs_seek["position_us"], json!(90_000_000));
    assert!(
        bridge
            .media_calls()
            .iter()
            .any(|(m, p)| m == "set_position" && *p == json!({ "position_us": 90_000_000 }))
    );

    let str_seek = ipc_ok(&mut mgr, "media", "seek", vec![json!("120")]);
    assert_eq!(str_seek["ok"], json!(true));
    assert_eq!(str_seek["position_us"], json!(120_000_000));

    let rel_fwd = ipc_ok(&mut mgr, "media", "seek", vec![json!("+15")]);
    assert_eq!(rel_fwd["ok"], json!(true));
    assert_eq!(rel_fwd["offset_us"], json!(15_000_000));
    assert!(
        bridge
            .media_calls()
            .iter()
            .any(|(m, p)| m == "seek" && *p == json!({ "offset_us": 15_000_000 }))
    );

    let rel_back = ipc_ok(&mut mgr, "media", "seek", vec![json!(-10)]);
    assert_eq!(rel_back["ok"], json!(true));
    assert_eq!(rel_back["offset_us"], json!(-10_000_000));
    assert!(
        bridge
            .media_calls()
            .iter()
            .any(|(m, p)| m == "seek" && *p == json!({ "offset_us": -10_000_000 }))
    );

    // 5. toggle IPC opens and closes panel cleanly.
    let tog1 = ipc_ok(&mut mgr, "media", "toggle", vec![]);
    assert_eq!(tog1["ok"], json!(true));
    assert_eq!(tog1["open"], json!(true));
    let tog2 = ipc_ok(&mut mgr, "media", "toggle", vec![]);
    assert_eq!(tog2["ok"], json!(true));
    assert_eq!(tog2["open"], json!(false));

    assert_clean(&mgr);
}

#[test]
fn art_url_sanitization_blocks_traversal_non_local_schemes_and_control_bytes() {
    let bridge = Arc::new(MediaMockBridge::default());
    {
        let mut s = bridge.lock_state();
        s.players = vec![MockPlayer::spotify_playing(now_epoch_ms())];
        s.active_key = Some("spotify".to_owned());
    }
    let mut mgr = load_media_extension(bridge.clone());

    // Valid local sources: file:/// with query/fragment, file://localhost/, bare absolute path.
    let valid_cases = [
        ("file:///tmp/my%20album.jpg?v=2#cover", "/tmp/my album.jpg"),
        ("file://localhost/tmp/cover.png?size=128", "/tmp/cover.png"),
        ("/tmp/direct_cover.webp", "/tmp/direct_cover.webp"),
    ];
    for (raw_url, expected_path) in valid_cases {
        {
            let mut s = bridge.lock_state();
            s.players[0].art_url = Some(raw_url.to_owned());
        }
        let _ = mgr.deliver_event("media.changed", bridge.snapshot());
        let Some(panel) = mgr.render_panel(EXT_ID, &dp1_panel()) else {
            panic!("expected panel for valid art_url {raw_url}");
        };
        let Some(ViewNode::Image { source, .. }) = find_by_key(&panel, "media-album-art") else {
            panic!("expected ViewNode::Image for valid art_url {raw_url}");
        };
        assert_eq!(source, expected_path, "art_url={raw_url}");
    }

    // Rejected traversal, non-localhost file URI, non-file schemes, relative paths, NUL/control/backslash.
    let rejected_cases = [
        "file:///tmp/%2e%2e/etc/passwd",
        "file:///tmp/%2E%2E/etc/passwd",
        "/tmp/../secret.png",
        "file:///tmp/..",
        "file://evil.example/art.jpg",
        "data:image/png;base64,iVBORw0KGgo=",
        "ftp://host/art.jpg",
        "smb://server/share/art.jpg",
        "http://example.com/art.jpg",
        "https://cdn.example.com/art.jpg",
        "cover.png",
        "./cover.png",
        "file:///tmp/art%00.png",
        "file:///tmp/art%0a.png",
        "file:///tmp/art%5csecret.png",
        "file:///",
        "/",
    ];
    for bad_url in rejected_cases {
        {
            let mut s = bridge.lock_state();
            s.players[0].art_url = Some(bad_url.to_owned());
        }
        let _ = mgr.deliver_event("media.changed", bridge.snapshot());
        let Some(panel) = mgr.render_panel(EXT_ID, &dp1_panel()) else {
            panic!("expected panel for rejected art_url {bad_url}");
        };
        assert!(
            find_by_key(&panel, "media-album-art").is_none(),
            "unsafe art_url `{bad_url}` must NOT render ViewNode::Image"
        );
        assert!(
            find_by_key(&panel, "media-album-art-fallback").is_some(),
            "unsafe art_url `{bad_url}` must render media-album-art-fallback"
        );
    }

    assert_clean(&mgr);
}

#[test]
fn fallback_active_player_syncs_before_transport_seek_and_wheel_cycling() {
    let bridge = Arc::new(MediaMockBridge::default());
    let mut empty_active = MockPlayer::spotify_playing(now_epoch_ms());
    empty_active.key = "idle".to_owned();
    empty_active.bus_name = "org.mpris.MediaPlayer2.idle".to_owned();
    empty_active.identity = "IdlePlayer".to_owned();
    empty_active.title = String::new();
    empty_active.artist = String::new();
    empty_active.playback_status = "stopped".to_owned();
    empty_active.position_us = Some(0);

    let spotify = MockPlayer::spotify_playing(now_epoch_ms());
    let mpv = MockPlayer::mpv_paused();

    {
        let mut s = bridge.lock_state();
        s.players = vec![empty_active, spotify, mpv];
        // Service active player has blank metadata, so UI displays fallback player "spotify".
        s.active_key = Some("idle".to_owned());
    }

    let mut mgr = load_media_extension(bridge.clone());
    bridge.clear_calls();

    // 1. Triggering play_pause while displayed player ("spotify") != service active ("idle")
    //    must select "spotify" FIRST before invoking play_pause.
    dispatch_ok(&mut mgr, "play_pause", Value::Null);
    let calls = bridge.media_calls();
    let select_pos = calls
        .iter()
        .position(|(m, p)| m == "select" && *p == json!("spotify"));
    let pp_pos = calls.iter().position(|(m, _)| m == "play_pause");
    assert!(
        matches!((select_pos, pp_pos), (Some(s), Some(p)) if s < p),
        "expected select(\"spotify\") before play_pause, got {calls:?}"
    );
    assert_eq!(bridge.lock_state().active_key.as_deref(), Some("spotify"));

    // 2. Reset service active back to "idle" and verify seek_commit selects "spotify" before set_position.
    {
        let mut s = bridge.lock_state();
        s.active_key = Some("idle".to_owned());
    }
    let _ = mgr.deliver_event("media.changed", bridge.snapshot());
    bridge.clear_calls();

    dispatch_ok(&mut mgr, "seek_commit", json!({ "value": 95 }));
    let seek_calls = bridge.media_calls();
    let sel_before_seek = seek_calls
        .iter()
        .position(|(m, p)| m == "select" && *p == json!("spotify"));
    let set_pos_idx = seek_calls
        .iter()
        .position(|(m, p)| m == "set_position" && *p == json!({ "position_us": 95_000_000 }));
    assert!(
        matches!((sel_before_seek, set_pos_idx), (Some(s), Some(p)) if s < p),
        "expected select(\"spotify\") before set_position, got {seek_calls:?}"
    );
    assert_eq!(bridge.lock_state().players[1].position_us, Some(95_000_000));
    assert_eq!(
        bridge.lock_state().players[0].position_us,
        Some(0),
        "idle player position must remain untouched"
    );

    // 3. Wheel fallback without `direction` uses luau_renderer sign: step_y < 0 = down (+1), step_y > 0 = up (-1).
    //    Also verify indexing starts from displayed player ("spotify" at index 2) even when active is "idle".
    {
        let mut s = bridge.lock_state();
        s.active_key = Some("idle".to_owned());
    }
    let _ = mgr.deliver_event("media.changed", bridge.snapshot());
    bridge.clear_calls();

    // step_y = -1 (scroll down -> next player after displayed "spotify" => "mpv")
    dispatch_ok(&mut mgr, "wheel", json!({ "step_y": -1 }));
    assert_eq!(bridge.lock_state().active_key.as_deref(), Some("mpv"));

    // step_y = 1 (scroll up -> previous player before "mpv" => "spotify")
    dispatch_ok(&mut mgr, "wheel", json!({ "step_y": 1 }));
    assert_eq!(bridge.lock_state().active_key.as_deref(), Some("spotify"));

    assert_clean(&mgr);
}

#[test]
fn failed_ui_panel_calls_and_failed_refresh_position_do_not_corrupt_state_or_start_timers() {
    let bridge = Arc::new(MediaMockBridge::default());
    {
        let mut s = bridge.lock_state();
        s.players = vec![MockPlayer::spotify_playing(now_epoch_ms())];
        s.active_key = Some("spotify".to_owned());
        s.fail_ui_panel = true;
    }

    let mut mgr = load_media_extension(bridge.clone());
    bridge.clear_calls();

    // 1. Failed toggle_panel action MUST NOT set panel_open or start the 1s timer.
    dispatch_ok(&mut mgr, "toggle_panel", json!({ "monitor": "DP-1" }));
    assert_eq!(
        ipc_ok(&mut mgr, "media", "status", vec![])["panel_open"],
        json!(false)
    );
    assert!(
        mgr.tick_timers(Instant::now() + Duration::from_secs(10))
            .is_empty(),
        "failed toggle_panel must NOT start interpolation timer"
    );

    // 2. Failed IPC open and toggle MUST return ok: false, open: false, and zero timers.
    let open_res = ipc_ok(&mut mgr, "media", "open", vec![]);
    assert_eq!(open_res["ok"], json!(false));
    assert_eq!(open_res["open"], json!(false));

    let toggle_res = ipc_ok(&mut mgr, "media", "toggle", vec![]);
    assert_eq!(toggle_res["ok"], json!(false));
    assert_eq!(toggle_res["open"], json!(false));
    assert!(
        mgr.tick_timers(Instant::now() + Duration::from_secs(20))
            .is_empty(),
        "failed IPC open/toggle must NOT start interpolation timer"
    );

    // 3. When refresh_position returns `{ ok: false, position_us: 199_000_000 }`, active position is NOT overwritten.
    {
        let mut s = bridge.lock_state();
        s.fail_ui_panel = false;
        s.refresh_position_ok = false;
        s.players[0].playback_status = "paused".to_owned();
        s.players[0].position_us = Some(65_000_000);
    }
    let _ = mgr.deliver_event("media.changed", bridge.snapshot());

    let Some(panel) = mgr.render_panel(EXT_ID, &dp1_panel()) else {
        panic!("expected panel");
    };
    let Some(ViewNode::Text { text: elapsed, .. }) = find_by_key(&panel, "media-seek-elapsed")
    else {
        panic!("expected media-seek-elapsed");
    };
    assert_eq!(
        elapsed, "01:05",
        "refresh_position with ok=false must not overwrite active position"
    );

    assert_clean(&mgr);
}
