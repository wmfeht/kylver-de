// SPDX-License-Identifier: MIT

use std::collections::HashSet;
use std::path::Path;

use crate::error::LuauError;
use crate::ext_manifest::{ExtensionCapability, ExtensionKind, ExtensionManifest};

use super::desktop::{
    ALLOWED_DESKTOP_CAPABILITIES, ALLOWED_SERVICE_SCOPES, ArgSchema, DESKTOP_API_VERSION,
    DesktopPermissionTable, DesktopPermissions, DesktopSpec, IpcCallRule, IpcReceiveRule,
    MAX_DESKTOP_OUTPUT_BYTES, MAX_DESKTOP_TIMEOUT_MS, ProcessRunRule, ProcessTrigger,
};

const ALLOWED_TOP_LEVEL_KEYS: &[&str] = &[
    "id",
    "name",
    "version",
    "description",
    "entry",
    "kinds",
    "core",
    "capabilities",
    "defaults",
    "settings_schema",
    "desktop",
    "permissions",
];

struct DesktopValidator<'a> {
    ext_id: &'a str,
    seen_rule_ids: HashSet<&'a str>,
}

impl<'a> DesktopValidator<'a> {
    fn new(ext_id: &'a str) -> Self {
        Self {
            ext_id,
            seen_rule_ids: HashSet::new(),
        }
    }

    fn err(&self, message: impl Into<String>) -> LuauError {
        LuauError::ManifestValidation {
            extension_id: self.ext_id.to_owned(),
            message: message.into(),
        }
    }

    fn validate_sizes(&self, spec: &DesktopSpec) -> Result<(), LuauError> {
        for (name, size) in [
            ("preferred_size", spec.preferred_size),
            ("min_size", spec.min_size),
        ] {
            if !is_positive_size(size) {
                return Err(self.err(format!(
                    "desktop.{name} must contain finite positive dimensions"
                )));
            }
        }
        if spec.preferred_size[0] < spec.min_size[0] || spec.preferred_size[1] < spec.min_size[1] {
            return Err(self.err("desktop.preferred_size must be >= desktop.min_size on both axes"));
        }
        Ok(())
    }

    fn validate_capabilities(&self, caps: &[ExtensionCapability]) -> Result<(), LuauError> {
        let mut seen = HashSet::new();
        for cap in caps {
            if !ALLOWED_DESKTOP_CAPABILITIES.contains(cap) {
                return Err(self.err(format!(
                    "capability '{cap}' is not supported in desktop API 1"
                )));
            }
            if !seen.insert(*cap) {
                return Err(self.err(format!("duplicate capability '{cap}' in desktop manifest")));
            }
        }
        Ok(())
    }

    fn validate_permissions(
        &mut self,
        caps: &[ExtensionCapability],
        perms: &'a DesktopPermissions,
    ) -> Result<(), LuauError> {
        let has_ipc = !perms.ipc.call.is_empty() || !perms.ipc.receive.is_empty();
        self.check_cap_rule_pair(
            caps,
            ExtensionCapability::Ipc,
            (has_ipc, "ipc.call or ipc.receive"),
        )?;
        let has_proc = !perms.process.run.is_empty();
        self.check_cap_rule_pair(
            caps,
            ExtensionCapability::Process,
            (has_proc, "process.run"),
        )?;
        self.validate_services(caps, &perms.services.read)?;
        for rule in &perms.ipc.call {
            self.validate_ipc_call(rule)?;
        }
        for rule in &perms.ipc.receive {
            self.validate_ipc_receive(rule)?;
        }
        for rule in &perms.process.run {
            self.validate_process_run(rule)?;
        }
        Ok(())
    }

    fn check_cap_rule_pair(
        &self,
        caps: &[ExtensionCapability],
        cap: ExtensionCapability,
        rule: (bool, &str),
    ) -> Result<(), LuauError> {
        let (has_rules, rule_label) = rule;
        let declared = caps.contains(&cap);
        if declared && !has_rules {
            return Err(self.err(format!(
                "capability '{cap}' requires at least one {rule_label} rule"
            )));
        }
        if !declared && has_rules {
            return Err(self.err(format!(
                "permissions.{rule_label} rules require capability '{cap}'"
            )));
        }
        Ok(())
    }

    fn validate_services(
        &self,
        caps: &[ExtensionCapability],
        read_scopes: &[String],
    ) -> Result<(), LuauError> {
        let mut seen = HashSet::new();
        for scope in read_scopes {
            self.validate_token("permissions.services.read", scope)?;
            let required = find_service_cap(scope)
                .ok_or_else(|| self.err(format!("unsupported service read scope '{scope}'")))?;
            if !caps.contains(&required) {
                return Err(self.err(format!(
                    "service scope '{scope}' requires capability '{required}'"
                )));
            }
            if !seen.insert(scope.as_str()) {
                return Err(self.err(format!("duplicate service read scope '{scope}'")));
            }
        }
        self.check_required_service_scopes(caps, &seen)
    }

    fn check_required_service_scopes(
        &self,
        caps: &[ExtensionCapability],
        seen: &HashSet<&str>,
    ) -> Result<(), LuauError> {
        for (scope, cap) in ALLOWED_SERVICE_SCOPES {
            if caps.contains(cap) && !seen.contains(scope) {
                return Err(self.err(format!(
                    "capability '{cap}' requires permissions.services.read entry '{scope}'"
                )));
            }
        }
        Ok(())
    }

    fn register_rule_id(&mut self, rule_id: &'a str) -> Result<(), LuauError> {
        let valid = !rule_id.is_empty()
            && rule_id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
        if !valid {
            return Err(self.err(format!("invalid rule id '{rule_id}'")));
        }
        if !self.seen_rule_ids.insert(rule_id) {
            return Err(self.err(format!("duplicate permission rule id '{rule_id}'")));
        }
        Ok(())
    }

    fn validate_token(&self, field: &str, value: &str) -> Result<(), LuauError> {
        if value.trim().is_empty() || value.contains('\0') {
            return Err(self.err(format!("{field} must be non-empty without NUL bytes")));
        }
        self.reject_patterns(field, value)
    }

    fn reject_patterns(&self, field: &str, value: &str) -> Result<(), LuauError> {
        if value.contains('*') {
            return Err(self.err(format!(
                "{field} must not contain wildcards ('*'): '{value}'"
            )));
        }
        if contains_interpolation(value) {
            return Err(self.err(format!(
                "{field} must not contain template or env interpolation: '{value}'"
            )));
        }
        Ok(())
    }

    fn validate_ipc_call(&mut self, rule: &'a IpcCallRule) -> Result<(), LuauError> {
        self.register_rule_id(&rule.id)?;
        self.validate_token("ipc.call.target", &rule.target)?;
        self.validate_token("ipc.call.action", &rule.action)?;
        for arg in &rule.args {
            if arg.contains('\0') {
                return Err(self.err(format!(
                    "ipc.call '{}' args must not contain NUL bytes",
                    rule.id
                )));
            }
            self.reject_patterns("ipc.call.args", arg)?;
        }
        self.check_timeout("ipc.call", &rule.id, rule.timeout_ms)?;
        self.check_interval("ipc.call", &rule.id, rule.min_interval_ms)
    }

    fn validate_ipc_receive(&mut self, rule: &'a IpcReceiveRule) -> Result<(), LuauError> {
        self.register_rule_id(&rule.id)?;
        self.validate_token("ipc.receive.action", &rule.action)?;
        if rule.callers.is_empty() {
            return Err(self.err(format!(
                "ipc.receive '{}' must specify at least one caller",
                rule.id
            )));
        }
        for caller in &rule.callers {
            self.validate_token("ipc.receive.callers", caller)?;
        }
        for arg in &rule.args {
            self.validate_arg_schema(&rule.id, arg)?;
        }
        Ok(())
    }

    fn validate_arg_schema(&self, rule_id: &str, schema: &ArgSchema) -> Result<(), LuauError> {
        let ArgSchema::Enum { values } = schema;
        if values.is_empty() {
            return Err(self.err(format!(
                "ipc.receive '{rule_id}' enum arg must list at least one value"
            )));
        }
        let mut seen = HashSet::new();
        for val in values {
            self.validate_token("ipc.receive.args.values", val)?;
            if !seen.insert(val.as_str()) {
                return Err(self.err(format!(
                    "ipc.receive '{rule_id}' enum arg contains duplicate value '{val}'"
                )));
            }
        }
        Ok(())
    }

    fn validate_process_run(&mut self, rule: &'a ProcessRunRule) -> Result<(), LuauError> {
        self.register_rule_id(&rule.id)?;
        self.validate_program_path(&rule.id, &rule.program)?;
        self.validate_process_args(&rule.id, &rule.args)?;
        self.validate_process_timer(rule)?;
        self.check_interval("process.run", &rule.id, rule.min_interval_ms)?;
        self.check_timeout("process.run", &rule.id, rule.timeout_ms)?;
        self.check_output_limit(&rule.id, rule.max_output_bytes)
    }

    fn validate_process_args(&self, rule_id: &str, args: &[String]) -> Result<(), LuauError> {
        for arg in args {
            if arg.contains('\0') {
                return Err(self.err(format!(
                    "process.run '{rule_id}' args must not contain NUL bytes"
                )));
            }
            self.reject_patterns("process.run.args", arg)?;
        }
        Ok(())
    }

    fn validate_process_timer(&self, rule: &ProcessRunRule) -> Result<(), LuauError> {
        if rule.trigger != ProcessTrigger::Timer {
            return Ok(());
        }
        let Some(key) = rule.timer_key.as_deref() else {
            return Err(self.err(format!(
                "process.run '{}' with trigger='timer' requires timer_key",
                rule.id
            )));
        };
        self.validate_token("process.run.timer_key", key)
    }

    fn validate_program_path(&self, rule_id: &str, program: &str) -> Result<(), LuauError> {
        self.validate_token("process.run.program", program)?;
        if program.chars().any(char::is_whitespace) {
            return Err(self.err(format!(
                "process.run '{rule_id}' program must not contain whitespace"
            )));
        }
        if program.contains("//") {
            return Err(self.err(format!(
                "process.run '{rule_id}' program must be normalized without '//': '{program}'"
            )));
        }
        let path = Path::new(program);
        if !path.is_absolute() {
            return Err(self.err(format!(
                "process.run '{rule_id}' program must be an absolute path: '{program}'"
            )));
        }
        // Check raw segments because Path::components strips interior '.' entries.
        let bad_seg = program.split('/').any(|seg| matches!(seg, "." | ".."));
        if bad_seg {
            return Err(self.err(format!(
                "process.run '{rule_id}' program must not contain '.' or '..': '{program}'"
            )));
        }
        Ok(())
    }

    fn check_timeout(&self, kind: &str, id: &str, timeout_ms: u64) -> Result<(), LuauError> {
        if (1..=MAX_DESKTOP_TIMEOUT_MS).contains(&timeout_ms) {
            return Ok(());
        }
        Err(self.err(format!(
            "{kind} '{id}' timeout_ms must be in 1..={MAX_DESKTOP_TIMEOUT_MS}"
        )))
    }

    fn check_interval(&self, kind: &str, id: &str, interval_ms: u64) -> Result<(), LuauError> {
        if interval_ms > 0 {
            return Ok(());
        }
        Err(self.err(format!("{kind} '{id}' min_interval_ms must be > 0")))
    }

    fn check_output_limit(&self, id: &str, max_bytes: u64) -> Result<(), LuauError> {
        if (1..=MAX_DESKTOP_OUTPUT_BYTES).contains(&max_bytes) {
            return Ok(());
        }
        Err(self.err(format!(
            "process.run '{id}' max_output_bytes must be in 1..={MAX_DESKTOP_OUTPUT_BYTES}"
        )))
    }
}

fn is_positive_size(size: [f32; 2]) -> bool {
    size.into_iter().all(|v| v.is_finite() && v > 0.0)
}

fn contains_interpolation(value: &str) -> bool {
    value.contains("${") || value.contains("{{") || value.contains('$')
}

fn find_service_cap(scope: &str) -> Option<ExtensionCapability> {
    ALLOWED_SERVICE_SCOPES
        .iter()
        .find(|(s, _)| *s == scope)
        .map(|(_, cap)| *cap)
}

pub(super) fn reject_unknown_desktop_top_level_keys(
    extension_id: &str,
    source: &str,
) -> Result<(), LuauError> {
    let Ok(toml::Value::Table(table)) = toml::from_str::<toml::Value>(source) else {
        return Ok(());
    };
    let validator = DesktopValidator::new(extension_id);
    for key in table.keys() {
        if !ALLOWED_TOP_LEVEL_KEYS.contains(&key.as_str()) {
            return Err(validator.err(format!("unknown desktop manifest field '{key}'")));
        }
    }
    Ok(())
}

pub(super) fn validate_desktop_manifest(manifest: &ExtensionManifest) -> Result<(), LuauError> {
    let mut validator = DesktopValidator::new(&manifest.id);
    if manifest.kinds != [ExtensionKind::Desktop] {
        return Err(
            validator.err("desktop widget manifests must declare kinds = [\"desktop\"] alone")
        );
    }
    let Some(spec) = &manifest.desktop else {
        return Err(validator.err("desktop widget manifests require a [desktop] section"));
    };
    if spec.api != DESKTOP_API_VERSION {
        return Err(LuauError::UnsupportedDesktopApiVersion {
            extension_id: manifest.id.clone(),
            version: spec.api,
        });
    }
    validator.validate_sizes(spec)?;
    validator.validate_capabilities(&manifest.capabilities)?;
    let empty = DesktopPermissions::default();
    let perms = manifest.permissions.as_ref().unwrap_or(&empty);
    validator.validate_permissions(&manifest.capabilities, perms)
}

pub fn compile_desktop_permissions(
    manifest: &ExtensionManifest,
) -> Result<DesktopPermissionTable, LuauError> {
    validate_desktop_manifest(manifest)?;
    let perms = manifest.permissions.clone().unwrap_or_default();
    Ok(DesktopPermissionTable::from_permissions(&perms))
}
