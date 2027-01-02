// SPDX-License-Identifier: MIT

use std::time::{Duration, Instant};

use super::*;
use crate::geometry::WindowId;
use crate::power::DesiredOutputPower;

const EDP: OutputId = OutputId(1);
const DP: OutputId = OutputId(2);
const HDMI: OutputId = OutputId(3);

type Change = (OutputId, fn(&mut OutputTopology<u8>));
type Tx = DisplayTransaction<u8>;
type Effects = Vec<DisplayEffect<u8>>;

fn output(name: &str, x: i32) -> OutputTopology<u8> {
    OutputTopology {
        name: name.to_owned(),
        user_enabled: true,
        mode: DisplayMode {
            width: 1920,
            height: 1080,
            refresh_mhz: 60_000,
        },
        scale_120: 120,
        x,
        ..OutputTopology::default()
    }
}

fn fixture() -> (Tx, Instant) {
    let mut tx = Tx::default();
    let topology = [
        (EDP, output("eDP-1", 0)),
        (DP, output("DP-1", 1920)),
        (HDMI, output("HDMI-A-1", 3840)),
    ]
    .into_iter()
    .collect();
    assert!(tx.reduce(DisplayAction::Observe(topology)).is_empty());
    (tx, Instant::now())
}

fn edit(output: OutputId, hdr: Option<bool>) -> DisplayEdit {
    DisplayEdit {
        hdr,
        suppress_prompt: false,
        ..DisplayEdit::implicit(output)
    }
}

fn candidate(tx: &Tx, changes: &[Change]) -> DisplayTopology<u8> {
    let mut next = tx.effective().clone();
    for (id, change) in changes {
        change(next.get_mut(*id).expect("known output"));
    }
    next
}

fn apply(tx: &mut Tx, now: Instant, changes: &[Change], edits: Vec<DisplayEdit>) -> Effects {
    let candidate = candidate(tx, changes);
    tx.reduce(DisplayAction::Apply(DisplayApply {
        candidate,
        edits,
        now,
    }))
}

fn stage_batch(tx: &mut Tx, now: Instant) -> Effects {
    apply(
        tx,
        now,
        &[(DP, |o| o.hdr = true), (HDMI, |o| o.scale_120 = 240)],
        vec![edit(DP, Some(true)), edit(HDMI, None)],
    )
}

fn diff_of(effects: &Effects) -> Vec<OutputDiff<u8>> {
    effects
        .iter()
        .find_map(|e| match e {
            DisplayEffect::ApplyToBackend(diff) => Some(diff.clone()),
            _ => None,
        })
        .expect("backend diff")
}

fn persisted(effects: &Effects) -> Vec<PersistedOutput<u8>> {
    effects
        .iter()
        .find_map(|e| match e {
            DisplayEffect::Persist(list) => Some(list.clone()),
            _ => None,
        })
        .expect("persist effect")
}

fn settled(effects: &Effects) -> (Vec<OutputId>, Option<RollbackReason>) {
    effects
        .iter()
        .find_map(|e| match e {
            DisplayEffect::Settled { outputs, rollback } => Some((
                outputs.iter().map(|(id, _)| *id).collect(),
                rollback.clone(),
            )),
            _ => None,
        })
        .expect("settled effect")
}

fn countdown(effects: &Effects) -> Option<u8> {
    effects.iter().find_map(|e| match e {
        DisplayEffect::Countdown { remaining_secs, .. } => Some(*remaining_secs),
        _ => None,
    })
}

fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

fn rejected(reason: DisplayRejection) -> Effects {
    vec![DisplayEffect::Rejected(reason)]
}

fn failure(output: OutputId) -> DisplayAction<u8> {
    DisplayAction::ApplyFailed {
        output,
        message: "modeset failed".to_owned(),
    }
}

#[test]
fn immediate_apply_commits_and_persists() {
    let (mut tx, now) = fixture();
    let effects = apply(
        &mut tx,
        now,
        &[(DP, |o| o.scale_120 = 180)],
        vec![edit(DP, None)],
    );
    assert!(tx.staged().is_none());
    assert_eq!(tx.committed().get(DP).expect("dp").scale_120, 180);
    assert_eq!(diff_of(&effects).len(), 1);
    assert_eq!(persisted(&effects)[0].hdr, HdrPersistence::Save(false));

    let noop = apply(&mut tx, now, &[], vec![edit(DP, None)]);
    assert_eq!(
        diff_of(&noop)[0].id,
        DP,
        "explicit edits always reach the backend"
    );
}

#[test]
fn unconfirmed_hdr_stages_whole_batch_and_keeps_committed_on_disk() {
    let (mut tx, now) = fixture();
    let base = tx.committed().clone();
    let effects = stage_batch(&mut tx, now);

    assert_eq!(tx.committed(), &base);
    assert_eq!(tx.effective().get(HDMI).expect("hdmi").scale_120, 240);
    assert_eq!(countdown(&effects), Some(15));
    assert!(tx.is_awaiting(DP) && !tx.is_awaiting(HDMI));
    assert_eq!(tx.remaining_secs(DP, now), Some(15));
    assert_eq!(tx.remaining_secs(HDMI, now), None);
    for saved in persisted(&effects) {
        assert_eq!(Some(&saved.topology), base.get(saved.id));
        assert_eq!(saved.hdr, HdrPersistence::Save(false));
    }
}

#[test]
fn later_edits_join_the_staged_transaction() {
    let (mut tx, now) = fixture();
    let base = tx.committed().clone();
    let _ = stage_batch(&mut tx, now);
    let effects = apply(
        &mut tx,
        now + secs(5),
        &[(EDP, |o| o.transform = 1)],
        vec![edit(EDP, None)],
    );
    assert_eq!(countdown(&effects), None);
    assert_eq!(tx.remaining_secs(DP, now + secs(5)), Some(10));
    let _ = tx.reduce(DisplayAction::Revert { output: DP });
    assert_eq!(tx.effective(), &base);
}

#[test]
fn confirm_commits_once_and_tolerates_sibling_confirms() {
    let (mut tx, now) = fixture();
    let _ = apply(
        &mut tx,
        now,
        &[(DP, |o| o.hdr = true), (HDMI, |o| o.hdr = true)],
        vec![edit(DP, Some(true)), edit(HDMI, Some(true))],
    );
    let staged = tx.effective().clone();
    assert_eq!(
        tx.reduce(DisplayAction::Confirm { output: EDP }),
        rejected(DisplayRejection::NothingPending)
    );
    let effects = tx.reduce(DisplayAction::Confirm { output: DP });
    assert_eq!(tx.committed(), &staged);
    assert_eq!(settled(&effects), (vec![DP, HDMI], None));
    assert!(
        persisted(&effects)
            .iter()
            .all(|p| p.hdr == HdrPersistence::Save(true))
    );
    assert!(
        tx.reduce(DisplayAction::Confirm { output: HDMI })
            .is_empty()
    );
    assert_eq!(
        tx.reduce(DisplayAction::Confirm { output: HDMI }),
        rejected(DisplayRejection::NothingPending)
    );
}

#[test]
fn user_revert_restores_every_output() {
    let (mut tx, now) = fixture();
    let base = tx.committed().clone();
    let _ = stage_batch(&mut tx, now);
    let effects = tx.reduce(DisplayAction::Revert { output: DP });
    assert_eq!(
        settled(&effects),
        (vec![DP], Some(RollbackReason::UserRevert))
    );
    assert_eq!(diff_of(&effects).len(), 2);
    assert_eq!(tx.effective(), &base);
    assert!(tx.reduce(DisplayAction::Revert { output: HDMI }).is_empty());
}

#[test]
fn timeout_counts_down_then_rolls_back() {
    let (mut tx, now) = fixture();
    let base = tx.committed().clone();
    let _ = stage_batch(&mut tx, now);
    assert!(tx.reduce(DisplayAction::Tick { now }).is_empty());
    let tick = tx.reduce(DisplayAction::Tick { now: now + secs(3) });
    assert_eq!(countdown(&tick), Some(12));
    let effects = tx.reduce(DisplayAction::Tick {
        now: now + DISPLAY_CONFIRMATION_TIMEOUT,
    });
    assert_eq!(settled(&effects).1, Some(RollbackReason::Timeout));
    assert_eq!(tx.effective(), &base);
}

#[test]
fn releasing_last_awaiting_output_commits_the_rest() {
    let (mut tx, now) = fixture();
    let _ = apply(
        &mut tx,
        now,
        &[(DP, |o| o.hdr = true), (HDMI, |o| o.hdr = true)],
        vec![edit(DP, Some(true)), edit(HDMI, Some(true))],
    );
    let partial = apply(
        &mut tx,
        now,
        &[(DP, |o| o.hdr = false)],
        vec![edit(DP, Some(false))],
    );
    assert_eq!(settled(&partial), (vec![DP], None));
    assert_eq!(countdown(&partial), Some(15));
    assert!(tx.is_awaiting(HDMI));

    let confirm = DisplayEdit {
        confirm: true,
        ..edit(HDMI, Some(true))
    };
    let done = apply(&mut tx, now, &[], vec![confirm]);
    assert!(tx.staged().is_none());
    assert_eq!(persisted(&done).len(), 2);
    assert!(tx.committed().get(HDMI).expect("hdmi").hdr);
}

#[test]
fn disabling_keeps_saved_hdr_only_when_confirmed() {
    let (mut tx, now) = fixture();
    let off: fn(&mut OutputTopology<u8>) = |o| {
        o.user_enabled = false;
        o.hdr = false;
    };
    let effects = apply(&mut tx, now, &[(EDP, off)], vec![edit(EDP, None)]);
    assert_eq!(persisted(&effects)[0].hdr, HdrPersistence::KeepSaved);

    let _ = stage_batch(&mut tx, now);
    let effects = apply(&mut tx, now, &[(DP, off)], vec![edit(DP, None)]);
    let saved = persisted(&effects);
    let dp = saved.iter().find(|p| p.id == DP).expect("dp saved");
    assert_eq!(dp.hdr, HdrPersistence::Save(false));
}

#[test]
fn backend_failure_rolls_back_staged_batch() {
    let (mut tx, now) = fixture();
    let base = tx.committed().clone();
    let _ = stage_batch(&mut tx, now);
    let effects = tx.reduce(failure(HDMI));
    assert_eq!(diff_of(&effects).len(), 2);
    let reason = settled(&effects).1.expect("rollback");
    assert_eq!(reason.notice(), Some("modeset failed"));
    assert_eq!(tx.effective(), &base);
}

#[test]
fn backend_failure_rolls_back_in_flight_batch_until_settled() {
    let (mut tx, now) = fixture();
    let base = tx.committed().clone();
    let batch: [Change; 2] = [(DP, |o| o.x = 2000), (HDMI, |o| o.x = 4000)];
    let edits = vec![edit(DP, None), edit(HDMI, None)];

    let _ = apply(&mut tx, now, &batch, edits.clone());
    assert!(tx.reduce(failure(EDP)).is_empty());
    let effects = tx.reduce(failure(HDMI));
    assert_eq!(persisted(&effects).len(), 2);
    assert_eq!(tx.committed(), &base);

    let _ = apply(&mut tx, now, &batch, edits);
    let _ = tx.reduce(DisplayAction::BackendSettled);
    assert!(tx.reduce(failure(HDMI)).is_empty());
}

#[test]
fn confirmed_batch_is_not_undone_by_a_later_failure() {
    let (mut tx, now) = fixture();
    let _ = stage_batch(&mut tx, now);
    let staged = tx.effective().clone();
    let _ = tx.reduce(DisplayAction::Confirm { output: DP });
    assert!(tx.reduce(failure(HDMI)).is_empty());
    assert_eq!(tx.committed(), &staged);
    assert_eq!(tx.rollback_count(), 0);
}

#[test]
fn normalized_mode_does_not_disturb_committed_mode() {
    let (mut tx, now) = fixture();
    let _ = apply(
        &mut tx,
        now,
        &[(DP, |o| {
            o.hdr = true;
            o.mode.refresh_mhz = 144_000;
        })],
        vec![edit(DP, Some(true))],
    );
    let actual = DisplayMode {
        width: 1920,
        height: 1080,
        refresh_mhz: 143_998,
    };
    let _ = tx.reduce(DisplayAction::NormalizeMode {
        output: DP,
        mode: actual,
    });
    let live = tx.effective().clone();
    assert!(tx.reduce(DisplayAction::Observe(live)).is_empty());
    let effects = tx.reduce(DisplayAction::Revert { output: DP });
    assert_eq!(diff_of(&effects)[0].to.mode.refresh_mhz, 60_000);
}

#[test]
fn hotplug_connect_rolls_back_with_notice() {
    let (mut tx, now) = fixture();
    let base = tx.committed().clone();
    let _ = stage_batch(&mut tx, now);
    let effects = tx.reduce(DisplayAction::Hotplug {
        disconnected: Vec::new(),
    });
    assert_eq!(settled(&effects), (vec![DP], Some(RollbackReason::Hotplug)));
    assert!(RollbackReason::Hotplug.notice().is_some());
    assert_eq!(tx.effective(), &base);
}

#[test]
fn hotplug_disconnect_of_awaiting_output_restores_survivors() {
    let (mut tx, now) = fixture();
    let _ = stage_batch(&mut tx, now);
    let effects = tx.reduce(DisplayAction::Hotplug {
        disconnected: vec![DP],
    });
    assert_eq!(settled(&effects).0, vec![DP]);
    let diff = diff_of(&effects);
    assert_eq!(diff.len(), 1);
    assert_eq!((diff[0].id, diff[0].to.scale_120), (HDMI, 120));
    assert!(tx.committed().get(DP).is_none());
}

#[test]
fn hotplug_never_restores_a_topology_without_an_active_output() {
    let (mut tx, now) = fixture();
    let _ = apply(
        &mut tx,
        now,
        &[(DP, |o| o.user_enabled = false)],
        vec![edit(DP, None)],
    );
    let _ = apply(
        &mut tx,
        now,
        &[(DP, |o| {
            o.user_enabled = true;
            o.hdr = true;
        })],
        vec![edit(DP, Some(true))],
    );
    let effects = tx.reduce(DisplayAction::Hotplug {
        disconnected: vec![EDP, HDMI],
    });
    let dp = tx.committed().get(DP).expect("dp");
    assert!(dp.is_independent() && !dp.hdr);
    assert!(persisted(&effects)[0].topology.user_enabled);
}

#[test]
fn diff_restores_mirror_targets_first_and_disables_last() {
    let (mut tx, now) = fixture();
    let _ = apply(
        &mut tx,
        now,
        &[(EDP, |o| o.mirror_of = Some("DP-1".to_owned()))],
        vec![edit(EDP, None)],
    );
    let _ = apply(
        &mut tx,
        now,
        &[
            (EDP, |o| o.mirror_of = None),
            (DP, |o| o.user_enabled = false),
            (HDMI, |o| o.hdr = true),
        ],
        vec![edit(EDP, None), edit(DP, None), edit(HDMI, Some(true))],
    );
    let effects = tx.reduce(DisplayAction::Revert { output: HDMI });
    let order: Vec<OutputId> = diff_of(&effects).iter().map(|d| d.id).collect();
    assert_eq!(order, vec![DP, HDMI, EDP]);
}

#[test]
fn vt_switch_pauses_and_resumes_countdown() {
    let (mut tx, now) = fixture();
    let _ = stage_batch(&mut tx, now);
    let _ = tx.reduce(DisplayAction::SessionPaused { now: now + secs(5) });
    let later = now + secs(600);
    assert_eq!(
        countdown(&tx.reduce(DisplayAction::Tick { now: later })),
        Some(10)
    );
    assert!(tx.reduce(DisplayAction::Tick { now: later }).is_empty());
    assert_eq!(
        tx.reduce(DisplayAction::Confirm { output: DP }),
        rejected(DisplayRejection::SessionInactive)
    );
    assert!(tx.is_awaiting(DP));

    let resumed = tx.reduce(DisplayAction::SessionResumed { now: later });
    assert_eq!(countdown(&resumed), Some(10));
    assert!(
        tx.reduce(DisplayAction::SessionResumed { now: later })
            .is_empty()
    );
    let expired = tx.reduce(DisplayAction::Tick {
        now: later + secs(10),
    });
    assert_eq!(settled(&expired).1, Some(RollbackReason::Timeout));
}

#[test]
fn paused_countdown_never_reports_zero() {
    let (mut tx, now) = fixture();
    let _ = stage_batch(&mut tx, now);
    let late = now + secs(20);
    let _ = tx.reduce(DisplayAction::SessionPaused { now: late });
    assert_eq!(tx.remaining_secs(DP, late), Some(1));
}

#[test]
fn external_changes_rebase_or_invalidate() {
    let (mut tx, now) = fixture();
    let _ = stage_batch(&mut tx, now);
    let moved = candidate(&tx, &[(EDP, |o| o.y = 100)]);
    assert!(tx.reduce(DisplayAction::Observe(moved)).is_empty());
    assert_eq!(tx.committed().get(EDP).expect("edp").y, 100);

    let lost = candidate(&tx, &[(DP, |o| o.hdr = false)]);
    let effects = tx.reduce(DisplayAction::Observe(lost));
    assert_eq!(settled(&effects).1, Some(RollbackReason::ExternalChange));
    assert_eq!(tx.committed().get(HDMI).expect("hdmi").scale_120, 120);
}

#[test]
fn shutdown_rolls_back() {
    let (mut tx, now) = fixture();
    assert!(tx.reduce(DisplayAction::Shutdown).is_empty());
    let _ = stage_batch(&mut tx, now);
    let effects = tx.reduce(DisplayAction::Shutdown);
    assert_eq!(settled(&effects).1, Some(RollbackReason::Shutdown));
}

fn clamshell() -> PowerState {
    PowerState {
        lid_closed: true,
        lid_blanked: true,
        ..PowerState::new()
    }
}

#[test]
fn clamshell_overlay_never_mutates_user_enabled() {
    let (mut tx, now) = fixture();
    let _ = apply(
        &mut tx,
        now,
        &[
            (EDP, |o| o.hdr = true),
            (DP, |o| o.hdr = true),
            (HDMI, |o| o.user_enabled = false),
        ],
        vec![
            edit(EDP, Some(true)),
            edit(DP, Some(true)),
            edit(HDMI, None),
        ],
    );
    let power = clamshell();
    assert_eq!(
        tx.effective().desired_power(EDP, &power),
        Some(DesiredOutputPower::ClamshellDisabled)
    );
    assert_eq!(
        tx.effective().desired_power(HDMI, &power),
        Some(DesiredOutputPower::Disabled)
    );
    assert_eq!(
        tx.committed().desired_power(HDMI, &power),
        Some(DesiredOutputPower::On)
    );
    assert_eq!(tx.prompt_target(&PowerState::new()), Some(EDP));
    assert_eq!(tx.prompt_target(&power), Some(DP));
    assert!(tx.effective().get(EDP).expect("edp").user_enabled);
    assert!(tx.committed().get(EDP).expect("edp").user_enabled);
}

struct Prompt {
    tx: Tx,
    popover: HdrPopoverCoordinator,
    now: Instant,
}

impl Prompt {
    fn new() -> Self {
        let (tx, now) = fixture();
        Self {
            tx,
            popover: HdrPopoverCoordinator::default(),
            now,
        }
    }

    fn feed(&mut self, effects: &Effects) {
        for effect in effects {
            self.popover.observe(effect);
        }
        self.popover.sync_prompt(&self.tx, &PowerState::new());
    }

    fn run(&mut self, action: DisplayAction<u8>) {
        let effects = self.tx.reduce(action);
        self.feed(&effects);
    }

    fn arm_both(&mut self) {
        let effects = apply(
            &mut self.tx,
            self.now,
            &[(EDP, |o| o.hdr = true), (DP, |o| o.hdr = true)],
            vec![edit(DP, Some(true)), edit(EDP, Some(true))],
        );
        self.feed(&effects);
    }

    fn open(&mut self, output: OutputId) {
        let target = HdrPopoverTarget {
            window: None,
            output,
        };
        self.popover.opened(target, self.tx.revision());
    }

    fn place(&mut self) -> HdrNoticePlacement {
        self.popover.place_notice(&self.tx, &PowerState::new(), EDP)
    }

    fn notice_on(&self, output: OutputId) -> Option<String> {
        self.popover.status(&self.tx, output, self.now)?.notice
    }

    fn requested(&mut self) -> Vec<String> {
        self.popover
            .take_requests()
            .into_iter()
            .map(|r| r.output_name)
            .collect()
    }
}

#[test]
fn popover_prompt_opens_once_per_generation_and_again_after_vt_return() {
    let mut p = Prompt::new();
    p.arm_both();
    assert_eq!(p.requested(), vec!["DP-1"]);
    assert_eq!(
        p.popover.take_events().last().expect("event").output_name,
        "DP-1"
    );
    p.open(DP);
    assert!(!p.popover.needs_snapshot(p.tx.revision()));

    let now = p.now + secs(1);
    p.run(DisplayAction::Tick { now });
    assert!(p.requested().is_empty());
    assert!(p.popover.needs_snapshot(p.tx.revision()));
    assert_eq!(
        p.popover.take_events().last().expect("event").output_name,
        "DP-1"
    );

    p.run(DisplayAction::SessionPaused { now });
    assert!(p.requested().is_empty());
    p.run(DisplayAction::SessionResumed { now });
    assert_eq!(p.requested(), vec!["DP-1"]);
}

#[test]
fn popover_status_follows_the_transaction_from_any_output() {
    let mut p = Prompt::new();
    p.arm_both();
    let _ = p.requested();
    p.open(DP);
    let status = p.popover.status(&p.tx, HDMI, p.now).expect("status");
    assert_eq!(
        (status.output_name.as_str(), status.remaining_secs),
        ("eDP-1", 15)
    );

    let effects = apply(
        &mut p.tx,
        p.now,
        &[(DP, |o| o.hdr = false)],
        vec![edit(DP, Some(false))],
    );
    p.feed(&effects);
    assert_eq!(p.requested(), vec!["eDP-1"]);
    assert_eq!(
        p.popover
            .take_events()
            .last()
            .expect("event")
            .remaining_secs,
        15
    );
}

#[test]
fn popover_keeps_hotplug_notice_until_dismissed() {
    let mut p = Prompt::new();
    p.arm_both();
    p.open(DP);
    let _ = p.popover.take_events();
    p.run(DisplayAction::Hotplug {
        disconnected: Vec::new(),
    });
    let events = p.popover.take_events();
    assert!(
        events
            .iter()
            .all(|e| e.remaining_secs == 0 && !e.error.is_empty())
    );
    let status = p.popover.status(&p.tx, DP, p.now).expect("notice");
    assert!(status.notice.is_some());
    p.popover.dismissed();
    assert!(p.popover.status(&p.tx, DP, p.now).is_none());
}

#[test]
fn suppressed_prompt_only_emits_events() {
    let mut p = Prompt::new();
    let effects = apply(
        &mut p.tx,
        p.now,
        &[(DP, |o| o.hdr = true)],
        vec![DisplayEdit::implicit(DP)],
    );
    p.feed(&effects);
    assert!(p.requested().is_empty());
    assert_eq!(p.popover.take_events().len(), 1);
    p.run(DisplayAction::Hotplug {
        disconnected: vec![DP],
    });
    assert!(!p.popover.awaits_notice_placement());
}

#[test]
fn notice_moves_to_a_survivor_when_the_prompted_output_is_lost() {
    let mut p = Prompt::new();
    p.arm_both();
    p.open(DP);
    assert!(!p.popover.displace());
    p.run(DisplayAction::Hotplug {
        disconnected: vec![DP],
    });
    assert!(p.popover.displace());
    p.popover.expect_stale_hide(p.now);
    assert_eq!(p.place(), HdrNoticePlacement::Open(EDP));
    p.open(EDP);
    assert!(p.popover.absorb_stale_hide(p.now));
    assert!(!p.popover.absorb_stale_hide(p.now));
    p.popover.expect_stale_hide(p.now);
    assert!(!p.popover.absorb_stale_hide(p.now + secs(5)));
    assert!(!p.popover.awaits_notice_placement());
    assert!(p.notice_on(EDP).is_some());
    p.popover.closed();
    assert!(p.notice_on(EDP).is_none());
}

#[test]
fn notice_waits_for_the_session_and_for_a_survivor() {
    let mut p = Prompt::new();
    p.arm_both();
    p.open(DP);
    p.popover.closed();
    let now = p.now;
    p.run(DisplayAction::SessionPaused { now });
    p.run(DisplayAction::Hotplug {
        disconnected: vec![EDP, DP, HDMI],
    });
    p.popover.dismissed();
    assert_eq!(p.place(), HdrNoticePlacement::Unchanged);
    p.run(DisplayAction::SessionResumed { now });
    assert_eq!(p.place(), HdrNoticePlacement::Unchanged);
    assert!(p.popover.awaits_notice_placement());

    let back = OutputId(9);
    p.run(DisplayAction::Observe(
        [(back, output("DP-1", 0))].into_iter().collect(),
    ));
    assert_eq!(p.place(), HdrNoticePlacement::Open(back));
}

#[test]
fn displaced_popover_closes_when_its_notice_is_dropped() {
    let mut p = Prompt::new();
    p.arm_both();
    p.open(DP);
    p.run(failure(DP));
    assert!(p.popover.displace());
    p.popover.discard_notice();
    assert_eq!(p.place(), HdrNoticePlacement::Close);
}

#[test]
fn popover_lifecycle_and_error_deduplication() {
    let mut popover = HdrPopoverCoordinator::default();
    assert!(!popover.needs_snapshot(0));
    popover.opened(
        HdrPopoverTarget {
            window: Some(WindowId(7)),
            output: DP,
        },
        0,
    );
    assert!(!popover.detach_window(WindowId(8)));
    assert!(popover.detach_window(WindowId(7)));
    assert!(popover.needs_snapshot(0));
    popover.snapshot_published(0);
    assert!(!popover.needs_snapshot(0));

    popover.closed();
    popover.dismissed();
    assert!(popover.is_closing());
    popover.shown();
    assert!(!popover.is_closing());

    popover.push_error("DP-1", "nope");
    popover.report_error(" DP-1 ", "nope");
    popover.report_error("", "nope");
    popover.report_error("DP-2", "nope");
    assert_eq!(popover.take_events().len(), 2);
}
