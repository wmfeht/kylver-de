// SPDX-License-Identifier: MIT

use kylver_compositor::syncobj::{SyncTimelinePoint, SyncobjCommitError, validate_syncobj_commit};

type Case = (bool, bool, bool, Option<u64>, Option<u64>);

const CASES: [Case; 9] = [
    (true, true, true, Some(1), Some(2)),
    (true, true, true, Some(2), Some(2)),
    (true, true, true, Some(5), Some(3)),
    (true, true, false, Some(5), Some(3)),
    (false, true, true, Some(1), Some(2)),
    (true, false, true, Some(1), Some(2)),
    (true, true, true, Some(1), None),
    (true, true, true, None, Some(2)),
    (false, false, true, None, None),
];

pub(super) fn check_commit_rules() -> Result<(), (String, String)> {
    CASES.into_iter().try_for_each(check_case)
}

fn check_case(case: Case) -> Result<(), (String, String)> {
    let (has_buffer, is_dmabuf, same_timeline, acq, rel) = case;
    let acq_pt = acq.map(|point| SyncTimelinePoint {
        timeline_id: 1,
        point,
    });
    let rel_pt = rel.map(|point| SyncTimelinePoint {
        timeline_id: if same_timeline { 1 } else { 2 },
        point,
    });
    let res = validate_syncobj_commit(has_buffer, is_dmabuf, acq_pt, rel_pt);
    let expected = expected_commit(has_buffer, is_dmabuf, acq_pt, rel_pt);
    if res != expected {
        return Err((
            "syncobj-commit-spec".to_owned(),
            format!("validate_syncobj_commit{case:?} = {res:?}, expected {expected:?}"),
        ));
    }
    Ok(())
}

fn expected_commit(
    has_buffer: bool,
    is_dmabuf: bool,
    acq_pt: Option<SyncTimelinePoint>,
    rel_pt: Option<SyncTimelinePoint>,
) -> Result<(), SyncobjCommitError> {
    match (acq_pt, rel_pt) {
        (None, None) => Ok(()),
        (Some(_), _) | (_, Some(_)) if !has_buffer => Err(SyncobjCommitError::NoBuffer),
        (Some(_), None) => Err(SyncobjCommitError::NoReleasePoint),
        (None, Some(_)) => Err(SyncobjCommitError::NoAcquirePoint),
        (Some(a), Some(r)) => {
            if a.timeline_id == r.timeline_id && r.point <= a.point {
                Err(SyncobjCommitError::ConflictingPoints)
            } else if !is_dmabuf {
                Err(SyncobjCommitError::UnsupportedBuffer)
            } else {
                Ok(())
            }
        }
    }
}
