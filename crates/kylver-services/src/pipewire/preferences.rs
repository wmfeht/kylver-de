// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::routing::{
    RememberRouteRequest, SavedAudioDeviceTarget, SavedAudioRoute, SavedAudioRouteKey,
};
use super::{AudioDevice, AudioStreamDirection, PipeWireSnapshot};
use crate::ServiceError;
use crate::config::write_file_atomic;

const AUDIO_ROUTES_SCHEMA_VERSION: u32 = 1;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct AudioRoutesFile {
    #[serde(default = "default_version")]
    version: u32,
    #[serde(default)]
    routes: Vec<SavedAudioRoute>,
}

const fn default_version() -> u32 {
    AUDIO_ROUTES_SCHEMA_VERSION
}

#[derive(Clone, Debug, PartialEq)]
pub enum DeviceTargetResolution<'a> {
    Matched(&'a AudioDevice),
    Missing,
    Ambiguous,
}

#[derive(Clone, Debug, Default)]
pub struct AudioRouteStore {
    path: Option<PathBuf>,
    routes: BTreeMap<SavedAudioRouteKey, SavedAudioDeviceTarget>,
}

impl AudioRouteStore {
    #[must_use]
    pub fn in_memory() -> Self {
        Self::default()
    }

    pub fn load_from_path(path: PathBuf) -> Result<Self, ServiceError> {
        let mut store = Self {
            path: Some(path.clone()),
            routes: BTreeMap::new(),
        };
        if !path.is_file() {
            return Ok(store);
        }
        let raw = fs::read_to_string(&path)?;
        let parsed: AudioRoutesFile = toml::from_str(&raw)?;
        for route in parsed.routes {
            if is_valid_key(&route.key) && !route.target.device_key.trim().is_empty() {
                store.routes.insert(route.key, route.target);
            }
        }
        Ok(store)
    }

    #[must_use]
    pub fn load_best_effort(path: PathBuf) -> Self {
        match Self::load_from_path(path.clone()) {
            Ok(store) => store,
            Err(err) => {
                tracing::warn!(
                    path = %path.display(),
                    error = %err,
                    "failed to load audio-routes.toml; starting with empty route preferences"
                );
                Self {
                    path: Some(path),
                    routes: BTreeMap::new(),
                }
            }
        }
    }

    #[must_use]
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    #[must_use]
    pub fn list(&self) -> Vec<SavedAudioRoute> {
        self.routes
            .iter()
            .map(|(key, target)| SavedAudioRoute {
                key: key.clone(),
                target: target.clone(),
            })
            .collect()
    }

    #[must_use]
    pub fn get(&self, key: &SavedAudioRouteKey) -> Option<&SavedAudioDeviceTarget> {
        self.routes.get(key)
    }

    pub fn apply_request(
        &mut self,
        req: &RememberRouteRequest,
    ) -> Result<Vec<SavedAudioRoute>, ServiceError> {
        let mut next = self.routes.clone();
        for update in &req.updates {
            apply_route_update(&mut next, update)?;
        }
        self.commit(next)?;
        Ok(self.list())
    }

    pub fn forget_device(
        &mut self,
        device_key: &str,
    ) -> Result<Vec<SavedAudioRoute>, ServiceError> {
        let needle = device_key.trim();
        if needle.is_empty() {
            return Ok(self.list());
        }
        let mut next = self.routes.clone();
        next.retain(|_, target| target.device_key != needle);
        self.commit(next)?;
        Ok(self.list())
    }

    fn commit(
        &mut self,
        next: BTreeMap<SavedAudioRouteKey, SavedAudioDeviceTarget>,
    ) -> Result<(), ServiceError> {
        if let Some(path) = &self.path {
            let file = AudioRoutesFile {
                version: AUDIO_ROUTES_SCHEMA_VERSION,
                routes: next
                    .iter()
                    .map(|(key, target)| SavedAudioRoute {
                        key: key.clone(),
                        target: target.clone(),
                    })
                    .collect(),
            };
            let mut body = toml::to_string_pretty(&file)?;
            if !body.ends_with('\n') {
                body.push('\n');
            }
            write_file_atomic(path, body.as_bytes())?;
        }
        self.routes = next;
        Ok(())
    }
}

fn is_valid_key(key: &SavedAudioRouteKey) -> bool {
    !key.app_id.trim().is_empty()
}

fn apply_route_update(
    routes: &mut BTreeMap<SavedAudioRouteKey, SavedAudioDeviceTarget>,
    update: &super::routing::RememberRouteUpdate,
) -> Result<(), ServiceError> {
    if !is_valid_key(&update.key) {
        return Err(ServiceError::Config(
            "Saved audio route requires a stable application identifier".to_owned(),
        ));
    }
    let Some(target) = &update.target else {
        routes.remove(&update.key);
        return Ok(());
    };
    if target.device_key.trim().is_empty() {
        return Err(ServiceError::Config(
            "Saved audio route requires a persistent device identifier".to_owned(),
        ));
    }
    routes.insert(update.key.clone(), target.clone());
    Ok(())
}

#[must_use]
pub fn resolve_saved_device_target<'a>(
    snapshot: &'a PipeWireSnapshot,
    direction: AudioStreamDirection,
    target: &SavedAudioDeviceTarget,
) -> DeviceTargetResolution<'a> {
    if target.device_key.trim().is_empty() {
        return DeviceTargetResolution::Missing;
    }
    let devices = match direction {
        AudioStreamDirection::Playback => &snapshot.sinks,
        AudioStreamDirection::Record => &snapshot.sources,
    };
    let matches: Vec<&AudioDevice> = devices
        .iter()
        .filter(|dev| {
            let Some(meta) = snapshot.routing.device_meta.get(&dev.id) else {
                return false;
            };
            if meta.device_key != target.device_key {
                return false;
            }
            match target
                .port
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(expected_port) => meta
                    .port_key
                    .as_deref()
                    .or(dev.active_port.as_deref())
                    .is_some_and(|p| p == expected_port),
                None => true,
            }
        })
        .collect();
    match matches.as_slice() {
        [single] => DeviceTargetResolution::Matched(single),
        [] => DeviceTargetResolution::Missing,
        _ => DeviceTargetResolution::Ambiguous,
    }
}
