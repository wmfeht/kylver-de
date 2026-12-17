// SPDX-License-Identifier: MIT

use std::sync::{Arc, Mutex};

use kylver_kit::{fonts::active_nerd_font_family, icons::IconName, look::KylverLook};
use kylver_luau::{
    ActionBinding, ActionRef, Align, BarSlotKind as LuauBarSlotKind, ButtonVariant, CanvasOp,
    CanvasPoint, ChoiceOption, EdgeInsets, IconSource, ImageFit, NodeProps, NodeStyle, ScrollAxis,
    TextAlign, ViewNode,
};
use kylver_shell_core::{BarEdge, CpuPanelRuntime, LogicalRect, ShellAction};
use rune::{El, Family, FontSmoothing, PointerButton, el};
use serde_json::{Value, json};

use super::decode::MAX_DECODE_SOURCE_DIMENSION;
use super::image_pool::MAX_DECODE_DIMENSION;
use super::*;
use crate::bar::chrome::BarMetrics;

mod appearance;
mod atlas;
mod controls;
mod images;
mod menu;
mod non_finite;
mod osd_compact;
mod tooltips;

#[derive(Default)]
struct RecordingSink {
    events: Mutex<Vec<(String, String, Value)>>,
}

impl LuauActionSink for RecordingSink {
    fn dispatch_action(&self, ext_id: &str, action_id: &str, payload: Value) {
        self.events.lock().expect("recording lock").push((
            ext_id.to_owned(),
            action_id.to_owned(),
            payload,
        ));
    }
}

#[derive(Default)]
struct TestRuntimeState {
    tree: Option<ViewNode>,
    sink: Arc<RecordingSink>,
    actions: Vec<ShellAction>,
}

impl LuauHostTarget for TestRuntimeState {
    fn emit_shell_action(&mut self, action: ShellAction) {
        self.actions.push(action);
    }
}

fn render_audio(s: &TestRuntimeState, _cx: &mut rune::Cx<TestRuntimeState>) -> El {
    let look = KylverLook::default();
    let ctx = RenderViewCtx::panel(
        &look,
        "audio",
        Arc::clone(&s.sink) as Arc<dyn LuauActionSink>,
    );
    s.tree.as_ref().map_or_else(el, |node| {
        render_view_node_for::<TestRuntimeState>(node, &ctx)
    })
}
