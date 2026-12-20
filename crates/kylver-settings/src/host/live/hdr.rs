// SPDX-License-Identifier: MIT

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
    let resolved_val = if let Some(inner) = val.get("resolved_window") {
        inner
    } else if let Some(inner) = val.get("resolved") {
        inner
    } else if val.get("output_config").is_some() || val.get("output_name").is_some() {
        return Err("HDR window profile snapshot is missing `resolved_window`".to_owned());
    } else {
        &val
    };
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
    if let Some(sim) = obj
        .get("simulate_nested")
        .or_else(|| obj.get("simulated_nested_hdr"))
        .and_then(Value::as_bool)
    {
        snap.simulate_nested = sim;
    }
    if let Some(capture) = obj
        .get("capture")
        .and_then(|v| serde_json::from_value::<CaptureHdrConfig>(v.clone()).ok())
    {
        snap.capture = capture;
    } else if let Ok(capture) = hdr_capture_get(host) {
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
    } else if let Ok(Some(list_val)) = send_hdr(host, HdrCommand::RuleList) {
        let rules_val = list_val
            .get("window_rules")
            .or_else(|| list_val.get("rules"))
            .unwrap_or(&list_val);
        if let Ok(rules) = serde_json::from_value::<Vec<WindowHdrRule>>(rules_val.clone()) {
            snap.window_rules = rules;
        }
    }
    parse_status_outputs(host, obj.get("output_configs"), obj.get("outputs"), snap);
}

fn find_output_config_for<'a>(
    configs: &'a [OutputHdrConfig],
    name: &str,
    serial: Option<&str>,
) -> Option<&'a OutputHdrConfig> {
    if let Some(s) = serial.map(str::trim).filter(|s| !s.is_empty())
        && let Some(found) = configs.iter().find(|c| c.serial.trim() == s)
    {
        return Some(found);
    }
    configs
        .iter()
        .find(|c| c.name == name && c.serial.trim().is_empty())
}

fn parse_status_outputs(
    host: &LiveSettingsHost,
    output_configs_val: Option<&Value>,
    outputs_val: Option<&Value>,
    snap: &mut HdrSettingsSnapshot,
) {
    let parsed_configs: Vec<OutputHdrConfig> = output_configs_val
        .and_then(Value::as_array)
        .map(|configs| {
            configs
                .iter()
                .filter_map(|entry| serde_json::from_value::<OutputHdrConfig>(entry.clone()).ok())
                .collect()
        })
        .unwrap_or_default();
    for cfg in &parsed_configs {
        if !cfg.name.is_empty() && cfg.serial.trim().is_empty() {
            snap.outputs.insert(cfg.name.clone(), cfg.clone());
        }
    }
    let Some(arr) = outputs_val.and_then(Value::as_array) else {
        for cfg in parsed_configs {
            if !cfg.name.is_empty() {
                snap.outputs.entry(cfg.name.clone()).or_insert(cfg);
            }
        }
        return;
    };
    for entry in arr {
        let entry_name = entry
            .get("name")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty());
        let entry_serial = entry
            .get("serial")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty());
        if let Some(cfg_val) = entry.get("config")
            && let Ok(mut cfg) = serde_json::from_value::<OutputHdrConfig>(cfg_val.clone())
        {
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
        if let Some(name) = entry_name {
            if let Some(matched) = find_output_config_for(&parsed_configs, name, entry_serial) {
                let mut cfg = matched.clone();
                cfg.name = name.to_owned();
                snap.outputs.insert(name.to_owned(), cfg);
                continue;
            }
            if !snap.outputs.contains_key(name)
                && let Ok(cfg) = hdr_output_get(host, name)
            {
                snap.outputs.insert(name.to_owned(), cfg);
            }
        }
    }
}

fn load_offline_hdr_toml(host: &LiveSettingsHost, snap: &mut HdrSettingsSnapshot) {
    let path = host.config_root().join("hdr.toml");
    let Ok(raw) = fs::read_to_string(path) else {
        return;
    };
    let Ok(mut file) = toml::from_str::<HdrConfigFile>(&raw) else {
        return;
    };
    let _ = kylver_tokens::hdr::sanitize_config_file(&mut file);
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

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;
    use std::sync::{Arc, Mutex};
    use std::thread;

    use kylver_services::ServicePaths;
    use kylver_tokens::hdr::{ClearableF32, ScreenshotColorMode};
    use tempfile::TempDir;

    use super::*;

    fn spawn_mock_compositor(
        responder: impl Fn(&ControlRequest) -> ControlResponse + Send + 'static,
    ) -> (TempDir, LiveSettingsHost, Arc<Mutex<Vec<HdrCommand>>>) {
        let tmp = TempDir::new().expect("tempdir");
        let sock = tmp.path().join("kylver.sock");
        let listener = UnixListener::bind(&sock).expect("bind mock socket");
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_bg = Arc::clone(&seen);
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    continue;
                }
                let Ok(req) = serde_json::from_str::<ControlRequest>(line.trim()) else {
                    continue;
                };
                if let ControlRequest::Hdr { ref command } = req {
                    seen_bg.lock().expect("lock").push(command.clone());
                }
                let resp = responder(&req);
                let mut out = serde_json::to_string(&resp).expect("serialize resp");
                out.push('\n');
                let mut writer = stream;
                let _ = writer.write_all(out.as_bytes());
                let _ = writer.flush();
            }
        });
        let host = LiveSettingsHost::with_service_paths(
            ServicePaths::in_dir(tmp.path()),
            None,
            sock,
            None,
        );
        (tmp, host, seen)
    }

    #[test]
    fn summary_outputs_without_config_fetch_output_get_capture_get_and_rule_list() {
        let (_tmp, host, seen) = spawn_mock_compositor(|req| match req {
            ControlRequest::Hdr {
                command: HdrCommand::Status,
            } => ControlResponse::Ok {
                message: None,
                // Summary-only shape (no "config", no "capture", no "window_rules").
                data: Some(serde_json::json!({
                    "simulate_nested": true,
                    "outputs": [
                        { "name": "DP-1", "hdr_capable": true, "hdr_enabled": true }
                    ]
                })),
            },
            ControlRequest::Hdr {
                command: HdrCommand::OutputGet { output },
            } => ControlResponse::Ok {
                message: None,
                data: Some(serde_json::json!({
                    "config": {
                        "name": output,
                        "peak_luminance_nits": 1450.0,
                        "global_hdr_luminance_scale": 0.7
                    }
                })),
            },
            ControlRequest::Hdr {
                command: HdrCommand::CaptureGet,
            } => ControlResponse::Ok {
                message: None,
                data: Some(serde_json::json!({
                    "screenshot_mode": "hdr-only"
                })),
            },
            ControlRequest::Hdr {
                command: HdrCommand::RuleList,
            } => ControlResponse::Ok {
                message: None,
                data: Some(serde_json::json!({
                    "rules": [{
                        "id": "mpv-1",
                        "label": "MPV",
                        "enabled": true,
                        "matcher": { "app_id": { "mode": "exact", "value": "mpv" } }
                    }]
                })),
            },
            _ => ControlResponse::Err {
                message: "unused".to_owned(),
            },
        });

        let snap = load_hdr_settings(&host);
        assert!(snap.loaded);
        assert!(snap.simulate_nested);
        let dp = snap
            .outputs
            .get("DP-1")
            .expect("DP-1 fetched via OutputGet");
        assert_eq!(dp.peak_luminance_nits, ClearableF32::Value(1450.0));
        assert!((dp.global_hdr_luminance_scale - 0.7).abs() < 1e-4);
        assert_eq!(snap.capture.screenshot_mode, ScreenshotColorMode::HdrOnly);
        assert_eq!(snap.window_rules.len(), 1);
        assert_eq!(snap.window_rules[0].id, "mpv-1");

        let cmds = seen.lock().expect("lock");
        assert!(
            cmds.iter()
                .any(|c| matches!(c, HdrCommand::OutputGet { output } if output == "DP-1"))
        );
        assert!(cmds.iter().any(|c| matches!(c, HdrCommand::CaptureGet)));
        assert!(cmds.iter().any(|c| matches!(c, HdrCommand::RuleList)));
    }

    #[test]
    fn output_configs_array_and_simulated_nested_hdr_alias_parse_without_redundant_output_get() {
        let (_tmp, host, seen) = spawn_mock_compositor(|req| match req {
            ControlRequest::Hdr {
                command: HdrCommand::Status,
            } => ControlResponse::Ok {
                message: None,
                data: Some(serde_json::json!({
                    "simulated_nested_hdr": true,
                    "capture": { "screenshot_mode": "sdr-only" },
                    "window_rules": [],
                    "output_configs": [{
                        "name": "DP-2",
                        "peak_luminance_nits": 800.0
                    }],
                    "outputs": [{ "name": "DP-2", "hdr_capable": true }]
                })),
            },
            _ => ControlResponse::Err {
                message: "unexpected fallback".to_owned(),
            },
        });

        let snap = load_hdr_settings(&host);
        assert!(snap.loaded);
        assert!(snap.simulate_nested);
        assert_eq!(snap.capture.screenshot_mode, ScreenshotColorMode::SdrOnly);
        let dp2 = snap.outputs.get("DP-2").expect("DP-2 from output_configs");
        assert_eq!(dp2.peak_luminance_nits, ClearableF32::Value(800.0));
        let cmds = seen.lock().expect("lock");
        assert!(
            !cmds
                .iter()
                .any(|c| matches!(c, HdrCommand::OutputGet { .. })),
            "output_configs entry must avoid redundant OutputGet: {cmds:?}"
        );
    }

    #[test]
    fn hdr_window_get_reads_resolved_window_from_snapshot_and_rejects_missing_key() {
        let (_tmp, host, _seen) = spawn_mock_compositor(|req| match req {
            ControlRequest::Hdr {
                command: HdrCommand::WindowGet { window_id: Some(7) },
            } => ControlResponse::Ok {
                message: None,
                data: Some(serde_json::json!({
                    "output_name": "DP-1",
                    "output_config": { "name": "DP-1" },
                    "resolved_window": {
                        "source": "session-override",
                        "matched_rule_id": "win:7",
                        "effective_peak_nits": 950.0,
                        "ab_compare_bypass": true,
                        "sdr": { "sdr_white_nits": 280.0 },
                        "hdr": { "exposure_ev": 0.5 }
                    }
                })),
            },
            ControlRequest::Hdr {
                command: HdrCommand::WindowGet { window_id: Some(8) },
            } => ControlResponse::Ok {
                message: None,
                data: Some(serde_json::json!({
                    "output_name": "DP-1",
                    "output_config": { "name": "DP-1" }
                })),
            },
            _ => ControlResponse::Err {
                message: "unexpected".to_owned(),
            },
        });

        let got = hdr_window_get(&host, Some(7)).expect("parse snapshot resolved_window");
        assert_eq!(got.matched_rule_id.as_deref(), Some("win:7"));
        assert!((got.sdr.sdr_white_nits - 280.0).abs() < 1e-3);
        assert!((got.hdr.exposure_ev - 0.5).abs() < 1e-3);
        assert!((got.effective_peak_nits - 950.0).abs() < 1e-3);
        assert!(got.ab_compare_bypass);

        let err = hdr_window_get(&host, Some(8))
            .expect_err("snapshot missing resolved_window must not silently default");
        assert!(err.contains("resolved_window"), "unexpected err: {err}");
    }

    #[test]
    fn parse_status_outputs_matches_serial_first_and_offline_load_sanitizes() {
        let (tmp, host, _seen) = spawn_mock_compositor(|req| match req {
            ControlRequest::Hdr {
                command: HdrCommand::Status,
            } => ControlResponse::Ok {
                message: None,
                data: Some(serde_json::json!({
                    "output_configs": [
                        { "name": "DP-1", "serial": "OLED-1", "peak_luminance_nits": 1200.0 },
                        { "name": "DP-1", "serial": "IPS-2", "peak_luminance_nits": 400.0 }
                    ],
                    "outputs": [
                        { "name": "DP-5", "serial": "OLED-1", "hdr_capable": true }
                    ]
                })),
            },
            _ => ControlResponse::Err {
                message: "unexpected".to_owned(),
            },
        });
        let snap = load_hdr_settings(&host);
        let dp5 = snap
            .outputs
            .get("DP-5")
            .expect("matched by serial onto DP-5");
        assert_eq!(dp5.peak_luminance_nits, ClearableF32::Value(1200.0));
        assert!(!snap.outputs.contains_key("DP-1"));

        let hdr_path = tmp.path().join("hdr.toml");
        std::fs::write(
            &hdr_path,
            "[defaults.sdr]\nsdr_white_nits = 99999.0\n[defaults.hdr]\nexposure_ev = nan\n",
        )
        .expect("write raw hdr.toml");
        let mut offline = HdrSettingsSnapshot::default();
        load_offline_hdr_toml(&host, &mut offline);
        assert!(offline.defaults.sdr.sdr_white_nits <= 1000.0);
        assert!(offline.defaults.hdr.exposure_ev.is_finite());
        assert_eq!(offline.defaults.hdr.exposure_ev, 0.0);
    }
}
