// SPDX-License-Identifier: MIT

use kylver_core::WindowId;
use kylver_gpu::{PanelId, SceneItem, SceneTextureKey};

use crate::state::KylverState;

#[derive(Default, Debug, Clone, PartialEq, Eq)]
pub struct FrameContents {
    pub panels: Vec<(PanelId, u32)>,
    pub windows: Vec<(WindowId, u64)>,
}

impl FrameContents {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.panels.is_empty() && self.windows.is_empty()
    }

    pub(crate) fn clear(&mut self) {
        self.panels.clear();
        self.windows.clear();
    }

    pub fn record_panel_seq(&mut self, id: PanelId, seq: u32) {
        if !self.panels.contains(&(id, seq)) {
            self.panels.push((id, seq));
        }
    }

    pub fn record_window_commit(&mut self, id: WindowId, surface_commit: u64) {
        if !self.windows.contains(&(id, surface_commit)) {
            self.windows.push((id, surface_commit));
        }
    }

    #[must_use]
    pub fn contains_panel(&self, id: PanelId, frame_seq: u32) -> bool {
        self.panels.contains(&(id, frame_seq))
    }

    #[must_use]
    pub fn contains_window(&self, id: WindowId, surface_commit: u64) -> bool {
        self.windows.contains(&(id, surface_commit))
    }

    pub(crate) fn record_panel(&mut self, state: &KylverState, id: PanelId) {
        let seq = state
            .shell
            .panel(id)
            .and_then(|panel| panel.last_frame_seq)
            .or_else(|| state.rune_surfaces.by_panel_id(id)?.last_frame_seq);
        if let Some(seq) = seq {
            self.record_panel_seq(id, seq);
        }
    }

    pub(crate) fn record_draws(&mut self, state: &KylverState, draws: &[SceneItem<'_>]) {
        for draw in draws {
            if let SceneItem::TexturedQuad {
                texture: SceneTextureKey::ShellPanel(id),
                ..
            } = draw
            {
                self.record_panel(state, *id);
            }
        }
    }
}
