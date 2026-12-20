//! Live compositor IPC bridge for HDR calibration, defaults, capture, rules, and presets.

use std::fs;

use kylver_protocol::ipc::{
    ControlRequest, ControlResponse, HdrCommand, HdrPresetTarget, HdrSaveScope,
};
use kylver_tokens::hdr::{
    CaptureHdrConfig, CaptureHdrPatch, HdrConfigFile, HdrContentPatch, HdrDefaultsConfig,
    HdrPreset, OutputHdrConfig, OutputHdrPatch, ResolvedWindowHdr, SdrToHdrPatch, WindowHdrRule,
    builtin_hdr_presets,
};
use serde_json::Value;

use crate::host::{HdrSettingsSnapshot, HostResult, LiveSettingsHost};

pub(in crate::host) fn load_hdr_settings(host: &LiveSettingsHost) -> HdrSettingsSnapshot {
    let mut snap = HdrSettingsSnapshot::default();
    if let Some(status) = host.query_compositor_status() {
        snap.open_windows = status.windows;
    }

    match send_hdr(host, HdrCommand::Status) {
        Ok(Some(val)) => {
            snap.loaded = true;
            parse_status_payload(host, &val, &mut snap);
        }
        Ok(None) => {
            snap.loaded = true;
        }
        Err(_) => {
            load_offline_hdr_toml(host, &mut snap);
        }
    }

    if let Ok(Some(val)) = send_hdr(host, HdrCommand::PresetList) {
        let list = val.get("presets").unwrap_or(&val);
        if let Ok(presets) = serde_json::from_value::<Vec<HdrPreset>>(list.clone())
            && !presets.is_empty()
        {
            snap.presets = presets;
        }
    }
    snap
}

pub(in crate::host) fn hdr_output_get(
    host: &LiveSettingsHost,
    output: &str,
) -> HostResult<OutputHdrConfig> {
    let val = send_hdr(
        host,
        HdrCommand::OutputGet {
            output: output.to_owned(),
        },
    )?
    .ok_or_else(|| format!("Compositor returned no HDR config for `{output}`"))?;
    let cfg_val = val.get("config").unwrap_or(&val);
    serde_json::from_value::<OutputHdrConfig>(cfg_val.clone())
        .map_err(|err| format!("Invalid HDR output config payload: {err}"))
}

pub(in crate::host) fn hdr_output_set(
    host: &LiveSettingsHost,
    output: &str,
    patch: &OutputHdrPatch,
) -> HostResult {
    send_hdr(
        host,
        HdrCommand::OutputSet {
            output: output.to_owned(),
            patch: patch.clone(),
        },
    )
    .map(|_| ())
}

pub(in crate::host) fn hdr_defaults_set(
    host: &LiveSettingsHost,
    sdr: Option<&SdrToHdrPatch>,
    hdr: Option<&HdrContentPatch>,
) -> HostResult {
    send_hdr(
        host,
        HdrCommand::DefaultsSet {
            sdr: sdr.cloned(),
            hdr: hdr.cloned(),
        },
    )
    .map(|_| ())
}

pub(in crate::host) fn hdr_capture_get(host: &LiveSettingsHost) -> HostResult<CaptureHdrConfig> {
    let val = send_hdr(host, HdrCommand::CaptureGet)?
        .ok_or_else(|| "Compositor returned no HDR capture config".to_owned())?;
    let cfg_val = val.get("capture").unwrap_or(&val);
    serde_json::from_value::<CaptureHdrConfig>(cfg_val.clone())
        .map_err(|err| format!("Invalid HDR capture config payload: {err}"))
}

pub(in crate::host) fn hdr_capture_set(
    host: &LiveSettingsHost,
    patch: &CaptureHdrPatch,
) -> HostResult {
    send_hdr(
        host,
        HdrCommand::CaptureSet {
            patch: patch.clone(),
        },
    )
    .map(|_| ())
}

pub(in crate::host) fn hdr_window_get(
    host: &LiveSettingsHost,
    window_id: Option<u64>,
) -> HostResult<ResolvedWindowHdr> {
    let val = send_hdr(host, HdrCommand::WindowGet { window_id })?
        .ok_or_else(|| "Compositor returned no HDR window profile".to_owned())?;
    let resolved_val = val.get("resolved").unwrap_or(&val);
    serde_json::from_value::<ResolvedWindowHdr>(resolved_val.clone())
        .map_err(|err| format!("Invalid HDR window profile payload: {err}"))
}

pub(in crate::host) fn hdr_window_set(
    host: &LiveSettingsHost,
    window_id: Option<u64>,
    sdr: Option<&SdrToHdrPatch>,
    hdr: Option<&HdrContentPatch>,
) -> HostResult {
    send_hdr(
        host,
        HdrCommand::WindowSet {
            window_id,
            sdr: sdr.cloned(),
            hdr: hdr.cloned(),
        },
    )
    .map(|_| ())
}

pub(in crate::host) fn hdr_window_save(
    host: &LiveSettingsHost,
    window_id: Option<u64>,
    scope: HdrSaveScope,
    label: Option<&str>,
    output_scoped: bool,
) -> HostResult {
    send_hdr(
        host,
        HdrCommand::WindowSave {
            window_id,
            scope,
            label: label.map(str::to_owned),
            output_scoped,
        },
    )
    .map(|_| ())
}

pub(in crate::host) fn hdr_window_reset(
    host: &LiveSettingsHost,
    window_id: Option<u64>,
    delete_saved: bool,
) -> HostResult {
    send_hdr(
        host,
        HdrCommand::WindowReset {
            window_id,
            delete_saved,
        },
    )
    .map(|_| ())
}

pub(in crate::host) fn hdr_rule_upsert(
    host: &LiveSettingsHost,
    rule: &WindowHdrRule,
) -> HostResult {
    send_hdr(host, HdrCommand::RuleUpsert { rule: rule.clone() }).map(|_| ())
}

pub(in crate::host) fn hdr_rule_delete(host: &LiveSettingsHost, id: &str) -> HostResult {
    send_hdr(host, HdrCommand::RuleDelete { id: id.to_owned() }).map(|_| ())
}

pub(in crate::host) fn hdr_preset_apply(
    host: &LiveSettingsHost,
    target: &HdrPresetTarget,
    slug: &str,
) -> HostResult {
    send_hdr(
        host,
        HdrCommand::PresetApply {
            target: target.clone(),
            slug: slug.to_owned(),
        },
    )
    .map(|_| ())
}

pub(in crate::host) fn hdr_reload(host: &LiveSettingsHost) -> HostResult {
    send_hdr(host, HdrCommand::Reload).map(|_| ())
}

fn send_hdr(host: &LiveSettingsHost, command: HdrCommand) -> HostResult<Option<Value>> {
    match host.send_ipc(&ControlRequest::Hdr { command })? {
        ControlResponse::Ok { data, .. } => Ok(data),
        ControlResponse::Err { message } => Err(message),
    }
}

fn parse_status_payload(host: &LiveSettingsHost, val: &Value, snap: &mut HdrSettingsSnapshot) {
    let Some(obj) = val.as_object() else {
        return;
    };
    if let Some(sim) = obj.get("simulate_nested").and_then(Value::as_bool) {
        snap.simulate_nested = sim;
    }
    if let Some(capture) = obj
        .get("capture")
        .and_then(|v| serde_json::from_value::<CaptureHdrConfig>(v.clone()).ok())
    {
        snap.capture = capture;
    }
    if let Some(defaults) = obj
        .get("defaults")
        .and_then(|v| serde_json::from_value::<HdrDefaultsConfig>(v.clone()).ok())
    {
        snap.defaults = defaults;
    }
    if let Some(rules_val) = obj.get("window_rules").or_else(|| obj.get("rules"))
        && let Ok(rules) = serde_json::from_value::<Vec<WindowHdrRule>>(rules_val.clone())
    {
        snap.window_rules = rules;
    }
    parse_status_outputs(host, obj.get("outputs"), snap);
}

fn parse_status_outputs(
    host: &LiveSettingsHost,
    outputs_val: Option<&Value>,
    snap: &mut HdrSettingsSnapshot,
) {
    let Some(arr) = outputs_val.and_then(Value::as_array) else {
        return;
    };
    for entry in arr {
        let cfg_val = entry.get("config").unwrap_or(entry);
        let parsed = serde_json::from_value::<OutputHdrConfig>(cfg_val.clone()).ok();
        let entry_name = entry
            .get("name")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty());
        if let Some(mut cfg) = parsed {
            if cfg.name.is_empty()
                && let Some(name) = entry_name
            {
                cfg.name = name.to_owned();
            }
            if !cfg.name.is_empty() {
                snap.outputs.insert(cfg.name.clone(), cfg);
                continue;
            }
        }
        if let Some(name) = entry_name
            && let Ok(cfg) = hdr_output_get(host, name)
        {
            snap.outputs.insert(name.to_owned(), cfg);
        }
    }
}

fn load_offline_hdr_toml(host: &LiveSettingsHost, snap: &mut HdrSettingsSnapshot) {
    let path = host.config_root().join("hdr.toml");
    let Ok(raw) = fs::read_to_string(path) else {
        return;
    };
    let Ok(file) = toml::from_str::<HdrConfigFile>(&raw) else {
        return;
    };
    snap.capture = file.capture;
    snap.defaults = file.defaults;
    for cfg in file.outputs {
        if !cfg.name.is_empty() {
            snap.outputs.insert(cfg.name.clone(), cfg);
        }
    }
    snap.window_rules = file.window_rules;
    snap.presets = builtin_hdr_presets();
}
