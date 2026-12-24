// SPDX-License-Identifier: MIT

mod failure;
mod inline;
mod trace;

pub(crate) use inline::execute as execute_inline;

use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context, Result, ensure};
use kylver_protocol::automation::Operation as Op;
use serde_json::{Value, json};

use crate::desktop::Desktop;
use crate::scenario::snap::{self, SavedCapture, Snap, SnapContext};
use crate::scenario::{
    ControlTarget, FocusCheck, LauncherCheck, Predicate, RememberTarget, Run, Selector,
    SettingsCheck, Step, Variant,
};
use crate::session::Session;
use crate::session::images::Failure as ImageFailure;

struct Replay {
    session: Session,
    variant: Variant,
    devices: HashMap<String, u32>,
    controls: HashMap<String, Selector>,
    captures: HashMap<String, SavedCapture>,
    last_snap_failure: Option<failure::SnapFailure>,
    trace: Vec<Value>,
    evidence: trace::Evidence,
}

impl Replay {
    fn new(run: &Run) -> Result<Self> {
        let desktop = Desktop::new(run.fixture, &run.variant)?;
        let evidence = trace::Evidence::new(run, &desktop);
        Ok(Self {
            session: Session::for_replay(desktop),
            variant: run.variant.clone(),
            devices: HashMap::new(),
            controls: HashMap::new(),
            captures: HashMap::new(),
            last_snap_failure: None,
            trace: Vec::new(),
            evidence,
        })
    }

    fn desktop(&self) -> &Desktop {
        &self.session.desktop
    }

    fn desktop_mut(&mut self) -> &mut Desktop {
        &mut self.session.desktop
    }

    fn resolve_target(&self, target: &ControlTarget) -> Result<Selector> {
        match target {
            ControlTarget::Selector(selector) => Ok(selector.clone()),
            ControlTarget::Ref { target } => self
                .controls
                .get(target)
                .cloned()
                .with_context(|| format!("missing control binding `{target}`")),
            ControlTarget::Mark { .. } => anyhow::bail!("mark target cannot resolve to selector"),
        }
    }

    fn resolve_element(&self, target: &ControlTarget) -> Result<rune::ElementInfo> {
        match target {
            ControlTarget::Mark { capture, mark } => {
                let saved = self
                    .captures
                    .get(capture)
                    .with_context(|| format!("missing capture binding `{capture}`"))?;
                self.session
                    .resolve_mark_element(&saved.id, *mark)
                    .map_err(|code| anyhow::anyhow!("mark resolution refused ({code:?})"))
            }
            other => {
                let selector = self.resolve_target(other)?;
                self.desktop().find(&selector)?.context("control not found")
            }
        }
    }

    fn record(&mut self, line: usize, step: &Step) -> Result<()> {
        self.last_snap_failure = None;
        self.evidence.begin(&self.session.desktop);
        let result = self.run(step);
        let entry = self
            .evidence
            .record(&self.session.desktop, line, step, result.is_ok());
        self.trace.push(entry);
        result
    }

    fn matches_focus(&self, check: &FocusCheck) -> bool {
        check
            .key
            .as_deref()
            .is_none_or(|key| self.desktop().focus_key() == Some(key))
            && check
                .window_focused
                .is_none_or(|expected| self.desktop().window_focused() == expected)
            && check
                .exclusive
                .is_none_or(|expected| self.desktop().keyboard_exclusive() == expected)
    }

    fn matches_launcher(&self, check: &LauncherCheck) -> Result<bool> {
        let state = self.desktop().launcher_snapshot()?;
        Ok(self.launcher_layout_matches(check, &state)
            && self.launcher_selection_matches(check, &state)
            && self.launcher_geometry_matches(check, &state))
    }

    fn launcher_geometry_matches(
        &self,
        check: &LauncherCheck,
        state: &crate::views::launcher::LauncherSnapshot,
    ) -> bool {
        check
            .decoration_insets_consistent
            .is_none_or(|expected| state.decoration_insets_consistent == Some(expected))
            && check
                .exclusive_zones_consistent
                .is_none_or(|expected| state.exclusive_zones_consistent == Some(expected))
            && check
                .hit_targets_valid
                .is_none_or(|expected| state.hit_targets_valid == expected)
    }

    fn launcher_layout_matches(
        &self,
        check: &LauncherCheck,
        state: &crate::views::launcher::LauncherSnapshot,
    ) -> bool {
        check.pins.is_none_or(|p| state.pins == p)
            && check.rows.is_none_or(|r| state.rows == r)
            && check
                .selected_index
                .is_none_or(|i| state.selected_index == i)
            && check
                .selected_window
                .is_none_or(|w| state.selected_window == Some(w))
            && check
                .removed_window
                .is_none_or(|w| state.removed_window == Some(w))
    }

    fn launcher_selection_matches(
        &self,
        check: &LauncherCheck,
        state: &crate::views::launcher::LauncherSnapshot,
    ) -> bool {
        check
            .focused_window
            .is_none_or(|w| state.focused_windows == [w])
            && check
                .selection_preserved
                .is_none_or(|v| state.selection_preserved == v)
            && check
                .focus_emitted_selected
                .is_none_or(|v| state.focus_emitted_selected == v)
            && check
                .removed_not_focused
                .is_none_or(|v| state.removed_not_focused == v)
    }

    fn matches_settings(&self, check: &SettingsCheck) -> Result<bool> {
        let state = self.desktop().settings_snapshot()?;
        Ok(check
            .display
            .as_deref()
            .is_none_or(|d| state.display.as_deref() == Some(d))
            && check.hdr.is_none_or(|h| state.hdr == Some(h))
            && check.pending.is_none_or(|p| state.pending == p)
            && check
                .hardware_writes
                .is_none_or(|w| state.hardware_writes == w))
    }

    fn matches(&mut self, predicate: &Predicate) -> Result<bool> {
        match predicate {
            Predicate::Visible { visible } => match visible {
                ControlTarget::Mark { .. } => {
                    let el = self.resolve_element(visible)?;
                    self.evidence.control(&self.session.desktop, &el);
                    Ok(true)
                }
                _ => {
                    let selector = self.resolve_target(visible)?;
                    let found = self.desktop().find(&selector)?;
                    if let Some(el) = &found {
                        self.evidence.control(&self.session.desktop, el);
                    }
                    Ok(found.is_some())
                }
            },
            Predicate::Device { device } => {
                let id = self
                    .devices
                    .get(&device.target)
                    .context("missing binding")?;
                self.evidence.device(*id);
                let actual = self.desktop().device(*id)?;
                Ok(device.muted.is_none_or(|v| v == actual.muted)
                    && device
                        .volume_pct
                        .is_none_or(|v| v == u32::from(actual.volume_pct)))
            }
            Predicate::Focus { focus } => Ok(self.matches_focus(focus)),
            Predicate::Launcher { launcher } => self.matches_launcher(launcher),
            Predicate::Settings { settings } => self.matches_settings(settings),
        }
    }

    fn remember(&mut self, remember: &RememberTarget, alias: &str) -> Result<()> {
        match remember {
            RememberTarget::Device { .. } => {
                let id = self.desktop().default_output()?.id;
                self.evidence.device(id);
                self.devices.insert(alias.to_owned(), id);
            }
            RememberTarget::Control { control } => {
                let el = self.desktop().find(control)?.context("control not found")?;
                self.evidence.control(&self.session.desktop, &el);
                self.controls.insert(alias.to_owned(), control.clone());
            }
        }
        Ok(())
    }

    fn snap_request(&self, snap: &Snap) -> Result<(Op, Value)> {
        let mut args = json!({"delivery": "handle"});
        let op = if let Some(parent) = &snap.parent {
            let saved = self
                .captures
                .get(parent)
                .with_context(|| format!("missing parent capture `{parent}`"))?;
            args["capture"] = json!(saved.id);
            Op::UiZoom
        } else {
            if let Some(surface) = &snap.surface {
                args["surface"] = json!(surface);
            }
            if let Some(width) = snap.max_width_px {
                args["max_width_px"] = json!(width);
            }
            Op::UiScreenshot
        };
        if let Some(region) = snap.region_px {
            args["region_px"] = json!(region);
        }
        if let Some(annotate) = &snap.annotate {
            args["annotate"] = serde_json::to_value(annotate)?;
        }
        Ok((op, args))
    }

    fn capture_snap(
        &mut self,
        snap: &Snap,
    ) -> Result<(String, Value, image::RgbaImage, snap::CaptureMeta)> {
        let (op, args) = self.snap_request(snap)?;
        let response = self.session.image(op, args).map_err(|err| match err {
            ImageFailure::Code(code) => anyhow::anyhow!("{op:?} refused ({code:?})"),
            ImageFailure::Size { bytes, limit } => {
                anyhow::anyhow!("{op:?} image too large ({bytes} > {limit})")
            }
        })?;
        let capture_id = response["capture"]
            .as_str()
            .context("missing capture id")?
            .to_owned();
        let handle = response["image"]["handle"]
            .as_str()
            .context("missing image handle")?;
        let png = self
            .session
            .images
            .png_bytes(handle)
            .context("missing captured PNG bytes")?;
        let image = image::load_from_memory(png)
            .context("invalid captured PNG")?
            .to_rgba8();
        let scale_120 = response["scale_120"]
            .as_u64()
            .context("missing scale_120")? as u32;
        let meta = self
            .session
            .images
            .capture_meta(&capture_id, scale_120)
            .context("missing capture metadata")?;
        Ok((capture_id, response, image, meta))
    }

    fn run_snap(&mut self, snap: &Snap, alias: Option<&str>) -> Result<()> {
        let (capture_id, response, image, meta) = self.capture_snap(snap)?;
        let mark_count = response["control_map"]["marks"].as_array().map(Vec::len);
        self.evidence.snap(json!({
            "capture": capture_id,
            "size_px": [image.width(), image.height()],
            "scale_120": meta.scale_120,
            "transform": response["transform"],
            "marks": mark_count,
        }));
        if let Some(expect) = &snap.expect {
            let elements = self.desktop().elements();
            let ctx = SnapContext {
                response: &response,
                image: &image,
                meta: &meta,
                variant: &self.variant,
                elements: &elements,
                previous: &self.captures,
            };
            let outcome = snap::check_snap(expect, &ctx);
            if !outcome.errors.is_empty() {
                let prefix = expect.message.as_deref().unwrap_or("snap assertion failed");
                let summary = format!("{prefix}: {}", outcome.errors.join("; "));
                self.last_snap_failure = Some(failure::SnapFailure {
                    image,
                    failed_mark_bounds_px: outcome.failed_mark_bounds_px,
                    response,
                    errors: outcome.errors,
                });
                anyhow::bail!("{summary}");
            }
        }
        if let Some(name) = alias {
            self.captures.insert(
                name.to_owned(),
                SavedCapture {
                    id: capture_id,
                    image,
                },
            );
        }
        Ok(())
    }

    fn run(&mut self, step: &Step) -> Result<()> {
        match step {
            Step::Remember { remember, alias } => self.remember(remember, alias)?,
            Step::Click { click } => {
                let el = self.resolve_element(click)?;
                self.evidence.control(&self.session.desktop, &el);
                self.desktop_mut().click(&el)?;
                self.desktop_mut().finish_reply()?;
                self.session.revision += 1;
            }
            Step::Hover { hover } => {
                let selector = self.resolve_target(&hover.target)?;
                self.desktop_mut()
                    .hover_offset(&selector, hover.offset.unwrap_or([0., 0.]))?;
                self.session.revision += 1;
            }
            Step::Reveal { reveal } => {
                let selector = self.resolve_target(reveal)?;
                self.desktop_mut().reveal(&selector)?;
                self.session.revision += 1;
            }
            Step::Key { key } => {
                self.desktop_mut().send_key(key)?;
                self.session.revision += 1;
            }
            Step::Activate { activate } => {
                let id = *self
                    .devices
                    .get(&activate.target)
                    .context("missing binding")?;
                self.evidence.device(id);
                let status = self.desktop_mut().set_muted(id, activate.value)?;
                self.desktop_mut().recipient = Some(format!("device:{id}"));
                self.evidence.activation(id, activate.value, status);
                self.desktop_mut().finish_reply()?;
                self.session.revision += 1;
            }
            Step::Fault { fault } => {
                self.desktop_mut().fault(fault)?;
                self.session.revision += 1;
            }
            Step::Tick { tick } => {
                self.desktop_mut().advance(tick.ms)?;
                self.session.revision += 1;
            }
            Step::Expect { expect, message } => ensure!(self.matches(expect)?, "{message}"),
            Step::Wait {
                wait,
                timeout_ms,
                message,
            } => {
                let end = self.desktop().now_ms + timeout_ms;
                while !self.matches(wait)? {
                    ensure!(self.desktop().now_ms < end, "{message}");
                    let delta = (end - self.desktop().now_ms).min(32);
                    self.desktop_mut().advance(delta)?;
                    self.session.revision += 1;
                }
            }
            Step::Snap { snap, alias } => self.run_snap(snap, alias.as_deref())?,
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
            let ctx = failure::FailureContext {
                run,
                line,
                reason: &reason,
            };
            if let Err(bundle) = replay.failure(&dir, &ctx) {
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
