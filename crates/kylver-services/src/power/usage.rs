// SPDX-License-Identifier: MIT

use super::*;

pub(super) const SECONDS_PER_HOUR: u64 = 3_600;
const SECONDS_PER_DAY: u64 = 86_400;
const USAGE_PERSIST_MIN_INTERVAL_SECS: u64 = 60;
const USAGE_PERSIST_MIN_PCT_DELTA: f64 = 1.0;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BatteryUsageSample {
    pub timestamp_secs: u64,
    pub percentage: f64,
    pub charging: bool,
    #[serde(default)]
    pub energy_rate_w: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HourlyBatteryBucket {
    pub hour_epoch: u64,
    pub avg_percentage: f64,
    pub min_percentage: f64,
    pub max_percentage: f64,
    pub charging: bool,
    pub sample_count: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BatteryUsageHistory {
    #[serde(default)]
    pub samples: Vec<BatteryUsageSample>,
}

impl BatteryUsageHistory {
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

    pub fn prune(&mut self, now_secs: u64) {
        let cutoff = now_secs.saturating_sub(SECONDS_PER_DAY);
        self.samples.retain(|s| s.timestamp_secs >= cutoff);
        self.samples.sort_by_key(|s| s.timestamp_secs);
    }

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
