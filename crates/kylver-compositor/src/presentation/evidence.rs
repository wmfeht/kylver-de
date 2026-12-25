// SPDX-License-Identifier: MIT

use std::{
    collections::{HashMap, VecDeque},
    time::Duration,
};

use kylver_core::{OutputId, WindowId};
use kylver_gpu::PanelId;
use kylver_protocol::automation::{ErrorCode, OutcomeStrength};

use super::FrameContents;

pub const MAX_OUTPUT_EVIDENCE_HISTORY: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OutcomeStrengthRejection {
    pub code: ErrorCode,
    pub requested: OutcomeStrength,
    pub max_outcome_strength: OutcomeStrength,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CorrelationError {
    StrengthUnsupported(OutcomeStrengthRejection),
    NoEvidenceForOutput,
    MissingHwMetadata,
    FrameNotAdvanced {
        observed_seq: u64,
        since_seq: u64,
    },
    MissingPanel {
        panel_id: PanelId,
        frame_seq: u32,
    },
    MissingWindow {
        window_id: WindowId,
        surface_commit: u64,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixelEvidenceOrigin {
    CompositedFrame,
    PresentedFrame,
    HeadlessPlaceholder,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EvidenceContentRef {
    Panel {
        panel_id: PanelId,
        frame_seq: u32,
    },
    Window {
        window_id: WindowId,
        surface_commit: u64,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EvidenceTarget {
    pub output_id: OutputId,
    pub content: EvidenceContentRef,
}

impl EvidenceTarget {
    #[must_use]
    pub const fn panel(output_id: OutputId, panel_id: PanelId, frame_seq: u32) -> Self {
        Self {
            output_id,
            content: EvidenceContentRef::Panel {
                panel_id,
                frame_seq,
            },
        }
    }

    #[must_use]
    pub const fn window(output_id: OutputId, window_id: WindowId, surface_commit: u64) -> Self {
        Self {
            output_id,
            content: EvidenceContentRef::Window {
                window_id,
                surface_commit,
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DrmVBlankSample {
    pub vblank_seq: u64,
    pub vblank_ts: Duration,
    pub has_hw_metadata: bool,
}

impl DrmVBlankSample {
    #[must_use]
    pub const fn hardware(vblank_seq: u64, vblank_ts: Duration) -> Self {
        Self {
            vblank_seq,
            vblank_ts,
            has_hw_metadata: true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PresentationKind {
    DrmVBlank(DrmVBlankSample),
    NestedComposited { composited_frame_id: u64 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputPresentationEvidence {
    pub output_id: OutputId,
    pub kind: PresentationKind,
    pub contents: FrameContents,
    pub strength: OutcomeStrength,
}

impl OutputPresentationEvidence {
    #[must_use]
    pub const fn drm_vblank(
        output_id: OutputId,
        sample: DrmVBlankSample,
        contents: FrameContents,
    ) -> Self {
        Self {
            output_id,
            kind: PresentationKind::DrmVBlank(sample),
            contents,
            strength: OutcomeStrength::Presented,
        }
    }

    #[must_use]
    pub const fn nested_composited(
        output_id: OutputId,
        composited_frame_id: u64,
        contents: FrameContents,
    ) -> Self {
        Self {
            output_id,
            kind: PresentationKind::NestedComposited {
                composited_frame_id,
            },
            contents,
            strength: OutcomeStrength::Composited,
        }
    }

    #[must_use]
    pub const fn vblank_seq(&self) -> Option<u64> {
        match self.kind {
            PresentationKind::DrmVBlank(sample) => Some(sample.vblank_seq),
            PresentationKind::NestedComposited { .. } => None,
        }
    }

    #[must_use]
    pub const fn vblank_ts(&self) -> Option<Duration> {
        match self.kind {
            PresentationKind::DrmVBlank(sample) => Some(sample.vblank_ts),
            PresentationKind::NestedComposited { .. } => None,
        }
    }

    #[must_use]
    pub const fn has_hw_metadata(&self) -> bool {
        match self.kind {
            PresentationKind::DrmVBlank(sample) => sample.has_hw_metadata,
            PresentationKind::NestedComposited { .. } => false,
        }
    }

    #[must_use]
    pub const fn composited_frame_id(&self) -> Option<u64> {
        match self.kind {
            PresentationKind::NestedComposited {
                composited_frame_id,
            } => Some(composited_frame_id),
            PresentationKind::DrmVBlank(_) => None,
        }
    }

    #[must_use]
    pub fn includes_panel(&self, panel_id: PanelId, frame_seq: u32) -> bool {
        self.contents.contains_panel(panel_id, frame_seq)
    }

    #[must_use]
    pub fn includes_window(&self, window_id: WindowId, surface_commit: u64) -> bool {
        self.contents.contains_window(window_id, surface_commit)
    }

    #[must_use]
    pub fn includes(&self, content: EvidenceContentRef) -> bool {
        match content {
            EvidenceContentRef::Panel {
                panel_id,
                frame_seq,
            } => self.includes_panel(panel_id, frame_seq),
            EvidenceContentRef::Window {
                window_id,
                surface_commit,
            } => self.includes_window(window_id, surface_commit),
        }
    }
}

#[must_use]
pub const fn drm_vblank_seq_after(prev: u64, next: u64) -> bool {
    if prev <= u32::MAX as u64 && next <= u32::MAX as u64 {
        (next as u32).wrapping_sub(prev as u32) as i32 > 0
    } else {
        next > prev
    }
}

#[must_use]
pub const fn drm_vblank_seq_at_least(observed: u64, target: u64) -> bool {
    observed == target || drm_vblank_seq_after(target, observed)
}

const fn resolve_ceiling(max_outcome_strength: Option<OutcomeStrength>) -> OutcomeStrength {
    match max_outcome_strength {
        Some(strength) => strength,
        None => OutcomeStrength::Accepted,
    }
}

const fn unsupported(
    requested: OutcomeStrength,
    ceiling: OutcomeStrength,
) -> OutcomeStrengthRejection {
    OutcomeStrengthRejection {
        code: ErrorCode::Unsupported,
        requested,
        max_outcome_strength: ceiling,
    }
}

pub const fn validate_outcome_strength(
    max_outcome_strength: Option<OutcomeStrength>,
    requested: OutcomeStrength,
) -> Result<(), OutcomeStrengthRejection> {
    let ceiling = resolve_ceiling(max_outcome_strength);
    if ceiling.supports(requested) {
        Ok(())
    } else {
        Err(unsupported(requested, ceiling))
    }
}

pub const fn validate_pixel_evidence(
    origin: PixelEvidenceOrigin,
    max_outcome_strength: Option<OutcomeStrength>,
    requested: OutcomeStrength,
) -> Result<(), OutcomeStrengthRejection> {
    let ceiling = resolve_ceiling(max_outcome_strength);
    if matches!(origin, PixelEvidenceOrigin::HeadlessPlaceholder) {
        return Err(unsupported(requested, ceiling));
    }
    if !ceiling.supports(OutcomeStrength::Composited) {
        return Err(unsupported(requested, ceiling));
    }
    let effective_ceiling = if matches!(origin, PixelEvidenceOrigin::CompositedFrame) {
        OutcomeStrength::Composited
    } else {
        ceiling
    };
    validate_outcome_strength(Some(effective_ceiling), requested)
}

fn is_stale_hw_vblank(
    prev: &OutputPresentationEvidence,
    next: &OutputPresentationEvidence,
) -> bool {
    let (Some(prev_seq), Some(next_seq)) = (prev.vblank_seq(), next.vblank_seq()) else {
        return false;
    };
    prev.has_hw_metadata() && next.has_hw_metadata() && !drm_vblank_seq_after(prev_seq, next_seq)
}

fn is_stale_hw_entry(
    entries: &VecDeque<OutputPresentationEvidence>,
    evidence: &OutputPresentationEvidence,
) -> bool {
    if !evidence.has_hw_metadata() {
        return false;
    }
    entries
        .iter()
        .rev()
        .find(|entry| entry.has_hw_metadata())
        .is_some_and(|prev| is_stale_hw_vblank(prev, evidence))
}

fn verify_content(
    evidence: &OutputPresentationEvidence,
    content: EvidenceContentRef,
) -> Result<&OutputPresentationEvidence, CorrelationError> {
    if evidence.includes(content) {
        return Ok(evidence);
    }
    match content {
        EvidenceContentRef::Panel {
            panel_id,
            frame_seq,
        } => Err(CorrelationError::MissingPanel {
            panel_id,
            frame_seq,
        }),
        EvidenceContentRef::Window {
            window_id,
            surface_commit,
        } => Err(CorrelationError::MissingWindow {
            window_id,
            surface_commit,
        }),
    }
}

fn ensure_strength_supported(
    evidence: &OutputPresentationEvidence,
    requested: OutcomeStrength,
) -> Result<(), CorrelationError> {
    if evidence.strength.supports(requested) {
        Ok(())
    } else {
        Err(CorrelationError::StrengthUnsupported(unsupported(
            requested,
            evidence.strength,
        )))
    }
}

#[derive(Debug, Clone)]
pub struct PresentationEvidenceTracker {
    by_output: HashMap<OutputId, VecDeque<OutputPresentationEvidence>>,
    next_composited_frame_id: u64,
}

impl Default for PresentationEvidenceTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl PresentationEvidenceTracker {
    #[must_use]
    pub fn new() -> Self {
        Self {
            by_output: HashMap::new(),
            next_composited_frame_id: 1,
        }
    }

    pub fn record(&mut self, evidence: OutputPresentationEvidence) -> bool {
        let entries = self.by_output.entry(evidence.output_id).or_default();
        if is_stale_hw_entry(entries, &evidence) {
            return false;
        }
        if entries.len() >= MAX_OUTPUT_EVIDENCE_HISTORY {
            entries.pop_front();
        }
        entries.push_back(evidence);
        true
    }

    pub fn record_drm_vblank(
        &mut self,
        output_id: OutputId,
        sample: DrmVBlankSample,
        contents: FrameContents,
    ) -> Option<OutputPresentationEvidence> {
        let evidence = OutputPresentationEvidence::drm_vblank(output_id, sample, contents);
        self.record(evidence.clone()).then_some(evidence)
    }

    pub fn record_nested_composited(
        &mut self,
        output_id: OutputId,
        contents: FrameContents,
    ) -> OutputPresentationEvidence {
        let frame_id = self.next_composited_frame_id;
        self.next_composited_frame_id = self.next_composited_frame_id.wrapping_add(1).max(1);
        let evidence = OutputPresentationEvidence::nested_composited(output_id, frame_id, contents);
        let _ = self.record(evidence.clone());
        evidence
    }

    #[must_use]
    pub fn latest(&self, output_id: OutputId) -> Option<&OutputPresentationEvidence> {
        self.by_output.get(&output_id)?.back()
    }

    #[must_use]
    pub fn history(&self, output_id: OutputId) -> Option<&VecDeque<OutputPresentationEvidence>> {
        self.by_output.get(&output_id)
    }

    #[must_use]
    pub fn find_drm_vblank(
        &self,
        output_id: OutputId,
        vblank_seq: u64,
    ) -> Option<&OutputPresentationEvidence> {
        self.find_matching(output_id, |entry| entry.vblank_seq() == Some(vblank_seq))
    }

    #[must_use]
    pub fn find_nested_frame(
        &self,
        output_id: OutputId,
        composited_frame_id: u64,
    ) -> Option<&OutputPresentationEvidence> {
        self.find_matching(output_id, |entry| {
            entry.composited_frame_id() == Some(composited_frame_id)
        })
    }

    pub fn clear_output(&mut self, output_id: OutputId) {
        self.by_output.remove(&output_id);
    }

    pub fn correlate_latest(
        &self,
        ceiling: Option<OutcomeStrength>,
        requested: OutcomeStrength,
        target: EvidenceTarget,
    ) -> Result<&OutputPresentationEvidence, CorrelationError> {
        let evidence = self.checked_evidence(ceiling, requested, self.latest(target.output_id))?;
        verify_content(evidence, target.content)
    }

    pub fn correlate_since_vblank(
        &self,
        ceiling: Option<OutcomeStrength>,
        since_seq: u64,
        target: EvidenceTarget,
    ) -> Result<&OutputPresentationEvidence, CorrelationError> {
        let evidence = self.checked_evidence(
            ceiling,
            OutcomeStrength::Presented,
            self.latest(target.output_id),
        )?;
        let observed_seq = evidence
            .vblank_seq()
            .ok_or(CorrelationError::NoEvidenceForOutput)?;
        if !evidence.has_hw_metadata() {
            return Err(CorrelationError::MissingHwMetadata);
        }
        if !drm_vblank_seq_after(since_seq, observed_seq) {
            return Err(CorrelationError::FrameNotAdvanced {
                observed_seq,
                since_seq,
            });
        }
        verify_content(evidence, target.content)
    }

    pub fn correlate_nested_frame(
        &self,
        ceiling: Option<OutcomeStrength>,
        composited_frame_id: u64,
        target: EvidenceTarget,
    ) -> Result<&OutputPresentationEvidence, CorrelationError> {
        let found = self.find_nested_frame(target.output_id, composited_frame_id);
        let evidence = self.checked_evidence(ceiling, OutcomeStrength::Composited, found)?;
        verify_content(evidence, target.content)
    }

    fn find_matching(
        &self,
        output_id: OutputId,
        predicate: impl Fn(&OutputPresentationEvidence) -> bool,
    ) -> Option<&OutputPresentationEvidence> {
        self.by_output
            .get(&output_id)?
            .iter()
            .rev()
            .find(|entry| predicate(entry))
    }

    fn checked_evidence<'a>(
        &self,
        ceiling: Option<OutcomeStrength>,
        requested: OutcomeStrength,
        candidate: Option<&'a OutputPresentationEvidence>,
    ) -> Result<&'a OutputPresentationEvidence, CorrelationError> {
        validate_outcome_strength(ceiling, requested)
            .map_err(CorrelationError::StrengthUnsupported)?;
        let evidence = candidate.ok_or(CorrelationError::NoEvidenceForOutput)?;
        ensure_strength_supported(evidence, requested)?;
        Ok(evidence)
    }
}
