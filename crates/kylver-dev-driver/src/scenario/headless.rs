// SPDX-License-Identifier: MIT

#[cfg(test)]
mod tests;
mod validate;

use std::collections::HashSet;
use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use kylver_protocol::automation::{MAX_REQUEST_BYTES, Timing, VERSION, command::DesktopAction};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{Snap, valid_id};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Backend {
    #[default]
    Headless,
    Nested,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct OutputSpec {
    pub size: [u32; 2],
    #[serde(default = "default_scale_120")]
    pub scale_120: u32,
    #[serde(default)]
    pub transform: u8,
}

fn default_scale_120() -> u32 {
    120
}

impl OutputSpec {
    pub fn is_default_headless(&self) -> bool {
        self.size == [1440, 900] && self.scale_120 == 120 && self.transform == 0
    }

    fn validate(&self) -> Result<()> {
        let [w, h] = self.size;
        ensure!(
            (1..=8192).contains(&w) && (1..=8192).contains(&h),
            "invalid output logical size"
        );
        ensure!((60..=480).contains(&self.scale_120), "invalid output scale");
        ensure!(self.transform <= 3, "invalid output transform");
        let max_px = 8192_u64 * 120;
        ensure!(
            u64::from(w) * u64::from(self.scale_120) <= max_px
                && u64::from(h) * u64::from(self.scale_120) <= max_px,
            "output scaled dimensions exceed limits"
        );
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Header {
    version: u32,
    scenario: String,
    host: String,
    backend: Backend,
    #[serde(default = "default_variants")]
    variants: Vec<Variant>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Variant {
    id: String,
    #[serde(default = "default_clients")]
    clients: u8,
    #[serde(default)]
    timing: Option<Timing>,
    #[serde(default)]
    outputs: Option<Vec<OutputSpec>>,
}

fn default_clients() -> u8 {
    2
}

fn default_variants() -> Vec<Variant> {
    vec![Variant {
        id: "default".into(),
        clients: default_clients(),
        timing: None,
        outputs: None,
    }]
}

#[derive(Debug)]
pub struct Run {
    pub scenario: String,
    pub backend: Backend,
    pub id: String,
    pub clients: u8,
    pub timing: Timing,
    pub outputs: Option<Vec<OutputSpec>>,
    pub steps: Arc<[Step]>,
}

impl Run {
    pub fn name(&self) -> String {
        format!("{}/{}", self.scenario, self.id)
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields, untagged)]
pub enum Step {
    Remember {
        remember: Selector,
        #[serde(rename = "as")]
        alias: String,
    },
    Window {
        window: Window,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expect_error: Option<String>,
    },
    Desktop {
        desktop: DesktopAction,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expect_error: Option<String>,
    },
    Fault {
        fault: Fault,
    },
    Settle {
        settle: Settle,
    },
    Expect {
        expect: Predicate,
        message: String,
    },
    Snap {
        snap: Box<Snap>,
        #[serde(rename = "as", default, skip_serializing_if = "Option::is_none")]
        alias: Option<String>,
    },
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
pub enum Selector {
    Window { app_id: String },
    Output(usize),
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Window {
    #[serde(rename = "ref")]
    pub target: String,
    #[serde(flatten)]
    pub action: WindowAction,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "action", deny_unknown_fields, rename_all = "snake_case")]
pub enum WindowAction {
    Focus {},
    ToggleFloat {},
    Close {},
    Stash {},
    Unstash {},
    MoveWorkspace { workspace: u32 },
    MoveOutput { output: String },
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum Fault {
    Hotplug { hotplug_output: bool },
    SetModal { set_modal: String, parent: String },
    SetLocked { set_locked: bool },
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WindowCheck {
    #[serde(rename = "ref")]
    pub target: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub focused: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub floating: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stashed: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub absent: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bounds_match: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decoration_insets: Option<[i32; 4]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_bounds_logical: Option<[i32; 4]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_insets_consistent: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hit_target_in_content: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub modal_parent: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct OutputCheck {
    #[serde(rename = "ref")]
    pub target: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub layout: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub absent: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scale_120: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transform: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bounds_logical: Option<[i32; 4]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exclusive_zones: Option<[i32; 4]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usable_bounds_logical: Option<[i32; 4]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usable_insets_consistent: Option<bool>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Settle {
    pub timeout_ms: u64,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
pub enum Predicate {
    Window(WindowCheck),
    Output(OutputCheck),
    Overview {
        active: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        filter: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        visible: Option<Vec<String>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        selected: Option<String>,
    },
    BlockingModal {
        active: bool,
        #[serde(rename = "ref", skip_serializing_if = "Option::is_none")]
        target: Option<String>,
    },
    TiledNonoverlap(bool),
    Settled(bool),
}

fn validate_outputs(outputs: Option<&[OutputSpec]>) -> Result<usize> {
    let Some(outputs) = outputs else {
        return Ok(1);
    };
    ensure!((1..=4).contains(&outputs.len()), "expected 1 to 4 outputs");
    for spec in outputs {
        spec.validate()?;
    }
    Ok(outputs.len())
}

fn default_timing_for(backend: Backend) -> Timing {
    match backend {
        Backend::Headless => Timing::Virtual,
        Backend::Nested => Timing::Realtime,
    }
}

fn validate_timing(backend: Backend, timing: Timing) -> Result<()> {
    ensure!(
        timing != Timing::Hybrid,
        "hybrid timing requires an application"
    );
    if backend == Backend::Nested {
        ensure!(
            timing != Timing::Virtual,
            "nested backend does not support virtual timing"
        );
    }
    Ok(())
}

impl Header {
    fn validate(&self) -> Result<(u8, usize)> {
        ensure!(
            self.version == VERSION && self.host == "isolated",
            "expected isolated scenario version 1"
        );
        ensure!(valid_id(&self.scenario), "invalid scenario id");
        ensure!(
            (1..=64).contains(&self.variants.len()),
            "expected 1 to 64 variants"
        );
        let mut seen = HashSet::new();
        let mut smallest = 4;
        let mut min_outputs = 4;
        for variant in &self.variants {
            ensure!(
                valid_id(&variant.id) && seen.insert(&variant.id),
                "invalid or duplicate variant"
            );
            ensure!(
                (2..=4).contains(&variant.clients),
                "expected 2 to 4 clients"
            );
            let timing = variant
                .timing
                .unwrap_or_else(|| default_timing_for(self.backend));
            validate_timing(self.backend, timing)?;
            let count = validate_outputs(variant.outputs.as_deref())?;
            smallest = smallest.min(variant.clients);
            min_outputs = min_outputs.min(count);
        }
        Ok((smallest, min_outputs))
    }
}

// Serde also accepts positional arrays for structs and null for optional fields.
fn named_fields(value: &Value) -> bool {
    match value {
        Value::Null | Value::Array(_) => false,
        Value::Object(map) => map.iter().all(|(key, field)| match key.as_str() {
            "variants" | "outputs" => field
                .as_array()
                .is_some_and(|list| list.iter().all(named_fields)),
            "bounds_logical"
            | "decoration_insets"
            | "content_bounds_logical"
            | "exclusive_zones"
            | "usable_bounds_logical" => field
                .as_array()
                .is_some_and(|v| v.iter().all(Value::is_i64)),
            "size" => field
                .as_array()
                .is_some_and(|v| v.len() == 2 && v.iter().all(Value::is_u64)),
            "visible" => field
                .as_array()
                .is_some_and(|list| list.iter().all(Value::is_string)),
            "action" | "timing" | "backend" => field.is_string(),
            "snap" => field.is_object(),
            _ => named_fields(field),
        }),
        _ => true,
    }
}

fn decode<T: serde::de::DeserializeOwned>(line: &str) -> Result<T> {
    ensure!(line.len() <= MAX_REQUEST_BYTES, "line too long");
    let value: Value = serde_json::from_str(line)?;
    ensure!(
        value.is_object() && named_fields(&value),
        "expected named fields"
    );
    super::reject_null_snap_value(&value)?;
    // Deserialize from the original line so duplicate fields remain visible.
    Ok(serde_json::from_str(line)?)
}

pub fn parse(text: &str) -> Result<Vec<Run>> {
    ensure!(text.len() <= 1 << 20, "scenario exceeds 1 MiB");
    let mut lines = text.lines();
    let header: Header = decode(lines.next().context("missing header")?).context("line 1")?;
    let (clients, min_outputs) = header.validate().context("line 1")?;
    let backend = header.backend;
    let default_timing = default_timing_for(backend);
    let virtual_only = header
        .variants
        .iter()
        .all(|variant| variant.timing.unwrap_or(default_timing) == Timing::Virtual);
    let custom_outputs = header
        .variants
        .iter()
        .any(|variant| variant.outputs.as_ref().is_some_and(|o| o.len() > 1));
    let mut validation = validate::Preflight::new(backend, min_outputs, custom_outputs);
    let mut steps = Vec::new();
    for (index, line) in lines.enumerate() {
        let context = || format!("{}:{}", header.scenario, index + 2);
        ensure!(index < 4096, "{} exceeds scenario limits", context());
        let step = decode(line).with_context(context)?;
        validation
            .step(&step, clients, virtual_only)
            .with_context(context)?;
        steps.push(step);
    }
    ensure!(!steps.is_empty(), "missing commands");
    let steps: Arc<[Step]> = steps.into();
    Ok(header
        .variants
        .into_iter()
        .map(|variant| Run {
            scenario: header.scenario.clone(),
            backend,
            id: variant.id,
            clients: variant.clients,
            timing: variant.timing.unwrap_or(default_timing),
            outputs: variant.outputs,
            steps: steps.clone(),
        })
        .collect())
}
