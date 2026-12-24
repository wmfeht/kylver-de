// SPDX-License-Identifier: MIT

use std::collections::{HashMap, HashSet};
use std::fs::OpenOptions;
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use kylver_protocol::automation::geometry::Transform;
use kylver_shell_harness::fixtures::FixtureProfile;
use serde::{Deserialize, Serialize};

#[cfg(test)]
pub(crate) mod execute;
#[cfg(not(test))]
mod execute;
pub mod headless;
pub mod options;
mod scene;
pub(crate) mod snap;

pub use options::{
    DEFAULT_SETTINGS_TARGET, FocusCheck, KeyInput, LauncherCheck, LauncherPins, SettingsCheck,
    View, is_ordinary_modal_id, is_valid_theme, validate_settings_target, validate_theme,
    validate_view,
};
pub use snap::{MarkExpect, Snap, SnapAnnotation, SnapExpect};

#[cfg(test)]
mod tests;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Header {
    version: u32,
    scenario: String,
    host: String,
    fixture: String,
    #[serde(default)]
    theme: Option<String>,
    #[serde(default)]
    launcher_pins: Option<LauncherPins>,
    #[serde(default)]
    view: Option<View>,
    #[serde(default = "default_variants")]
    variants: Vec<Variant>,
}

fn default_variants() -> Vec<Variant> {
    vec![Variant {
        id: "default".into(),
        size: default_size(),
        scale: default_scale(),
        edge: Edge::Top,
        theme: None,
        launcher_pins: None,
        view: None,
        transform: Transform::Normal,
    }]
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Variant {
    pub id: String,
    #[serde(default = "default_size")]
    pub size: [u32; 2],
    #[serde(default = "default_scale")]
    pub scale: f32,
    #[serde(default)]
    pub edge: Edge,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub theme: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launcher_pins: Option<LauncherPins>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view: Option<View>,
    #[serde(
        default,
        skip_serializing_if = "crate::session::images::transform::is_normal"
    )]
    pub transform: Transform,
}

fn default_size() -> [u32; 2] {
    [1440, 900]
}
fn default_scale() -> f32 {
    1.0
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Edge {
    #[default]
    Top,
    Bottom,
    Left,
    Right,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields, untagged)]
pub enum Step {
    Remember {
        remember: RememberTarget,
        #[serde(rename = "as")]
        alias: String,
    },
    Click {
        click: ControlTarget,
    },
    Hover {
        hover: HoverTarget,
    },
    Reveal {
        reveal: ControlTarget,
    },
    Key {
        key: KeyInput,
    },
    Activate {
        activate: Activation,
    },
    Wait {
        wait: Predicate,
        message: String,
        #[serde(default = "timeout")]
        timeout_ms: u64,
    },
    Expect {
        expect: Predicate,
        message: String,
    },
    Tick {
        tick: Tick,
    },
    Fault {
        fault: Fault,
    },
    Snap {
        snap: Box<Snap>,
        #[serde(rename = "as", default, skip_serializing_if = "Option::is_none")]
        alias: Option<String>,
    },
}

pub(crate) const REPLY_DELAY_MS: u64 = 160;

fn timeout() -> u64 {
    1500
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Tick {
    pub ms: u64,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Fault {
    SuppressServiceUpdate,
    DelayReply,
    ChangeDefaultDevice,
    RemovePrecedingResult,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields, untagged)]
pub enum RememberTarget {
    Device { device: String },
    Control { control: Selector },
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields, untagged)]
pub enum ControlTarget {
    Ref {
        #[serde(rename = "ref")]
        target: String,
    },
    Mark {
        capture: String,
        mark: usize,
    },
    Selector(Selector),
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct HoverTarget {
    pub target: ControlTarget,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<[f32; 2]>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Activation {
    #[serde(rename = "ref")]
    pub target: String,
    pub action: String,
    pub value: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Scope {
    pub surface: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Selector {
    pub within: Scope,
    pub key: Option<String>,
    pub role: Option<String>,
    pub name: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields, untagged)]
pub enum Predicate {
    Visible { visible: ControlTarget },
    Device { device: DeviceState },
    Focus { focus: FocusCheck },
    Launcher { launcher: LauncherCheck },
    Settings { settings: SettingsCheck },
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceState {
    #[serde(rename = "ref")]
    pub target: String,
    pub muted: Option<bool>,
    pub volume_pct: Option<u32>,
}

#[derive(Debug)]
pub struct Run {
    pub scenario: String,
    pub fixture: FixtureProfile,
    pub variant: Variant,
    pub steps: Arc<[Step]>,
}

impl Run {
    pub fn name(&self) -> String {
        format!("{}/{}", self.scenario, self.variant.id)
    }
}

fn valid_id(name: &str) -> bool {
    (1..=80).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

pub(crate) fn validate_selector(selector: &Selector) -> Result<()> {
    let keyed = selector.key.as_ref().is_some_and(|k| !k.is_empty())
        && selector.role.is_none()
        && selector.name.is_none();
    let named = selector.key.is_none()
        && selector.role.as_ref().is_some_and(|r| !r.is_empty())
        && selector.name.as_ref().is_some_and(|n| !n.is_empty());
    ensure!(
        (keyed || named) && valid_id(&selector.within.surface),
        "expected a key or role and name within a surface"
    );
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AliasKind {
    Device,
    Control,
}

fn require_alias(aliases: &HashMap<String, AliasKind>, name: &str, kind: AliasKind) -> Result<()> {
    match aliases.get(name) {
        Some(actual) if *actual == kind => Ok(()),
        Some(_) => anyhow::bail!("alias `{name}` has incompatible kind"),
        None => match kind {
            AliasKind::Device => anyhow::bail!("unresolved device alias"),
            AliasKind::Control => anyhow::bail!("unresolved control alias"),
        },
    }
}

fn validate_control_target(
    target: &ControlTarget,
    aliases: &HashMap<String, AliasKind>,
    captures: &HashSet<String>,
) -> Result<()> {
    match target {
        ControlTarget::Ref { target } => require_alias(aliases, target, AliasKind::Control),
        ControlTarget::Mark { capture, mark } => {
            snap::validate_mark_target(capture, *mark, captures)
        }
        ControlTarget::Selector(selector) => validate_selector(selector),
    }
}

fn validate_predicate(
    predicate: &Predicate,
    view: &View,
    aliases: &HashMap<String, AliasKind>,
    captures: &HashSet<String>,
) -> Result<()> {
    match predicate {
        Predicate::Visible { visible } => validate_control_target(visible, aliases, captures),
        Predicate::Device { device } => {
            ensure!(view.is_bar(), "device predicate requires bar view");
            require_alias(aliases, &device.target, AliasKind::Device)?;
            ensure!(
                device.muted.is_some() || device.volume_pct.is_some(),
                "empty predicate"
            );
            Ok(())
        }
        Predicate::Focus { focus } => options::validate_focus_check(focus),
        Predicate::Launcher { launcher } => options::validate_launcher_check(view, launcher),
        Predicate::Settings { settings } => options::validate_settings_check(view, settings),
    }
}

fn validate_remember(
    remember: &RememberTarget,
    alias: &str,
    view: &View,
    aliases: &mut HashMap<String, AliasKind>,
) -> Result<()> {
    let kind = match remember {
        RememberTarget::Device { device } => {
            ensure!(view.is_bar(), "device alias requires bar view");
            ensure!(device == "default_output", "unknown device selector");
            AliasKind::Device
        }
        RememberTarget::Control { control } => {
            validate_selector(control)?;
            AliasKind::Control
        }
    };
    ensure!(
        valid_id(alias) && aliases.insert(alias.to_owned(), kind).is_none(),
        "invalid or duplicate alias"
    );
    Ok(())
}

fn validate(
    step: &Step,
    view: &View,
    aliases: &mut HashMap<String, AliasKind>,
    captures: &mut HashSet<String>,
) -> Result<()> {
    match step {
        Step::Remember { remember, alias } => validate_remember(remember, alias, view, aliases)?,
        Step::Click { click } | Step::Reveal { reveal: click } => {
            validate_control_target(click, aliases, captures)?;
        }
        Step::Hover { hover } => {
            validate_control_target(&hover.target, aliases, captures)?;
            if let Some(offset) = hover.offset {
                ensure!(
                    offset
                        .iter()
                        .all(|v| v.is_finite() && (-512.0..=512.0).contains(v)),
                    "invalid hover offset"
                );
            }
        }
        Step::Key { key } => {
            ensure!(
                matches!(view, View::Launcher { .. } | View::Modal { .. }),
                "key input requires launcher or modal view"
            );
            options::validate_key(key)?;
        }
        Step::Activate { activate } => {
            ensure!(view.is_bar(), "device activation requires bar view");
            ensure!(activate.action == "set_muted", "unsupported action");
            require_alias(aliases, &activate.target, AliasKind::Device)?;
        }
        Step::Wait { timeout_ms, .. } if *timeout_ms > 15000 => {
            anyhow::bail!("wait exceeds 15000 ms")
        }
        Step::Wait {
            wait: predicate, ..
        }
        | Step::Expect {
            expect: predicate, ..
        } => validate_predicate(predicate, view, aliases, captures)?,
        Step::Tick { tick } => ensure!(tick.ms <= 15000, "tick exceeds 15000 ms"),
        Step::Fault {
            fault: Fault::RemovePrecedingResult,
        } => ensure!(
            view.is_launcher(),
            "remove_preceding_result requires launcher view"
        ),
        Step::Fault { .. } => {}
        Step::Snap { snap, alias } => snap::validate_snap(snap, alias.as_deref(), captures)?,
    }
    Ok(())
}

fn check_object_options(
    obj: &serde_json::Map<String, serde_json::Value>,
    label: &str,
) -> Result<()> {
    for key in ["theme", "launcher_pins", "view", "transform"] {
        ensure!(
            obj.get(key).is_none_or(|v| !v.is_null()),
            "null {label}`{key}` option"
        );
    }
    if let Some(view) = obj.get("view").and_then(serde_json::Value::as_object) {
        for (field, val) in view {
            ensure!(!val.is_null(), "null {label}`view.{field}` option");
        }
    }
    Ok(())
}

fn reject_null_options(line: &str) -> Result<()> {
    let value: serde_json::Value = serde_json::from_str(line)?;
    let Some(obj) = value.as_object() else {
        return Ok(());
    };
    check_object_options(obj, "")?;
    if let Some(variants) = obj.get("variants").and_then(serde_json::Value::as_array) {
        for variant in variants.iter().filter_map(serde_json::Value::as_object) {
            check_object_options(variant, "variant ")?;
        }
    }
    Ok(())
}

fn reject_null_values(value: &serde_json::Value, path: &str) -> Result<()> {
    match value {
        serde_json::Value::Null => anyhow::bail!("null `{path}` option"),
        serde_json::Value::Object(map) => {
            for (key, val) in map {
                let child = if path.is_empty() {
                    key.clone()
                } else {
                    format!("{path}.{key}")
                };
                reject_null_values(val, &child)?;
            }
        }
        serde_json::Value::Array(items) => {
            for (idx, val) in items.iter().enumerate() {
                reject_null_values(val, &format!("{path}[{idx}]"))?;
            }
        }
        serde_json::Value::Bool(_)
        | serde_json::Value::Number(_)
        | serde_json::Value::String(_) => {}
    }
    Ok(())
}

pub(super) fn reject_null_snap_value(value: &serde_json::Value) -> Result<()> {
    if value
        .as_object()
        .is_some_and(|obj| obj.contains_key("snap"))
    {
        reject_null_values(value, "")?;
    }
    Ok(())
}

fn reject_null_snap_step(line: &str) -> Result<()> {
    let value: serde_json::Value = serde_json::from_str(line)?;
    reject_null_snap_value(&value)
}

fn validate_header(header: &Header) -> Result<FixtureProfile> {
    ensure!(
        header.host == "offline" && header.version == 1,
        "expected offline scenario version 1"
    );
    ensure!(valid_id(&header.scenario), "invalid scenario id");
    ensure!(
        (1..=64).contains(&header.variants.len()),
        "expected 1 to 64 variants"
    );
    if let Some(theme) = &header.theme {
        options::validate_theme(theme)?;
    }
    if let Some(view) = &header.view {
        options::validate_view(view, header.launcher_pins)?;
    }
    header.fixture.parse().map_err(anyhow::Error::msg)
}

fn parse_steps<'a>(scenario: &str, lines: impl Iterator<Item = &'a str>) -> Result<Arc<[Step]>> {
    let mut steps = Vec::new();
    for (index, line) in lines.enumerate() {
        let context = || format!("{scenario}:{}", index + 2);
        ensure!(
            line.len() <= 65536 && index < 4096,
            "{} exceeds scenario limits",
            context()
        );
        reject_null_snap_step(line).with_context(context)?;
        steps.push(serde_json::from_str(line).with_context(context)?);
    }
    ensure!(!steps.is_empty(), "missing commands");
    Ok(steps.into())
}

fn resolve_variant(header: &Header, mut variant: Variant) -> Result<Variant> {
    if variant.theme.is_none() {
        variant.theme.clone_from(&header.theme);
    }
    if let Some(theme) = &variant.theme {
        options::validate_theme(theme)?;
    }
    if variant.view.is_none() {
        variant.view.clone_from(&header.view);
    }
    let effective_pins = variant.launcher_pins.or(header.launcher_pins);
    let view = variant.view.as_ref().unwrap_or(&View::Bar);
    options::validate_view(view, effective_pins)?;
    if variant.launcher_pins.is_none() {
        variant.launcher_pins = effective_pins.or_else(|| view.launcher_pins());
    }
    Ok(variant)
}

fn validate_steps_for_variant(scenario: &str, steps: &[Step], variant: &Variant) -> Result<()> {
    let view = variant.view.as_ref().unwrap_or(&View::Bar);
    let mut aliases = HashMap::new();
    let mut captures = HashSet::new();
    for (index, step) in steps.iter().enumerate() {
        validate(step, view, &mut aliases, &mut captures)
            .with_context(|| format!("{}:{}", scenario, index + 2))?;
    }
    Ok(())
}

pub(crate) fn parse(text: &str) -> Result<Vec<Run>> {
    let mut lines = text.lines();
    let header_line = lines.next().context("missing header")?;
    reject_null_options(header_line).context("line 1")?;
    let header: Header = serde_json::from_str(header_line).context("line 1")?;
    let fixture = validate_header(&header).context("line 1")?;
    let steps = parse_steps(&header.scenario, lines)?;
    let mut seen = HashSet::new();
    let mut runs = Vec::new();
    for raw_variant in header.variants.iter().cloned() {
        let variant = resolve_variant(&header, raw_variant).context("line 1")?;
        ensure!(
            valid_id(&variant.id) && seen.insert(variant.id.clone()),
            "invalid or duplicate variant"
        );
        ensure!(
            (0.5..=4.).contains(&variant.scale)
                && variant
                    .size
                    .iter()
                    .all(|&s| s > 0 && s <= 8192 && s as f32 * variant.scale <= 4096.),
            "invalid variant dimensions"
        );
        validate_steps_for_variant(&header.scenario, &steps, &variant)?;
        runs.push(Run {
            scenario: header.scenario.clone(),
            fixture,
            variant,
            steps: steps.clone(),
        });
    }
    Ok(runs)
}

fn read(path: &Path) -> Result<String> {
    const LIMIT: u64 = 1 << 20;
    let flags = rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(flags.bits() as i32)
        .open(path)?;
    ensure!(
        file.metadata()?.is_file(),
        "expected a regular scenario file"
    );
    let mut text = String::new();
    file.take(LIMIT + 1).read_to_string(&mut text)?;
    ensure!(text.len() as u64 <= LIMIT, "scenario exceeds 1 MiB");
    Ok(text)
}

fn collect<T>(
    paths: &[PathBuf],
    select: Option<&str>,
    expand: impl Fn(&str) -> Result<Vec<T>>,
    key: impl Fn(&T) -> (&str, &str),
) -> Result<Vec<T>> {
    let mut names = HashSet::new();
    let mut selected = Vec::new();
    for path in paths {
        let runs = read(path)
            .and_then(|text| expand(&text))
            .with_context(|| path.display().to_string())?;
        let (scenario, _) = key(runs.first().context("missing variants")?);
        ensure!(names.insert(scenario.to_owned()), "duplicate scenario");
        selected.extend(runs.into_iter().filter(|run| {
            let (name, id) = key(run);
            select.is_none_or(|s| s.split_once('/') == Some((name, id)))
        }));
    }
    ensure!(!selected.is_empty(), "empty scenario selection");
    Ok(selected)
}

pub fn load(paths: &[PathBuf], select: Option<&str>) -> Result<Vec<Run>> {
    collect(paths, select, parse, |run| (&run.scenario, &run.variant.id))
}

enum FileRun {
    Offline(Run),
    Headless(headless::Run),
}

impl FileRun {
    fn parse_file(text: &str) -> Result<Vec<Self>> {
        let header: serde_json::Value =
            serde_json::from_str(text.lines().next().context("missing header")?)
                .context("line 1")?;
        match header["host"].as_str() {
            Some("offline") => Ok(parse(text)?.into_iter().map(Self::Offline).collect()),
            Some("isolated") => Ok(headless::parse(text)?
                .into_iter()
                .map(Self::Headless)
                .collect()),
            _ => anyhow::bail!("line 1 expected offline or isolated host"),
        }
    }

    fn key(&self) -> (&str, &str) {
        match self {
            Self::Offline(run) => (&run.scenario, &run.variant.id),
            Self::Headless(run) => (&run.scenario, &run.id),
        }
    }
}

pub fn run_files(paths: &[PathBuf], select: Option<&str>, list: bool) -> Result<()> {
    for run in collect(paths, select, FileRun::parse_file, FileRun::key)? {
        let (scenario, id) = run.key();
        if list {
            println!("{scenario}/{id}");
            continue;
        }
        match &run {
            FileRun::Offline(run) => crate::replay::execute(run)?,
            FileRun::Headless(run) => execute::headless(run)?,
        }
        println!("{scenario}/{id} passed");
    }
    Ok(())
}
