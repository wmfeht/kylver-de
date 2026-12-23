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

use super::valid_id;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Header {
    version: u32,
    scenario: String,
    host: String,
    backend: String,
    #[serde(default = "default_variants")]
    variants: Vec<Variant>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Variant {
    id: String,
    #[serde(default = "default_clients")]
    clients: u8,
    #[serde(default = "default_timing")]
    timing: Timing,
}

fn default_clients() -> u8 {
    2
}

fn default_timing() -> Timing {
    Timing::Virtual
}

fn default_variants() -> Vec<Variant> {
    vec![Variant {
        id: "default".into(),
        clients: default_clients(),
        timing: default_timing(),
    }]
}

#[derive(Debug)]
pub struct Run {
    pub scenario: String,
    pub id: String,
    pub clients: u8,
    pub timing: Timing,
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
    },
    Desktop {
        desktop: DesktopAction,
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
#[serde(deny_unknown_fields)]
pub struct Fault {
    pub hotplug_output: bool,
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
    TiledNonoverlap(bool),
    Settled(bool),
}

impl Header {
    fn validate(&self) -> Result<u8> {
        ensure!(
            self.version == VERSION && self.host == "isolated" && self.backend == "headless",
            "expected isolated headless scenario version 1"
        );
        ensure!(valid_id(&self.scenario), "invalid scenario id");
        ensure!(
            (1..=64).contains(&self.variants.len()),
            "expected 1 to 64 variants"
        );
        let mut seen = HashSet::new();
        let mut smallest = 4;
        for variant in &self.variants {
            ensure!(
                valid_id(&variant.id) && seen.insert(&variant.id),
                "invalid or duplicate variant"
            );
            ensure!(
                (2..=4).contains(&variant.clients),
                "expected 2 to 4 clients"
            );
            ensure!(
                variant.timing != Timing::Hybrid,
                "hybrid timing requires an application"
            );
            smallest = smallest.min(variant.clients);
        }
        Ok(smallest)
    }
}

// Serde also accepts positional arrays for structs and null for optional fields.
fn named_fields(value: &Value) -> bool {
    match value {
        Value::Null | Value::Array(_) => false,
        Value::Object(map) => map.iter().all(|(key, field)| match key.as_str() {
            "variants" => field
                .as_array()
                .is_some_and(|list| list.iter().all(named_fields)),
            "bounds_logical" => field
                .as_array()
                .is_some_and(|v| v.iter().all(Value::is_i64)),
            "visible" => field
                .as_array()
                .is_some_and(|list| list.iter().all(Value::is_string)),
            "action" | "timing" => field.is_string(),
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
    // Deserialize from the original line so duplicate fields remain visible.
    Ok(serde_json::from_str(line)?)
}

pub fn parse(text: &str) -> Result<Vec<Run>> {
    ensure!(text.len() <= 1 << 20, "scenario exceeds 1 MiB");
    let mut lines = text.lines();
    let header: Header = decode(lines.next().context("missing header")?).context("line 1")?;
    let clients = header.validate().context("line 1")?;
    let virtual_only = header
        .variants
        .iter()
        .all(|variant| variant.timing == Timing::Virtual);
    let mut validation = validate::Preflight::default();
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
            id: variant.id,
            clients: variant.clients,
            timing: variant.timing,
            steps: steps.clone(),
        })
        .collect())
}
