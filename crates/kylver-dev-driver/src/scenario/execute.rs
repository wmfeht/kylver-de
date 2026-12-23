// SPDX-License-Identifier: MIT

use anyhow::{Context, Result, ensure};
use kylver_protocol::automation::{HelloRequest, Operation, VERSION, command::DesktopAction};
use serde_json::{Value, json};

use super::headless::{Run, Step};
use super::scene::{Bindings, Scene};
use crate::isolated::Isolated;

pub(super) fn headless(run: &Run) -> Result<()> {
    let hello = HelloRequest {
        version: VERSION,
        timing: Some(run.timing),
        request: ["inspect", "window_manage", "desktop_manage"]
            .map(String::from)
            .to_vec(),
        client_name: None,
        dry_run: false,
        journal: false,
    };
    let (mut host, _) = Isolated::open(hello, run.clients, vec![], None).map_err(|code| {
        anyhow::anyhow!("{}:1 failed to start headless host ({code:?})", run.name())
    })?;
    run_steps(run, |op, args| {
        host.route(op, args)
            .map_err(|code| anyhow::anyhow!("{op:?} refused ({code:?})"))
    })
}

type Route<'a> = dyn FnMut(Operation, Value) -> Result<Value> + 'a;

fn run_steps(run: &Run, mut route: impl FnMut(Operation, Value) -> Result<Value>) -> Result<()> {
    let mut bindings = Bindings::default();
    let mut failures = Vec::new();
    for (index, step) in run.steps.iter().enumerate() {
        let line = index + 2;
        let assertion = matches!(step, Step::Expect { .. });
        if !failures.is_empty() && !assertion {
            break;
        }
        if let Err(error) = dispatch(&mut route, &mut bindings, line, step) {
            failures.push(format!("{}:{line} {error:#}", run.name()));
            if !assertion {
                break;
            }
        }
    }
    ensure!(failures.is_empty(), "{}", failures.join("\n"));
    Ok(())
}

fn snapshot(route: &mut Route<'_>) -> Result<Scene> {
    Ok(serde_json::from_value(route(
        Operation::DesktopSnapshot,
        json!({}),
    )?)?)
}

fn dispatch(
    route: &mut Route<'_>,
    bindings: &mut Bindings,
    line: usize,
    step: &Step,
) -> Result<()> {
    match step {
        Step::Remember { remember, alias } => bindings.remember(&snapshot(route)?, remember, alias),
        Step::Window { window } => {
            let target = bindings.get(&window.target)?;
            let args = json!({"window":target,"action":window.action});
            manage(route, Operation::WindowManage, line, args)
        }
        Step::Desktop { desktop } => {
            let mut args = serde_json::to_value(desktop)?;
            if let DesktopAction::SwitchWorkspace { output, .. }
            | DesktopAction::SetLayout { output, .. }
            | DesktopAction::CycleLayout { output } = desktop
            {
                args["output"] = json!(bindings.get(output)?);
            }
            manage(route, Operation::DesktopManage, line, args)
        }
        Step::Settle { settle } => {
            let args = json!({"until":{"settled":true},"timeout_ms":settle.timeout_ms});
            let scene: Scene = serde_json::from_value(route(Operation::UiWait, args)?)?;
            ensure!(scene.settled(), "desktop still moving");
            Ok(())
        }
        Step::Expect { expect, message } => {
            let result = snapshot(route).and_then(|scene| scene.matches(expect, bindings));
            ensure!(result.with_context(|| message.clone())?, "{message}");
            Ok(())
        }
    }
}

fn manage(route: &mut Route<'_>, op: Operation, line: usize, mut args: Value) -> Result<()> {
    args["request_id"] = json!(format!("line-{line}"));
    let result = route(op, args)?;
    ensure!(
        result["status"] == "accepted" && result["delivered"] == true,
        "{op:?} delivery unconfirmed"
    );
    Ok(())
}
