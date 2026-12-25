// SPDX-License-Identifier: MIT

use std::collections::{HashMap, HashSet};
use std::num::NonZeroU32;

use kylver_protocol::automation::{Coverage, WindowReadiness, geometry::window_point_logical};

#[cfg(test)]
mod tests;

pub const PROVIDER_ATSPI: &str = "atspi";
pub const PATH_SEMANTIC: &str = "semantic";
pub const PATH_ANNOTATED_CAPTURE: &str = "annotated_capture";
pub const PATH_POINTER: &str = "pointer";
const GEOMETRY_TOLERANCE: f64 = 2.0;
const MAX_APP_ID_BYTES: usize = 128;
const CHROMIUM_REMEDY: &str =
    "Consider --force-renderer-accessibility=complete when starting Chromium or Electron.";
const GENERIC_FRAME_ONLY_REMEDY: &str =
    "Enable accessibility support in the target application before retrying.";

#[derive(Clone, Debug, PartialEq)]
pub struct GrantedWindow {
    pub target: String,
    pub pid: NonZeroU32,
    pub generation: u64,
    pub expected_generation: u64,
    pub app_id: Option<String>,
    pub bounds_logical: [f64; 4],
    pub window_geometry_offset: [f64; 2],
}

#[derive(Clone, Debug, PartialEq)]
pub struct AtSpiControl {
    pub object_path: String,
    pub role: String,
    pub name: Option<String>,
    pub actionable: bool,
    pub bounds_window_relative: Option<[f64; 4]>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AtSpiWindow {
    pub bus_name: String,
    pub object_path: String,
    pub pid: NonZeroU32,
    pub generation: u64,
    pub app_id: Option<String>,
    pub bounds_window_relative: Option<[f64; 4]>,
    pub controls: Vec<AtSpiControl>,
    pub ambiguous_subtree: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct AtSpiSnapshot {
    pub bus_reachable: bool,
    pub registry_reachable: bool,
    pub windows: Vec<AtSpiWindow>,
}

impl AtSpiSnapshot {
    pub fn available(windows: Vec<AtSpiWindow>) -> Self {
        Self {
            bus_reachable: true,
            registry_reachable: true,
            windows,
        }
    }

    pub fn unavailable() -> Self {
        Self::default()
    }

    pub fn reachable(&self) -> bool {
        self.bus_reachable && self.registry_reachable
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BindingReason {
    Bound,
    AtSpiUnavailable,
    AppAbsent,
    NoMatchingWindow,
    MultipleCandidates,
    ReusedIdentifier,
    StaleGeneration,
    AmbiguousSubtree,
    InvalidGeometry,
    FrameOnly,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BoundControl {
    pub object_path: String,
    pub role: String,
    pub name: Option<String>,
    pub bounds_logical: [f64; 4],
}

#[derive(Clone, Debug, PartialEq)]
pub struct WindowBinding {
    pub readiness: WindowReadiness,
    pub reason: BindingReason,
    pub actionable_marks_allowed: bool,
    pub remedy: Option<&'static str>,
    pub matched_bus_name: Option<String>,
    pub matched_object_path: Option<String>,
    pub controls: Vec<BoundControl>,
}

type AtSpiKey<'a> = (&'a str, &'a str);

pub fn classify_windows(granted: &[GrantedWindow], snapshot: &AtSpiSnapshot) -> Vec<WindowBinding> {
    if !snapshot.reachable() {
        return granted
            .iter()
            .map(|window| unreachable(window, BindingReason::AtSpiUnavailable))
            .collect();
    }
    let reused_targets = count_targets(granted);
    let reused_atspi = count_atspi_ids(&snapshot.windows);
    let mut results: Vec<_> = granted
        .iter()
        .map(|window| classify_one(window, snapshot, &reused_targets, &reused_atspi))
        .collect();
    downgrade_shared_bindings(&mut results);
    results
}

fn count_targets(granted: &[GrantedWindow]) -> HashMap<&str, usize> {
    let mut counts = HashMap::new();
    for window in granted {
        *counts.entry(window.target.as_str()).or_insert(0) += 1;
    }
    counts
}

fn count_atspi_ids(windows: &[AtSpiWindow]) -> HashMap<AtSpiKey<'_>, usize> {
    let mut counts = HashMap::new();
    for window in windows {
        *counts
            .entry((window.bus_name.as_str(), window.object_path.as_str()))
            .or_insert(0) += 1;
    }
    counts
}

fn downgrade_shared_bindings(results: &mut [WindowBinding]) {
    let mut counts: HashMap<(String, String), usize> = HashMap::new();
    for item in results.iter() {
        if let (Some(bus), Some(path)) = (&item.matched_bus_name, &item.matched_object_path) {
            *counts.entry((bus.clone(), path.clone())).or_insert(0) += 1;
        }
    }
    for item in results {
        let shared = item
            .matched_bus_name
            .as_ref()
            .zip(item.matched_object_path.as_ref())
            .is_some_and(|(bus, path)| {
                counts
                    .get(&(bus.clone(), path.clone()))
                    .copied()
                    .unwrap_or(0)
                    > 1
            });
        if shared {
            item.readiness.coverage = Coverage::Ambiguous;
            item.readiness.bounds_usable = false;
            item.readiness.paths.clear();
            item.reason = BindingReason::ReusedIdentifier;
            item.actionable_marks_allowed = false;
            item.remedy = None;
            item.matched_bus_name = None;
            item.matched_object_path = None;
            item.controls.clear();
        }
    }
}

fn classify_one(
    window: &GrantedWindow,
    snapshot: &AtSpiSnapshot,
    reused_targets: &HashMap<&str, usize>,
    reused_atspi: &HashMap<AtSpiKey<'_>, usize>,
) -> WindowBinding {
    if is_blank(&window.target) {
        return ambiguous(window, BindingReason::ReusedIdentifier);
    }
    if reused_targets
        .get(window.target.as_str())
        .copied()
        .unwrap_or(0)
        > 1
    {
        return ambiguous(window, BindingReason::ReusedIdentifier);
    }
    if window.generation != window.expected_generation {
        return ambiguous(window, BindingReason::StaleGeneration);
    }
    if !valid_window_frame(window) {
        return ambiguous(window, BindingReason::InvalidGeometry);
    }
    let pid_candidates: Vec<_> = snapshot
        .windows
        .iter()
        .filter(|cand| cand.pid == window.pid)
        .collect();
    if pid_candidates.is_empty() {
        return unreachable(window, BindingReason::AppAbsent);
    }
    let current: Vec<_> = pid_candidates
        .into_iter()
        .filter(|cand| cand.generation == window.expected_generation)
        .collect();
    if current.is_empty() {
        return ambiguous(window, BindingReason::StaleGeneration);
    }
    let compatible: Vec<_> = current
        .into_iter()
        .filter(|cand| compatible_app_id(window.app_id.as_deref(), cand.app_id.as_deref()))
        .collect();
    if compatible.is_empty() {
        return unreachable(window, BindingReason::NoMatchingWindow);
    }
    select_by_geometry(window, compatible, reused_atspi)
}

fn partition_by_geometry<'a>(
    window: &GrantedWindow,
    compatible: &[&'a AtSpiWindow],
) -> (Vec<&'a AtSpiWindow>, bool) {
    let mut matched = Vec::new();
    let mut has_unverified = false;
    for &cand in compatible {
        match measured_window_bounds(cand, window) {
            Some(bounds) if same_rect(bounds, window.bounds_logical) => matched.push(cand),
            Some(_) => {}
            None => has_unverified = true,
        }
    }
    (matched, has_unverified)
}

fn select_by_geometry(
    window: &GrantedWindow,
    compatible: Vec<&AtSpiWindow>,
    reused_atspi: &HashMap<AtSpiKey<'_>, usize>,
) -> WindowBinding {
    let (matched, has_unverified) = partition_by_geometry(window, &compatible);
    if compatible.len() > 1 && has_unverified {
        return ambiguous(window, BindingReason::MultipleCandidates);
    }
    if matched
        .iter()
        .any(|cand| is_reused_atspi(cand, reused_atspi))
    {
        return ambiguous(window, BindingReason::ReusedIdentifier);
    }
    match matched.as_slice() {
        [] if compatible.len() > 1 => ambiguous(window, BindingReason::MultipleCandidates),
        [] => ambiguous(window, BindingReason::InvalidGeometry),
        [cand] => bind_candidate(window, cand),
        _ => ambiguous(window, BindingReason::MultipleCandidates),
    }
}

fn is_reused_atspi(cand: &AtSpiWindow, reused_atspi: &HashMap<AtSpiKey<'_>, usize>) -> bool {
    let key = (cand.bus_name.as_str(), cand.object_path.as_str());
    reused_atspi.get(&key).copied().unwrap_or(0) > 1
}

fn bind_candidate(window: &GrantedWindow, cand: &AtSpiWindow) -> WindowBinding {
    if is_blank(&cand.bus_name) || is_blank(&cand.object_path) {
        return ambiguous(window, BindingReason::ReusedIdentifier);
    }
    if cand.ambiguous_subtree {
        return ambiguous(window, BindingReason::AmbiguousSubtree);
    }
    if has_duplicate_control_paths(&cand.controls) {
        return ambiguous(window, BindingReason::ReusedIdentifier);
    }
    let inner: Vec<_> = cand
        .controls
        .iter()
        .filter(|control| control.actionable && !is_frame_role(&control.role))
        .collect();
    if inner.is_empty() {
        return frame_only(window, cand);
    }
    let controls: Vec<_> = inner
        .into_iter()
        .filter_map(|control| transform_control(control, window))
        .collect();
    if controls.is_empty() {
        return ambiguous(window, BindingReason::InvalidGeometry);
    }
    complete(window, cand, controls)
}

fn is_blank(value: &str) -> bool {
    value.trim().is_empty()
}

fn has_duplicate_control_paths(controls: &[AtSpiControl]) -> bool {
    let mut seen = HashSet::new();
    controls
        .iter()
        .any(|control| is_blank(&control.object_path) || !seen.insert(control.object_path.as_str()))
}

fn transform_control(control: &AtSpiControl, window: &GrantedWindow) -> Option<BoundControl> {
    let rel = control.bounds_window_relative?;
    let origin = [window.bounds_logical[0], window.bounds_logical[1]];
    let bounds_logical = transform_rect(rel, origin, window.window_geometry_offset)?;
    if !rect_within(bounds_logical, window.bounds_logical) {
        return None;
    }
    Some(BoundControl {
        object_path: control.object_path.clone(),
        role: control.role.clone(),
        name: control.name.clone(),
        bounds_logical,
    })
}

fn measured_window_bounds(cand: &AtSpiWindow, window: &GrantedWindow) -> Option<[f64; 4]> {
    let rel = cand.bounds_window_relative?;
    let origin = [window.bounds_logical[0], window.bounds_logical[1]];
    transform_rect(rel, origin, window.window_geometry_offset)
}

fn valid_window_frame(window: &GrantedWindow) -> bool {
    valid_rect(window.bounds_logical)
        && window
            .window_geometry_offset
            .into_iter()
            .all(f64::is_finite)
}

fn valid_rect(rect: [f64; 4]) -> bool {
    let [_, _, w, h] = rect;
    rect.into_iter().all(f64::is_finite) && w > 0.0 && h > 0.0
}

fn transform_rect(rect: [f64; 4], origin: [f64; 2], offset: [f64; 2]) -> Option<[f64; 4]> {
    if !valid_rect(rect) || !offset.into_iter().all(f64::is_finite) {
        return None;
    }
    let [x, y, w, h] = rect;
    let [lx, ly] = window_point_logical(origin, [x, y], offset)?;
    let transformed = [lx, ly, w, h];
    ((lx + w).is_finite() && (ly + h).is_finite()).then_some(transformed)
}

fn same_rect(left: [f64; 4], right: [f64; 4]) -> bool {
    left.into_iter()
        .zip(right)
        .all(|(a, b)| (a - b).abs() <= GEOMETRY_TOLERANCE)
}

fn rect_within(inner: [f64; 4], outer: [f64; 4]) -> bool {
    let [inner_x, inner_y, inner_w, inner_h] = inner;
    let [ox, oy, ow, oh] = outer;
    let (ir, ib) = (inner_x + inner_w, inner_y + inner_h);
    let (or, ob) = (ox + ow, oy + oh);
    [ir, ib, or, ob].into_iter().all(f64::is_finite)
        && inner_x >= ox - GEOMETRY_TOLERANCE
        && inner_y >= oy - GEOMETRY_TOLERANCE
        && ir <= or + GEOMETRY_TOLERANCE
        && ib <= ob + GEOMETRY_TOLERANCE
}

fn compatible_app_id(expected: Option<&str>, candidate: Option<&str>) -> bool {
    match (expected, candidate) {
        (Some(a), Some(b)) => {
            a.eq_ignore_ascii_case(b)
                || matches_reverse_dns_basename(a, b)
                || matches_reverse_dns_basename(b, a)
        }
        _ => true,
    }
}

fn matches_reverse_dns_basename(reverse_dns: &str, bare: &str) -> bool {
    if bare.is_empty() || bare.contains('.') {
        return false;
    }
    reverse_dns
        .rsplit_once('.')
        .is_some_and(|(_, tail)| !tail.is_empty() && tail.eq_ignore_ascii_case(bare))
}

fn is_frame_role(role: &str) -> bool {
    matches!(
        role.to_ascii_lowercase().as_str(),
        "frame" | "window" | "application" | "desktop-frame" | "root-pane"
    )
}

fn sanitize_app_id(app_id: Option<&str>) -> Option<String> {
    let value = app_id?;
    let safe = !value.is_empty()
        && value.len() <= MAX_APP_ID_BYTES
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'+' | b':'));
    safe.then(|| value.to_owned())
}

fn is_chromium_family(app_id: Option<&str>) -> bool {
    app_id.is_some_and(|app| {
        let lower = app.to_ascii_lowercase();
        ["chromium", "chrome", "electron"]
            .iter()
            .any(|needle| lower.contains(needle))
    })
}

fn remedy_for(window: &GrantedWindow, cand: &AtSpiWindow) -> &'static str {
    if is_chromium_family(window.app_id.as_deref()) || is_chromium_family(cand.app_id.as_deref()) {
        CHROMIUM_REMEDY
    } else {
        GENERIC_FRAME_ONLY_REMEDY
    }
}

fn window_readiness(
    window: &GrantedWindow,
    coverage: Coverage,
    bounds_usable: bool,
    paths: Vec<String>,
) -> WindowReadiness {
    WindowReadiness {
        target: window.target.clone(),
        app_id: sanitize_app_id(window.app_id.as_deref()),
        provider: PROVIDER_ATSPI.to_owned(),
        coverage,
        bounds_usable,
        paths,
    }
}

fn complete(
    window: &GrantedWindow,
    cand: &AtSpiWindow,
    controls: Vec<BoundControl>,
) -> WindowBinding {
    WindowBinding {
        readiness: window_readiness(
            window,
            Coverage::Complete,
            true,
            vec![
                PATH_SEMANTIC.to_owned(),
                PATH_ANNOTATED_CAPTURE.to_owned(),
                PATH_POINTER.to_owned(),
            ],
        ),
        reason: BindingReason::Bound,
        actionable_marks_allowed: true,
        remedy: None,
        matched_bus_name: Some(cand.bus_name.clone()),
        matched_object_path: Some(cand.object_path.clone()),
        controls,
    }
}

fn frame_only(window: &GrantedWindow, cand: &AtSpiWindow) -> WindowBinding {
    WindowBinding {
        readiness: window_readiness(
            window,
            Coverage::FrameOnly,
            true,
            vec![PATH_POINTER.to_owned()],
        ),
        reason: BindingReason::FrameOnly,
        actionable_marks_allowed: false,
        remedy: Some(remedy_for(window, cand)),
        matched_bus_name: Some(cand.bus_name.clone()),
        matched_object_path: Some(cand.object_path.clone()),
        controls: Vec::new(),
    }
}

fn ambiguous(window: &GrantedWindow, reason: BindingReason) -> WindowBinding {
    WindowBinding {
        readiness: window_readiness(window, Coverage::Ambiguous, false, Vec::new()),
        reason,
        actionable_marks_allowed: false,
        remedy: None,
        matched_bus_name: None,
        matched_object_path: None,
        controls: Vec::new(),
    }
}

fn unreachable(window: &GrantedWindow, reason: BindingReason) -> WindowBinding {
    WindowBinding {
        readiness: window_readiness(window, Coverage::Unreachable, false, Vec::new()),
        reason,
        actionable_marks_allowed: false,
        remedy: None,
        matched_bus_name: None,
        matched_object_path: None,
        controls: Vec::new(),
    }
}
