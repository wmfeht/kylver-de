// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;

use kylver_luau::ExtensionManifest;
use kylver_luau::desktop::{DesktopContext, DesktopThemeSnapshot, DesktopValue};
use kylver_shell_harness::desktop_trace::{TraceThemeConfig, format_utc_clock};
use kylver_tokens::{SemanticTokens, ThemeSnapshot};
use serde::{Deserialize, Serialize};

pub const DEFAULT_DESKTOP_UNIX_S: i64 = 1_798_828_976;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WallpaperBackdrop {
    #[default]
    Midnight,
    Dusk,
    Light,
    Checker,
    Solid,
}

impl WallpaperBackdrop {
    pub const ALL: [Self; 5] = [
        Self::Midnight,
        Self::Dusk,
        Self::Light,
        Self::Checker,
        Self::Solid,
    ];

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Midnight => "midnight",
            Self::Dusk => "dusk",
            Self::Light => "light",
            Self::Checker => "checker",
            Self::Solid => "solid",
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "midnight" => Some(Self::Midnight),
            "dusk" => Some(Self::Dusk),
            "light" => Some(Self::Light),
            "checker" | "alpha" => Some(Self::Checker),
            "solid" => Some(Self::Solid),
            _ => None,
        }
    }

    #[must_use]
    pub fn next(self) -> Self {
        let idx = Self::ALL.iter().position(|&b| b == self).unwrap_or(0);
        Self::ALL[(idx + 1) % Self::ALL.len()]
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionOutcome {
    Granted,
    #[default]
    Denied,
    Unavailable,
    Pending,
}

impl PermissionOutcome {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Granted => "granted",
            Self::Denied => "denied",
            Self::Unavailable => "unavailable",
            Self::Pending => "pending",
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "granted" | "allow" => Some(Self::Granted),
            "denied" | "deny" => Some(Self::Denied),
            "unavailable" => Some(Self::Unavailable),
            "pending" => Some(Self::Pending),
            _ => None,
        }
    }

    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::Granted => Self::Denied,
            Self::Denied => Self::Unavailable,
            Self::Unavailable => Self::Pending,
            Self::Pending => Self::Granted,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SimulatedService {
    pub source: String,
    pub available: bool,
    pub value: DesktopValue,
}

#[derive(Debug, Clone)]
pub struct DesktopFixtureConfig {
    pub bounds: [f32; 4],
    pub scale: f32,
    pub wallpaper: WallpaperBackdrop,
    pub locale: String,
    pub timezone: String,
    pub initial_unix_s: i64,
    pub settings: BTreeMap<String, DesktopValue>,
    pub permissions: BTreeMap<String, PermissionOutcome>,
    pub services: BTreeMap<String, SimulatedService>,
}

pub struct ContextRequest<'a> {
    pub tokens: &'a SemanticTokens,
    pub active_preset: &'a str,
    pub theme_revision: u64,
    pub unix_s: i64,
    pub frozen: bool,
}

impl DesktopFixtureConfig {
    #[must_use]
    pub fn for_manifest(manifest: Option<&ExtensionManifest>, scale: f32) -> Self {
        let (w, h) = manifest
            .and_then(|m| m.desktop.as_ref())
            .map_or((320.0, 320.0), |d| {
                (d.preferred_size[0], d.preferred_size[1])
            });
        let settings = manifest
            .map(default_settings_from_manifest)
            .unwrap_or_default();
        let permissions = manifest
            .map(default_permissions_from_manifest)
            .unwrap_or_default();
        Self {
            bounds: [0.0, 0.0, w.max(64.0), h.max(64.0)],
            scale: scale.clamp(0.5, 4.0),
            wallpaper: WallpaperBackdrop::Midnight,
            locale: "en-US".to_owned(),
            timezone: "UTC".to_owned(),
            initial_unix_s: DEFAULT_DESKTOP_UNIX_S,
            settings,
            permissions,
            services: default_services(),
        }
    }

    pub fn merge_manifest(&mut self, manifest: &ExtensionManifest) {
        for (k, v) in default_settings_from_manifest(manifest) {
            self.settings.entry(k).or_insert(v);
        }
        let next_perms = default_permissions_from_manifest(manifest);
        self.permissions.retain(|k, _| next_perms.contains_key(k));
        for (k, v) in next_perms {
            self.permissions.entry(k).or_insert(v);
        }
    }

    #[must_use]
    pub fn build_context(&self, req: ContextRequest<'_>) -> DesktopContext {
        let mut resolved = req.tokens.clone();
        if req.frozen {
            resolved.motion.animations_enabled = false;
        }
        let snap = ThemeSnapshot {
            tokens: resolved,
            revision: req.theme_revision,
            active_preset: req.active_preset.to_owned(),
            wallpaper_config: Default::default(),
        };
        let tz = (!self.timezone.is_empty()).then(|| self.timezone.clone());
        let permissions = self
            .permissions
            .iter()
            .map(|(k, v)| (k.clone(), v.as_str().to_owned()))
            .collect();
        let snapshots = self
            .services
            .iter()
            .filter(|(_, svc)| svc.available)
            .map(|(k, svc)| (k.clone(), svc.value.clone()))
            .collect();
        DesktopContext {
            clock: format_utc_clock(req.unix_s, tz),
            theme: DesktopThemeSnapshot::from_snapshot(&snap),
            settings: self.settings.clone(),
            bounds: self.bounds,
            scale: self.scale,
            locale: self.locale.clone(),
            permissions,
            snapshots,
        }
    }

    #[must_use]
    pub fn trace_theme_config(
        tokens: &SemanticTokens,
        active_preset: &str,
        frozen: bool,
    ) -> TraceThemeConfig {
        TraceThemeConfig {
            preset: active_preset.to_owned(),
            is_light: tokens.is_light,
            sans: tokens.typography.sans.clone(),
            mono: tokens.typography.mono.clone(),
            base_size: tokens.typography.base_size,
            roundness: tokens.roundness,
            animations_enabled: tokens.motion.animations_enabled && !frozen,
        }
    }
}

fn default_settings_from_manifest(manifest: &ExtensionManifest) -> BTreeMap<String, DesktopValue> {
    manifest
        .defaults
        .iter()
        .filter_map(|(k, v)| DesktopValue::from_json(v).map(|dv| (k.clone(), dv)))
        .collect()
}

fn default_permissions_from_manifest(
    manifest: &ExtensionManifest,
) -> BTreeMap<String, PermissionOutcome> {
    let mut map = BTreeMap::new();
    let Some(perms) = &manifest.permissions else {
        return map;
    };
    for rule in &perms.ipc.call {
        map.insert(rule.id.clone(), PermissionOutcome::Pending);
    }
    for rule in &perms.ipc.receive {
        map.insert(rule.id.clone(), PermissionOutcome::Pending);
    }
    for rule in &perms.process.run {
        map.insert(rule.id.clone(), PermissionOutcome::Pending);
    }
    map
}

fn default_services() -> BTreeMap<String, SimulatedService> {
    let mut map = BTreeMap::new();
    map.insert(
        "system.cpu".to_owned(),
        SimulatedService {
            source: "system.cpu".to_owned(),
            available: true,
            value: DesktopValue::Record(BTreeMap::from([(
                "percent".to_owned(),
                DesktopValue::Number(44.0),
            )])),
        },
    );
    map.insert(
        "power.battery".to_owned(),
        SimulatedService {
            source: "power.battery".to_owned(),
            available: true,
            value: DesktopValue::Record(BTreeMap::from([
                ("percent".to_owned(), DesktopValue::Number(82.0)),
                ("charging".to_owned(), DesktopValue::Bool(false)),
            ])),
        },
    );
    map.insert(
        "media.now_playing".to_owned(),
        SimulatedService {
            source: "media.now_playing".to_owned(),
            available: true,
            value: DesktopValue::Record(BTreeMap::from([
                (
                    "title".to_owned(),
                    DesktopValue::String("Northern Lights".to_owned()),
                ),
                (
                    "artist".to_owned(),
                    DesktopValue::String("Offline Fixture".to_owned()),
                ),
                ("playing".to_owned(), DesktopValue::Bool(true)),
            ])),
        },
    );
    map
}
