// SPDX-License-Identifier: MIT

use super::FixtureProfile;
use kylver_services::power::ChargeLimitSnapshot;
use kylver_services::{
    BatterySnapshot, BatteryState, HourlyBatteryBucket, PowerProfileSnapshot, PowerSnapshot,
};

pub(super) fn build_power_snapshot(profile: FixtureProfile) -> PowerSnapshot {
    let usage_24h = battery_history();
    let profiles = power_profiles(profile);
    let mut snap = PowerSnapshot {
        available: true,
        on_battery: profile != FixtureProfile::Minimal,
        battery: battery(profile),
        power_profiles: profiles,
        usage_24h: if profile == FixtureProfile::Minimal {
            Vec::new()
        } else {
            usage_24h
        },
        ..PowerSnapshot::default()
    };
    snap.set_charge_limit_snapshot(charge_limit(profile));
    snap
}

fn battery_history() -> Vec<HourlyBatteryBucket> {
    let base_hour = 1_796_812_800u64;
    (0u64..24)
        .map(|i| {
            let charging = i < 6 || i == 15;
            let pct = if charging {
                (58.0 + (i as f64) * 6.5).min(100.0)
            } else {
                (98.0 - ((i.saturating_sub(5)) as f64) * 2.1).clamp(12.0, 100.0)
            };
            HourlyBatteryBucket {
                hour_epoch: base_hour + i * 3600,
                avg_percentage: pct,
                min_percentage: (pct - 2.0).max(0.0),
                max_percentage: (pct + 2.0).min(100.0),
                charging,
                sample_count: 12,
            }
        })
        .collect()
}

fn power_profiles(profile: FixtureProfile) -> PowerProfileSnapshot {
    PowerProfileSnapshot {
        available: true,
        active_profile: match profile {
            FixtureProfile::Stress => "power-saver".to_owned(),
            _ => "balanced".to_owned(),
        },
        profiles: vec![
            "power-saver".to_owned(),
            "balanced".to_owned(),
            "performance".to_owned(),
        ],
    }
}

fn battery(profile: FixtureProfile) -> BatterySnapshot {
    match profile {
        FixtureProfile::Minimal => BatterySnapshot {
            is_present: false,
            percentage: 0.0,
            state: BatteryState::Unknown,
            time_to_empty: 0,
            time_to_full: 0,
            energy: 0.0,
            energy_rate: 0.0,
            energy_full: 0.0,
            energy_full_design: 0.0,
            capacity: 0.0,
        },
        FixtureProfile::Stress => BatterySnapshot {
            is_present: true,
            percentage: 12.0,
            state: BatteryState::Discharging,
            time_to_empty: 24 * 60,
            time_to_full: 0,
            energy: 7.4,
            energy_rate: 18.5,
            energy_full: 62.0,
            energy_full_design: 66.0,
            capacity: 93.9,
        },
        FixtureProfile::Rich | FixtureProfile::Recording => BatterySnapshot {
            is_present: true,
            percentage: 74.0,
            state: BatteryState::Discharging,
            time_to_empty: 4 * 3600 + 12 * 60,
            time_to_full: 0,
            energy: 46.2,
            energy_rate: 11.0,
            energy_full: 62.4,
            energy_full_design: 66.0,
            capacity: 94.5,
        },
    }
}

fn charge_limit(profile: FixtureProfile) -> ChargeLimitSnapshot {
    match profile {
        FixtureProfile::Minimal => ChargeLimitSnapshot {
            supported: false,
            writable: false,
            enabled: false,
            percent: 100,
            min_percent: 50,
            max_percent: 95,
            top_up_active: false,
            device: None,
        },
        FixtureProfile::Stress => ChargeLimitSnapshot {
            supported: true,
            writable: false,
            enabled: true,
            percent: 80,
            min_percent: 50,
            max_percent: 95,
            top_up_active: true,
            device: Some("BAT0".to_owned()),
        },
        FixtureProfile::Rich | FixtureProfile::Recording => ChargeLimitSnapshot {
            supported: true,
            writable: true,
            enabled: true,
            percent: 80,
            min_percent: 50,
            max_percent: 95,
            top_up_active: false,
            device: Some("BAT0".to_owned()),
        },
    }
}
