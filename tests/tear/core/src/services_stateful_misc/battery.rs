// SPDX-License-Identifier: MIT

use super::{FloatInput, MiscAction, MiscApp};
use kylver_services::power::{BatteryUsageHistory, BatteryUsageSample, HourlyBatteryBucket};
use std::collections::BTreeSet;
use tear_host::{Choice, Failure};

pub(super) fn prune(app: &mut MiscApp, now_secs: u64) {
    app.battery_now = now_secs;
    app.battery.prune(now_secs);
}

pub(super) fn save_reload(app: &mut MiscApp) {
    if let Err(e) = app.battery.save_atomic(&app.battery_path) {
        app.err = Some((
            "battery-save-atomic".to_owned(),
            format!("BatteryUsageHistory::save_atomic failed: {e}"),
        ));
        return;
    }
    let reloaded = BatteryUsageHistory::load(&app.battery_path);
    if reloaded.samples.len() != app.battery.samples.len() {
        app.err = Some((
            "battery-save-load-len".to_owned(),
            format!(
                "reloaded samples len {} != {}",
                reloaded.samples.len(),
                app.battery.samples.len()
            ),
        ));
    }
}

pub(super) fn check(app: &MiscApp) -> Result<(), Failure> {
    check_order(&app.battery)?;
    check_percentages(&app.battery)?;
    // 3. hourly_buckets <= 24, strictly increasing hour_epoch, min <= avg <= max, all finite.
    let buckets = app.battery.hourly_buckets(app.battery_now);
    if buckets.len() > 24 {
        return Err(Failure::assert(
            "battery-buckets-max-24",
            format!("hourly_buckets returned {} > 24", buckets.len()),
        ));
    }
    let mut seen_hours = BTreeSet::new();
    for b in &buckets {
        if !seen_hours.insert(b.hour_epoch) {
            return Err(Failure::assert(
                "battery-buckets-unique-hours",
                format!("duplicate hour_epoch {}", b.hour_epoch),
            ));
        }
        if !valid_stats(b) {
            return Err(Failure::assert(
                "battery-bucket-stats-valid",
                format!("invalid bucket stats: {b:?}"),
            ));
        }
    }

    Ok(())
}

fn valid_stats(b: &HourlyBatteryBucket) -> bool {
    let finite = b.avg_percentage.is_finite()
        && b.min_percentage.is_finite()
        && b.max_percentage.is_finite();
    finite
        && b.min_percentage <= b.avg_percentage + 1e-6
        && b.avg_percentage <= b.max_percentage + 1e-6
}

fn check_order(history: &BatteryUsageHistory) -> Result<(), Failure> {
    // 1. Chronological order of samples.
    for pair in history.samples.windows(2) {
        if pair[0].timestamp_secs > pair[1].timestamp_secs {
            return Err(Failure::assert(
                "battery-samples-chronological",
                format!(
                    "samples out of order: {} > {}",
                    pair[0].timestamp_secs, pair[1].timestamp_secs
                ),
            ));
        }
    }
    Ok(())
}

fn check_percentages(history: &BatteryUsageHistory) -> Result<(), Failure> {
    // 2. All recorded sample percentages must be finite and in 0.0..=100.0!
    for sample in &history.samples {
        if !sample.percentage.is_finite() || !(0.0..=100.0).contains(&sample.percentage) {
            return Err(Failure::assert(
                "battery-sample-percentage-finite-clamped",
                format!("recorded sample has invalid percentage: {:?}", sample),
            ));
        }
    }
    Ok(())
}

pub(super) fn choices(out: &mut Vec<Choice<MiscAction>>) {
    out.extend([
        Choice::exact(MiscAction::BatteryRecordSample {
            timestamp_secs: 1_750_000_000,
            percentage: FloatInput::Finite(80.0),
            charging: false,
            now_secs: 1_750_000_100,
        }),
        Choice::exact(MiscAction::BatteryRecordSample {
            timestamp_secs: 1_750_003_600,
            percentage: FloatInput::Finite(150.0),
            charging: true,
            now_secs: 1_750_003_700,
        }),
        Choice::exact(MiscAction::BatteryRecordSample {
            timestamp_secs: 1_750_007_200,
            percentage: FloatInput::Nan,
            charging: false,
            now_secs: 1_750_007_300,
        }),
        Choice::exact(MiscAction::BatteryRecordSample {
            timestamp_secs: 1_749_900_000,
            percentage: FloatInput::Finite(20.0),
            charging: false,
            now_secs: 1_750_007_300,
        }),
        Choice::exact(MiscAction::BatteryPrune(1_750_050_000)),
        Choice::exact(MiscAction::BatterySaveReloadCheck),
    ]);
}

pub(super) fn sample(
    timestamp_secs: u64,
    percentage: FloatInput,
    charging: bool,
) -> BatteryUsageSample {
    BatteryUsageSample {
        timestamp_secs,
        percentage: percentage.as_f64(),
        charging,
        energy_rate_w: 10.0,
    }
}
