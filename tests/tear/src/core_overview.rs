use std::collections::BTreeMap;

use kylver_core::{
    Action, CompositorState, MAX_OVERVIEW_FILTER_CHARS, OverviewState, Size, WindowId,
    compute_overview_poses, derive_overview_cards, filter_overview_items, hit_test_card_or_label,
    match_overview_window, reduce,
};
use serde::{Deserialize, Serialize};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum OverviewModelAction {
    // Pure overview module exercises
    PureAddWindow {
        title: String,
        app_id: String,
        w: i32,
        h: i32,
    },
    PureRemoveWindow(u64),
    PureSetFilter(String),
    PureSelectIndex(Option<usize>),
    PureHoverIndex(Option<usize>),
    PureSetManualPan {
        enabled: bool,
        camera_x: i32,
    },
    PureSetOutput {
        w: i32,
        h: i32,
        top_inset: i32,
    },
    PureSetZoom(i32),
    // CompositorState overview reducer actions
    CompToggleOverview,
    CompAddWindow {
        title: String,
        app_id: String,
    },
    CompSelectDelta(i32),
    CompSelectIndex(usize),
    CompSelectWindow(u64),
    CompHoverWindow(Option<u64>),
    CompPanCamera(i32),
    CompFilterAppend(String),
    CompFilterPop,
    CompFilterPopWord,
    CompFilterClear,
    CompSetFilter(String),
    CompCloseOverview(bool),
}

pub struct OverviewApp {
    pub next_id: u64,
    pub meta: BTreeMap<WindowId, (String, String)>,
    pub sizes: BTreeMap<WindowId, (f32, f32)>,
    pub output_size: Size,
    pub top_inset: i32,
    pub overview: OverviewState,
    pub comp: CompositorState,
    pub err: Option<(String, String)>,
}

#[derive(Clone, Debug, Serialize)]
pub struct OverviewSnap {
    pub pure_all_count: usize,
    pub pure_filtered_count: usize,
    pub pure_selected: Option<u64>,
    pub comp_overview_active: bool,
    pub comp_filter_len: usize,
}

pub struct OverviewHost;

impl Host for OverviewHost {
    type App = OverviewApp;
    type Action = OverviewModelAction;
    type Reply = ();
    type Snap = OverviewSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<OverviewApp, Failure> {
        let mut comp = CompositorState::new(Size::new(1920, 1080));
        let w1 = comp.allocate_window_id();
        let _ = reduce(&mut comp, Action::WindowAdded { id: w1 });
        let _ = reduce(
            &mut comp,
            Action::WindowMetadataChanged {
                id: w1,
                app_id: "foot".to_owned(),
                title: "Terminal".to_owned(),
            },
        );
        let w2 = comp.allocate_window_id();
        let _ = reduce(&mut comp, Action::WindowAdded { id: w2 });
        let _ = reduce(
            &mut comp,
            Action::WindowMetadataChanged {
                id: w2,
                app_id: "org.mozilla.firefox".to_owned(),
                title: "GitHub - PRs".to_owned(),
            },
        );
        Ok(OverviewApp {
            next_id: 1,
            meta: BTreeMap::new(),
            sizes: BTreeMap::new(),
            output_size: Size::new(1920, 1080),
            top_inset: 30,
            overview: OverviewState {
                active: true,
                ..OverviewState::default()
            },
            comp,
            err: None,
        })
    }

    fn act(
        &self,
        app: &mut OverviewApp,
        action: OverviewModelAction,
        _ctx: &HostCtx,
    ) -> Result<(), Failure> {
        app.err = None;
        match action {
            OverviewModelAction::PureAddWindow {
                title,
                app_id,
                w,
                h,
            } => {
                if app.overview.all_items.len() >= 12 {
                    return Ok(());
                }
                let id = WindowId(app.next_id);
                app.next_id += 1;
                app.meta.insert(id, (title, app_id));
                app.sizes.insert(id, (w as f32, h as f32));
                app.overview.all_items.push(id);
                reapply_pure_filter(app);
            }
            OverviewModelAction::PureRemoveWindow(raw_id) => {
                let id = WindowId(raw_id);
                app.meta.remove(&id);
                app.sizes.remove(&id);
                app.overview.all_items.retain(|&w| w != id);
                reapply_pure_filter(app);
            }
            OverviewModelAction::PureSetFilter(q) => {
                app.overview.filter_query = q;
                reapply_pure_filter(app);
            }
            OverviewModelAction::PureSelectIndex(opt) => {
                app.overview.selected = opt.and_then(|i| app.overview.items.get(i).copied());
            }
            OverviewModelAction::PureHoverIndex(opt) => {
                app.overview.hovered = opt.and_then(|i| app.overview.items.get(i).copied());
            }
            OverviewModelAction::PureSetManualPan { enabled, camera_x } => {
                app.overview.manual_pan = enabled;
                app.overview.camera_x = camera_x as f32;
            }
            OverviewModelAction::PureSetOutput { w, h, top_inset } => {
                app.output_size = Size::new(w, h);
                app.top_inset = top_inset;
            }
            OverviewModelAction::PureSetZoom(pct) => {
                app.overview.zoom = pct as f32 / 100.0;
            }
            OverviewModelAction::CompToggleOverview => {
                let _ = reduce(&mut app.comp, Action::ToggleOverview);
            }
            OverviewModelAction::CompAddWindow { title, app_id } => {
                if app.comp.window_order().len() < 10 {
                    let id = app.comp.allocate_window_id();
                    let _ = reduce(&mut app.comp, Action::WindowAdded { id });
                    let _ = reduce(
                        &mut app.comp,
                        Action::WindowMetadataChanged { id, app_id, title },
                    );
                }
            }
            OverviewModelAction::CompSelectDelta(d) => {
                let _ = reduce(&mut app.comp, Action::OverviewSelectDelta(d));
            }
            OverviewModelAction::CompSelectIndex(idx) => {
                let _ = reduce(&mut app.comp, Action::OverviewSelectIndex(idx));
            }
            OverviewModelAction::CompSelectWindow(id) => {
                let _ = reduce(&mut app.comp, Action::OverviewSelectWindow(WindowId(id)));
            }
            OverviewModelAction::CompHoverWindow(opt) => {
                let _ = reduce(
                    &mut app.comp,
                    Action::OverviewHoverWindow(opt.map(WindowId)),
                );
            }
            OverviewModelAction::CompPanCamera(dx) => {
                let _ = reduce(&mut app.comp, Action::OverviewPanCamera(dx as f32));
            }
            OverviewModelAction::CompFilterAppend(s) => {
                let _ = reduce(&mut app.comp, Action::OverviewFilterAppend(s));
            }
            OverviewModelAction::CompFilterPop => {
                let _ = reduce(&mut app.comp, Action::OverviewFilterPop);
            }
            OverviewModelAction::CompFilterPopWord => {
                let _ = reduce(&mut app.comp, Action::OverviewFilterPopWord);
            }
            OverviewModelAction::CompFilterClear => {
                let _ = reduce(&mut app.comp, Action::OverviewFilterClear);
            }
            OverviewModelAction::CompSetFilter(s) => {
                let _ = reduce(&mut app.comp, Action::OverviewSetFilter(s));
            }
            OverviewModelAction::CompCloseOverview(confirm) => {
                let mode = if confirm {
                    kylver_core::CloseOverviewMode::Confirm
                } else {
                    kylver_core::CloseOverviewMode::Cancel
                };
                let _ = reduce(&mut app.comp, Action::CloseOverview { mode });
            }
        }
        Ok(())
    }

    fn observe(&self, app: &OverviewApp, _ctx: &HostCtx) -> Option<OverviewSnap> {
        Some(OverviewSnap {
            pure_all_count: app.overview.all_items.len(),
            pure_filtered_count: app.overview.items.len(),
            pure_selected: app.overview.selected.map(|w| w.0),
            comp_overview_active: app.comp.overview().active,
            comp_filter_len: app.comp.overview().filter_query.chars().count(),
        })
    }
}

fn reapply_pure_filter(app: &mut OverviewApp) {
    let res = filter_overview_items(
        &app.overview.all_items,
        &app.overview.filter_query,
        app.overview.selected,
        app.overview.hovered,
        |id| app.meta.get(&id).map(|(t, a)| (t.as_str(), a.as_str())),
    );
    app.overview.items = res.items;
    app.overview.selected = res.selected;
    app.overview.hovered = res.hovered;
}

pub struct CoreOverviewTest;

impl Test for CoreOverviewTest {
    type State = ();
    type Action = OverviewModelAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "core_overview".to_owned(),
            description: Some("kylver-core::overview filter/ranking, zero-reflow geometry, card derivation, hit-testing, and compositor overview reducer".to_owned()),
            max_steps: Some(20),
            bug: None,
            services: None,
            hosts: vec!["ov".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("ov", OverviewHost)
    }

    fn state(&self) -> () {}

    fn choices(&self, w: &World<'_, ()>) -> Vec<Choice<OverviewModelAction>> {
        let app = w.app::<OverviewApp>("ov");
        let mut out = Vec::new();

        for (title, app_id, ww, hh) in [
            ("Terminal", "foot", 1200, 800),
            ("GitHub - PRs", "org.mozilla.firefox", 1600, 900),
            ("overview.rs", "code-oss", 1400, 900),
            ("Übung 1", "dev/my_tool", 600, 400),
            ("Tiny", "tiny.app", 0, -20),
        ] {
            out.push(Choice::exact(OverviewModelAction::PureAddWindow {
                title: title.to_owned(),
                app_id: app_id.to_owned(),
                w: ww,
                h: hh,
            }));
            out.push(Choice::exact(OverviewModelAction::CompAddWindow {
                title: title.to_owned(),
                app_id: app_id.to_owned(),
            }));
        }

        for &id in &app.overview.all_items {
            out.push(Choice::exact(OverviewModelAction::PureRemoveWindow(id.0)));
        }

        for q in [
            "",
            "   ",
            "fire",
            "code oss",
            "übung",
            "github firefox",
            "zzzz",
        ] {
            out.push(Choice::exact(OverviewModelAction::PureSetFilter(
                q.to_owned(),
            )));
            out.push(Choice::exact(OverviewModelAction::CompSetFilter(
                q.to_owned(),
            )));
        }

        for idx in [None, Some(0), Some(1), Some(3), Some(99)] {
            out.push(Choice::exact(OverviewModelAction::PureSelectIndex(idx)));
            out.push(Choice::exact(OverviewModelAction::PureHoverIndex(idx)));
        }

        for (enabled, cam) in [(false, 0), (true, -5000), (true, 0), (true, 50000)] {
            out.push(Choice::exact(OverviewModelAction::PureSetManualPan {
                enabled,
                camera_x: cam,
            }));
        }

        for (ww, hh, top) in [
            (1920, 1080, 30),
            (120, 90, 20),
            (40, 40, 100),
            (3840, 2160, 0),
        ] {
            out.push(Choice::exact(OverviewModelAction::PureSetOutput {
                w: ww,
                h: hh,
                top_inset: top,
            }));
        }

        for z in [-50, 0, 30, 52, 65, 200] {
            out.push(Choice::exact(OverviewModelAction::PureSetZoom(z)));
        }

        out.push(Choice::exact(OverviewModelAction::CompToggleOverview).weight(3));
        out.push(Choice::exact(OverviewModelAction::CompSelectDelta(1)));
        out.push(Choice::exact(OverviewModelAction::CompSelectDelta(-1)));
        out.push(Choice::exact(OverviewModelAction::CompSelectIndex(0)));
        out.push(Choice::exact(OverviewModelAction::CompSelectIndex(99)));
        out.push(Choice::exact(OverviewModelAction::CompSelectWindow(1)));
        out.push(Choice::exact(OverviewModelAction::CompHoverWindow(Some(1))));
        out.push(Choice::exact(OverviewModelAction::CompHoverWindow(None)));
        out.push(Choice::exact(OverviewModelAction::CompPanCamera(120)));
        out.push(Choice::exact(OverviewModelAction::CompPanCamera(-250)));
        out.push(Choice::exact(OverviewModelAction::CompFilterAppend(
            "fire ".to_owned(),
        )));
        out.push(Choice::exact(OverviewModelAction::CompFilterAppend(
            "fox\n\t".to_owned(),
        )));
        out.push(Choice::exact(OverviewModelAction::CompFilterAppend(
            " ".repeat(140),
        )));
        out.push(Choice::exact(OverviewModelAction::CompFilterPop));
        out.push(Choice::exact(OverviewModelAction::CompFilterPopWord));
        out.push(Choice::exact(OverviewModelAction::CompFilterClear));
        out.push(Choice::exact(OverviewModelAction::CompCloseOverview(true)));
        out.push(Choice::exact(OverviewModelAction::CompCloseOverview(false)));

        out
    }

    fn act(&self, w: &mut World<'_, ()>, action: OverviewModelAction) -> Result<(), Failure> {
        w.send("ov", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        let app = w.app::<OverviewApp>("ov");
        if let Some((ref name, ref msg)) = app.err {
            return Err(Failure::assert(name.clone(), msg.clone()));
        }

        // 1. Verify filter_overview_items matches match_overview_window exactly & preserves order.
        let expected_items: Vec<WindowId> = app
            .overview
            .all_items
            .iter()
            .copied()
            .filter(|id| {
                let (t, a) = app
                    .meta
                    .get(id)
                    .map(|(t, a)| (t.as_str(), a.as_str()))
                    .unwrap_or(("", ""));
                match_overview_window(&app.overview.filter_query, t, a)
            })
            .collect();
        if app.overview.items != expected_items {
            return Err(Failure::assert(
                "filter-matches-predicate-and-order",
                format!(
                    "filtered items {:?} != expected {:?}",
                    app.overview.items, expected_items
                ),
            ));
        }
        if let Some(sel) = app.overview.selected
            && !app.overview.items.contains(&sel)
        {
            return Err(Failure::assert(
                "selected-in-filtered-items",
                format!("selected {sel:?} not in {:?}", app.overview.items),
            ));
        }
        if let Some(hov) = app.overview.hovered
            && !app.overview.items.contains(&hov)
        {
            return Err(Failure::assert(
                "hovered-in-filtered-items",
                format!("hovered {hov:?} not in {:?}", app.overview.items),
            ));
        }

        // 2. Verify compute_overview_poses zero-reflow, finiteness, ordering, alignment, derive_overview_cards, and hit-testing.
        let layout =
            compute_overview_poses(&app.overview, &app.sizes, app.output_size, app.top_inset);
        if !layout.camera_x.is_finite() {
            return Err(Failure::assert(
                "overview-camera-finite",
                format!("camera_x is not finite: {}", layout.camera_x),
            ));
        }
        if layout.cards.len() != app.overview.items.len()
            || layout.poses.len() != app.overview.items.len()
        {
            return Err(Failure::assert(
                "overview-card-pose-count",
                format!(
                    "cards={} poses={} items={}",
                    layout.cards.len(),
                    layout.poses.len(),
                    app.overview.items.len()
                ),
            ));
        }

        let mut baseline_y: Option<f32> = None;
        for (i, card) in layout.cards.iter().enumerate() {
            let wid = card.window_id().ok_or_else(|| {
                Failure::assert(
                    "overview-card-window-id",
                    format!("expected window card, got {:?}", card.item),
                )
            })?;
            let pose = layout.poses.get(&wid).ok_or_else(|| {
                Failure::assert(
                    "overview-pose-present",
                    format!("missing pose for {:?}", wid),
                )
            })?;
            // Zero-reflow check
            if let Some(&(rw, rh)) = app.sizes.get(&wid) {
                let exp_w = rw.max(1.0);
                let exp_h = rh.max(1.0);
                if (pose.rect.width - exp_w).abs() > 1e-4 || (pose.rect.height - exp_h).abs() > 1e-4
                {
                    return Err(Failure::assert(
                        "overview-zero-reflow",
                        format!(
                            "logical size changed for {:?}: ({}, {}) != ({exp_w}, {exp_h})",
                            wid, pose.rect.width, pose.rect.height
                        ),
                    ));
                }
            }
            // Finite & positive geometry
            if !pose.rect.x.is_finite()
                || !pose.rect.y.is_finite()
                || !pose.scale.is_finite()
                || pose.scale <= 0.0
                || !card.visual_rect.x.is_finite()
                || !card.visual_rect.y.is_finite()
                || card.visual_rect.width <= 0.0
                || card.visual_rect.height <= 0.0
                || !card.label_rect.x.is_finite()
                || !card.label_rect.y.is_finite()
            {
                return Err(Failure::assert(
                    "overview-geometry-finite",
                    format!(
                        "non-finite or non-positive geometry for {:?}: pose={pose:?}, card={card:?}",
                        wid
                    ),
                ));
            }
            // Shared bottom baseline
            let bottom = card.visual_rect.y + card.visual_rect.height;
            if let Some(base) = baseline_y {
                if (bottom - base).abs() > 1e-2 {
                    return Err(Failure::assert(
                        "overview-shared-baseline",
                        format!("card bottom {bottom} != baseline {base}"),
                    ));
                }
            } else {
                baseline_y = Some(bottom);
            }
            // Label below card
            if card.label_rect.y < bottom - 1e-3 {
                return Err(Failure::assert(
                    "overview-label-below-card",
                    format!("label_rect.y {} < card bottom {bottom}", card.label_rect.y),
                ));
            }
            // Non-overlapping horizontally with previous card
            if i > 0 {
                let prev = &layout.cards[i - 1];
                let prev_right = prev.visual_rect.x + prev.visual_rect.width;
                if prev_right > card.visual_rect.x + 1e-2 {
                    return Err(Failure::assert(
                        "overview-cards-non-overlapping",
                        format!(
                            "card {} right {prev_right} overlaps card {} left {}",
                            i - 1,
                            i,
                            card.visual_rect.x
                        ),
                    ));
                }
            }
            // Hit-test at card center must hit this exact card
            let cx = card.visual_rect.x + card.visual_rect.width * 0.5;
            let cy = card.visual_rect.y + card.visual_rect.height * 0.5;
            let hit = layout.hit_test_card_or_label(cx, cy);
            if hit != Some(wid) {
                return Err(Failure::assert(
                    "overview-hit-test-center",
                    format!(
                        "hit_test({cx}, {cy}) = {hit:?}, expected Some({:?})",
                        wid
                    ),
                ));
            }
        }

        // 3. derive_overview_cards must agree with compute_overview_poses.cards
        let derived = derive_overview_cards(&app.overview, &layout.poses);
        if derived.len() != layout.cards.len() {
            return Err(Failure::assert(
                "derive-cards-len-match",
                format!("derived {} != layout {}", derived.len(), layout.cards.len()),
            ));
        }
        for (d, c) in derived.iter().zip(layout.cards.iter()) {
            if d.item != c.item
                || d.selected != c.selected
                || d.hovered != c.hovered
                || (d.visual_rect.x - c.visual_rect.x).abs() > 1e-2
                || (d.visual_rect.y - c.visual_rect.y).abs() > 1e-2
                || (d.visual_rect.width - c.visual_rect.width).abs() > 1e-2
                || (d.visual_rect.height - c.visual_rect.height).abs() > 1e-2
                || (d.label_rect.x - c.label_rect.x).abs() > 1e-2
                || (d.label_rect.y - c.label_rect.y).abs() > 1e-2
            {
                return Err(Failure::assert(
                    "derive-cards-geometry-match",
                    format!("derive_overview_cards disagreed:\n derived={d:?}\n layout={c:?}"),
                ));
            }
        }

        // 4. hit_test far outside must return None
        if hit_test_card_or_label(&layout.cards, -1e6, -1e6).is_some() {
            return Err(Failure::assert(
                "overview-hit-test-miss",
                "hit_test(-1e6, -1e6) unexpectedly hit a card",
            ));
        }

        // 5. CompositorState overview invariants
        let comp_ov = app.comp.overview();
        if comp_ov.filter_query.chars().count() > MAX_OVERVIEW_FILTER_CHARS {
            return Err(Failure::assert(
                "comp-overview-filter-cap",
                format!(
                    "filter_query exceeded {MAX_OVERVIEW_FILTER_CHARS}: {}",
                    comp_ov.filter_query.chars().count()
                ),
            ));
        }
        if comp_ov.filter_query.chars().any(char::is_control) {
            return Err(Failure::assert(
                "comp-overview-filter-no-control",
                format!(
                    "control chars leaked into filter_query: {:?}",
                    comp_ov.filter_query
                ),
            ));
        }
        if comp_ov.active {
            if !comp_ov.camera_x.is_finite() {
                return Err(Failure::assert(
                    "comp-overview-camera-finite",
                    "compositor overview camera_x became non-finite",
                ));
            }
            if let Some(sel) = comp_ov.selected
                && !comp_ov.items.contains(&sel)
            {
                return Err(Failure::assert(
                    "comp-overview-selected-in-items",
                    format!(
                        "comp overview selected {sel:?} not in items {:?}",
                        comp_ov.items
                    ),
                ));
            }
            if let Some(hov) = comp_ov.hovered
                && !comp_ov.items.contains(&hov)
            {
                return Err(Failure::assert(
                    "comp-overview-hovered-in-items",
                    format!(
                        "comp overview hovered {hov:?} not in items {:?}",
                        comp_ov.items
                    ),
                ));
            }
        }

        Ok(())
    }
}
