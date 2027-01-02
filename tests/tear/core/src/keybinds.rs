// SPDX-License-Identifier: MIT

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use kylver_luau::keybinds::{
    BUILTIN_KEYBINDS, KeybindOverrides, MAX_RESIZE_STEP_PX, MIN_RESIZE_STEP_PX, detect_conflicts,
    format_key_chord, validate_chord,
};
use serde::{Deserialize, Serialize};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};
use tempfile::TempDir;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum KeybindAction {
    SetBinding { action_id: String, chord: String },
    RemoveBinding(String),
    SetResizeStep(Option<i32>),
    Normalize,
    SaveAndReloadCheck,
}

pub struct KeybindApp {
    pub _tmp: TempDir,
    pub path: PathBuf,
    pub overrides: KeybindOverrides,
    pub err: Option<(String, String)>,
}

#[derive(Clone, Debug, Serialize)]
pub struct KeybindSnap {
    pub resize_step_px: Option<i32>,
    pub binding_count: usize,
    pub conflict_count: usize,
}

pub struct KeybindHost;

impl Host for KeybindHost {
    type App = KeybindApp;
    type Action = KeybindAction;
    type Reply = ();
    type Snap = KeybindSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<KeybindApp, Failure> {
        let tmp = tempfile::tempdir()
            .map_err(|e| Failure::assert("tempdir", format!("tempdir failed: {e}")))?;
        let path = tmp.path().join("keybinds.toml");
        Ok(KeybindApp {
            _tmp: tmp,
            path,
            overrides: KeybindOverrides::default(),
            err: None,
        })
    }

    fn act(
        &self,
        app: &mut KeybindApp,
        action: KeybindAction,
        _ctx: &HostCtx,
    ) -> Result<(), Failure> {
        app.err = None;
        match action {
            KeybindAction::SetBinding { action_id, chord } => {
                app.overrides.bindings.insert(action_id, chord);
            }
            KeybindAction::RemoveBinding(action_id) => {
                app.overrides.bindings.remove(&action_id);
            }
            KeybindAction::SetResizeStep(px) => {
                app.overrides.resize_step_px = px;
            }
            KeybindAction::Normalize => {
                let once = app.overrides.clone().normalized();
                let twice = once.clone().normalized();
                if once != twice {
                    app.err = Some((
                        "normalize-idempotent".to_owned(),
                        format!("normalized() not idempotent: {once:?} != {twice:?}"),
                    ));
                }
                if let Some(px) = once.resize_step_px
                    && !(MIN_RESIZE_STEP_PX..=MAX_RESIZE_STEP_PX).contains(&px)
                {
                    app.err = Some((
                        "resize-step-clamped".to_owned(),
                        format!("normalized resize_step_px={px} out of bounds"),
                    ));
                }
                app.overrides = once;
            }
            KeybindAction::SaveAndReloadCheck => {
                let expected = app.overrides.clone().normalized();
                if let Err(e) = app.overrides.save_atomic(&app.path) {
                    app.err = Some(("save-atomic".to_owned(), format!("save_atomic failed: {e}")));
                } else {
                    match KeybindOverrides::load_from_path(&app.path) {
                        Ok(reloaded) => {
                            if reloaded != expected {
                                app.err = Some((
                                    "save-load-roundtrip".to_owned(),
                                    format!(
                                        "reloaded != normalized:\n expected={expected:?}\n reloaded={reloaded:?}"
                                    ),
                                ));
                            }
                        }
                        Err(e) => {
                            app.err = Some((
                                "load-after-save".to_owned(),
                                format!("load_from_path failed after save: {e}"),
                            ));
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn observe(&self, app: &KeybindApp, _ctx: &HostCtx) -> Option<KeybindSnap> {
        Some(KeybindSnap {
            resize_step_px: app.overrides.resize_step_px,
            binding_count: app.overrides.bindings.len(),
            conflict_count: detect_conflicts(BUILTIN_KEYBINDS, &app.overrides).len(),
        })
    }
}

pub struct KeybindsTest;

impl Test for KeybindsTest {
    type State = ();
    type Action = KeybindAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "keybinds".to_owned(),
            description: Some("KeybindOverrides normalization, chord formatting roundtrip, conflict detection, and TOML persistence".to_owned()),
            max_steps: Some(20),
            bug: None,
            services: None,
            hosts: vec!["kb".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("kb", KeybindHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<KeybindAction>> {
        let actions = [
            "launcher_toggle",
            "terminal_open",
            "window_close",
            "overview_toggle",
            " workspace_prev ",
            " ",
        ];
        let chords = [
            "Mod+D",
            "mod+return",
            "Mod+Enter",
            "Super+Shift+Tab",
            "Alt+ISO_Left_Tab",
            "Mod+Page_Up",
            "Mod+Prior",
            "Ctrl+Mod+Spacebar",
            "PrintScreen",
            "Mod+BackSpace",
            "Mod+F12",
            "invalid++chord",
            "Mod+",
            "  ",
        ];
        let mut out = Vec::new();
        for a in actions {
            out.push(Choice::exact(KeybindAction::RemoveBinding(a.to_owned())));
            for c in chords {
                out.push(Choice::exact(KeybindAction::SetBinding {
                    action_id: a.to_owned(),
                    chord: c.to_owned(),
                }));
            }
        }
        for px in [None, Some(-5), Some(0), Some(16), Some(64), Some(999)] {
            out.push(Choice::exact(KeybindAction::SetResizeStep(px)));
        }
        out.push(Choice::exact(KeybindAction::Normalize).weight(4));
        out.push(Choice::exact(KeybindAction::SaveAndReloadCheck).weight(4));
        out
    }

    fn act(&self, w: &mut World<'_, ()>, action: KeybindAction) -> Result<(), Failure> {
        w.send("kb", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        let app = w.app::<KeybindApp>("kb");
        if let Some((ref name, ref msg)) = app.err {
            return Err(Failure::assert(name.clone(), msg.clone()));
        }

        // 1. Every effective chord for BUILTIN_KEYBINDS must parse and round-trip through format_key_chord!
        let mut by_parsed: BTreeMap<kylver_core::KeyChord, Vec<String>> = BTreeMap::new();
        for spec in BUILTIN_KEYBINDS {
            for eff in app.overrides.effective_chords(spec) {
                let parsed = validate_chord(eff).map_err(|e| {
                    Failure::assert(
                        "effective-chord-valid",
                        format!(
                            "effective chord for {} ({eff:?}) failed validate_chord: {e}",
                            spec.id
                        ),
                    )
                })?;
                let formatted = format_key_chord(&parsed);
                let reparsed = validate_chord(&formatted).map_err(|e| {
                    Failure::assert(
                        "format-chord-reparses",
                        format!(
                            "format_key_chord({parsed:?}) -> {formatted:?} failed validate_chord: {e}"
                        ),
                    )
                })?;
                if reparsed != parsed {
                    return Err(Failure::assert(
                        "format-chord-roundtrip",
                        format!(
                            "format_key_chord({parsed:?}) -> {formatted:?} reparsed as {reparsed:?}"
                        ),
                    ));
                }
                let ids = by_parsed.entry(parsed).or_default();
                if !ids.iter().any(|existing| existing == spec.id) {
                    ids.push(spec.id.to_owned());
                }
            }
        }

        // 2. detect_conflicts must exactly match colliding parsed chords (>= 2 actions).
        let conflicts = detect_conflicts(BUILTIN_KEYBINDS, &app.overrides);
        let expected_conflict_sets: BTreeSet<Vec<String>> = by_parsed
            .into_values()
            .filter(|ids| ids.len() > 1)
            .collect();
        let actual_conflict_sets: BTreeSet<Vec<String>> = conflicts.values().cloned().collect();
        if actual_conflict_sets != expected_conflict_sets {
            return Err(Failure::assert(
                "conflicts-exact",
                format!(
                    "detect_conflicts mismatch:\n expected={expected_conflict_sets:?}\n actual={actual_conflict_sets:?}"
                ),
            ));
        }

        Ok(())
    }
}
