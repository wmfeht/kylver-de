// SPDX-License-Identifier: MIT

use super::*;

fn two_sample_bucket(buckets: &[HourlyBatteryBucket]) -> &HourlyBatteryBucket {
    assert_eq!(buckets.len(), 1);
    assert_eq!(buckets[0].sample_count, 2);
    &buckets[0]
}

fn check_percentages(bucket: &HourlyBatteryBucket, min: f64, max: f64, avg: f64) {
    assert!((bucket.min_percentage - min).abs() < 1e-6);
    assert!((bucket.max_percentage - max).abs() < 1e-6);
    assert!((bucket.avg_percentage - avg).abs() < 1e-6);
}

fn check_sample(sample: &BatteryUsageSample, percentage: f64, rate: f64) {
    assert!((sample.percentage - percentage).abs() < 1e-6);
    assert!((sample.energy_rate_w - rate).abs() < 1e-6);
}

fn populate_history(history: &mut BatteryUsageHistory, h1: u64, now: u64) {
    assert!(history.record_sample(
        BatteryUsageSample {
            timestamp_secs: h1,
            percentage: 60.0,
            charging: false,
            energy_rate_w: 12.0,
        },
        now,
    ));
    assert!(history.record_sample(
        BatteryUsageSample {
            timestamp_secs: h1 + 300,
            percentage: 80.0,
            charging: true,
            energy_rate_w: 24.0,
        },
        now,
    ));
}

fn check_finite(bucket: &HourlyBatteryBucket) {
    assert!(bucket.avg_percentage.is_finite());
    assert!(bucket.min_percentage.is_finite());
    assert!(bucket.max_percentage.is_finite());
}

#[test]
fn battery_state_mapping() {
    assert_eq!(BatteryState::from_upower_u32(1), BatteryState::Charging);
    assert!(BatteryState::Charging.is_charging_or_full());
    assert!(!BatteryState::Discharging.is_charging_or_full());
    assert_eq!(BatteryState::from_upower_u32(99), BatteryState::Unknown);
}

#[test]
fn usage_history_prunes_and_aggregates_samples() {
    let dir = tempfile::tempdir().expect("tempdir");
    let usage_path = dir.path().join("battery/usage.json");
    let svc = PowerService::with_usage_path(usage_path.clone());

    let base: u64 = 1_700_000_000;
    let now = base + 30 * SECONDS_PER_HOUR;

    // Stale sample (>24h old) gets pruned.
    svc.record_usage_sample(
        BatteryUsageSample {
            timestamp_secs: base,
            percentage: 10.0,
            charging: false,
            energy_rate_w: 8.0,
        },
        now,
    )
    .expect("record stale");

    // Two samples in the same hour aggregate into one hourly bucket.
    let h1 = now - 2 * SECONDS_PER_HOUR;
    svc.record_usage_sample(
        BatteryUsageSample {
            timestamp_secs: h1,
            percentage: 60.0,
            charging: true,
            energy_rate_w: 25.0,
        },
        now,
    )
    .expect("record h1a");
    let buckets = svc
        .record_usage_sample(
            BatteryUsageSample {
                timestamp_secs: h1 + 600,
                percentage: 80.0,
                charging: true,
                energy_rate_w: 25.0,
            },
            now,
        )
        .expect("record h1b");

    let bucket = two_sample_bucket(&buckets);
    assert!((bucket.avg_percentage - 70.0).abs() < 1e-6);
    assert!(bucket.charging);
    assert!(usage_path.is_file());

    // Reloading from disk preserves persisted samples.
    let reloaded = BatteryUsageHistory::load(&usage_path);
    assert_eq!(reloaded.samples.len(), 2);
}

#[test]
fn record_sample_rejects_non_finite_percentage_on_empty_and_populated_history() {
    let dir = tempfile::tempdir().expect("tempdir");
    let usage_path = dir.path().join("battery/usage.json");
    let now: u64 = 1_700_100_000;
    let h1 = (now / SECONDS_PER_HOUR) * SECONDS_PER_HOUR;

    // Empty history rejects NaN, +Inf, and -Inf without mutating or poisoning JSON.
    let mut history = BatteryUsageHistory::default();
    for bad_pct in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let accepted = history.record_sample(
            BatteryUsageSample {
                timestamp_secs: h1,
                percentage: bad_pct,
                charging: false,
                energy_rate_w: 10.0,
            },
            now,
        );
        assert!(!accepted);
        assert!(history.samples.is_empty());
        assert!(history.hourly_buckets(now).is_empty());
    }
    history.save_atomic(&usage_path).expect("save empty");
    assert!(BatteryUsageHistory::load(&usage_path).samples.is_empty());

    // Populated history preserves valid samples and finite hourly buckets after bad samples.
    populate_history(&mut history, h1, now);

    for (idx, bad_pct) in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY]
        .into_iter()
        .enumerate()
    {
        let accepted = history.record_sample(
            BatteryUsageSample {
                timestamp_secs: h1 + 600 + (idx as u64) * 60,
                percentage: bad_pct,
                charging: false,
                energy_rate_w: 15.0,
            },
            now,
        );
        assert!(!accepted);
    }

    assert_eq!(history.samples.len(), 2);
    let buckets = history.hourly_buckets(now);
    let bucket = two_sample_bucket(&buckets);
    check_finite(bucket);
    assert!((0.0..=100.0).contains(&bucket.avg_percentage));
    check_percentages(bucket, 60.0, 80.0, 70.0);

    history.save_atomic(&usage_path).expect("save populated");
    let raw = fs::read_to_string(&usage_path).expect("read json");
    assert!(
        !raw.contains("null"),
        "persisted JSON must not contain null: {raw}"
    );
    let reloaded = BatteryUsageHistory::load(&usage_path);
    assert_eq!(reloaded, history);
}

#[test]
fn record_sample_clamps_out_of_range_finite_percentages() {
    let dir = tempfile::tempdir().expect("tempdir");
    let usage_path = dir.path().join("battery/usage.json");
    let now: u64 = 1_700_100_000;
    let h1 = (now / SECONDS_PER_HOUR) * SECONDS_PER_HOUR;

    let mut history = BatteryUsageHistory::default();
    assert!(history.record_sample(
        BatteryUsageSample {
            timestamp_secs: h1,
            percentage: -10.0,
            charging: false,
            energy_rate_w: 5.0,
        },
        now,
    ));
    assert!(history.record_sample(
        BatteryUsageSample {
            timestamp_secs: h1 + 120,
            percentage: 150.0,
            charging: true,
            energy_rate_w: 20.0,
        },
        now,
    ));

    assert_eq!(history.samples.len(), 2);
    assert!((history.samples[0].percentage - 0.0).abs() < 1e-6);
    assert!((history.samples[1].percentage - 100.0).abs() < 1e-6);

    let buckets = history.hourly_buckets(now);
    let bucket = two_sample_bucket(&buckets);
    check_percentages(bucket, 0.0, 100.0, 50.0);

    history.save_atomic(&usage_path).expect("save clamped");
    let reloaded = BatteryUsageHistory::load(&usage_path);
    assert_eq!(reloaded, history);
}

#[test]
fn record_sample_normalizes_non_finite_energy_rate_for_json_roundtrip() {
    let dir = tempfile::tempdir().expect("tempdir");
    let usage_path = dir.path().join("battery/usage.json");
    let now: u64 = 1_700_100_000;
    let h1 = (now / SECONDS_PER_HOUR) * SECONDS_PER_HOUR;

    let mut history = BatteryUsageHistory::default();
    for (idx, bad_rate) in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY]
        .into_iter()
        .enumerate()
    {
        assert!(history.record_sample(
            BatteryUsageSample {
                timestamp_secs: h1 + (idx as u64) * 60,
                percentage: 55.0 + (idx as f64) * 10.0,
                charging: false,
                energy_rate_w: bad_rate,
            },
            now,
        ));
    }

    assert_eq!(history.samples.len(), 3);
    for sample in &history.samples {
        assert!(sample.energy_rate_w.is_finite());
        assert!((sample.energy_rate_w - 0.0).abs() < 1e-6);
    }

    history
        .save_atomic(&usage_path)
        .expect("save sanitized energy rates");
    let raw = fs::read_to_string(&usage_path).expect("read json");
    assert!(
        !raw.contains("null"),
        "persisted JSON must not contain null: {raw}"
    );
    let reloaded = BatteryUsageHistory::load(&usage_path);
    assert_eq!(reloaded, history);
}

#[test]
fn hourly_buckets_and_save_atomic_sanitize_directly_inserted_non_finite_samples() {
    let dir = tempfile::tempdir().expect("tempdir");
    let usage_path = dir.path().join("battery/usage.json");
    let now: u64 = 1_700_100_000;
    let h1 = (now / SECONDS_PER_HOUR) * SECONDS_PER_HOUR;

    let history = BatteryUsageHistory {
        samples: vec![
            BatteryUsageSample {
                timestamp_secs: h1,
                percentage: 40.0,
                charging: false,
                energy_rate_w: f64::NAN,
            },
            BatteryUsageSample {
                timestamp_secs: h1 + 60,
                percentage: f64::NAN,
                charging: false,
                energy_rate_w: 10.0,
            },
            BatteryUsageSample {
                timestamp_secs: h1 + 120,
                percentage: f64::INFINITY,
                charging: true,
                energy_rate_w: 10.0,
            },
            BatteryUsageSample {
                timestamp_secs: h1 + 180,
                percentage: 120.0,
                charging: true,
                energy_rate_w: f64::NEG_INFINITY,
            },
        ],
    };

    let buckets = history.hourly_buckets(now);
    let bucket = two_sample_bucket(&buckets);
    check_percentages(bucket, 40.0, 100.0, 70.0);

    history.save_atomic(&usage_path).expect("save sanitized");
    let reloaded = BatteryUsageHistory::load(&usage_path);
    assert_eq!(reloaded.samples.len(), 2);
    check_sample(&reloaded.samples[0], 40.0, 0.0);
    check_sample(&reloaded.samples[1], 100.0, 0.0);
}

#[test]
fn save_atomic_clamps_directly_inserted_out_of_range_finite_percentages() {
    let dir = tempfile::tempdir().expect("tempdir");
    let usage_path = dir.path().join("battery/usage.json");
    let h1: u64 = (1_700_100_000 / SECONDS_PER_HOUR) * SECONDS_PER_HOUR;

    let history = BatteryUsageHistory {
        samples: vec![
            BatteryUsageSample {
                timestamp_secs: h1,
                percentage: -10.0,
                charging: false,
                energy_rate_w: 8.5,
            },
            BatteryUsageSample {
                timestamp_secs: h1 + 60,
                percentage: 120.0,
                charging: true,
                energy_rate_w: 19.0,
            },
        ],
    };

    history
        .save_atomic(&usage_path)
        .expect("save clamped finite samples");
    let raw = fs::read_to_string(&usage_path).expect("read persisted json");
    let persisted: BatteryUsageHistory =
        serde_json::from_str(&raw).expect("parse persisted json directly");
    assert_eq!(persisted.samples.len(), 2);
    check_sample(&persisted.samples[0], 0.0, 8.5);
    check_sample(&persisted.samples[1], 100.0, 19.0);
}

#[test]
fn power_service_and_should_persist_reject_non_finite_samples() {
    let now: u64 = 1_700_100_000;
    let h1 = (now / SECONDS_PER_HOUR) * SECONDS_PER_HOUR;

    for bad_pct in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let bad_sample = BatteryUsageSample {
            timestamp_secs: h1 + 600,
            percentage: bad_pct,
            charging: true,
            energy_rate_w: 10.0,
        };
        assert!(!should_persist_usage_sample(None, &bad_sample));
        assert!(!should_persist_usage_sample(
            Some((h1, 50.0, false)),
            &bad_sample
        ));
    }

    let dir = tempfile::tempdir().expect("tempdir");
    let usage_path = dir.path().join("battery/usage.json");
    let svc = PowerService::with_usage_path(usage_path.clone());

    // Non-finite samples on an empty service leave history empty and do not write a file.
    for bad_pct in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let buckets = svc
            .record_usage_sample(
                BatteryUsageSample {
                    timestamp_secs: h1,
                    percentage: bad_pct,
                    charging: false,
                    energy_rate_w: 10.0,
                },
                now,
            )
            .expect("ignore bad sample on empty service");
        assert!(buckets.is_empty());
    }
    assert!(!usage_path.exists());

    // Valid sample persists cleanly.
    let buckets = svc
        .record_usage_sample(
            BatteryUsageSample {
                timestamp_secs: h1,
                percentage: 72.0,
                charging: false,
                energy_rate_w: 14.0,
            },
            now,
        )
        .expect("record valid sample");
    assert_eq!(buckets.len(), 1);
    assert!((buckets[0].avg_percentage - 72.0).abs() < 1e-6);

    // Non-finite samples after valid history keep buckets and persisted JSON intact.
    for bad_pct in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let buckets = svc
            .record_usage_sample(
                BatteryUsageSample {
                    timestamp_secs: h1 + 300,
                    percentage: bad_pct,
                    charging: true,
                    energy_rate_w: f64::NAN,
                },
                now,
            )
            .expect("ignore bad sample on populated service");
        assert_eq!(buckets.len(), 1);
        assert_eq!(buckets[0].sample_count, 1);
        assert!((buckets[0].avg_percentage - 72.0).abs() < 1e-6);
    }

    let reloaded = BatteryUsageHistory::load(&usage_path);
    assert_eq!(reloaded.samples.len(), 1);
    assert!((reloaded.samples[0].percentage - 72.0).abs() < 1e-6);
}
