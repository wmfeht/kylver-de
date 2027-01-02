// SPDX-License-Identifier: MIT

use kylver_core::{Action, WindowId};

use super::{ConnectedApp, ConnectedObserver, Failure, MiniEnv, ToplevelState, check, no_err};

#[derive(Debug, PartialEq, Eq)]
enum Visibility {
    Focused,
    Minimized,
    Stashed,
}

fn expect_visibility(
    env: &MiniEnv,
    obs: &ConnectedObserver,
    id: WindowId,
    expected: Visibility,
) -> Result<(), Failure> {
    let window = env
        .state
        .core
        .window(id)
        .ok_or_else(|| Failure::assert("min-window", "window disappeared"))?;
    let handle = obs
        .data
        .ft
        .by_title("Minimize")
        .ok_or_else(|| Failure::assert("min-handle", "foreign handle disappeared"))?;
    let focused = env.state.core.focused_window() == Some(id);
    let core = (window.minimized, window.stashed, focused);
    let wire = (
        handle.states.contains(&ToplevelState::Minimized),
        handle.states.contains(&ToplevelState::Activated),
    );
    let minimized = expected == Visibility::Minimized;
    let active = expected == Visibility::Focused;
    check(
        core == (minimized, expected == Visibility::Stashed, active) && wire == (minimized, active),
        "min-visibility",
        format!(
            "expected {expected:?}, got (minimized, stashed, focused)={core:?}, wlr={:?}",
            handle.states
        ),
    )
}

pub(super) fn probe_minimize() -> Result<(), Failure> {
    probe_mapped()?;
    probe_initial_minimize_and_limbo()
}

fn probe_mapped() -> Result<(), Failure> {
    let mut env = MiniEnv::new("probe-minimize")?;
    let mut app = ConnectedApp::connect(&mut env.display)?;
    let mut obs = ConnectedObserver::connect_pair(&mut env.display, true, true, Some(3))?;
    no_err("min-init", env.pump_app_obs(&mut app, &mut obs))?;
    let window = app.create_window("Minimize", "org.tear.Minimize", None, true)?;
    no_err("min-map", env.pump_app_obs(&mut app, &mut obs))?;
    let id = *env.state.windows.keys().next().unwrap();
    expect_visibility(&env, &obs, id, Visibility::Focused)?;
    let handle = obs
        .data
        .ft
        .by_title("Minimize")
        .unwrap()
        .handle
        .clone()
        .unwrap();

    window.toplevel.set_minimized();
    no_err("min-xdg", env.pump_app_obs(&mut app, &mut obs))?;
    expect_visibility(&env, &obs, id, Visibility::Minimized)?;
    env.state.dispatch(Action::FocusWindow { id });
    no_err("min-focus", env.pump_app_obs(&mut app, &mut obs))?;
    expect_visibility(&env, &obs, id, Visibility::Focused)?;

    handle.set_minimized();
    no_err("min-set", env.pump_app_obs(&mut app, &mut obs))?;
    expect_visibility(&env, &obs, id, Visibility::Minimized)?;
    handle.unset_minimized();
    no_err("min-unset", env.pump_app_obs(&mut app, &mut obs))?;
    expect_visibility(&env, &obs, id, Visibility::Focused)?;

    env.state.dispatch(Action::StashWindow(id));
    no_err("min-stash", env.pump_app_obs(&mut app, &mut obs))?;
    expect_visibility(&env, &obs, id, Visibility::Stashed)?;
    handle.unset_minimized();
    no_err("min-unset-stashed", env.pump_app_obs(&mut app, &mut obs))?;
    expect_visibility(&env, &obs, id, Visibility::Stashed)?;
    handle.activate(&obs.data.seats[0]);
    no_err("min-activate", env.pump_app_obs(&mut app, &mut obs))?;
    expect_visibility(&env, &obs, id, Visibility::Focused)?;
    window.destroy();
    obs.release_resources();
    Ok(())
}

fn probe_initial_minimize_and_limbo() -> Result<(), Failure> {
    let mut env = MiniEnv::new("probe-minimize-limbo")?;
    let mut app = ConnectedApp::connect(&mut env.display)?;
    let mut obs = ConnectedObserver::connect_pair(&mut env.display, true, true, Some(3))?;
    no_err("min-initial", env.pump_app_obs(&mut app, &mut obs))?;
    let window = app.create_window("Minimize", "org.tear.Minimize", None, false)?;
    window.toplevel.set_minimized();
    window.surface.commit();
    no_err("min-initial-map", env.pump_app_obs(&mut app, &mut obs))?;
    let id = *env.state.windows.keys().next().unwrap();
    expect_visibility(&env, &obs, id, Visibility::Minimized)?;
    let handle = obs
        .data
        .ft
        .by_title("Minimize")
        .unwrap()
        .handle
        .clone()
        .unwrap();

    let output = env.state.outputs.iter().next().unwrap().id;
    env.state.remove_output(output);
    no_err("min-limbo", env.pump_app_obs(&mut app, &mut obs))?;
    handle.unset_minimized();
    no_err("min-blocked", env.pump_app_obs(&mut app, &mut obs))?;
    expect_visibility(&env, &obs, id, Visibility::Minimized)?;

    let restored = env.add_output("DP-RESTORED", 0, None);
    no_err("min-output", env.pump_app_obs(&mut app, &mut obs))?;
    expect_visibility(&env, &obs, id, Visibility::Minimized)?;
    handle.unset_minimized();
    no_err("min-restored", env.pump_app_obs(&mut app, &mut obs))?;
    expect_visibility(&env, &obs, id, Visibility::Focused)?;
    check(
        env.state.core.output_for_window(id) == Some(restored),
        "min-restored-output",
        "window restored to a stale output",
    )?;
    window.destroy();
    obs.release_resources();
    Ok(())
}
