// SPDX-License-Identifier: MIT

use kylver_core::OutputId;
use kylver_gpu::PanelId;
use kylver_protocol::wayland::server::{
    kylver_rune_surface_v1::KylverRuneSurfaceV1, kylver_shell_panel_v1::KylverShellPanelV1,
};
use smithay::reexports::wayland_server::Resource;

use crate::{presentation::FrameContents, state::KylverState};

#[derive(Default)]
pub(in crate::backend) struct FrameReceipts {
    recipients: Vec<(Recipient, u32, u32)>,
    #[cfg(debug_assertions)]
    pub(super) cleared_badge: Option<std::num::NonZeroU64>,
}

#[derive(Clone)]
enum Recipient {
    Shell(KylverShellPanelV1),
    Rune(KylverRuneSurfaceV1),
}

impl FrameReceipts {
    pub(in crate::backend) fn collect(
        state: &mut KylverState,
        contents: &FrameContents,
        mirror_of: Option<OutputId>,
        source_active: impl FnOnce(OutputId) -> bool,
    ) -> Self {
        let mut receipts = Self {
            recipients: Vec::new(),
            #[cfg(debug_assertions)]
            cleared_badge: state.drm_badge_clear_epoch(),
        };
        if mirror_of.is_some_and(source_active) {
            return receipts;
        }
        if !state.shell.has_pending_frame_dones() && !state.rune_surfaces.has_pending_frame_dones()
        {
            return receipts;
        }
        for &(id, seq) in &contents.panels {
            let (queue, recipient) = if let Some(panel) = state.shell.panel(id) {
                let recipient = Recipient::Shell(panel.resource.clone());
                (&mut state.shell.pending_frame_dones, recipient)
            } else if let Some(record) = state.rune_surfaces.by_panel_id(id) {
                let recipient = Recipient::Rune(record.resource.clone());
                (&mut state.rune_surfaces.pending_frame_dones, recipient)
            } else {
                continue;
            };
            take_batch(queue, id, seq, |slot, frame| {
                receipts.recipients.push((recipient.clone(), slot, frame));
            });
        }

        receipts
    }

    pub(in crate::backend) fn release(&mut self) {
        for (recipient, slot, seq) in self.recipients.drain(..) {
            match recipient {
                Recipient::Shell(panel) if panel.is_alive() => panel.frame_done(slot, seq),
                Recipient::Rune(surface) if surface.is_alive() => surface.frame_done(slot, seq),
                _ => {}
            }
        }
    }
}

impl Drop for FrameReceipts {
    fn drop(&mut self) {
        // A cancelled flip must release its ring slots without publishing presentation evidence.
        self.release();
    }
}

fn take_batch(
    queue: &mut Vec<(PanelId, u32, u32)>,
    id: PanelId,
    seq: u32,
    mut take: impl FnMut(u32, u32),
) {
    // Superseded atlas updates precede the draw. Frame sequence numbers can wrap.
    let Some(last) = queue
        .iter()
        .rposition(|&(panel, _, frame)| panel == id && frame == seq)
    else {
        return;
    };
    for (_, slot, frame) in queue.extract_if(..=last, |entry| entry.0 == id) {
        take(slot, frame);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drm_frame_receipts_bind_only_drawn_batches_across_sequence_wrap() {
        let a = PanelId(1);
        let b = PanelId(crate::rune_surface::RUNE_SURFACE_PANEL_ID_BIT | 2);
        let mut queue = vec![(a, 0, u32::MAX), (b, 0, 0), (a, 1, 0), (a, 2, 1)];
        let mut first = Vec::new();
        take_batch(&mut queue, a, 0, |slot, seq| first.push((slot, seq)));
        assert_eq!(first, [(0, u32::MAX), (1, 0)]);
        assert_eq!(queue, [(b, 0, 0), (a, 2, 1)]);
        take_batch(&mut queue, a, 0, |_, _| panic!("replayed frame"));
        take_batch(&mut queue, b, 0, |slot, seq| {
            assert_eq!((slot, seq), (0, 0))
        });
        assert_eq!(queue, [(a, 2, 1)]);
    }
}
