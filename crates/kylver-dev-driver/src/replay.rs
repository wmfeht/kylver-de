// SPDX-License-Identifier: MIT

mod failure;
mod inline;
mod trace;

pub(crate) use inline::execute as execute_inline;

use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context, Result, ensure};
use serde_json::Value;

use crate::desktop::Desktop;
use crate::scenario::{Predicate, Run, Step};

struct Replay {
    desktop: Desktop,
    devices: HashMap<String, u32>,
    trace: Vec<Value>,
    evidence: trace::Evidence,
}

impl Replay {
    fn new(run: &Run) -> Result<Self> {
        let desktop = Desktop::new(run.fixture, &run.variant)?;
        Ok(Self {
            evidence: trace::Evidence::new(run, &desktop),
            desktop,
            devices: HashMap::new(),
            trace: Vec::new(),
        })
    }

    fn record(&mut self, line: usize, step: &Step) -> Result<()> {
        self.evidence.begin(&self.desktop);
        let result = self.run(step);
        let entry = self
            .evidence
            .record(&self.desktop, line, step, result.is_ok());
        self.trace.push(entry);
        result
    }

    fn matches(&mut self, predicate: &Predicate) -> Result<bool> {
        match predicate {
            Predicate::Visible { visible } => {
                let found = self.desktop.find(visible)?;
                if let Some(el) = &found {
                    self.evidence.control(&self.desktop, el);
                }
                Ok(found.is_some())
            }
            Predicate::Device { device } => {
                let id = self
                    .devices
                    .get(&device.target)
                    .context("missing binding")?;
                self.evidence.device(*id);
                let actual = self.desktop.device(*id)?;
                Ok(device.muted.is_none_or(|v| v == actual.muted)
                    && device
                        .volume_pct
                        .is_none_or(|v| v == u32::from(actual.volume_pct)))
            }
        }
    }

    fn run(&mut self, step: &Step) -> Result<()> {
        match step {
            Step::Remember { alias, .. } => {
                let id = self.desktop.default_output()?.id;
                self.evidence.device(id);
                self.devices.insert(alias.clone(), id);
            }
            Step::Click { click } => {
                let el = self.desktop.find(click)?.context("control not found")?;
                self.evidence.control(&self.desktop, &el);
                self.desktop.click(&el)?;
                self.desktop.finish_reply()?;
            }
            Step::Activate { activate } => {
                let id = self
                    .devices
                    .get(&activate.target)
                    .context("missing binding")?;
                self.evidence.device(*id);
                let status = self.desktop.set_muted(*id, activate.value)?;
                self.desktop.recipient = Some(format!("device:{id}"));
                self.evidence.activation(*id, activate.value, status);
                self.desktop.finish_reply()?;
            }
            Step::Fault { fault } => self.desktop.fault(fault)?,
            Step::Tick { tick } => self.desktop.advance(tick.ms)?,
            Step::Expect { expect, message } => ensure!(self.matches(expect)?, "{message}"),
            Step::Wait {
                wait,
                timeout_ms,
                message,
            } => {
                let end = self.desktop.now_ms + timeout_ms;
                while !self.matches(wait)? {
                    ensure!(self.desktop.now_ms < end, "{message}");
                    self.desktop.advance((end - self.desktop.now_ms).min(32))?;
                }
            }
        }
        Ok(())
    }
}

pub fn execute(run: &Run) -> Result<()> {
    execute_in(run, Path::new("target/scenario-failures"))
}

fn execute_in(run: &Run, root: &Path) -> Result<()> {
    let mut replay = Replay::new(run)?;
    let mut failures = Vec::new();
    for (index, step) in run.steps.iter().enumerate() {
        let line = index + 2;
        if let Err(error) = replay.record(line, step) {
            let reason = format!("{}:{line} {error:#}", run.name());
            let mut dir = root.join(run.name());
            if !failures.is_empty() {
                dir.push(format!("line-{line}"));
            }
            if let Err(bundle) = replay.failure(&dir, run, line, &reason) {
                anyhow::bail!("{reason} (failure bundle: {bundle:#})");
            }
            failures.push(reason);
            if !matches!(step, Step::Expect { .. }) {
                break;
            }
        }
    }
    ensure!(failures.is_empty(), "{}", failures.join("\n"));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offline_audio_scenarios_require_device_state() {
        let file = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/scenarios/audio/mute-preserves-volume.jsonl");
        let dir = tempfile::tempdir().expect("private bundles");
        for run in crate::scenario::load(std::slice::from_ref(&file), None).expect("fixture") {
            execute_in(&run, dir.path()).expect("production pointer path");
        }
        let audio = std::fs::read_to_string(file).expect("fixture");
        let suppressed = audio.replace(
            "{\"click\":{\"role\"",
            "{\"fault\":\"suppress_service_update\"}\n{\"click\":{\"role\"",
        );
        let path = dir.path().join("suppressed.jsonl");
        std::fs::write(&path, suppressed).expect("write fault");
        let runs =
            crate::scenario::load(&[path], Some("mute-preserves-volume/compact")).expect("fault");
        let error = execute_in(&runs[0], dir.path()).expect_err("suppressed device");
        assert!(
            error.to_string().contains(":8 the original speakers"),
            "{error}"
        );
        let bundle = dir.path().join(runs[0].name());
        assert!(bundle.join("failure.json").is_file());
        let report: Value =
            serde_json::from_slice(&std::fs::read(bundle.join("failure.json")).expect("failure"))
                .expect("report");
        assert_eq!(report["expected"]["device"]["muted"], true);
        assert_eq!(report["actual"]["devices"][0]["muted"], false);
        assert_eq!(
            report["last_recipient"],
            "luau:kylver.audio:audio_hero_mute_btn"
        );
        let crop = image::open(bundle.join("crop.png"))
            .expect("crop")
            .to_rgba8();
        let frame = image::open(bundle.join("surface.png"))
            .expect("surface")
            .to_rgba8();
        let [x, y, w, h] =
            serde_json::from_value::<[u32; 4]>(report["crop_px"].clone()).expect("crop geometry");
        assert!(w < frame.width() && h < frame.height());
        assert_eq!(
            crop,
            image::imageops::crop_imm(&frame, x, y, w, h).to_image()
        );
    }

    #[test]
    fn missing_microphone_label_crops_the_panel_after_a_speaker_click() {
        let dir = tempfile::tempdir().expect("private bundles");
        let source = r#"{"version":1,"scenario":"microphone","host":"offline","fixture":"rich"}
{"click":{"key":"luau-bar:kylver.audio:audio_bar_btn","within":{"surface":"bar"}}}
{"click":{"role":"button","name":"Mute default output","within":{"surface":"audio"}}}
{"expect":{"visible":{"role":"button","name":"Unmute microphone","within":{"surface":"audio"}}},"message":"microphone label"}"#;
        let runs = crate::scenario::parse(source).expect("scenario");
        let run = &runs[0];
        execute_in(run, dir.path()).expect_err("microphone is still audible");
        let bundle = dir.path().join(run.name());
        let data = std::fs::read(bundle.join("failure.json")).expect("bundle");
        let report: Value = serde_json::from_slice(&data).expect("report");
        assert_eq!(
            report["last_recipient"],
            "luau:kylver.audio:audio_hero_mute_btn"
        );
        let controls = report["actual"]["resolution"]["controls"]
            .as_array()
            .expect("controls");
        let microphone = controls
            .iter()
            .find(|el| el["name"] == "Mute microphone")
            .expect("microphone");
        let [a, b, u, v]: [f64; 4] =
            serde_json::from_value(microphone["bounds"].clone()).expect("microphone bounds");
        let [x, y, w, h]: [f64; 4] =
            serde_json::from_value(report["crop_px"].clone()).expect("crop");
        assert!(x <= a && y <= b && x + w >= a + u && y + h >= b + v);
    }

    #[test]
    fn failed_labels_preserve_each_observed_state_and_image() {
        let dir = tempfile::tempdir().expect("private bundles");
        let file = dir.path().join("labels.jsonl");
        let source = r#"{"version":1,"scenario":"labels","host":"offline","fixture":"rich"}
{"click":{"key":"luau-bar:kylver.audio:audio_bar_btn","within":{"surface":"bar"}}}
{"expect":{"visible":{"role":"button","name":"Wrong label","within":{"surface":"audio"}}},"message":"before mute"}
{"click":{"role":"button","name":"Mute default output","within":{"surface":"audio"}}}
{"expect":{"visible":{"role":"button","name":"Wrong label","within":{"surface":"audio"}}},"message":"after mute"}"#;
        std::fs::write(&file, source).expect("scenario");
        let runs = crate::scenario::load(&[file], None).expect("labels");
        let err = execute_in(&runs[0], dir.path()).expect_err("two failed labels");
        let message = err.to_string();
        assert!(
            message.contains(":3 before mute") && message.contains(":5 after mute"),
            "{message}"
        );
        let root = dir.path().join(runs[0].name());
        check_label(&root, 3, "Mute default output");
        check_label(&root.join("line-5"), 5, "Unmute default output");
    }

    fn check_label(dir: &Path, line: usize, label: &str) {
        let data = std::fs::read(dir.join("failure.json")).expect("bundle");
        let bundle: Value = serde_json::from_slice(&data).expect("json");
        assert_eq!(bundle["line"], line);
        let resolution = &bundle["actual"]["resolution"];
        assert_eq!(resolution["in_scope"], true);
        assert_eq!(resolution["match_count"], 0);
        let controls = resolution["controls"].as_array().expect("controls");
        assert!(controls.len() <= 32);
        assert!(
            controls
                .iter()
                .any(|el| el["role"] == "button" && el["name"] == label),
            "{resolution}"
        );
        assert!(dir.join("surface.png").is_file());
    }
}
