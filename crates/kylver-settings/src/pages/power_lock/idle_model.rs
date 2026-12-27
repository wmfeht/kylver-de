// SPDX-License-Identifier: MIT

use kylver_services::idle::{DEFAULT_LOCK_SECS, DEFAULT_SCREENSAVER_SECS};
use kylver_services::{DEFAULT_DPMS_SECS, IdleConfig};

pub const DEFAULT_SAVED_SUSPEND_SECS: u64 = 900;

const STAGE_PRESETS_STANDARD: &[u64] = &[30, 60, 120, 150, 180, 300, 600, 900, 1200, 1800, 3600];
const STAGE_PRESETS_LOCK: &[u64] = &[30, 60, 120, 150, 180, 300, 600, 900, 1200, 1800, 3600, 7200];
const STAGE_PRESETS_SUSPEND: &[u64] = &[
    60, 180, 300, 600, 900, 1200, 1800, 2700, 3600, 5400, 7200, 14_400,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum IdleStage {
    Dim = 0,
    Dpms = 1,
    Lock = 2,
    Suspend = 3,
}

impl IdleStage {
    pub const ALL: [Self; 4] = [Self::Dim, Self::Dpms, Self::Lock, Self::Suspend];

    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Dim => "power-idle-dim-secs",
            Self::Dpms => "power-idle-dpms-secs",
            Self::Lock => "power-idle-lock-secs",
            Self::Suspend => "power-idle-suspend-secs",
        }
    }

    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::Dim => "Dim screen",
            Self::Dpms => "Turn off display (DPMS)",
            Self::Lock => "Lock screen",
            Self::Suspend => "Auto-suspend",
        }
    }

    #[must_use]
    pub const fn active_secs(self, idle: &IdleConfig) -> u64 {
        match self {
            Self::Dim => idle.screensaver_secs,
            Self::Dpms => idle.dpms_secs,
            Self::Lock => idle.lock_secs,
            Self::Suspend => idle.suspend_secs,
        }
    }

    pub const fn set_active_secs(self, idle: &mut IdleConfig, secs: u64) {
        let clamped = self.clamp_secs(secs);
        match self {
            Self::Dim => idle.screensaver_secs = clamped,
            Self::Dpms => idle.dpms_secs = clamped,
            Self::Lock => idle.lock_secs = clamped,
            Self::Suspend => idle.suspend_secs = clamped,
        }
    }

    #[must_use]
    pub const fn clamp_secs(self, secs: u64) -> u64 {
        let max = match self {
            Self::Dim => 3600,
            Self::Dpms => 86_400,
            Self::Lock => 7200,
            Self::Suspend => 86_400,
        };
        if secs > max { max } else { secs }
    }

    #[must_use]
    pub const fn default_saved_secs(self) -> u64 {
        match self {
            Self::Dim => DEFAULT_SCREENSAVER_SECS,
            Self::Dpms => DEFAULT_DPMS_SECS,
            Self::Lock => DEFAULT_LOCK_SECS,
            Self::Suspend => DEFAULT_SAVED_SUSPEND_SECS,
        }
    }

    #[must_use]
    pub const fn presets(self) -> &'static [u64] {
        match self {
            Self::Dim | Self::Dpms => STAGE_PRESETS_STANDARD,
            Self::Lock => STAGE_PRESETS_LOCK,
            Self::Suspend => STAGE_PRESETS_SUSPEND,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SavedIdleDelays {
    pub dim_secs: u64,
    pub dpms_secs: u64,
    pub lock_secs: u64,
    pub suspend_secs: u64,
}

impl Default for SavedIdleDelays {
    fn default() -> Self {
        Self {
            dim_secs: DEFAULT_SCREENSAVER_SECS,
            dpms_secs: DEFAULT_DPMS_SECS,
            lock_secs: DEFAULT_LOCK_SECS,
            suspend_secs: DEFAULT_SAVED_SUSPEND_SECS,
        }
    }
}

impl SavedIdleDelays {
    #[must_use]
    pub fn from_idle_config(idle: &IdleConfig) -> Self {
        let mut saved = Self::default();
        saved.sync_from_idle_config(idle);
        saved
    }

    pub fn sync_from_idle_config(&mut self, idle: &IdleConfig) {
        for stage in IdleStage::ALL {
            let active = stage.active_secs(idle);
            if active > 0 {
                self.set(stage, active);
            }
        }
    }

    #[must_use]
    pub const fn get(self, stage: IdleStage) -> u64 {
        match stage {
            IdleStage::Dim => self.dim_secs,
            IdleStage::Dpms => self.dpms_secs,
            IdleStage::Lock => self.lock_secs,
            IdleStage::Suspend => self.suspend_secs,
        }
    }

    pub const fn set(&mut self, stage: IdleStage, secs: u64) {
        if secs == 0 {
            return;
        }
        let clamped = stage.clamp_secs(secs);
        match stage {
            IdleStage::Dim => self.dim_secs = clamped,
            IdleStage::Dpms => self.dpms_secs = clamped,
            IdleStage::Lock => self.lock_secs = clamped,
            IdleStage::Suspend => self.suspend_secs = clamped,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IdleStageItem {
    pub stage: IdleStage,
    pub enabled: bool,
    pub active_secs: u64,
    pub display_secs: u64,
}

#[must_use]
pub fn ordered_idle_stages(idle: &IdleConfig, saved: SavedIdleDelays) -> Vec<IdleStageItem> {
    let mut items: Vec<IdleStageItem> = IdleStage::ALL
        .into_iter()
        .map(|stage| {
            let active_secs = stage.active_secs(idle);
            let enabled = active_secs > 0;
            let saved_secs = saved.get(stage);
            let display_secs = if enabled {
                active_secs
            } else if saved_secs > 0 {
                saved_secs
            } else {
                stage.default_saved_secs()
            };
            IdleStageItem {
                stage,
                enabled,
                active_secs,
                display_secs,
            }
        })
        .collect();
    items.sort_by_key(|item| (item.display_secs, item.stage));
    items
}

#[must_use]
pub fn shared_delay_peer_labels(
    items: &[IdleStageItem],
    target: IdleStageItem,
) -> Vec<&'static str> {
    if !target.enabled {
        return Vec::new();
    }
    items
        .iter()
        .filter(|other| {
            other.enabled
                && other.stage != target.stage
                && other.display_secs == target.display_secs
        })
        .map(|other| other.stage.title())
        .collect()
}

#[must_use]
pub fn format_delay_label(secs: u64) -> String {
    if secs == 0 {
        return "Off".to_owned();
    }
    if secs < 60 {
        return format!("{secs} s");
    }
    if secs.is_multiple_of(3600) {
        return format!("{} h", secs / 3600);
    }
    if secs.is_multiple_of(60) {
        return format!("{} min", secs / 60);
    }
    if secs.is_multiple_of(30) {
        let mins = secs / 60;
        return format!("{mins}.5 min");
    }
    let hours = secs / 3600;
    let mins = (secs % 3600) / 60;
    let rem_secs = secs % 60;
    if hours > 0 {
        format!("{hours}h {mins}m")
    } else {
        format!("{mins}m {rem_secs}s")
    }
}

#[must_use]
pub fn preset_delays_for(stage: IdleStage, current_secs: u64) -> Vec<u64> {
    let mut presets = stage.presets().to_vec();
    if current_secs > 0 && !presets.contains(&current_secs) {
        presets.push(current_secs);
        presets.sort_unstable();
    }
    presets
}

#[must_use]
pub fn step_delay(stage: IdleStage, current_secs: u64, delta: i32) -> u64 {
    let presets = preset_delays_for(stage, current_secs);
    if presets.is_empty() {
        return stage.default_saved_secs();
    }
    let current_idx = presets
        .iter()
        .position(|&value| value == current_secs)
        .unwrap_or_else(|| {
            presets
                .iter()
                .position(|&value| value > current_secs)
                .unwrap_or(presets.len().saturating_sub(1))
        });
    let max_idx = presets.len().saturating_sub(1) as i32;
    let next_idx = (current_idx as i32 + delta).clamp(0, max_idx) as usize;
    presets[next_idx]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_order_matches_approved_sequence_and_saved_suspend() {
        let idle = IdleConfig {
            screensaver_secs: 150,
            dpms_secs: 300,
            lock_secs: 300,
            suspend_secs: 0,
            ..IdleConfig::default()
        };
        let saved = SavedIdleDelays::from_idle_config(&idle);
        let items = ordered_idle_stages(&idle, saved);
        let summary: Vec<(&str, u64, bool)> = items
            .iter()
            .map(|i| (i.stage.title(), i.display_secs, i.enabled))
            .collect();
        assert_eq!(
            summary,
            vec![
                ("Dim screen", 150, true),
                ("Turn off display (DPMS)", 300, true),
                ("Lock screen", 300, true),
                ("Auto-suspend", 900, false),
            ]
        );
        assert_eq!(
            shared_delay_peer_labels(&items, items[1]),
            vec!["Lock screen"]
        );
        assert_eq!(
            shared_delay_peer_labels(&items, items[2]),
            vec!["Turn off display (DPMS)"]
        );
        assert!(shared_delay_peer_labels(&items, items[0]).is_empty());
        assert!(shared_delay_peer_labels(&items, items[3]).is_empty());
    }

    #[test]
    fn reordering_tracks_changes_and_preserves_disabled_saved_delay() {
        let idle = IdleConfig {
            screensaver_secs: 300,
            dpms_secs: 0,
            lock_secs: 60,
            suspend_secs: 600,
            ..IdleConfig::default()
        };
        let mut saved = SavedIdleDelays::from_idle_config(&idle);
        saved.set(IdleStage::Dpms, 120);
        let items = ordered_idle_stages(&idle, saved);
        let titles: Vec<_> = items.iter().map(|i| i.stage).collect();
        assert_eq!(
            titles,
            vec![
                IdleStage::Lock,
                IdleStage::Dpms,
                IdleStage::Dim,
                IdleStage::Suspend
            ]
        );
        assert!(!items[1].enabled);
        assert_eq!(items[1].display_secs, 120);
    }

    #[test]
    fn delay_label_formatting_and_stepping() {
        assert_eq!(format_delay_label(0), "Off");
        assert_eq!(format_delay_label(30), "30 s");
        assert_eq!(format_delay_label(60), "1 min");
        assert_eq!(format_delay_label(150), "2.5 min");
        assert_eq!(format_delay_label(300), "5 min");
        assert_eq!(format_delay_label(900), "15 min");
        assert_eq!(format_delay_label(3600), "1 h");
        assert_eq!(format_delay_label(135), "2m 15s");

        assert_eq!(step_delay(IdleStage::Dim, 150, 1), 180);
        assert_eq!(step_delay(IdleStage::Dim, 150, -1), 120);
        assert_eq!(step_delay(IdleStage::Dim, 30, -1), 30);
        assert_eq!(step_delay(IdleStage::Dim, 3600, 1), 3600);
        assert_eq!(step_delay(IdleStage::Suspend, 900, 1), 1200);
        assert_eq!(step_delay(IdleStage::Dim, 210, 1), 300);
        assert_eq!(step_delay(IdleStage::Dim, 210, -1), 180);
    }
}
