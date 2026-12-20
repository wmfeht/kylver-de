// SPDX-License-Identifier: MIT

use super::FixtureProfile;
use kylver_services::{MprisPlayer, PlaybackStatus};

pub(super) fn build_media_players(profile: FixtureProfile) -> Vec<MprisPlayer> {
    match profile {
        FixtureProfile::Minimal => Vec::new(),
        FixtureProfile::Rich | FixtureProfile::Recording => vec![spotify(false), firefox(false)],
        FixtureProfile::Stress => vec![spotify(true), firefox(true), vlc()],
    }
}

fn spotify(stress: bool) -> MprisPlayer {
    let track = if stress {
        Track {
            title: "A Very Long Ambient Synthwave Track Title Testing Horizontal Bar Marquee"
                .to_owned(),
            artist: "Kylver Sound Collective feat. Wayland".to_owned(),
            album: "Out-of-Process Compositor Sessions (Deluxe Edition)".to_owned(),
            track_id: Some("/com/spotify/track/99".to_owned()),
            length_us: Some(365_000_000),
            position_us: Some(182_000_000),
        }
    } else {
        Track {
            title: "Midnight City".to_owned(),
            artist: "M83".to_owned(),
            album: "Hurry Up, We're Dreaming".to_owned(),
            track_id: Some("/com/spotify/track/1".to_owned()),
            length_us: Some(243_000_000),
            position_us: Some(64_000_000),
        }
    };
    player("spotify", "Spotify", "spotify", track)
}

fn firefox(stress: bool) -> MprisPlayer {
    let track = if stress {
        Track {
            title: "Wayland Layer-Shell Deep Dive".to_owned(),
            artist: "Desktop Engineering".to_owned(),
            album: String::new(),
            track_id: Some("/org/mozilla/firefox/track/3".to_owned()),
            length_us: Some(900_000_000),
            position_us: Some(210_000_000),
        }
    } else {
        Track {
            title: "Kylver Architecture Walkthrough".to_owned(),
            artist: "Kylver Dev".to_owned(),
            album: String::new(),
            track_id: Some("/org/mozilla/firefox/track/2".to_owned()),
            length_us: Some(600_000_000),
            position_us: Some(120_000_000),
        }
    };
    player("firefox", "Firefox", "firefox.instance_1", track)
}

fn vlc() -> MprisPlayer {
    let track = Track {
        title: "capture-demo.mp4".to_owned(),
        artist: String::new(),
        album: String::new(),
        track_id: Some("/org/videolan/vlc/1".to_owned()),
        length_us: Some(42_000_000),
        position_us: Some(10_000_000),
    };
    player("vlc", "VLC Media Player", "vlc", track)
}

struct Track {
    title: String,
    artist: String,
    album: String,
    track_id: Option<String>,
    length_us: Option<u64>,
    position_us: Option<u64>,
}

fn player(key: &str, identity: &str, bus: &str, track: Track) -> MprisPlayer {
    let playing = key == "spotify";
    let can_skip = key != "firefox";
    MprisPlayer {
        bus_name: format!("org.mpris.MediaPlayer2.{bus}"),
        key: key.to_owned(),
        identity: identity.to_owned(),
        desktop_entry: Some(key.to_owned()),
        owner_pid: None,
        playback_status: if playing {
            PlaybackStatus::Playing
        } else {
            PlaybackStatus::Paused
        },
        title: track.title,
        artist: track.artist,
        album: track.album,
        art_url: None,
        track_id: track.track_id,
        length_us: track.length_us,
        position_us: track.position_us,
        position_updated_at_ms: Some(1_796_899_320_000),
        can_play: true,
        can_pause: true,
        can_go_next: can_skip,
        can_go_previous: can_skip,
        can_seek: true,
        can_control: true,
        is_proxy: false,
        has_active_audio_stream: playing,
    }
}
