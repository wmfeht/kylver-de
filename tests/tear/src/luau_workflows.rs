use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use kylver_core::{Action, Direction, KeyChord};
use kylver_luau::error::LuauError;
use kylver_luau::keybinds::{KeybindOverrides, MAX_RESIZE_STEP_PX, MIN_RESIZE_STEP_PX};
use kylver_luau::workflow::{LuauWorkflowPlugin, WorkflowContext, WorkflowRegistry};
use serde::{Deserialize, Serialize};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};
use tempfile::TempDir;

const DEBUG_BUDGET: Duration = Duration::from_secs(2);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum WorkflowAction {
    SetLayoutContext(String),
    SetTerminal(String),
    DispatchChord(String),
    SetOverrideBinding {
        action_id: String,
        chord: String,
    },
    RemoveOverrideBinding(String),
    SetResizeStep(Option<i32>),
    SaveOverridesAndReload,
    CorruptKeybindsTomlAndReload,
    InstallCustomRegistryPlugin {
        id: String,
        chord: String,
        action_lua: String,
    },
    RemoveCustomRegistryPlugin(String),
    TestCapabilityGate {
        action_kind: CapTestAction,
    },
    TestHugeFloatAction,
    TestFallbackRegistry(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CapTestAction {
    Spawn,
    OpenSettings,
    Quit,
    ResizeFocused,
    ResizeMaster,
    CloseFocused,
}

pub struct WorkflowApp {
    pub _tmp: TempDir,
    pub bundled_keybinds_dir: PathBuf,
    pub user_workflows_dir: PathBuf,
    pub keybinds_path: PathBuf,
    pub bundled_plugin: LuauWorkflowPlugin,
    pub active_overrides: KeybindOverrides,
    pub registry: WorkflowRegistry,
    pub fallback_registry: WorkflowRegistry,
    pub pending_overrides: KeybindOverrides,
    pub ctx: WorkflowContext,
    pub err: Option<(String, String)>,
}

#[derive(Clone, Debug, Serialize)]
pub struct WorkflowSnap {
    pub active_layout: String,
    pub bundled_bindings: usize,
    pub registry_plugins: usize,
    pub resize_step_px: Option<i32>,
    pub override_count: usize,
}

fn nonfinite_resize(action: &Action) -> Option<(String, String)> {
    match action {
        Action::ResizeFocused { dx, dy } if !dx.is_finite() || !dy.is_finite() => Some((
            "workflow-resize-finite".to_owned(),
            format!("ResizeFocused produced non-finite ({dx}, {dy})"),
        )),
        Action::ResizeMaster { delta } if !delta.is_finite() => Some((
            "workflow-resize-master-finite".to_owned(),
            format!("ResizeMaster produced non-finite {delta}"),
        )),
        _ => None,
    }
}

impl WorkflowApp {
    fn dispatch(&mut self, chord_str: &str) {
        let Ok(chord) = KeyChord::parse(chord_str) else {
            return;
        };
        let dispatched = match self.bundled_plugin.trigger(&chord, &self.ctx) {
            Ok(v) => v,
            Err(e) => {
                self.err = Some((
                    "bundled-workflow-trigger-error".to_owned(),
                    format!("trigger({chord_str}) failed: {e}"),
                ));
                return;
            }
        };

        if let Some(error) = dispatched.iter().flatten().find_map(nonfinite_resize) {
            self.err = Some(error);
            return;
        }
        if self.active_overrides.bindings.is_empty() {
            self.check_default_binding(chord_str, dispatched);
        }
    }

    fn check_default_binding(&mut self, chord: &str, dispatched: Option<Vec<Action>>) {
        let is_scroll = self.ctx.active_layout == "kylver.scroll";
        let step = self
            .active_overrides
            .resize_step_px
            .map(|s| s.clamp(MIN_RESIZE_STEP_PX, MAX_RESIZE_STEP_PX))
            .unwrap_or(64) as f32;

        let (name, expected) = match (chord, is_scroll) {
            ("Mod+Left", true) => (
                "dispatch-mod-left",
                Some(vec![Action::FocusDirection(Direction::Left)]),
            ),
            ("Mod+Left", false) => (
                "dispatch-mod-left",
                Some(vec![Action::ResizeFocused { dx: -step, dy: 0.0 }]),
            ),
            ("Mod+R", true) => (
                "dispatch-mod-r",
                Some(vec![Action::LayoutCommand {
                    command: "switch_preset_column_width".to_owned(),
                    args: BTreeMap::new(),
                }]),
            ),
            ("Mod+R", false) => ("dispatch-mod-r", None),
            ("Mod+F", true) => (
                "dispatch-mod-f",
                Some(vec![Action::LayoutCommand {
                    command: "maximize_column".to_owned(),
                    args: BTreeMap::new(),
                }]),
            ),
            ("Mod+F", false) => ("dispatch-mod-f", Some(vec![Action::ToggleFocusedFloating])),
            ("Mod+Return", _) => (
                "dispatch-mod-return",
                Some(vec![Action::Spawn {
                    program: self.ctx.terminal.clone(),
                    args: Vec::new(),
                }]),
            ),
            _ => return,
        };
        if dispatched != expected {
            let context = if chord == "Mod+Return" {
                String::new()
            } else {
                format!(" on {}", self.ctx.active_layout)
            };
            self.err = Some((
                name.to_owned(),
                format!("{chord}{context} got {dispatched:?}, expected {expected:?}"),
            ));
        }
    }

    fn save_and_reload(&mut self) {
        if let Err(e) = self.pending_overrides.save_atomic(&self.keybinds_path) {
            self.err = Some(("save-keybinds-atomic".to_owned(), format!("{e}")));
            return;
        }
        let loaded = match KeybindOverrides::load_from_path(&self.keybinds_path) {
            Ok(v) => v,
            Err(e) => {
                self.err = Some(("load-keybinds-after-save".to_owned(), format!("{e}")));
                return;
            }
        };
        match LuauWorkflowPlugin::load_dir_with_budget_and_overrides(
            &self.bundled_keybinds_dir,
            DEBUG_BUDGET,
            &loaded,
        ) {
            Ok(p) => {
                self.bundled_plugin = p;
                self.active_overrides = loaded;
            }
            Err(e) => {
                self.err = Some((
                    "reload-bundled-with-overrides".to_owned(),
                    format!("failed to reload bundled keybinds with overrides: {e}"),
                ));
                return;
            }
        }
        self.registry.rescan_and_reload();
        self.check_launcher_rebind();
    }

    fn launcher_chord_available(&self, raw_chord: &str, parsed: &KeyChord) -> bool {
        let ws_up_moved = self
            .active_overrides
            .bindings
            .get("workspace_up")
            .is_some_and(|c| KeyChord::parse(c).ok().as_ref() != Some(parsed));
        let is_unique_rebind = raw_chord.eq_ignore_ascii_case("Mod+D")
            || (raw_chord.eq_ignore_ascii_case("Mod+Prior") && ws_up_moved)
            || (raw_chord.eq_ignore_ascii_case("Mod+Page_Up") && ws_up_moved);
        let other_collides = self.active_overrides.bindings.iter().any(|(k, v)| {
            k != "launcher_toggle" && KeyChord::parse(v).ok().as_ref() == Some(parsed)
        });
        is_unique_rebind && !other_collides
    }

    fn check_launcher_rebind(&mut self) {
        let Some(raw_chord) = self.active_overrides.bindings.get("launcher_toggle") else {
            return;
        };
        let Ok(parsed) = KeyChord::parse(raw_chord) else {
            return;
        };
        if !self.launcher_chord_available(raw_chord, &parsed) {
            return;
        }
        let got = self
            .bundled_plugin
            .trigger(&parsed, &self.ctx)
            .ok()
            .flatten();
        if got != Some(vec![Action::ToggleLauncher]) {
            self.err = Some((
                "rebind-launcher-takes-effect".to_owned(),
                format!(
                    "rebound launcher_toggle to {raw_chord:?} (overrides={:?}), but trigger returned {got:?} instead of ToggleLauncher",
                    self.active_overrides.bindings
                ),
            ));
        }
    }

    fn corrupt_and_reload(&mut self) -> Result<(), Failure> {
        let prev = self.registry.overrides().clone();
        fs::write(&self.keybinds_path, "[[[ corrupt keybinds toml")
            .map_err(|e| Failure::assert("write-corrupt-kb", format!("{e}")))?;
        self.registry.rescan_and_reload();
        if self.registry.overrides() != &prev {
            self.err = Some((
                "corrupt-keybinds-preserves-prev".to_owned(),
                format!(
                    "corrupt keybinds.toml overwrote previous overrides:\n prev={prev:?}\n now={:?}",
                    self.registry.overrides()
                ),
            ));
        }
        Ok(())
    }

    fn install_plugin(&mut self, id: &str, chord: &str, action_lua: &str) -> Result<(), Failure> {
        let dir = self.user_workflows_dir.join(id.replace('.', "_"));
        fs::create_dir_all(&dir).map_err(|e| Failure::assert("mkdir-custom-wf", format!("{e}")))?;
        fs::write(
            dir.join("manifest.toml"),
            format!(
                "id = \"{id}\"\nname = \"{id}\"\nkind = \"workflow\"\nentry = \"wf.luau\"\ncapabilities = [\"window.manage\"]\n"
            ),
        )
        .map_err(|e| Failure::assert("write-wf-manifest", format!("{e}")))?;
        fs::write(
            dir.join("wf.luau"),
            format!(
                "local M = {{}}\nfunction M.setup(kylver)\n  kylver.bind(\"{chord}\", function(_ctx)\n    return {{ {action_lua} }}\n  end)\nend\nreturn M\n"
            ),
        )
        .map_err(|e| Failure::assert("write-wf-script", format!("{e}")))?;
        self.registry.rescan_and_reload();
        Ok(())
    }

    fn test_capability(&mut self, action_kind: CapTestAction) -> Result<(), Failure> {
        let dir = self._tmp.path().join("cap_test_wf");
        fs::create_dir_all(&dir).map_err(|e| Failure::assert("mkdir-cap", format!("{e}")))?;
        fs::write(
            dir.join("manifest.toml"),
            "id = \"test.capgate\"\nname = \"CapGate\"\nkind = \"workflow\"\nentry = \"wf.luau\"\ncapabilities = [\"window.manage\"]\n",
        )
        .map_err(|e| Failure::assert("write-cap-manifest", format!("{e}")))?;
        let (expr, expect_denied) = match action_kind {
            CapTestAction::Spawn => ("kylver.action.spawn(\"foot\")", true),
            CapTestAction::OpenSettings => ("kylver.action.open_settings()", true),
            CapTestAction::Quit => ("kylver.action.quit()", true),
            CapTestAction::ResizeFocused => ("kylver.action.resize_focused(32, 0)", true),
            CapTestAction::ResizeMaster => ("kylver.action.resize_master(0.05)", true),
            CapTestAction::CloseFocused => ("kylver.action.close_focused()", false),
        };
        fs::write(
            dir.join("wf.luau"),
            format!(
                "local M = {{}}\nfunction M.setup(kylver)\n  kylver.bind(\"Mod+X\", function(_ctx)\n    return {{ {expr} }}\n  end)\nend\nreturn M\n"
            ),
        )
        .map_err(|e| Failure::assert("write-cap-script", format!("{e}")))?;
        let plugin = LuauWorkflowPlugin::load_dir_with_budget(&dir, DEBUG_BUDGET)
            .map_err(|e| Failure::assert("load-cap-wf", format!("{e}")))?;
        let chord = KeyChord::parse("Mod+X").unwrap();
        let res = plugin.trigger(&chord, &self.ctx);
        if expect_denied {
            if !matches!(res, Err(LuauError::CapabilityDenied { .. })) {
                self.err = Some((
                    "capability-gate-denied".to_owned(),
                    format!(
                        "action {action_kind:?} with only window.manage was not CapabilityDenied: {res:?}"
                    ),
                ));
            }
        } else if !matches!(res, Ok(Some(_))) {
            self.err = Some((
                "capability-gate-allowed".to_owned(),
                format!("allowed action {action_kind:?} failed: {res:?}"),
            ));
        }
        Ok(())
    }

    fn test_huge_float(&self) -> Result<(), Failure> {
        let dir = self._tmp.path().join("huge_float_wf");
        fs::create_dir_all(&dir).map_err(|e| Failure::assert("mkdir-hf", format!("{e}")))?;
        fs::write(
            dir.join("manifest.toml"),
            "id = \"test.hugefloat\"\nname = \"HugeFloat\"\nkind = \"workflow\"\nentry = \"wf.luau\"\ncapabilities = [\"window.resize\"]\n",
        )
        .map_err(|e| Failure::assert("write-hf-manifest", format!("{e}")))?;
        fs::write(
            dir.join("wf.luau"),
            "local M = {}\nfunction M.setup(kylver)\n  kylver.bind(\"Mod+Y\", function(_ctx)\n    return { kylver.action.resize_focused(1e300, -1e300), kylver.action.resize_master(1e300) }\n  end)\nend\nreturn M\n",
        )
        .map_err(|e| Failure::assert("write-hf-script", format!("{e}")))?;
        let plugin = LuauWorkflowPlugin::load_dir_with_budget(&dir, DEBUG_BUDGET)
            .map_err(|e| Failure::assert("load-hf-wf", format!("{e}")))?;
        let chord = KeyChord::parse("Mod+Y").unwrap();
        if let Ok(Some(actions)) = plugin.trigger(&chord, &self.ctx)
            && let Some((_, message)) = actions.iter().find_map(nonfinite_resize)
        {
            return Err(Failure::assert("workflow-huge-f64-to-f32-finite", message));
        }
        Ok(())
    }

    fn test_fallback(&mut self, chord_str: &str) {
        if let Ok(chord) = KeyChord::parse(chord_str) {
            let res = self.fallback_registry.dispatch_key(&chord, &self.ctx);
            let (name, expected) = match chord_str {
                "Mod+W" => ("fallback-mod-w", Action::CloseFocused),
                "Mod+O" => ("fallback-mod-o", Action::ToggleOverview),
                "Mod+Space" => ("fallback-mod-space", Action::ToggleLauncher),
                "Print" => (
                    "fallback-print",
                    Action::OpenCaptureOverlay {
                        mode: Some("screenshot".to_owned()),
                    },
                ),
                "Mod+Shift+E" => ("fallback-quit", Action::Quit),
                "Ctrl+A" if res.is_some() => {
                    self.err = Some((
                        "fallback-unbound-none".to_owned(),
                        format!("Ctrl+A got {res:?}"),
                    ));
                    return;
                }
                _ => return,
            };
            if res != Some(vec![expected]) {
                self.err = Some((name.to_owned(), format!("got {res:?}")));
            }
        }
    }
}

pub struct WorkflowHost;

impl Host for WorkflowHost {
    type App = WorkflowApp;
    type Action = WorkflowAction;
    type Reply = ();
    type Snap = WorkflowSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<WorkflowApp, Failure> {
        let tmp = tempfile::tempdir()
            .map_err(|e| Failure::assert("tempdir", format!("tempdir failed: {e}")))?;
        let bundled_keybinds_dir =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../workflows/keybinds");
        let user_workflows_dir = tmp.path().join("user_workflows");
        fs::create_dir_all(&user_workflows_dir)
            .map_err(|e| Failure::assert("mkdir-wf", format!("{e}")))?;
        let keybinds_path = tmp.path().join("keybinds.toml");

        let bundled_plugin = LuauWorkflowPlugin::load_dir_with_budget_and_overrides(
            &bundled_keybinds_dir,
            DEBUG_BUDGET,
            &KeybindOverrides::default(),
        )
        .map_err(|e| {
            Failure::assert(
                "load-bundled-keybinds",
                format!("failed to load bundled keybinds workflow: {e}"),
            )
        })?;

        let registry = WorkflowRegistry::discover_with_keybinds_path(
            vec![user_workflows_dir.clone()],
            Some(keybinds_path.clone()),
        );
        let fallback_registry = WorkflowRegistry::discover(vec![]);

        Ok(WorkflowApp {
            _tmp: tmp,
            bundled_keybinds_dir,
            user_workflows_dir,
            keybinds_path,
            bundled_plugin,
            active_overrides: KeybindOverrides::default(),
            registry,
            fallback_registry,
            pending_overrides: KeybindOverrides::default(),
            ctx: WorkflowContext {
                terminal: "foot".to_owned(),
                focused_id: Some(kylver_core::WindowId(1)),
                window_count: 2,
                master_ratio: 0.55,
                focused_floating: false,
                active_layout: "kylver.scroll".to_owned(),
                overview_active: false,
            },
            err: None,
        })
    }

    fn act(
        &self,
        app: &mut WorkflowApp,
        action: WorkflowAction,
        _ctx: &HostCtx,
    ) -> Result<(), Failure> {
        app.err = None;
        match action {
            WorkflowAction::SetLayoutContext(layout) => {
                app.ctx.active_layout = layout;
            }
            WorkflowAction::SetTerminal(term) => {
                app.ctx.terminal = term;
            }
            WorkflowAction::DispatchChord(chord) => app.dispatch(&chord),
            WorkflowAction::SetOverrideBinding { action_id, chord } => {
                app.pending_overrides.bindings.insert(action_id, chord);
            }
            WorkflowAction::RemoveOverrideBinding(action_id) => {
                app.pending_overrides.bindings.remove(&action_id);
            }
            WorkflowAction::SetResizeStep(step) => {
                app.pending_overrides.resize_step_px = step;
            }
            WorkflowAction::SaveOverridesAndReload => app.save_and_reload(),
            WorkflowAction::CorruptKeybindsTomlAndReload => app.corrupt_and_reload()?,
            WorkflowAction::InstallCustomRegistryPlugin {
                id,
                chord,
                action_lua,
            } => app.install_plugin(&id, &chord, &action_lua)?,
            WorkflowAction::RemoveCustomRegistryPlugin(id) => {
                let dir = app.user_workflows_dir.join(id.replace('.', "_"));
                let _ = fs::remove_dir_all(&dir);
                app.registry.rescan_and_reload();
            }
            WorkflowAction::TestCapabilityGate { action_kind } => {
                app.test_capability(action_kind)?
            }
            WorkflowAction::TestHugeFloatAction => app.test_huge_float()?,
            WorkflowAction::TestFallbackRegistry(chord) => app.test_fallback(&chord),
        }
        Ok(())
    }

    fn observe(&self, app: &WorkflowApp, _ctx: &HostCtx) -> Option<WorkflowSnap> {
        Some(WorkflowSnap {
            active_layout: app.ctx.active_layout.clone(),
            bundled_bindings: app.bundled_plugin.bound_chords().len(),
            registry_plugins: app.registry.loaded_ids().len(),
            resize_step_px: app.active_overrides.resize_step_px,
            override_count: app.active_overrides.bindings.len(),
        })
    }
}

pub struct LuauWorkflowsTest;

fn override_choices(out: &mut Vec<Choice<WorkflowAction>>) {
    for (action_id, chord) in [
        ("launcher_toggle", "Mod+D"),
        ("launcher_toggle", "Mod+Prior"),
        ("launcher_toggle", "Mod+Page_Up"),
        ("workspace_up", "Mod+Q"),
        ("window_close", "Mod+Shift+Q"),
        ("terminal_open", "invalid++chord"),
    ] {
        out.push(Choice::exact(WorkflowAction::SetOverrideBinding {
            action_id: action_id.to_owned(),
            chord: chord.to_owned(),
        }));
    }
    for action_id in ["launcher_toggle", "workspace_up", "window_close"] {
        out.push(Choice::exact(WorkflowAction::RemoveOverrideBinding(
            action_id.to_owned(),
        )));
    }
    for step in [None, Some(-10), Some(16), Some(48), Some(500)] {
        out.push(Choice::exact(WorkflowAction::SetResizeStep(step)));
    }
    out.push(Choice::exact(WorkflowAction::SaveOverridesAndReload).weight(3));
    out.push(Choice::exact(WorkflowAction::CorruptKeybindsTomlAndReload));
}

fn registry_choices(out: &mut Vec<Choice<WorkflowAction>>) {
    out.push(Choice::exact(WorkflowAction::InstallCustomRegistryPlugin {
        id: "z.custom".to_owned(),
        chord: "Mod+Z".to_owned(),
        action_lua: "kylver.action.toggle_overview()".to_owned(),
    }));
    out.push(Choice::exact(WorkflowAction::RemoveCustomRegistryPlugin(
        "z.custom".to_owned(),
    )));

    for kind in [
        CapTestAction::Spawn,
        CapTestAction::OpenSettings,
        CapTestAction::Quit,
        CapTestAction::ResizeFocused,
        CapTestAction::ResizeMaster,
        CapTestAction::CloseFocused,
    ] {
        out.push(Choice::exact(WorkflowAction::TestCapabilityGate {
            action_kind: kind,
        }));
    }
    out.push(Choice::exact(WorkflowAction::TestHugeFloatAction));

    for chord in [
        "Mod+W",
        "Mod+O",
        "Mod+Space",
        "Print",
        "Mod+Shift+E",
        "Ctrl+A",
    ] {
        out.push(Choice::exact(WorkflowAction::TestFallbackRegistry(
            chord.to_owned(),
        )));
    }
}

impl Test for LuauWorkflowsTest {
    type State = ();
    type Action = WorkflowAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "luau_workflows".to_owned(),
            description: Some("kylver-luau::workflow LuauWorkflowPlugin, WorkflowRegistry, bundled keybinds.luau overrides/context dispatch, and capability gating".to_owned()),
            max_steps: Some(20),
            bug: None,
            services: None,
            hosts: vec!["wf".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("wf", WorkflowHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<WorkflowAction>> {
        let mut out = Vec::new();
        for layout in [
            "kylver.scroll",
            "kylver.master",
            "kylver.dwindle",
            "kylver.floating",
        ] {
            out.push(Choice::exact(WorkflowAction::SetLayoutContext(
                layout.to_owned(),
            )));
        }
        for term in ["foot", "ghostty", "alacritty"] {
            out.push(Choice::exact(WorkflowAction::SetTerminal(term.to_owned())));
        }
        for chord in [
            "Mod+W",
            "Mod+O",
            "Mod+Space",
            "Mod+Return",
            "Mod+Left",
            "Mod+Right",
            "Mod+Up",
            "Mod+Down",
            "Mod+R",
            "Mod+F",
            "Mod+Shift+F",
            "Mod+T",
            "Mod+Prior",
            "Mod+Page_Up",
            "Mod+Next",
            "Mod+1",
            "Mod+Shift+2",
            "Print",
            "Mod+Shift+E",
            "Ctrl+A",
        ] {
            out.push(Choice::exact(WorkflowAction::DispatchChord(
                chord.to_owned(),
            )));
        }

        override_choices(&mut out);
        registry_choices(&mut out);

        out
    }

    fn act(&self, w: &mut World<'_, ()>, action: WorkflowAction) -> Result<(), Failure> {
        w.send("wf", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        let app = w.app::<WorkflowApp>("wf");
        if let Some((ref name, ref msg)) = app.err {
            return Err(Failure::assert(name.clone(), msg.clone()));
        }
        if app.bundled_plugin.bound_chords().is_empty() {
            return Err(Failure::assert(
                "bundled-keybinds-has-chords",
                "bundled keybinds plugin bound 0 chords",
            ));
        }
        Ok(())
    }
}
