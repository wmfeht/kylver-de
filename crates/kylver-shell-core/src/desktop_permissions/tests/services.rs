// SPDX-License-Identifier: MIT

use kylver_services::{
    BatterySnapshot, BatteryState, MediaSnapshot, MprisPlayer, PlaybackStatus, PowerSnapshot,
    SystemCpuSample,
};
use serde_json::json;

use crate::desktop_permissions::{
    GrantDecision, SERVICE_SCOPE_MEDIA_NOW_PLAYING, SERVICE_SCOPE_POWER_BATTERY,
    SERVICE_SCOPE_SYSTEM_CPU, ServiceProjection, ServiceSources, project_service,
    service_grants_playback_control,
};

fn sample_media() -> MediaSnapshot {
    MediaSnapshot {
        available: true,
        active_key: Some("spotify".to_owned()),
        active: Some(MprisPlayer {
            bus_name: "org.mpris.MediaPlayer2.spotify".to_owned(),
            key: "spotify".to_owned(),
            identity: "Spotify".to_owned(),
            desktop_entry: Some("spotify".to_owned()),
            owner_pid: Some(4242),
            playback_status: PlaybackStatus::Playing,
            title: "Track".to_owned(),
            artist: "Artist".to_owned(),
            album: "Album".to_owned(),
            art_url: Some("file:///secret".to_owned()),
            track_id: None,
            length_us: Some(120_000_000),
            position_us: Some(10_000_000),
            position_updated_at_ms: Some(1_000),
            can_play: true,
            can_pause: true,
            can_go_next: true,
            can_go_previous: true,
            can_seek: true,
            can_control: true,
            is_proxy: false,
            has_active_audio_stream: true,
        }),
        players: Vec::new(),
    }
}

fn sample_power() -> PowerSnapshot {
    PowerSnapshot {
        available: true,
        on_battery: true,
        battery: BatterySnapshot {
            is_present: true,
            percentage: 72.5,
            state: BatteryState::Discharging,
            time_to_empty: 3600,
            time_to_full: 0,
            ..BatterySnapshot::default()
        },
        ..PowerSnapshot::default()
    }
}

#[test]
fn service_projections_enforce_scope_and_freshness() {
    let power = sample_power();
    let media = sample_media();
    let sources = ServiceSources {
        system_cpu: Some(SystemCpuSample::Available {
            sample_ms: 500,
            percent: 44.0,
        }),
        power: Some(&power),
        media: Some(&media),
        sample_ms: 500,
        stale: false,
    };

    assert_eq!(
        project_service(SERVICE_SCOPE_SYSTEM_CPU, &sources, GrantDecision::Denied),
        ServiceProjection::Denied {
            scope: SERVICE_SCOPE_SYSTEM_CPU
        }
    );
    assert_eq!(
        project_service(SERVICE_SCOPE_SYSTEM_CPU, &sources, GrantDecision::Granted),
        ServiceProjection::Available {
            scope: SERVICE_SCOPE_SYSTEM_CPU,
            sample_ms: 500,
            value: json!({ "percent": 44.0 }),
        }
    );

    let stale_sources = ServiceSources {
        stale: true,
        ..sources
    };
    assert!(matches!(
        project_service(
            SERVICE_SCOPE_POWER_BATTERY,
            &stale_sources,
            GrantDecision::Granted
        ),
        ServiceProjection::Stale {
            scope: SERVICE_SCOPE_POWER_BATTERY,
            sample_ms: 500,
            ..
        }
    ));
}

#[test]
fn media_now_playing_is_read_only_and_handles_unavailable_or_unknown() {
    let media = sample_media();
    let sources = ServiceSources {
        media: Some(&media),
        sample_ms: 500,
        ..ServiceSources::default()
    };
    let media_proj = project_service(
        SERVICE_SCOPE_MEDIA_NOW_PLAYING,
        &sources,
        GrantDecision::Granted,
    );
    let ServiceProjection::Available { value, .. } = media_proj else {
        panic!("expected available media projection");
    };
    assert_eq!(value["title"], json!("Track"));
    assert!(value.get("bus_name").is_none());
    assert!(value.get("owner_pid").is_none());
    assert!(value.get("can_control").is_none());
    assert!(!service_grants_playback_control(
        SERVICE_SCOPE_MEDIA_NOW_PLAYING
    ));
    assert_eq!(
        project_service(
            SERVICE_SCOPE_SYSTEM_CPU,
            &ServiceSources::default(),
            GrantDecision::Granted
        ),
        ServiceProjection::Unavailable {
            scope: SERVICE_SCOPE_SYSTEM_CPU
        }
    );
    assert_eq!(
        project_service("unknown.scope", &sources, GrantDecision::Granted),
        ServiceProjection::Denied { scope: "unknown" }
    );

    for bad_pct in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let mut power = sample_power();
        power.battery.percentage = bad_pct;
        let bad_sources = ServiceSources {
            power: Some(&power),
            sample_ms: 500,
            ..ServiceSources::default()
        };
        assert_eq!(
            project_service(
                SERVICE_SCOPE_POWER_BATTERY,
                &bad_sources,
                GrantDecision::Granted
            ),
            ServiceProjection::Unavailable {
                scope: SERVICE_SCOPE_POWER_BATTERY
            }
        );
    }
}
