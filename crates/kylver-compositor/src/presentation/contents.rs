// SPDX-License-Identifier: MIT

use kylver_core::WindowId;
use kylver_gpu::{PanelId, SceneItem, SceneTextureKey};

use crate::state::KylverState;

#[derive(Default, Debug, PartialEq, Eq)]
pub struct FrameContents {
    pub panels: Vec<(PanelId, u32)>,
    pub windows: Vec<(WindowId, u64)>,
}

impl FrameContents {
    pub(crate) fn clear(&mut self) {
        self.panels.clear();
        self.windows.clear();
    }

    pub(crate) fn record_panel(&mut self, state: &KylverState, id: PanelId) {
        let seq = state
            .shell
            .panel(id)
            .and_then(|panel| panel.last_frame_seq)
            .or_else(|| state.rune_surfaces.by_panel_id(id)?.last_frame_seq);
        if let Some(seq) = seq {
            self.panels.push((id, seq));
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
