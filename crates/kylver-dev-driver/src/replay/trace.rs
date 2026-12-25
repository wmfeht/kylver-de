// SPDX-License-Identifier: MIT

use rune::ElementInfo;
use serde_json::{Value, json};

use super::{Desktop, Run, Step};

#[derive(PartialEq)]
struct State {
    surface: String,
    outputs: Vec<Value>,
    controls: Vec<(String, Option<String>, bool)>,
}

// Lock contention adds a temporary tooltip to the last good label. Keep the raw name on resolved targets.
fn semantic_name(mut name: String) -> String {
    if let Some(label) = name.strip_suffix(" (stale: extension manager busy)") {
        name.truncate(label.len());
    }
    name
}

impl State {
    fn capture(desktop: &Desktop) -> Self {
        Self {
            surface: desktop.surface(),
            outputs: desktop.outputs().into_iter().map(|d| json!({
                "id":d.id, "muted":d.muted, "volume_pct":d.volume_pct, "default":d.is_default
            })).collect(),
            controls: desktop.elements().into_iter()
                .filter_map(|el| Some((el.key?, el.accessible_name.map(semantic_name), el.disabled)))
                .collect(),
        }
    }

    fn changes(&self, next: &Self) -> Value {
        let mut delta = json!({});
        if self.surface != next.surface {
            delta["surface"] = json!([self.surface, next.surface]);
        }
        if self.outputs != next.outputs {
            delta["outputs"] = json!({"before":self.outputs,"after":next.outputs});
        }
        if self.controls != next.controls {
            delta["controls_changed"] = json!(true);
        }
        delta
    }
}

pub(super) struct Evidence {
    config: Value,
    state: State,
    revision: u64,
    start_ms: u64,
    target: Value,
    history: Vec<Value>,
    activation: Option<Value>,
    snap: Option<Value>,
}

impl Evidence {
    pub(super) fn new(run: &Run, desktop: &Desktop) -> Self {
        Self {
            config: json!({
                "fixture":run.fixture.as_str(),"variant":run.variant,
                "theme_preset":desktop.theme_preset()
            }),
            state: State::capture(desktop),
            revision: 1,
            start_ms: desktop.now_ms,
            target: Value::Null,
            history: desktop.effects(),
            activation: None,
            snap: None,
        }
    }

    pub(super) fn begin(&mut self, desktop: &Desktop) {
        self.start_ms = desktop.now_ms;
        self.target = Value::Null;
        self.snap = None;
    }

    pub(super) fn snap(&mut self, summary: Value) {
        self.snap = Some(summary);
    }

    pub(super) fn control(&mut self, desktop: &Desktop, el: &ElementInfo) {
        self.target = json!({
            "surface":desktop.surface(),"key":el.key,"role":el.role,
            "name":el.accessible_name,"bounds_logical":el.visible,
            "revision":self.revision
        });
    }

    pub(super) fn device(&mut self, id: u32) {
        self.target = json!({"device":id,"revision":self.revision});
    }

    pub(super) fn activation(&mut self, id: u32, muted: bool, status: &str) {
        if status != "unchanged" {
            self.activation =
                Some(json!({"kind":"set_muted","device":id,"muted":muted,"status":status}));
        }
    }

    pub(super) fn record(
        &mut self,
        desktop: &Desktop,
        line: usize,
        step: &Step,
        ok: bool,
    ) -> Value {
        let next = State::capture(desktop);
        let changes = self.state.changes(&next);
        self.revision += u64::from(next != self.state);
        self.state = next;
        let effects = desktop.effects();
        let first = retained_prefix(&self.history, &effects);
        self.history = effects;
        let activation = self.activation.take();
        let intercepted: Vec<_> = activation.iter().chain(&self.history[first..]).collect();
        let audio = desktop
            .default_output()
            .ok()
            .map(|d| json!({"id":d.id, "muted":d.muted, "volume_pct":d.volume_pct}));
        let mut entry = json!({
            "line":line,"command":step,"start_ms":self.start_ms,"at_ms":desktop.now_ms,
            "recipient":desktop.recipient,"ok":ok,"surface":self.state.surface,
            "default_output":audio,"config":self.config,
            "renderer":"production-panel-driver","view_mode":"interactive",
            "resolved":self.target,"frame_id":desktop.image_geometry().2,
            "semantic_revision":self.revision,"changes":changes,"effects":intercepted,
            "effect_history_full":self.history.len() >= 256
        });
        if let Some(snap) = self.snap.take() {
            entry["snap"] = snap;
        }
        entry
    }
}

// OfflinePanels keeps a sliding history. Equal repeated actions at capacity are ambiguous.
fn retained_prefix(previous: &[Value], current: &[Value]) -> usize {
    (0..=previous.len().min(current.len()))
        .rev()
        .find(|&n| previous[previous.len() - n..] == current[..n])
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replay_ignores_transient_tooltip_contention_but_keeps_mute_changes() {
        let mute = semantic_name("Mute (stale: extension manager busy)".into());
        assert_eq!(mute, "Mute");
        assert_ne!(mute, semantic_name("Unmute".into()));
    }

    #[test]
    fn replay_effects_follow_the_rolling_harness_history() {
        let old = [json!("a"), json!("b"), json!("c")];
        let next = [json!("b"), json!("c"), json!("d")];
        assert_eq!(retained_prefix(&old, &old), 3);
        assert_eq!(retained_prefix(&old, &next), 2);
        assert_eq!(retained_prefix(&old, &[json!("d")]), 0);
    }
}
