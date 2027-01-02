// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::ext_manifest::ExtensionCapability;

pub const DESKTOP_API_VERSION: u32 = 1;
pub const MAX_DESKTOP_TIMEOUT_MS: u64 = 5_000;
pub const MAX_DESKTOP_OUTPUT_BYTES: u64 = 32_768;

pub const ALLOWED_DESKTOP_CAPABILITIES: &[ExtensionCapability] = &[
    ExtensionCapability::Ui,
    ExtensionCapability::Clock,
    ExtensionCapability::Timer,
    ExtensionCapability::Config,
    ExtensionCapability::Ipc,
    ExtensionCapability::Process,
    ExtensionCapability::Power,
    ExtensionCapability::Media,
    ExtensionCapability::System,
];

pub const ALLOWED_SERVICE_SCOPES: &[(&str, ExtensionCapability)] = &[
    ("power.battery", ExtensionCapability::Power),
    ("media.now_playing", ExtensionCapability::Media),
    ("system.cpu", ExtensionCapability::System),
];

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DesktopAspect {
    #[default]
    Free,
    Preserve,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopSpec {
    pub api: u32,
    pub preferred_size: [f32; 2],
    pub min_size: [f32; 2],
    #[serde(default)]
    pub aspect: DesktopAspect,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum IpcCallTrigger {
    Activate,
    Timer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProcessTrigger {
    Activate,
    Timer,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ArgSchema {
    Enum { values: Vec<String> },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IpcCallRule {
    pub id: String,
    pub target: String,
    pub action: String,
    #[serde(default)]
    pub args: Vec<String>,
    pub trigger: IpcCallTrigger,
    pub timeout_ms: u64,
    pub min_interval_ms: u64,
    #[serde(default)]
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IpcReceiveRule {
    pub id: String,
    pub action: String,
    pub callers: Vec<String>,
    #[serde(default)]
    pub args: Vec<ArgSchema>,
    #[serde(default)]
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProcessRunRule {
    pub id: String,
    pub program: String,
    #[serde(default)]
    pub args: Vec<String>,
    pub trigger: ProcessTrigger,
    #[serde(default)]
    pub timer_key: Option<String>,
    pub min_interval_ms: u64,
    pub timeout_ms: u64,
    pub max_output_bytes: u64,
    #[serde(default)]
    pub reason: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct IpcPermissions {
    pub call: Vec<IpcCallRule>,
    pub receive: Vec<IpcReceiveRule>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ProcessPermissions {
    pub run: Vec<ProcessRunRule>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ServicesPermissions {
    pub read: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DesktopPermissions {
    pub ipc: IpcPermissions,
    pub process: ProcessPermissions,
    pub services: ServicesPermissions,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DesktopRuleKind {
    IpcCall,
    IpcReceive,
    ProcessRun,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DesktopRuleDescriptor {
    IpcCall(IpcCallRule),
    IpcReceive(IpcReceiveRule),
    ProcessRun(ProcessRunRule),
}

impl DesktopRuleDescriptor {
    #[must_use]
    pub const fn kind(&self) -> DesktopRuleKind {
        match self {
            Self::IpcCall(_) => DesktopRuleKind::IpcCall,
            Self::IpcReceive(_) => DesktopRuleKind::IpcReceive,
            Self::ProcessRun(_) => DesktopRuleKind::ProcessRun,
        }
    }

    #[must_use]
    pub fn id(&self) -> &str {
        match self {
            Self::IpcCall(r) => &r.id,
            Self::IpcReceive(r) => &r.id,
            Self::ProcessRun(r) => &r.id,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompiledDesktopRule {
    pub descriptor: DesktopRuleDescriptor,
    pub fingerprint: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DesktopPermissionTable {
    rules: BTreeMap<String, CompiledDesktopRule>,
    services: Vec<String>,
}

impl DesktopPermissionTable {
    #[must_use]
    pub fn from_permissions(permissions: &DesktopPermissions) -> Self {
        let mut rules = BTreeMap::new();
        for rule in &permissions.ipc.call {
            let fingerprint = fingerprint_ipc_call(rule);
            rules.insert(
                rule.id.clone(),
                CompiledDesktopRule {
                    descriptor: DesktopRuleDescriptor::IpcCall(rule.clone()),
                    fingerprint,
                },
            );
        }
        for rule in &permissions.ipc.receive {
            let fingerprint = fingerprint_ipc_receive(rule);
            rules.insert(
                rule.id.clone(),
                CompiledDesktopRule {
                    descriptor: DesktopRuleDescriptor::IpcReceive(rule.clone()),
                    fingerprint,
                },
            );
        }
        for rule in &permissions.process.run {
            let fingerprint = fingerprint_process_run(rule);
            rules.insert(
                rule.id.clone(),
                CompiledDesktopRule {
                    descriptor: DesktopRuleDescriptor::ProcessRun(rule.clone()),
                    fingerprint,
                },
            );
        }
        let mut services = permissions.services.read.clone();
        services.sort();
        services.dedup();
        Self { rules, services }
    }

    #[must_use]
    pub fn get(&self, id: &str) -> Option<&CompiledDesktopRule> {
        self.rules.get(id)
    }

    #[must_use]
    pub fn rules(&self) -> &BTreeMap<String, CompiledDesktopRule> {
        &self.rules
    }

    #[must_use]
    pub fn services(&self) -> &[String] {
        &self.services
    }

    #[must_use]
    pub fn allows_service(&self, scope: &str) -> bool {
        self.services.iter().any(|s| s == scope)
    }
}

fn feed_str(hasher: &mut Sha256, value: &str) {
    hasher.update((value.len() as u64).to_le_bytes());
    hasher.update(value.as_bytes());
}

fn fingerprint_ipc_call(rule: &IpcCallRule) -> String {
    let mut h = Sha256::new();
    feed_str(&mut h, "ipc.call:v1");
    feed_str(&mut h, &rule.id);
    feed_str(&mut h, &rule.target);
    feed_str(&mut h, &rule.action);
    h.update((rule.args.len() as u64).to_le_bytes());
    for arg in &rule.args {
        feed_str(&mut h, arg);
    }
    let trigger = match rule.trigger {
        IpcCallTrigger::Activate => "activate",
        IpcCallTrigger::Timer => "timer",
    };
    feed_str(&mut h, trigger);
    h.update(rule.timeout_ms.to_le_bytes());
    h.update(rule.min_interval_ms.to_le_bytes());
    hex::encode(h.finalize())
}

fn fingerprint_ipc_receive(rule: &IpcReceiveRule) -> String {
    let mut h = Sha256::new();
    feed_str(&mut h, "ipc.receive:v1");
    feed_str(&mut h, &rule.id);
    feed_str(&mut h, &rule.action);
    let mut callers = rule.callers.clone();
    callers.sort();
    h.update((callers.len() as u64).to_le_bytes());
    for caller in callers {
        feed_str(&mut h, &caller);
    }
    h.update((rule.args.len() as u64).to_le_bytes());
    for arg in &rule.args {
        match arg {
            ArgSchema::Enum { values } => {
                feed_str(&mut h, "enum");
                h.update((values.len() as u64).to_le_bytes());
                for v in values {
                    feed_str(&mut h, v);
                }
            }
        }
    }
    hex::encode(h.finalize())
}

fn fingerprint_process_run(rule: &ProcessRunRule) -> String {
    let mut h = Sha256::new();
    feed_str(&mut h, "process.run:v1");
    feed_str(&mut h, &rule.id);
    feed_str(&mut h, &rule.program);
    h.update((rule.args.len() as u64).to_le_bytes());
    for arg in &rule.args {
        feed_str(&mut h, arg);
    }
    let trigger = match rule.trigger {
        ProcessTrigger::Activate => "activate",
        ProcessTrigger::Timer => "timer",
    };
    feed_str(&mut h, trigger);
    feed_str(&mut h, rule.timer_key.as_deref().unwrap_or(""));
    h.update(rule.min_interval_ms.to_le_bytes());
    h.update(rule.timeout_ms.to_le_bytes());
    h.update(rule.max_output_bytes.to_le_bytes());
    hex::encode(h.finalize())
}
