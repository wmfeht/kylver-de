// SPDX-License-Identifier: MIT

pub(crate) mod launcher;
pub(crate) mod modal;
pub(crate) mod settings;

use anyhow::Result;
use kylver_shell_harness::fixtures::FixtureProfile;
use serde_json::{Value, json};

#[derive(Clone, Copy)]
pub(crate) struct ViewConfig<'a> {
    pub(crate) fixture: FixtureProfile,
    pub(crate) theme: Option<&'a str>,
    pub(crate) size: (f32, f32),
    pub(crate) scale: f32,
}

pub fn check() -> Result<Value> {
    Ok(json!({
        "environment":"offline",
        "renderer":"production-panel-driver",
        "view_mode":"interactive",
        "launcher":launcher::check()?,
        "settings":settings::check()?,
    }))
}
