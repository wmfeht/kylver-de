// SPDX-License-Identifier: MIT

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::geometry::Transform;
use super::{Environment, OutcomeStrength};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum TargetRef {
    Bound {
        #[serde(rename = "ref")]
        target: String,
    },
    Mark {
        capture: String,
        mark: std::num::NonZeroU32,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Observation {
    pub desktop: Desktop,
    pub surfaces: Vec<Surface>,
    pub controls: Vec<Control>,
    pub cursor: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Desktop {
    pub session: String,
    pub environment: Environment,
    pub max_outcome_strength: OutcomeStrength,
    pub structural_revision: u64,
    pub active_output: Option<String>,
    pub active_workspace: Option<String>,
    pub active_layout: Option<String>,
    pub settling: bool,
    pub focused_window: Option<String>,
    pub keyboard_owner: Option<InputTarget>,
    pub pointer_target: Option<InputTarget>,
    pub selected_item: Option<String>,
    pub blocking_modal: Option<Modal>,
    pub locked: bool,
    pub granted: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputTarget {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(rename = "ref")]
    pub target: String,
    pub surface: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Modal {
    #[serde(rename = "ref")]
    pub target: Option<String>,
    pub protected: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Surface {
    #[serde(rename = "ref")]
    pub target: String,
    pub owner: Owner,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub panel_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app_id: Option<String>,
    pub instance_gen: u64,
    pub output: Output,
    pub workspace: Option<String>,
    pub bounds_logical: [f64; 4],
    pub desired_bounds_logical: Option<[f64; 4]>,
    pub visual_bounds_logical: Option<[f64; 4]>,
    pub clipped_bounds_logical: [f64; 4],
    pub floating: bool,
    pub fullscreen: bool,
    pub stashed: bool,
    pub tab_group: Option<String>,
    pub stacking_layer: String,
    pub modal_parent: Option<String>,
    pub input_eligible: bool,
    pub protected: bool,
    pub semantic_revision: u64,
    pub frame_id: u64,
    pub renderer: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Owner {
    Shell,
    Settings,
    Client,
    Compositor,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Output {
    #[serde(rename = "ref")]
    pub target: String,
    pub output_epoch: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Control {
    #[serde(rename = "ref")]
    pub target: String,
    pub revision: u64,
    pub role: String,
    pub name: Option<String>,
    pub name_status: NameStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub range: Option<ControlRange>,
    pub states: Vec<ControlState>,
    pub actions: Vec<String>,
    pub scroll_parent: Option<String>,
    pub bounds_logical: [f64; 4],
    pub bounds_px: [u32; 4],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub test_key: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NameStatus {
    Ok,
    Missing,
    IconOnly,
    Redacted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlState {
    Disabled,
    Checked,
    Selected,
    Expanded,
    Focused,
    Offscreen,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ControlRange {
    pub min: f64,
    pub max: f64,
    pub step: f64,
    pub unit: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ControlMap {
    pub capture: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_size_px: Option<[u32; 2]>,
    pub marks: Vec<Mark>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Mark {
    pub mark: std::num::NonZeroU32,
    pub tag_bounds_px: Option<[u32; 4]>,
    #[serde(flatten)]
    pub control: Control,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Image {
    pub capture: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    pub frame_id: u64,
    pub source_semantic_revision: u64,
    pub origin_logical: [f64; 2],
    pub scale_120: u32,
    pub scale: f64,
    pub transform: Transform,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview_scale: Option<f64>,
    pub size_px: [u32; 2],
    pub image: ImageDescriptor,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageDescriptor {
    #[serde(rename = "type")]
    pub mime: String,
    pub bytes: usize,
    #[serde(flatten)]
    pub source: ImageSource,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "delivery", rename_all = "lowercase")]
pub enum ImageSource {
    Handle { handle: String },
    File { path: String, expires_in_s: u64 },
    Inline { encoding: String, data: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ObservationPhase {
    Current,
    After,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioOutput {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phase: Option<ObservationPhase>,
    #[serde(rename = "ref")]
    pub target: String,
    pub revision: u64,
    pub muted: bool,
    pub volume_pct: u16,
    pub actions: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ScopedObservation<T> {
    pub scope: super::command::Scope,
    pub cursor: super::command::Cursor,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<super::command::Cursor>,
    pub items: Vec<T>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub removed: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WaitOutcome<T> {
    pub request_id: String,
    pub status: super::Status,
    #[serde(flatten)]
    pub observation: T,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Outcome<T> {
    pub request_id: String,
    pub status: super::Status,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delivered: Option<bool>,
    #[serde(rename = "ref", skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revision: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub would_act: Option<super::Operation>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completed: Option<Vec<usize>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stopped_before: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub partial_event_count: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observation: Option<T>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observation_error: Option<super::Error>,
}
