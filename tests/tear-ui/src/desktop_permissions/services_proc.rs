// SPDX-License-Identifier: MIT

use kylver_services::{
    BatterySnapshot, BatteryState, BwrapDesktopProcessRunner, CpuCounters, DesktopProcessOutcome,
    DesktopProcessRequest, DesktopProcessRunner, FakeDesktopProcessRunner, MediaSnapshot,
    MprisPlayer, PlaybackStatus, PowerSnapshot, SystemCpuSample, SystemCpuSampler,
    compute_cpu_percent, parse_proc_stat_cpu,
};
use kylver_shell_core::desktop_permissions::{
    GrantDecision, SERVICE_SCOPE_MEDIA_NOW_PLAYING, SERVICE_SCOPE_POWER_BATTERY,
    SERVICE_SCOPE_SYSTEM_CPU, ServiceProjection, ServiceSources, project_service,
    service_grants_playback_control,
};
use tokio::sync::watch;

use super::{CheckResult, DesktopPermissionsAction, ensure, fail};

pub(crate) fn apply(action: DesktopPermissionsAction) -> CheckResult {
    match action {
        DesktopPermissionsAction::ServiceMatrix => check_service_matrix(),
        DesktopPermissionsAction::ProcessRunnerMatrix => check_process_runner_matrix(),
        DesktopPermissionsAction::ProcStatMatrix => check_proc_stat_matrix(),
        _ => fail("svc-unknown-action", "unexpected action in services_proc"),
    }
}

fn sample_power(percentage: f64, available: bool, present: bool) -> PowerSnapshot {
    PowerSnapshot {
        available,
        on_battery: true,
        battery: BatterySnapshot {
            is_present: present,
            percentage,
            state: BatteryState::Discharging,
            ..BatterySnapshot::default()
        },
        ..PowerSnapshot::default()
    }
}

fn sample_media(available: bool) -> MediaSnapshot {
    let player = MprisPlayer {
        bus_name: "org.mpris.MediaPlayer2.test".to_owned(),
        key: "test".to_owned(),
        identity: "Test".to_owned(),
        desktop_entry: None,
        owner_pid: None,
        playback_status: PlaybackStatus::Playing,
        title: "Track".to_owned(),
        artist: "Artist".to_owned(),
        album: "Album".to_owned(),
        art_url: None,
        track_id: None,
        length_us: Some(120_000_000),
        position_us: Some(30_000_000),
        position_updated_at_ms: None,
        can_play: true,
        can_pause: true,
        can_go_next: false,
        can_go_previous: false,
        can_seek: false,
        can_control: true,
        is_proxy: false,
        has_active_audio_stream: true,
    };
    MediaSnapshot {
        available,
        active_key: available.then(|| "test".to_owned()),
        active: available.then_some(player.clone()),
        players: if available { vec![player] } else { Vec::new() },
    }
}

fn check_service_matrix() -> CheckResult {
    let power_ok = sample_power(72.5, true, true);
    let media_ok = sample_media(true);
    let sources = ServiceSources {
        system_cpu: Some(SystemCpuSample::Available {
            sample_ms: 42,
            percent: 44.0,
        }),
        power: Some(&power_ok),
        media: Some(&media_ok),
        sample_ms: 42,
        stale: false,
    };
    check_scope_grants_and_freshness(&sources)?;
    check_unavailable_services(&sources)
}

fn check_scope_grants_and_freshness(sources: &ServiceSources<'_>) -> CheckResult {
    let scopes = [
        SERVICE_SCOPE_SYSTEM_CPU,
        SERVICE_SCOPE_POWER_BATTERY,
        SERVICE_SCOPE_MEDIA_NOW_PLAYING,
    ];
    for scope in scopes {
        ensure(
            !service_grants_playback_control(scope),
            "svc-no-playback-control",
            format!("scope {scope} granted playback control"),
        )?;
        let denied = matches!(
            project_service(scope, sources, GrantDecision::Denied),
            ServiceProjection::Denied { .. }
        );
        let pending = matches!(
            project_service(scope, sources, GrantDecision::Pending),
            ServiceProjection::Denied { .. }
        );
        ensure(
            denied && pending,
            "svc-denied-when-ungranted",
            format!("scope {scope} leaked data without grant"),
        )?;
        let stale_sources = ServiceSources {
            stale: true,
            ..sources.clone()
        };
        ensure(
            matches!(
                project_service(scope, &stale_sources, GrantDecision::Granted),
                ServiceProjection::Stale { .. }
            ),
            "svc-stale-explicit",
            format!("scope {scope} omitted Stale variant"),
        )?;
    }
    ensure(
        matches!(
            project_service("unknown.scope", sources, GrantDecision::Granted),
            ServiceProjection::Denied { .. }
        ),
        "svc-unknown-denied",
        "unknown scope was not denied",
    )
}

fn check_unavailable_services(sources: &ServiceSources<'_>) -> CheckResult {
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let power = sample_power(bad, true, true);
        let bad_src = ServiceSources {
            power: Some(&power),
            ..sources.clone()
        };
        ensure(
            matches!(
                project_service(
                    SERVICE_SCOPE_POWER_BATTERY,
                    &bad_src,
                    GrantDecision::Granted
                ),
                ServiceProjection::Unavailable { .. }
            ),
            "svc-nonfinite-battery",
            format!("non-finite battery {bad} was not Unavailable"),
        )?;
    }
    let bad_cpu = ServiceSources {
        system_cpu: Some(SystemCpuSample::Available {
            sample_ms: 42,
            percent: f32::NAN,
        }),
        ..sources.clone()
    };
    ensure(
        matches!(
            project_service(SERVICE_SCOPE_SYSTEM_CPU, &bad_cpu, GrantDecision::Granted),
            ServiceProjection::Unavailable { .. }
        ),
        "svc-nonfinite-cpu",
        "non-finite CPU was not Unavailable",
    )?;
    let unavail_media = sample_media(false);
    let media_src = ServiceSources {
        media: Some(&unavail_media),
        ..sources.clone()
    };
    ensure(
        matches!(
            project_service(
                SERVICE_SCOPE_MEDIA_NOW_PLAYING,
                &media_src,
                GrantDecision::Granted
            ),
            ServiceProjection::Unavailable { .. }
        ),
        "svc-unavail-media",
        "unavailable media was not Unavailable",
    )
}

fn uptime_req(max_output_bytes: usize, timeout_ms: u64) -> DesktopProcessRequest {
    DesktopProcessRequest {
        program: "/usr/bin/uptime".to_owned(),
        args: vec!["--pretty".to_owned()],
        timeout_ms,
        max_output_bytes,
    }
}

fn fake_outcome(req: &DesktopProcessRequest, cancelled: bool) -> DesktopProcessOutcome {
    if cancelled {
        return DesktopProcessOutcome::failure("cancelled", 1);
    }
    if req.max_output_bytes == 4 {
        return DesktopProcessOutcome::failure("output_limit_exceeded", 2);
    }
    match req.timeout_ms {
        1 => DesktopProcessOutcome::failure("timeout", 1),
        2 => DesktopProcessOutcome {
            ok: false,
            exit_code: Some(3),
            stdout: None,
            stderr: Some("err".to_owned()),
            error: Some("nonzero_exit".to_owned()),
            elapsed_ms: 2,
            output_bytes: 3,
        },
        _ => DesktopProcessOutcome {
            ok: true,
            exit_code: Some(0),
            stdout: Some("up 1 hour".to_owned()),
            stderr: None,
            error: None,
            elapsed_ms: 5,
            output_bytes: 9,
        },
    }
}

async fn check_failure_modes(
    fake: &FakeDesktopProcessRunner,
    rx: &watch::Receiver<bool>,
) -> CheckResult {
    let missing = DesktopProcessRequest {
        program: "/usr/bin/sh".to_owned(),
        args: vec!["-c".to_owned(), "id".to_owned()],
        timeout_ms: 1_000,
        max_output_bytes: 1_024,
    };
    let cases = [
        (missing, "profile_missing", "proc-missing-profile"),
        (uptime_req(1_024, 1), "timeout", "proc-timeout"),
        (
            uptime_req(4, 1_000),
            "output_limit_exceeded",
            "proc-overflow",
        ),
        (uptime_req(1_024, 2), "nonzero_exit", "proc-nonzero"),
    ];
    for (req, expected_err, tag) in cases {
        let out = fake.run(req, rx.clone()).await;
        let matches = !out.ok && out.error.as_deref() == Some(expected_err);
        ensure(matches, tag, format!("unexpected outcome {out:?}"))?;
    }
    Ok(())
}

fn check_process_runner_matrix() -> CheckResult {
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .map_err(|e| ("proc-rt".to_owned(), format!("{e}")))?;
    rt.block_on(async {
        let (tx, rx) = watch::channel(false);
        let fake = FakeDesktopProcessRunner::new(fake_outcome);
        check_failure_modes(&fake, &rx).await?;
        let out_ok = fake.run(uptime_req(1_024, 1_000), rx.clone()).await;
        let ok_valid = out_ok.ok && out_ok.exit_code == Some(0);
        ensure(
            ok_valid && out_ok.stdout.as_deref() == Some("up 1 hour"),
            "proc-uptime-ok",
            "valid uptime profile failed",
        )?;
        let _ = tx.send(true);
        let out_cancel = fake.run(uptime_req(1_024, 1_000), rx.clone()).await;
        ensure(
            !out_cancel.ok && out_cancel.error.as_deref() == Some("cancelled"),
            "proc-cancel",
            "cancel outcome mismatch",
        )?;
        let bad_bounds = BwrapDesktopProcessRunner::new()
            .run(uptime_req(0, 1_000), rx)
            .await;
        ensure(
            !bad_bounds.ok && bad_bounds.error.as_deref() == Some("invalid_bounds"),
            "proc-bwrap-zero-bounds",
            "bwrap accepted zero max_output_bytes",
        )
    })
}

fn is_approx_50(sample: SystemCpuSample, expected_ms: u64) -> bool {
    matches!(
        sample,
        SystemCpuSample::Available { sample_ms, percent }
            if sample_ms == expected_ms && (percent - 50.0).abs() < 0.01
    )
}

fn check_proc_stat_deltas() -> CheckResult {
    let prev = CpuCounters {
        total: 1_000,
        idle: 600,
    };
    let invalid = [
        CpuCounters {
            total: 900,
            idle: 650,
        },
        CpuCounters {
            total: 1_200,
            idle: 500,
        },
        prev,
        CpuCounters {
            total: 1_050,
            idle: 700,
        },
    ];
    for cur in invalid {
        ensure(
            compute_cpu_percent(prev, cur).is_none(),
            "procstat-wrap-reject",
            format!("invalid counter delta accepted: {cur:?}"),
        )?;
    }
    Ok(())
}

fn check_proc_stat_matrix() -> CheckResult {
    let valid_8 = "cpu  100 20 30 400 50 10 5 5 999 888";
    ensure(
        parse_proc_stat_cpu(valid_8)
            == Some(CpuCounters {
                total: 620,
                idle: 450,
            }),
        "procstat-valid-8",
        "8-column /proc/stat parse mismatch",
    )?;
    for malformed in [
        "",
        "intr 1 2 3",
        "cpu0 10 20 30 40",
        "cpu 10 20 30",
        "cpu 10 20 30 bad",
        "cpu 10 20 30 40 bad",
        "cpu 10 20 30 40 50 bad",
        "cpu 10 20 30 40 50 60 bad",
        "cpu 10 20 30 40 50 60 70 bad",
    ] {
        ensure(
            parse_proc_stat_cpu(malformed).is_none(),
            "procstat-malformed",
            format!("malformed line parsed: {malformed:?}"),
        )?;
    }
    check_proc_stat_deltas()?;
    let mut sampler = SystemCpuSampler::new();
    let s1 = sampler.sample_from_line("cpu  100 0 0 100 0 0 0 0", 1_000);
    let s2 = sampler.sample_from_line("cpu  150 0 0 150 0 0 0 0", 2_000);
    let s3 = sampler.sample_from_line("cpu  50 0 0 50 0 0 0 0", 3_000);
    let s4 = sampler.sample_from_line("cpu  100 0 0 100 0 0 0 0", 4_000);
    let reset_ok = s1 == SystemCpuSample::Unavailable && s3 == SystemCpuSample::Unavailable;
    ensure(
        reset_ok && is_approx_50(s2, 2_000) && is_approx_50(s4, 4_000),
        "procstat-sampler-wrap",
        "sampler did not reset cleanly on counter wrap",
    )
}
