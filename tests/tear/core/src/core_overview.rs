// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;

mod layout;

use kylver_core::{
    Action, CompositorState, MAX_OVERVIEW_FILTER_CHARS, OverviewState, Size, WindowId,
    filter_overview_items, match_overview_window, reduce,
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

fn add_window(comp: &mut CompositorState, title: String, app_id: String) {
    let id = comp.allocate_window_id();
    let _ = reduce(comp, Action::WindowAdded { id });
    let _ = reduce(comp, Action::WindowMetadataChanged { id, app_id, title });
}

impl OverviewApp {
    fn remove_pure_window(&mut self, id: WindowId) {
        self.meta.remove(&id);
        self.sizes.remove(&id);
        self.overview.all_items.retain(|&w| w != id);
        reapply_pure_filter(self);
    }

    fn dispatch(&mut self, action: Action) {
        let _ = reduce(&mut self.comp, action);
    }

    fn add_pure_window(&mut self, title: String, app_id: String, (w, h): (i32, i32)) {
        if self.overview.all_items.len() >= 12 {
            return;
        }
        let id = WindowId(self.next_id);
        self.next_id += 1;
        self.meta.insert(id, (title, app_id));
        self.sizes.insert(id, (w as f32, h as f32));
        self.overview.all_items.push(id);
        reapply_pure_filter(self);
    }
}

pub struct OverviewHost;

impl Host for OverviewHost {
    type App = OverviewApp;
    type Action = OverviewModelAction;
    type Reply = ();
    type Snap = OverviewSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<OverviewApp, Failure> {
        let mut comp = CompositorState::new(Size::new(1920, 1080));
        add_window(&mut comp, "Terminal".to_owned(), "foot".to_owned());
        add_window(
            &mut comp,
            "GitHub - PRs".to_owned(),
            "org.mozilla.firefox".to_owned(),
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
        use OverviewModelAction::*;
        app.err = None;
        match action {
            PureAddWindow {
                title,
                app_id,
                w,
                h,
            } => app.add_pure_window(title, app_id, (w, h)),
            PureRemoveWindow(raw_id) => app.remove_pure_window(WindowId(raw_id)),
            PureSetFilter(q) => {
                app.overview.filter_query = q;
                reapply_pure_filter(app);
            }
            PureSelectIndex(opt) => {
                app.overview.selected = opt.and_then(|i| app.overview.items.get(i).copied());
            }
            PureHoverIndex(opt) => {
                app.overview.hovered = opt.and_then(|i| app.overview.items.get(i).copied());
            }
            PureSetManualPan { enabled, camera_x } => {
                app.overview.manual_pan = enabled;
                app.overview.camera_x = camera_x as f32;
            }
            PureSetOutput { w, h, top_inset } => {
                app.output_size = Size::new(w, h);
                app.top_inset = top_inset;
            }
            PureSetZoom(pct) => {
                app.overview.zoom = pct as f32 / 100.0;
            }
            CompToggleOverview => app.dispatch(Action::ToggleOverview),
            CompAddWindow { title, app_id } => {
                if app.comp.window_order().len() < 10 {
                    add_window(&mut app.comp, title, app_id);
                }
            }
            CompSelectDelta(d) => app.dispatch(Action::OverviewSelectDelta(d)),
            CompSelectIndex(idx) => app.dispatch(Action::OverviewSelectIndex(idx)),
            CompSelectWindow(id) => app.dispatch(Action::OverviewSelectWindow(WindowId(id))),
            CompHoverWindow(opt) => app.dispatch(Action::OverviewHoverWindow(opt.map(WindowId))),
            CompPanCamera(dx) => app.dispatch(Action::OverviewPanCamera(dx as f32)),
            CompFilterAppend(s) => app.dispatch(Action::OverviewFilterAppend(s)),
            CompFilterPop => app.dispatch(Action::OverviewFilterPop),
            CompFilterPopWord => app.dispatch(Action::OverviewFilterPopWord),
            CompFilterClear => app.dispatch(Action::OverviewFilterClear),
            CompSetFilter(s) => app.dispatch(Action::OverviewSetFilter(s)),
            CompCloseOverview(confirm) => {
                let mode = if confirm {
                    kylver_core::CloseOverviewMode::Confirm
                } else {
                    kylver_core::CloseOverviewMode::Cancel
                };
                app.dispatch(Action::CloseOverview { mode });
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

    fn state(&self) {}

    fn choices(&self, w: &World<'_, ()>) -> Vec<Choice<OverviewModelAction>> {
        let app = w.app::<OverviewApp>("ov");
        let mut out = Vec::new();

        window_choices(app, &mut out);
        pure_layout_choices(&mut out);
        compositor_choices(&mut out);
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

        check_filtered_items(app)?;
        layout::check(app)?;
        check_compositor(app.comp.overview())
    }
}

fn window_choices(app: &OverviewApp, out: &mut Vec<Choice<OverviewModelAction>>) {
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
}
fn pure_layout_choices(out: &mut Vec<Choice<OverviewModelAction>>) {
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
}
fn compositor_choices(out: &mut Vec<Choice<OverviewModelAction>>) {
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
}

fn check_filtered_items(app: &OverviewApp) -> Result<(), Failure> {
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
                .map_or(("", ""), |(t, a)| (t.as_str(), a.as_str()));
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
    Ok(())
}

fn check_compositor(comp_ov: &OverviewState) -> Result<(), Failure> {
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
        check_active_overview(comp_ov)?;
    }
    Ok(())
}

fn check_active_overview(comp_ov: &OverviewState) -> Result<(), Failure> {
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
    Ok(())
}
