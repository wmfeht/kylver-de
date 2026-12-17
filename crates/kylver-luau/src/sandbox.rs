// SPDX-License-Identifier: MIT

//! Sandboxed Luau VM creation and per-call execution budget enforcement.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use mlua::{Lua, VmState};

use crate::error::LuauError;

/// Default per-callback CPU/time budget for compositor layout plugins (20 ms).
pub const DEFAULT_LAYOUT_BUDGET: Duration = Duration::from_millis(20);
/// Default per-callback CPU/time budget for window decoration plugins (4 ms).
pub const DEFAULT_DECORATION_BUDGET: Duration = Duration::from_millis(4);

/// Creates a fresh, sandboxed Luau VM with safe standard libraries only.
///
/// # Errors
/// Returns [`LuauError::Runtime`] if enabling Luau sandboxing fails.
pub fn create_sandboxed_vm(plugin_id: &str) -> Result<Lua, LuauError> {
    let lua = Lua::new();
    lua.sandbox(true).map_err(|source| LuauError::Runtime {
        plugin_id: plugin_id.to_owned(),
        source,
    })?;
    Ok(lua)
}

/// Runs `f` with a strict Luau VM interrupt deadline so runaway scripts cannot hang the compositor.
///
/// # Errors
/// Returns [`LuauError::BudgetExceeded`] if the deadline expires, or [`LuauError::Runtime`] on
/// any other Luau error.
pub fn run_with_budget<T>(
    lua: &Lua,
    plugin_id: &str,
    budget: Duration,
    f: impl FnOnce() -> mlua::Result<T>,
) -> Result<T, LuauError> {
    let deadline = Instant::now() + budget;
    let timed_out = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&timed_out);

    lua.set_interrupt(move |_| {
        if Instant::now() >= deadline {
            flag.store(true, Ordering::Relaxed);
            Err(mlua::Error::RuntimeError(
                "luau execution budget exceeded".to_owned(),
            ))
        } else {
            Ok(VmState::Continue)
        }
    });

    let result = f();
    lua.remove_interrupt();

    match result {
        Ok(val) => Ok(val),
        Err(source) => {
            if timed_out.load(Ordering::Relaxed) {
                Err(LuauError::BudgetExceeded {
                    plugin_id: plugin_id.to_owned(),
                })
            } else {
                Err(LuauError::Runtime {
                    plugin_id: plugin_id.to_owned(),
                    source,
                })
            }
        }
    }
}
