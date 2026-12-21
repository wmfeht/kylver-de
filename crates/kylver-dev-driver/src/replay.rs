// SPDX-License-Identifier: MIT

use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use crate::desktop::Desktop;
use crate::scenario::{Predicate, Run, Step};

struct Replay {
    desktop: Desktop,
    devices: HashMap<String, u32>,
    trace: Vec<Value>,
}

impl Replay {
    fn matches(&self, predicate: &Predicate) -> Result<bool> {
        match predicate {
            Predicate::Visible { visible } => Ok(self.desktop.find(visible)?.is_some()),
            Predicate::Device { device } => {
                let id = self
                    .devices
                    .get(&device.target)
                    .context("missing binding")?;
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
                self.devices
                    .insert(alias.clone(), self.desktop.default_output()?.id);
            }
            Step::Click { click } => {
                let el = self.desktop.find(click)?.context("control not found")?;
                self.desktop.click(&el)?;
            }
            Step::Activate { activate } => {
                let id = self
                    .devices
                    .get(&activate.target)
                    .context("missing binding")?;
                self.desktop.set_muted(*id, activate.value)?;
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

    fn failure(&self, dir: &Path, run: &Run, line: usize, reason: &str) -> Result<()> {
        std::fs::create_dir_all(dir)?;
        let bundle = json!({
            "scenario":run.scenario, "fixture":run.fixture.as_str(),"variant":run.variant,
            "line":line, "reason":reason,"trace":self.trace,"aliases":self.devices,
            "actual":self.desktop.observation()
        });
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        serde_json::to_writer_pretty(&mut file, &bundle)?;
        file.persist(dir.join("failure.json"))?;
        let mut image = tempfile::NamedTempFile::new_in(dir)?;
        self.desktop
            .pixels()?
            .write_to(&mut image, image::ImageFormat::Png)?;
        image.persist(dir.join("surface.png"))?;
        Ok(())
    }
}

pub fn execute(run: &Run) -> Result<()> {
    execute_in(run, Path::new("target/scenario-failures"))
}

fn execute_in(run: &Run, root: &Path) -> Result<()> {
    let mut replay = Replay {
        desktop: Desktop::new(run.fixture, &run.variant)?,
        devices: HashMap::new(),
        trace: Vec::new(),
    };
    let mut failures = Vec::new();
    for (index, step) in run.steps.iter().enumerate() {
        let line = index + 2;
        let result = replay.run(step);
        replay.trace.push(json!({"line":line,"command":step,"at_ms":replay.desktop.now_ms,"recipient":replay.desktop.recipient,"ok":result.is_ok()}));
        if let Err(error) = result {
            let reason = format!("{}:{line} {error:#}", run.name());
            let dir = root.join(run.name());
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
        assert!(bundle.join("surface.png").is_file());
    }
}
