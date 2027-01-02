// SPDX-License-Identifier: MIT

use super::{SsdAction, SsdApp};
use kylver_core::{Rect, TabEntrySpec, TabPosition, TabStripSpec, WindowId};
use kylver_kit::KylverLook;
use kylver_ssd::{CompiledTabIndicator, compile_tab_indicator, hit_test_tab_segment};

fn tab_spec(position: u8, within_column: bool, tab_count: usize) -> TabStripSpec {
    let pos = match position % 4 {
        0 => TabPosition::Left,
        1 => TabPosition::Right,
        2 => TabPosition::Top,
        _ => TabPosition::Bottom,
    };
    let tabs: Vec<TabEntrySpec> = (0..tab_count)
        .map(|i| TabEntrySpec {
            id: WindowId(100 + i as u64),
            active: i == 0,
            urgent: i == 1,
        })
        .collect();
    TabStripSpec {
        position: pos,
        place_within_column: within_column,
        tabs,
    }
}

fn valid_segment(r: Rect) -> bool {
    let finite = r.x.is_finite() && r.y.is_finite() && r.width.is_finite() && r.height.is_finite();
    finite && r.width >= 0.0 && r.height >= 0.0
}

fn segment_center(r: Rect) -> Result<Option<(f32, f32)>, (String, String)> {
    if !valid_segment(r) {
        return Err((
            "tab-segment-rect-finite".to_owned(),
            format!("invalid segment rect {r:?}"),
        ));
    }
    if r.width > 0.0 && r.height > 0.0 {
        Ok(Some((r.x + r.width * 0.5, r.y + r.height * 0.5)))
    } else {
        Ok(None)
    }
}

impl SsdApp {
    pub(super) fn check_indicator(&mut self, action: SsdAction) {
        let SsdAction::CheckTabIndicator {
            position,
            within_column,
            tab_count,
            w,
            h,
        } = action
        else {
            unreachable!("expected tab indicator")
        };
        let spec = tab_spec(position, within_column, tab_count);
        let look = KylverLook::from_tokens(&self.tokens);
        match compile_tab_indicator(&spec, w, h, &look, self.theme_rev) {
            None => {
                let expected = tab_count > 0 && w > 0 && h > 0;
                if expected {
                    self.invariant_err = Some((
                        "tab-indicator-nonempty".to_owned(),
                        format!(
                            "compile_tab_indicator returned None for tab_count={tab_count}, w={w}, h={h}"
                        ),
                    ));
                }
            }
            Some(compiled) => {
                if let Err(err) = check_segments(&compiled, &spec, (w, h)) {
                    self.invariant_err = Some(err);
                }
            }
        }
    }
}

fn check_segments(
    compiled: &CompiledTabIndicator,
    spec: &TabStripSpec,
    (w, h): (u32, u32),
) -> Result<(), (String, String)> {
    let pos = spec.position;
    let within_column = spec.place_within_column;
    let tab_count = spec.tabs.len();
    if compiled.segments.len() != tab_count || compiled.instances.len() != tab_count {
        return Err((
            "tab-indicator-count-match".to_owned(),
            format!(
                "expected {tab_count} segments/instances, got {}/{}",
                compiled.segments.len(),
                compiled.instances.len()
            ),
        ));
    }
    for (i, &(wid, r)) in compiled.segments.iter().enumerate() {
        let Some((cx, cy)) = segment_center(r)? else {
            continue;
        };
        let hit = hit_test_tab_segment(compiled, cx, cy);
        if hit != Some(wid) {
            return Err((
                "tab-segment-center-hits-self".to_owned(),
                format!(
                    "pos={pos:?} within={within_column} w={w} h={h} tabs={tab_count} seg[{i}] rect={r:?} center=({cx},{cy}) hit={hit:?} != Some({wid:?})"
                ),
            ));
        }
    }
    Ok(())
}
