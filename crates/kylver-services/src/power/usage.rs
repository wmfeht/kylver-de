// SPDX-License-Identifier: MIT

use super::*;

pub(super) const SECONDS_PER_HOUR: u64 = 3_600;
const SECONDS_PER_DAY: u64 = 86_400;
const USAGE_PERSIST_MIN_INTERVAL_SECS: u64 = 60;
const USAGE_PERSIST_MIN_PCT_DELTA: f64 = 1.0;

/// A single timestamped battery sample recorded to `usage.json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BatteryUsageSample {
    /// Unix epoch timestamp in seconds.
    pub timestamp_secs: u64,
    /// Battery charge percentage (`0.0..=100.0`).
    pub percentage: f64,
    /// Whether AC charging was active when sampled.
    pub charging: bool,
    /// Instantaneous power draw/charge rate in watts.
    #[serde(default)]
    pub energy_rate_w: f64,
}

/// One hourly bucket aggregated over the rolling 24-hour usage window.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HourlyBatteryBucket {
    /// Start of the hour bucket as Unix epoch seconds (multiple of `3600`).
    pub hour_epoch: u64,
    /// Mean battery percentage across samples in this hour.
    pub avg_percentage: f64,
    /// Minimum battery percentage across samples in this hour.
    pub min_percentage: f64,
    /// Maximum battery percentage across samples in this hour.
    pub max_percentage: f64,
    /// Majority charging status for this hour.
    pub charging: bool,
    /// Number of samples aggregated into this bucket.
    pub sample_count: u32,
}

/// Persistent rolling 24-hour battery usage log (`~/.local/state/kylver/battery/usage.json`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BatteryUsageHistory {
    /// Chronologically ordered samples from the last 24 hours.
    #[serde(default)]
    pub samples: Vec<BatteryUsageSample>,
}

impl BatteryUsageHistory {
    /// Loads existing usage history from `path`, returning an empty history if missing or invalid.
    #[must_use]
    pub fn load(path: &Path) -> Self {
        let Ok(raw) = fs::read_to_string(path) else {
            return Self::default();
        };
        let mut history: Self = serde_json::from_str(&raw).unwrap_or_default();
        history.samples.retain(|s| s.percentage.is_finite());
        for sample in &mut history.samples {
            sample.percentage = sample.percentage.clamp(0.0, 100.0);
            if !sample.energy_rate_w.is_finite() {
                sample.energy_rate_w = 0.0;
            }
        }
        history
    }

    /// Persists the usage history atomically to `path`.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if JSON serialization or atomic file replacement fails.
    pub fn save_atomic(&self, path: &Path) -> Result<(), ServiceError> {
        let data = if self
            .samples
            .iter()
            .all(|s| (0.0..=100.0).contains(&s.percentage) && s.energy_rate_w.is_finite())
        {
            serde_json::to_vec_pretty(self)?
        } else {
            let sanitized = Self {
                samples: self
                    .samples
                    .iter()
                    .filter(|s| s.percentage.is_finite())
                    .map(|s| BatteryUsageSample {
                        percentage: s.percentage.clamp(0.0, 100.0),
                        energy_rate_w: if s.energy_rate_w.is_finite() {
                            s.energy_rate_w
                        } else {
                            0.0
                        },
                        ..*s
                    })
                    .collect(),
            };
            serde_json::to_vec_pretty(&sanitized)?
        };
        write_file_atomic(path, &data)?;
        Ok(())
    }

    /// Appends `sample` and prunes samples older than 24 hours relative to `now_secs`.
    ///
    /// Returns `false` without mutating history when `sample.percentage` is non-finite
    /// (`NaN` or `±Inf`). Non-finite `sample.energy_rate_w` values are normalized to `0.0`
    /// so persisted JSON stays valid.
    pub fn record_sample(&mut self, mut sample: BatteryUsageSample, now_secs: u64) -> bool {
        if !sample.percentage.is_finite() {
            return false;
        }
        sample.percentage = sample.percentage.clamp(0.0, 100.0);
        if !sample.energy_rate_w.is_finite() {
            sample.energy_rate_w = 0.0;
        }
        self.samples.push(sample);
        self.prune(now_secs);
        true
    }

    /// Removes samples older than `SECONDS_PER_DAY` relative to `now_secs` and keeps chronological
    /// order.
    pub fn prune(&mut self, now_secs: u64) {
        let cutoff = now_secs.saturating_sub(SECONDS_PER_DAY);
        self.samples.retain(|s| s.timestamp_secs >= cutoff);
        self.samples.sort_by_key(|s| s.timestamp_secs);
    }

    /// Aggregates samples within the last 24 hours into at most 24 chronological hourly buckets.
    #[must_use]
    pub fn hourly_buckets(&self, now_secs: u64) -> Vec<HourlyBatteryBucket> {
        let cutoff = now_secs.saturating_sub(SECONDS_PER_DAY);
        let mut grouped: BTreeMap<u64, Vec<&BatteryUsageSample>> = BTreeMap::new();
        for sample in &self.samples {
            if sample.timestamp_secs < cutoff || !sample.percentage.is_finite() {
                continue;
            }
            let hour_epoch = (sample.timestamp_secs / SECONDS_PER_HOUR) * SECONDS_PER_HOUR;
            grouped.entry(hour_epoch).or_default().push(sample);
        }

        let mut buckets: Vec<HourlyBatteryBucket> = grouped
            .into_iter()
            .map(|(hour_epoch, items)| HourlyBatteryBucket::from_samples(hour_epoch, &items))
            .collect();

        if buckets.len() > 24 {
            let drain_count = buckets.len() - 24;
            buckets.drain(..drain_count);
        }
        buckets
    }
}

/// Returns `true` when `sample` represents a meaningful change or sufficient elapsed time
/// (`>= 60s`, `>= 1%` change, or charging state transition) to justify persisting `usage.json`.
///
/// Always returns `false` when `sample.percentage` is non-finite (`NaN` or `±Inf`).
#[must_use]
pub fn should_persist_usage_sample(
    last: Option<(u64, f64, bool)>,
    sample: &BatteryUsageSample,
) -> bool {
    if !sample.percentage.is_finite() {
        return false;
    }
    let Some((last_ts, last_pct, last_charging)) = last else {
        return true;
    };
    let percentage = sample.percentage.clamp(0.0, 100.0);
    sample.timestamp_secs.saturating_sub(last_ts) >= USAGE_PERSIST_MIN_INTERVAL_SECS
        || !last_pct.is_finite()
        || (percentage - last_pct).abs() >= USAGE_PERSIST_MIN_PCT_DELTA
        || sample.charging != last_charging
}

impl HourlyBatteryBucket {
    fn from_samples(hour_epoch: u64, items: &[&BatteryUsageSample]) -> Self {
        let count = u32::try_from(items.len()).unwrap_or(u32::MAX);
        let mut sum = 0.0;
        let mut min_p = f64::INFINITY;
        let mut max_p = f64::NEG_INFINITY;
        let mut charging_votes = 0usize;
        for item in items {
            let pct = item.percentage.clamp(0.0, 100.0);
            sum += pct;
            min_p = min_p.min(pct);
            max_p = max_p.max(pct);
            if item.charging {
                charging_votes += 1;
            }
        }
        let avg = if items.is_empty() {
            0.0
        } else {
            (sum / items.len() as f64).clamp(0.0, 100.0)
        };
        HourlyBatteryBucket {
            hour_epoch,
            avg_percentage: avg,
            min_percentage: if min_p.is_finite() { min_p } else { 0.0 },
            max_percentage: if max_p.is_finite() { max_p } else { 0.0 },
            charging: charging_votes * 2 >= items.len(),
            sample_count: count,
        }
    }
}
