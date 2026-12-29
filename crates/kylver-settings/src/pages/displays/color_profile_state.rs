// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

pub const COLOR_PROFILE_MODAL_DELAY: Duration = Duration::from_millis(120);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColorProfileOpKind {
    Import,
    Reload,
    Export,
}

impl ColorProfileOpKind {
    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::Import => "Importing color profile",
            Self::Reload => "Applying color profile",
            Self::Export => "Exporting color profile",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ColorProfileProgressState {
    pub job_id: u64,
    pub output: String,
    pub kind: ColorProfileOpKind,
    pub started_at: Instant,
    pub stage: String,
    pub fraction: f32,
    pub modal_visible: bool,
    pub canceled: bool,
}

impl ColorProfileProgressState {
    #[must_use]
    pub fn should_show_modal(&self) -> bool {
        self.modal_visible && !self.canceled
    }

    #[must_use]
    pub fn percent(&self) -> u8 {
        (self.fraction.clamp(0.0, 1.0) * 100.0).round() as u8
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ColorProfileUiState {
    pub next_job_id: u64,
    pub active_job: Option<ColorProfileProgressState>,
    pub last_error_by_output: BTreeMap<String, String>,
    pub status_notice: Option<String>,
}

impl ColorProfileUiState {
    #[must_use]
    pub fn visible_modal(&self) -> Option<&ColorProfileProgressState> {
        self.active_job.as_ref().filter(|j| j.should_show_modal())
    }

    #[must_use]
    pub fn error_for(&self, output: &str) -> Option<&str> {
        self.last_error_by_output.get(output).map(String::as_str)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum ColorProfileEvent {
    Start {
        output: String,
        kind: ColorProfileOpKind,
        stage: String,
        now: Instant,
    },
    Progress {
        job_id: u64,
        output: String,
        stage: String,
        fraction: f32,
        now: Instant,
    },
    Tick {
        now: Instant,
    },
    Complete {
        job_id: u64,
        output: String,
        notice: Option<String>,
    },
    Fail {
        job_id: u64,
        output: String,
        error: String,
    },
    Cancel,
    SelectedOutputChanged {
        output: String,
    },
    ClearError {
        output: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ColorProfileEffect {
    CancelWorker { job_id: u64 },
}

fn job_matches(job: Option<&ColorProfileProgressState>, job_id: u64, output: &str) -> bool {
    job.is_some_and(|j| !j.canceled && j.job_id == job_id && j.output == output)
}

fn reveal_if_due(job: &mut ColorProfileProgressState, now: Instant) {
    if !job.canceled && now.saturating_duration_since(job.started_at) >= COLOR_PROFILE_MODAL_DELAY {
        job.modal_visible = true;
    }
}

fn cancel_active_job(state: &mut ColorProfileUiState, effects: &mut Vec<ColorProfileEffect>) {
    if let Some(prev) = state.active_job.take() {
        effects.push(ColorProfileEffect::CancelWorker {
            job_id: prev.job_id,
        });
    }
}

struct StartSpec {
    output: String,
    kind: ColorProfileOpKind,
    stage: String,
    now: Instant,
}

fn handle_start(
    state: &mut ColorProfileUiState,
    effects: &mut Vec<ColorProfileEffect>,
    spec: StartSpec,
) {
    cancel_active_job(state, effects);
    state.next_job_id = state.next_job_id.saturating_add(1).max(1);
    state.last_error_by_output.remove(&spec.output);
    state.status_notice = None;
    state.active_job = Some(ColorProfileProgressState {
        job_id: state.next_job_id,
        output: spec.output,
        kind: spec.kind,
        started_at: spec.now,
        stage: spec.stage,
        fraction: 0.0,
        modal_visible: false,
        canceled: false,
    });
}

struct ProgressUpdate {
    job_id: u64,
    output: String,
    stage: String,
    fraction: f32,
    now: Instant,
}

fn handle_progress(state: &mut ColorProfileUiState, update: ProgressUpdate) {
    if !job_matches(state.active_job.as_ref(), update.job_id, &update.output) {
        return;
    }
    if let Some(job) = state.active_job.as_mut() {
        job.stage = update.stage;
        if update.fraction.is_finite() {
            job.fraction = update.fraction.clamp(0.0, 1.0);
        }
        reveal_if_due(job, update.now);
    }
}

fn finish_job(
    state: &mut ColorProfileUiState,
    job_id: u64,
    output: String,
    outcome: Result<Option<String>, String>,
) {
    if !job_matches(state.active_job.as_ref(), job_id, &output) {
        return;
    }
    state.active_job = None;
    match outcome {
        Ok(notice) => {
            state.last_error_by_output.remove(&output);
            state.status_notice = notice;
        }
        Err(error) => {
            state.last_error_by_output.insert(output, error);
        }
    }
}

#[must_use]
pub fn reduce(
    mut state: ColorProfileUiState,
    event: ColorProfileEvent,
) -> (ColorProfileUiState, Vec<ColorProfileEffect>) {
    let mut effects = Vec::new();
    match event {
        ColorProfileEvent::Start {
            output,
            kind,
            stage,
            now,
        } => handle_start(
            &mut state,
            &mut effects,
            StartSpec {
                output,
                kind,
                stage,
                now,
            },
        ),
        ColorProfileEvent::Progress {
            job_id,
            output,
            stage,
            fraction,
            now,
        } => handle_progress(
            &mut state,
            ProgressUpdate {
                job_id,
                output,
                stage,
                fraction,
                now,
            },
        ),
        ColorProfileEvent::Tick { now } => {
            if let Some(job) = state.active_job.as_mut() {
                reveal_if_due(job, now);
            }
        }
        ColorProfileEvent::Complete {
            job_id,
            output,
            notice,
        } => finish_job(&mut state, job_id, output, Ok(notice)),
        ColorProfileEvent::Fail {
            job_id,
            output,
            error,
        } => finish_job(&mut state, job_id, output, Err(error)),
        ColorProfileEvent::Cancel => cancel_active_job(&mut state, &mut effects),
        ColorProfileEvent::SelectedOutputChanged { output } => {
            if state
                .active_job
                .as_ref()
                .is_some_and(|j| j.output != output)
            {
                cancel_active_job(&mut state, &mut effects);
            }
        }
        ColorProfileEvent::ClearError { output } => {
            state.last_error_by_output.remove(&output);
        }
    }
    (state, effects)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delays_modal_until_120ms_and_tracks_progress() {
        let t0 = Instant::now();
        let (s, _) = reduce(
            ColorProfileUiState::default(),
            ColorProfileEvent::Start {
                output: "DP-1".to_owned(),
                kind: ColorProfileOpKind::Import,
                stage: "Validating".to_owned(),
                now: t0,
            },
        );
        let job_id = s.active_job.as_ref().expect("job").job_id;
        assert!(s.visible_modal().is_none());

        let (s, _) = reduce(
            s,
            ColorProfileEvent::Progress {
                job_id,
                output: "DP-1".to_owned(),
                stage: "Building 3D LUT".to_owned(),
                fraction: 0.42,
                now: t0 + Duration::from_millis(50),
            },
        );
        assert!(s.visible_modal().is_none());
        assert_eq!(s.active_job.as_ref().expect("job").percent(), 42);

        let (s, _) = reduce(
            s,
            ColorProfileEvent::Tick {
                now: t0 + COLOR_PROFILE_MODAL_DELAY,
            },
        );
        assert!(s.visible_modal().is_some());
    }

    #[test]
    fn discards_stale_completion_after_cancel_or_output_switch() {
        let t0 = Instant::now();
        let (s, _) = reduce(
            ColorProfileUiState::default(),
            ColorProfileEvent::Start {
                output: "DP-1".to_owned(),
                kind: ColorProfileOpKind::Import,
                stage: "Validating".to_owned(),
                now: t0,
            },
        );
        let job_id = s.active_job.as_ref().expect("job").job_id;

        let (s, fx) = reduce(
            s,
            ColorProfileEvent::SelectedOutputChanged {
                output: "HDMI-A-1".to_owned(),
            },
        );
        assert_eq!(fx, vec![ColorProfileEffect::CancelWorker { job_id }]);
        assert!(s.active_job.is_none());

        // Late completion and failure from old job must be discarded.
        let (s, _) = reduce(
            s,
            ColorProfileEvent::Complete {
                job_id,
                output: "DP-1".to_owned(),
                notice: Some("stale".to_owned()),
            },
        );
        assert!(s.status_notice.is_none());

        let (s, _) = reduce(
            s,
            ColorProfileEvent::Fail {
                job_id,
                output: "DP-1".to_owned(),
                error: "stale err".to_owned(),
            },
        );
        assert!(s.error_for("DP-1").is_none());
    }

    #[test]
    fn cancels_previous_job_when_new_job_starts() {
        let t0 = Instant::now();
        let (s, _) = reduce(
            ColorProfileUiState::default(),
            ColorProfileEvent::Start {
                output: "DP-1".to_owned(),
                kind: ColorProfileOpKind::Import,
                stage: "First".to_owned(),
                now: t0,
            },
        );
        let first_id = s.active_job.as_ref().expect("first").job_id;

        let (s, fx) = reduce(
            s,
            ColorProfileEvent::Start {
                output: "DP-1".to_owned(),
                kind: ColorProfileOpKind::Reload,
                stage: "Second".to_owned(),
                now: t0 + Duration::from_millis(10),
            },
        );
        assert_eq!(
            fx,
            vec![ColorProfileEffect::CancelWorker { job_id: first_id }]
        );
        let second_id = s.active_job.as_ref().expect("second").job_id;
        assert_ne!(first_id, second_id);

        // Stale completion for first job does not clear second job.
        let (s, _) = reduce(
            s,
            ColorProfileEvent::Complete {
                job_id: first_id,
                output: "DP-1".to_owned(),
                notice: Some("old".to_owned()),
            },
        );
        assert_eq!(s.active_job.as_ref().map(|j| j.job_id), Some(second_id));
    }
}
