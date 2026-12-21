// SPDX-License-Identifier: MIT

mod seek;

use zbus::zvariant::{OwnedObjectPath, Str};

use super::artwork::{fetch_and_cache_remote_art, validate_remote_art_bytes};
use super::*;
use std::{io::Cursor, path::Path};

fn assert_position(player: &MprisPlayer, us: u64, updated: Option<u64>) {
    assert_eq!(player.position_us, Some(us));
    assert_eq!(player.position_updated_at_ms, updated);
}

fn mk_player(bus_name: &str, identity: &str, status: PlaybackStatus, title: &str) -> MprisPlayer {
    MprisPlayer {
        bus_name: bus_name.to_owned(),
        key: player_key_from_bus_name(bus_name),
        identity: identity.to_owned(),
        desktop_entry: None,
        owner_pid: None,
        playback_status: status,
        title: title.to_owned(),
        artist: "Artist".to_owned(),
        album: String::new(),
        art_url: None,
        track_id: None,
        length_us: None,
        position_us: None,
        position_updated_at_ms: None,
        can_play: true,
        can_pause: true,
        can_go_next: true,
        can_go_previous: true,
        can_seek: false,
        can_control: true,
        is_proxy: is_proxy_player(bus_name),
        has_active_audio_stream: false,
    }
}

#[test]
fn ranks_playing_and_audio_stream_players_and_deprioritizes_playerctld() {
    let players = vec![
        mk_player(
            "org.mpris.MediaPlayer2.playerctld",
            "playerctld",
            PlaybackStatus::Playing,
            "Proxy Track",
        ),
        mk_player(
            "org.mpris.MediaPlayer2.chromium.instance1",
            "Chromium",
            PlaybackStatus::Paused,
            "Video",
        ),
        mk_player(
            "org.mpris.MediaPlayer2.spotify",
            "Spotify",
            PlaybackStatus::Playing,
            "Track A",
        ),
        mk_player(
            "org.mpris.MediaPlayer2.mpv",
            "mpv",
            PlaybackStatus::Playing,
            "Track B",
        ),
    ];

    let ranked = rank_players(&players, &["mpv".to_owned()]);
    assert_eq!(ranked[0].key, "mpv");
    assert!(ranked[0].has_active_audio_stream);
    assert_eq!(ranked[1].key, "spotify");
    assert_eq!(ranked[2].key, "chromium.instance1");
    let last = &ranked[3];
    assert_eq!(last.key, "playerctld");
    assert!(last.is_proxy);
}

#[test]
fn supports_manual_selection_and_source_cycling() {
    let svc = MediaService::offline();
    svc.set_players(
        vec![
            mk_player(
                "org.mpris.MediaPlayer2.spotify",
                "Spotify",
                PlaybackStatus::Playing,
                "Track A",
            ),
            mk_player(
                "org.mpris.MediaPlayer2.mpv",
                "mpv",
                PlaybackStatus::Paused,
                "Track B",
            ),
        ],
        true,
    );
    assert_eq!(svc.snapshot().active_key.as_deref(), Some("spotify"));
    assert_eq!(svc.source_next().active_key.as_deref(), Some("mpv"));
    assert_eq!(svc.source_previous().active_key.as_deref(), Some("spotify"));
    let selected = svc.select_player("mpv").expect("select mpv");
    assert_eq!(selected.active_key.as_deref(), Some("mpv"));
    assert!(svc.select_player("missing").is_err());
}

#[test]
fn remote_art_validation_and_disk_cache_resolution() {
    assert!(validate_remote_art_bytes(b"").is_err());
    assert!(validate_remote_art_bytes(b"<html>not image</html>").is_err());

    let mut png_bytes = Vec::new();
    let img = image::RgbaImage::from_pixel(2, 2, image::Rgba([255, 0, 128, 255]));
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut Cursor::new(&mut png_bytes), image::ImageFormat::Png)
        .expect("encode png");
    assert!(validate_remote_art_bytes(&png_bytes).is_ok());

    let dir = tempfile::tempdir().expect("tempdir");
    let url = "https://example.invalid/cover.png";
    let cached = remote_art_cache_path(dir.path(), url);
    std::fs::write(&cached, &png_bytes).expect("write cache");

    let svc = MediaService::offline_with_cache_dir(dir.path().to_path_buf());
    let mut player = mk_player(
        "org.mpris.MediaPlayer2.mpv",
        "mpv",
        PlaybackStatus::Playing,
        "Cached Art",
    );
    player.art_url = Some(url.to_owned());
    let snap = svc.set_players(vec![player], true);
    let expected = format!("file://{}", cached.display());
    assert_eq!(
        snap.active.expect("active").art_url.as_deref(),
        Some(expected.as_str())
    );
}

#[test]
fn empty_cache_dir_disables_remote_art_disk_lookup_and_writes() {
    let url = "https://example.invalid/empty-cache-dir-cover.png";
    let cwd_candidate = remote_art_cache_path(Path::new(""), url);
    assert!(!cwd_candidate.exists());

    assert!(fetch_and_cache_remote_art(url, Path::new("")).is_err());
    let svc = MediaService::offline_with_cache_dir(PathBuf::new());
    let mut player = mk_player(
        "org.mpris.MediaPlayer2.mpv",
        "mpv",
        PlaybackStatus::Playing,
        "Offline Track",
    );
    player.art_url = Some(url.to_owned());
    let snap = svc.set_players(vec![player], true);
    assert_eq!(snap.active.expect("active").art_url, None);
    assert!(
        !cwd_candidate.exists(),
        "empty art_cache_dir must never write into CWD"
    );
}

fn check_length_variants(meta: &mut HashMap<String, OwnedValue>) {
    assert_eq!(parse_length_us(meta), None);

    meta.insert("mpris:length".to_owned(), OwnedValue::from(180_000_000_i64));
    assert_eq!(parse_length_us(meta), Some(180_000_000));

    meta.insert("mpris:length".to_owned(), OwnedValue::from(240_000_000_u64));
    assert_eq!(parse_length_us(meta), Some(240_000_000));

    meta.insert("mpris:length".to_owned(), OwnedValue::from(90_000_000_i32));
    assert_eq!(parse_length_us(meta), Some(90_000_000));

    meta.insert("mpris:length".to_owned(), OwnedValue::from(60_000_000_u32));
    assert_eq!(parse_length_us(meta), Some(60_000_000));

    for invalid in [
        OwnedValue::from(0_i64),
        OwnedValue::from(-1_000_i64),
        OwnedValue::from(0_u64),
        OwnedValue::from(0_i32),
        OwnedValue::from(-5_i32),
        OwnedValue::from(0_u32),
        OwnedValue::from(Str::from("180000000")),
    ] {
        meta.insert("mpris:length".to_owned(), invalid);
        assert_eq!(parse_length_us(meta), None);
    }
}

fn check_track_id_variants(meta: &mut HashMap<String, OwnedValue>) {
    // mpris:trackid variants (ObjectPath, Str, empty/whitespace, wrong type)
    meta.clear();
    assert_eq!(parse_track_id(meta), None);

    let obj_path =
        OwnedObjectPath::try_from("/org/mpris/MediaPlayer2/Track/42").expect("valid path");
    meta.insert(
        "mpris:trackid".to_owned(),
        OwnedValue::try_from(Value::from(obj_path)).expect("trackid value"),
    );
    assert_eq!(
        parse_track_id(meta).as_deref(),
        Some("/org/mpris/MediaPlayer2/Track/42")
    );

    meta.insert(
        "mpris:trackid".to_owned(),
        OwnedValue::from(Str::from("  /spotify/track/abc  ")),
    );
    assert_eq!(parse_track_id(meta).as_deref(), Some("/spotify/track/abc"));

    meta.insert("mpris:trackid".to_owned(), OwnedValue::from(Str::from("")));
    assert_eq!(parse_track_id(meta), None);

    meta.insert(
        "mpris:trackid".to_owned(),
        OwnedValue::from(Str::from("   ")),
    );
    assert_eq!(parse_track_id(meta), None);

    meta.insert("mpris:trackid".to_owned(), OwnedValue::from(42_i64));
    assert_eq!(parse_track_id(meta), None);

    let no_track_path = OwnedObjectPath::try_from(MPRIS_NO_TRACK_ID).expect("valid path");
    meta.insert(
        "mpris:trackid".to_owned(),
        OwnedValue::try_from(Value::from(no_track_path)).expect("no-track path value"),
    );
    assert_eq!(parse_track_id(meta), None);

    meta.insert(
        "mpris:trackid".to_owned(),
        OwnedValue::from(Str::from(MPRIS_NO_TRACK_ID)),
    );
    assert_eq!(parse_track_id(meta), None);
}

fn spotify_properties() -> (HashMap<String, OwnedValue>, HashMap<String, OwnedValue>) {
    let mut root_props = HashMap::new();
    root_props.insert(
        "Identity".to_owned(),
        OwnedValue::from(Str::from("Spotify")),
    );

    let mut player_meta = HashMap::new();
    player_meta.insert(
        "xesam:title".to_owned(),
        OwnedValue::from(Str::from("Track One")),
    );
    player_meta.insert(
        "mpris:trackid".to_owned(),
        OwnedValue::try_from(Value::from(
            OwnedObjectPath::try_from("/org/mpris/MediaPlayer2/Track/7").expect("valid path"),
        ))
        .expect("trackid value"),
    );
    player_meta.insert("mpris:length".to_owned(), OwnedValue::from(200_000_000_i64));

    let mut player_props = HashMap::new();
    player_props.insert(
        "PlaybackStatus".to_owned(),
        OwnedValue::from(Str::from("Playing")),
    );
    player_props.insert("CanPlay".to_owned(), OwnedValue::from(true));
    player_props.insert("CanPause".to_owned(), OwnedValue::from(true));
    player_props.insert("CanGoNext".to_owned(), OwnedValue::from(true));
    player_props.insert("CanGoPrevious".to_owned(), OwnedValue::from(true));
    player_props.insert("CanSeek".to_owned(), OwnedValue::from(true));
    player_props.insert("CanControl".to_owned(), OwnedValue::from(true));
    player_props.insert("Position".to_owned(), OwnedValue::from(-500_i64));
    player_props.insert(
        "Metadata".to_owned(),
        OwnedValue::try_from(Value::from(player_meta)).expect("metadata dict"),
    );

    (root_props, player_props)
}

#[test]
fn extracts_length_track_id_can_seek_and_position_metadata() {
    let mut meta = HashMap::new();
    check_length_variants(&mut meta);
    check_track_id_variants(&mut meta);
    let (root_props, mut player_props) = spotify_properties();
    // Negative Position from GetAll clamps to 0.
    let parsed = parse_mpris_player_props(
        "org.mpris.MediaPlayer2.spotify",
        PlayerProperties {
            root: &root_props,
            player: &player_props,
        },
        None,
        1_700_000_000_000,
    );
    assert_eq!(
        parsed.track_id.as_deref(),
        Some("/org/mpris/MediaPlayer2/Track/7")
    );
    assert_eq!(parsed.length_us, Some(200_000_000));
    assert_position(&parsed, 0, Some(1_700_000_000_000));
    assert!(parsed.can_seek);

    // Explicit Position override takes precedence and clamps > length_us to length_us.
    let explicit = OwnedValue::from(350_000_000_i64);
    let parsed_explicit = parse_mpris_player_props(
        "org.mpris.MediaPlayer2.spotify",
        PlayerProperties {
            root: &root_props,
            player: &player_props,
        },
        Some(&explicit),
        1_700_000_005_000,
    );
    assert_eq!(parsed_explicit.position_us, Some(200_000_000));
    assert_eq!(
        parsed_explicit.position_updated_at_ms,
        Some(1_700_000_005_000)
    );

    // Unparseable explicit_position falls back cleanly to player_props["Position"].
    player_props.insert("Position".to_owned(), OwnedValue::from(75_000_000_i64));
    let invalid_explicit = OwnedValue::from(Str::from("not-a-position"));
    let parsed_fallback = parse_mpris_player_props(
        "org.mpris.MediaPlayer2.spotify",
        PlayerProperties {
            root: &root_props,
            player: &player_props,
        },
        Some(&invalid_explicit),
        1_700_000_007_000,
    );
    assert_eq!(parsed_fallback.position_us, Some(75_000_000));
    assert_eq!(
        parsed_fallback.position_updated_at_ms,
        Some(1_700_000_007_000)
    );

    // Missing CanSeek and Position default cleanly to false / None.
    player_props.remove("CanSeek");
    player_props.remove("Position");
    let parsed_minimal = parse_mpris_player_props(
        "org.mpris.MediaPlayer2.spotify",
        PlayerProperties {
            root: &root_props,
            player: &player_props,
        },
        None,
        1_700_000_009_000,
    );
    assert!(!parsed_minimal.can_seek);
    assert_eq!(parsed_minimal.position_us, None);
    assert_eq!(parsed_minimal.position_updated_at_ms, None);
}

fn assert_no_seek_metadata(parsed: &MprisPlayer) {
    assert_eq!(parsed.position_us, None);
    assert_eq!(parsed.position_updated_at_ms, None);
    assert!(!parsed.can_seek);
}

#[test]
fn mpris_player_backwards_compatible_json_deserialization() {
    let legacy_json = r#"{
            "bus_name": "org.mpris.MediaPlayer2.spotify",
            "key": "spotify",
            "identity": "Spotify",
            "playback_status": "playing",
            "title": "Legacy Track",
            "artist": "Legacy Artist",
            "album": "Legacy Album",
            "can_play": true,
            "can_pause": true,
            "can_go_next": true,
            "can_go_previous": true,
            "can_control": true,
            "is_proxy": false,
            "has_active_audio_stream": true
        }"#;

    let parsed: MprisPlayer =
        serde_json::from_str(legacy_json).expect("deserialize legacy MprisPlayer");
    assert_eq!(parsed.key, "spotify");
    assert_eq!(parsed.art_url, None);
    assert_eq!(parsed.track_id, None);
    assert_eq!(parsed.length_us, None);
    assert_no_seek_metadata(&parsed);

    let mut full = parsed;
    full.track_id = Some("/org/mpris/MediaPlayer2/Track/9".to_owned());
    full.length_us = Some(210_000_000);
    full.position_us = Some(42_000_000);
    full.position_updated_at_ms = Some(1_700_000_123_456);
    full.can_seek = true;

    let roundtrip: MprisPlayer =
        serde_json::from_str(&serde_json::to_string(&full).expect("serialize full MprisPlayer"))
            .expect("deserialize full MprisPlayer");
    assert_eq!(roundtrip, full);
}

#[tokio::test]
async fn stop_returns_dbus_error_when_no_player_or_offline() {
    let svc = MediaService::offline();
    let no_player = svc.stop().await.expect_err("no active player");
    assert!(matches!(no_player, ServiceError::Dbus(_)));

    let player = mk_player(
        "org.mpris.MediaPlayer2.spotify",
        "Spotify",
        PlaybackStatus::Playing,
        "Track",
    );
    svc.set_players(vec![player], true);

    let offline_err = svc.stop().await.expect_err("offline D-Bus error");
    assert!(matches!(offline_err, ServiceError::Dbus(_)));
}

#[tokio::test]
async fn targeted_transport_methods_return_dbus_error_when_offline() {
    let svc = MediaService::offline();
    let bus = "org.mpris.MediaPlayer2.spotify";

    assert!(matches!(
        svc.previous_on(bus).await,
        Err(ServiceError::Dbus(_))
    ));
    assert!(matches!(
        svc.play_pause_on(bus).await,
        Err(ServiceError::Dbus(_))
    ));
    assert!(matches!(svc.next_on(bus).await, Err(ServiceError::Dbus(_))));
}
