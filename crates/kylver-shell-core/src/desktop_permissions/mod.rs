// SPDX-License-Identifier: MIT

pub mod audit;
pub mod grants;
pub mod ipc_adapter;
pub mod policy;
pub mod services;

pub use audit::{AuditEntry, AuditLog, AuditOutcome, DEFAULT_AUDIT_CAPACITY};
pub use grants::{
    EffectivePermission, GRANTS_FILE_NAME, GRANTS_SCHEMA_VERSION, GrantBinding, GrantDecision,
    GrantKey, GrantRecord, GrantStore, GrantStoreError, MAX_GRANTS_FILE_BYTES,
    default_grants_store_path, resolve_grants_store_path,
};
pub use ipc_adapter::{
    BUILTIN_OUTBOUND_ALLOWLIST, DEFAULT_INBOUND_MIN_INTERVAL_MS, InboundAck, InboundCallRequest,
    InboundIpcRegistry, InboundRegistration, IpcPolicyError, MAX_INBOUND_PAYLOAD_BYTES,
    MAX_OUTBOUND_ERROR_BYTES, OutboundAllowlistEntry, OutboundArgKind, OutboundCall,
    OutboundIpcAdapter, PEER_AUTH_CHANNEL_NAME, PlacementInteractionState, ReplyProjection,
    project_outbound_reply,
};
pub use policy::{
    ActivationToken, DEFAULT_MAX_IN_FLIGHT_PER_INSTANCE, DEFAULT_MAX_IN_FLIGHT_PER_PACKAGE,
    DispatchProvenance, DispatchRequest, DispatchResultMeta, DispatchTicket, DispatchTrigger,
    PolicyConfig, PolicyEnforcer, PolicyError, TimerDeliveryToken, TimerTokenParams,
};
pub use services::{
    SERVICE_SCOPE_MEDIA_NOW_PLAYING, SERVICE_SCOPE_POWER_BATTERY, SERVICE_SCOPE_SYSTEM_CPU,
    ServiceProjection, ServiceSources, project_media_now_playing, project_power_battery,
    project_service, project_system_cpu, service_grants_playback_control,
};

#[cfg(test)]
mod tests;
