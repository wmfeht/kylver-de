// SPDX-License-Identifier: MIT

use kylver_tokens::{MonitorKey, NormalizedRect};
use serde::{Deserialize, Serialize};

use crate::{Rect, Size};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct WorkspaceKey {
    pub output: OutputId,
    pub index: u32,
}

impl WorkspaceKey {
    pub const MAX_INDEX: u32 = u16::MAX as u32;

    #[must_use]
    pub const fn new(output: OutputId, index: u32) -> Self {
        Self {
            output,
            index: clamp_workspace_index(index),
        }
    }

    #[must_use]
    pub const fn engine_id(self) -> u32 {
        let out = self.output.0.saturating_sub(1);
        let idx = clamp_workspace_index(self.index);
        (out << 16) | idx
    }
}

const fn clamp_workspace_index(index: u32) -> u32 {
    if index < 1 {
        1
    } else if index > WorkspaceKey::MAX_INDEX {
        WorkspaceKey::MAX_INDEX
    } else {
        index
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReturnHomeBookmark {
    pub monitor: MonitorKey,
    pub workspace_index: u32,
    pub rel_floating_rect: Option<NormalizedRect>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct OutputId(pub u32);

impl OutputId {
    pub const DEFAULT: Self = Self(1);
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct OutputInsets {
    pub top: i32,
    pub bottom: i32,
    pub left: i32,
    pub right: i32,
}

impl OutputInsets {
    #[must_use]
    pub const fn new(top: i32, bottom: i32, left: i32, right: i32) -> Self {
        Self {
            top: if top < 0 { 0 } else { top },
            bottom: if bottom < 0 { 0 } else { bottom },
            left: if left < 0 { 0 } else { left },
            right: if right < 0 { 0 } else { right },
        }
    }

    #[must_use]
    pub const fn clamped(self) -> Self {
        Self::new(self.top, self.bottom, self.left, self.right)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct OutputCoreState {
    pub id: OutputId,
    pub name: String,
    pub logical_rect: Rect,
    pub scale_120: u32,
    pub transform: u8,
    pub insets: OutputInsets,
    pub active_workspace: u32,
    pub prev_workspace: u32,
    pub mirror_of: Option<OutputId>,
    pub enabled: bool,
}

impl OutputCoreState {
    #[must_use]
    pub fn default_primary(output_size: Size) -> Self {
        Self {
            id: OutputId::DEFAULT,
            name: "output-1".to_owned(),
            logical_rect: Rect::new(
                0.0,
                0.0,
                output_size.width.max(1) as f32,
                output_size.height.max(1) as f32,
            ),
            scale_120: 120,
            transform: 0,
            insets: OutputInsets::default(),
            active_workspace: 1,
            prev_workspace: 1,
            mirror_of: None,
            enabled: true,
        }
    }

    #[must_use]
    pub const fn is_independent(&self) -> bool {
        self.enabled && self.mirror_of.is_none()
    }

    #[must_use]
    pub fn logical_size(&self) -> Size {
        Size::new(
            (self.logical_rect.width.round() as i32).max(1),
            (self.logical_rect.height.round() as i32).max(1),
        )
    }

    #[must_use]
    pub fn usable_local_rect(&self) -> Rect {
        let insets = self.insets.clamped();
        let size = self.logical_size();
        let w = (size.width - insets.left - insets.right).max(1);
        let h = (size.height - insets.top - insets.bottom).max(1);
        Rect::new(insets.left as f32, insets.top as f32, w as f32, h as f32)
    }

    #[must_use]
    pub fn usable_global_rect(&self) -> Rect {
        let local = self.usable_local_rect();
        Rect::new(
            self.logical_rect.x + local.x,
            self.logical_rect.y + local.y,
            local.width,
            local.height,
        )
    }

    #[must_use]
    pub fn center(&self) -> (f32, f32) {
        (
            self.logical_rect.x + self.logical_rect.width * 0.5,
            self.logical_rect.y + self.logical_rect.height * 0.5,
        )
    }
}
