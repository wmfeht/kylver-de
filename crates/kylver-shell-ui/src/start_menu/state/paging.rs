// SPDX-License-Identifier: MIT

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

pub(crate) const PINNED_LIST_GAP: f32 = 3.0;
const FIT_EPSILON: f32 = 0.01;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PageDirection {
    Forward,
    Backward,
}

impl PageDirection {
    #[must_use]
    pub(crate) const fn from_forward(forward: bool) -> Self {
        if forward {
            Self::Forward
        } else {
            Self::Backward
        }
    }

    #[must_use]
    pub(crate) const fn next_index(self, index: usize, len: usize) -> Option<usize> {
        match self {
            Self::Forward if index + 1 < len => Some(index + 1),
            Self::Forward => None,
            Self::Backward => index.checked_sub(1),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct PageQuery<'a> {
    pub(crate) viewport_h: f32,
    pub(crate) row_heights: &'a [f32],
    pub(crate) row_gap: f32,
    pub(crate) current: usize,
    pub(crate) direction: PageDirection,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct PageRequest<'a> {
    pub(crate) ids: &'a [&'a str],
    pub(crate) fallback_h: f32,
    pub(crate) current: usize,
    pub(crate) direction: PageDirection,
}

#[derive(Default)]
struct ListMetricsInner {
    viewport_h: f32,
    row_heights: HashMap<String, f32>,
}

#[derive(Clone, Default)]
pub(crate) struct ListMetrics(Rc<RefCell<ListMetricsInner>>);

impl ListMetrics {
    #[cfg(test)]
    pub(crate) fn set_viewport_height(&self, height: f32) {
        if is_positive_finite(height) {
            self.0.borrow_mut().viewport_h = height;
        }
    }

    #[cfg(test)]
    pub(crate) fn set_row_height(&self, item_id: &str, height: f32) {
        if !is_positive_finite(height) {
            return;
        }
        let mut inner = self.0.borrow_mut();
        let unchanged = inner
            .row_heights
            .get(item_id)
            .is_some_and(|&prev| (prev - height).abs() <= FIT_EPSILON);
        if !unchanged {
            inner.row_heights.insert(item_id.to_owned(), height);
        }
    }

    pub(crate) fn retain_ids<'a>(&self, ids: impl IntoIterator<Item = &'a str>) {
        let keep: HashSet<&str> = ids.into_iter().collect();
        self.0
            .borrow_mut()
            .row_heights
            .retain(|id, _| keep.contains(id.as_str()));
    }

    pub(crate) fn page_step(&self, request: PageRequest<'_>) -> Option<usize> {
        let inner = self.0.borrow();
        let fallback = request
            .ids
            .get(request.current)
            .and_then(|id| inner.row_heights.get(*id).copied())
            .filter(|&h| is_positive_finite(h))
            .unwrap_or(request.fallback_h);
        let heights: Vec<f32> = request
            .ids
            .iter()
            .map(|id| inner.row_heights.get(*id).copied().unwrap_or(fallback))
            .collect();
        visible_page_step(PageQuery {
            viewport_h: inner.viewport_h,
            row_heights: &heights,
            row_gap: PINNED_LIST_GAP,
            current: request.current,
            direction: request.direction,
        })
    }
}

#[must_use]
pub(crate) fn visible_page_step(query: PageQuery<'_>) -> Option<usize> {
    if !is_positive_finite(query.viewport_h) || query.row_heights.is_empty() {
        return None;
    }
    let gap = if is_positive_finite(query.row_gap) {
        query.row_gap
    } else {
        0.0
    };
    let start = query.current.min(query.row_heights.len() - 1);
    let visible = count_fitting_rows(query, gap, start);
    Some(if visible >= 2 { visible - 1 } else { 1 })
}

fn count_fitting_rows(query: PageQuery<'_>, gap: f32, start: usize) -> usize {
    let mut used = 0.0;
    let mut count = 0usize;
    let mut idx = Some(start);
    let len = query.row_heights.len();
    while let Some(i) = idx {
        let h = query.row_heights[i];
        if !is_positive_finite(h) {
            break;
        }
        let next = if count == 0 { h } else { used + gap + h };
        if next > query.viewport_h + FIT_EPSILON {
            break;
        }
        used = next;
        count += 1;
        idx = query.direction.next_index(i, len);
    }
    count.max(1)
}

const fn is_positive_finite(value: f32) -> bool {
    value.is_finite() && value > 0.0
}
