// SPDX-License-Identifier: MIT

mod launcher;
mod settings;

use anyhow::Result;
use serde_json::{Value, json};

pub fn check() -> Result<Value> {
    Ok(json!({
        "environment":"offline",
        "renderer":"production-panel-driver",
        "view_mode":"interactive",
        "launcher":launcher::check()?,
        "settings":settings::check()?,
    }))
}
