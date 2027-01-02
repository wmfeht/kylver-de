// SPDX-License-Identifier: MIT

mod choices;
mod ops;

use std::collections::VecDeque;

use kylver_services::portal_picker::{PortalPickerReply, PortalPickerService};
use serde::{Deserialize, Serialize};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};
use tokio::sync::oneshot;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum PickerAction {
    PickerCheckValidation {
        req_id: String,
        options_json: String,
        candidates_json: String,
        oversized_candidates: bool,
    },
    PickerEnqueue {
        req_id: String,
        allow_monitors: bool,
        allow_windows: bool,
        multiple: bool,
        allow_persist: bool,
    },
    PickerConfirm {
        req_id: String,
        selected: Vec<String>,
        persist: bool,
    },
    PickerCancel(String),
    PickerStop,
}

pub struct PickerApp {
    pub picker: PortalPickerService,
    pub picker_queue: VecDeque<String>,
    pub picker_rxs: Vec<(String, oneshot::Receiver<PortalPickerReply>)>,
    pub err: Option<(String, String)>,
}

pub struct PickerHost;

impl Host for PickerHost {
    type App = PickerApp;
    type Action = PickerAction;
    type Reply = ();
    type Snap = usize;

    fn open(&self, _ctx: &HostCtx) -> Result<PickerApp, Failure> {
        Ok(PickerApp {
            picker: PortalPickerService::offline(),
            picker_queue: VecDeque::new(),
            picker_rxs: Vec::new(),
            err: None,
        })
    }

    fn act(
        &self,
        app: &mut PickerApp,
        action: PickerAction,
        _ctx: &HostCtx,
    ) -> Result<(), Failure> {
        app.err = None;
        dispatch_action(app, action);
        Ok(())
    }

    fn observe(&self, app: &PickerApp, _ctx: &HostCtx) -> Option<usize> {
        Some(app.picker.snapshot().queue_len)
    }
}

fn dispatch_action(app: &mut PickerApp, action: PickerAction) {
    match action {
        PickerAction::PickerCheckValidation {
            req_id,
            options_json,
            candidates_json,
            oversized_candidates,
        } => ops::check_validation(
            app,
            &ops::ValidationInput {
                req_id,
                options_json,
                candidates_json,
                oversized_candidates,
            },
        ),
        PickerAction::PickerEnqueue {
            req_id,
            allow_monitors,
            allow_windows,
            multiple,
            allow_persist,
        } => ops::enqueue(
            app,
            ops::EnqueueInput {
                req_id,
                allow_monitors,
                allow_windows,
                multiple,
                allow_persist,
            },
        ),
        PickerAction::PickerConfirm {
            req_id,
            selected,
            persist,
        } => ops::confirm(app, &req_id, selected, persist),
        PickerAction::PickerCancel(req_id) => ops::cancel(app, &req_id),
        PickerAction::PickerStop => ops::stop(app),
    }
}

pub struct PortalPickerTest;

impl Test for PortalPickerTest {
    type State = ();
    type Action = PickerAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "portal-picker".to_owned(),
            description: Some("PortalPickerService validation and request lifecycle".to_owned()),
            max_steps: Some(25),
            ..TestInfo::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("picker", PickerHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<PickerAction>> {
        choices::all()
    }

    fn act(&self, w: &mut World<'_, ()>, action: PickerAction) -> Result<(), Failure> {
        w.send("picker", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        let app = w.app::<PickerApp>("picker");
        if let Some((ref name, ref msg)) = app.err {
            return Err(Failure::assert(name.clone(), msg.clone()));
        }
        ops::check_invariants(app)
    }
}
