// SPDX-License-Identifier: MIT

use std::collections::HashSet;
use std::fs::OpenOptions;
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use kylver_shell_harness::fixtures::FixtureProfile;
use serde::{Deserialize, Serialize};

mod execute;
pub mod headless;
mod scene;

#[cfg(test)]
mod tests;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Header {
    version: u32,
    scenario: String,
    host: String,
    fixture: String,
    #[serde(default = "default_variants")]
    variants: Vec<Variant>,
}

fn default_variants() -> Vec<Variant> {
    vec![Variant {
        id: "default".into(),
        size: default_size(),
        scale: default_scale(),
        edge: Edge::Top,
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
        remember: Device,
        #[serde(rename = "as")]
        alias: String,
    },
    Click {
        click: Selector,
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
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Device {
    pub device: String,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Activation {
    #[serde(rename = "ref")]
    pub target: String,
    pub action: String,
    pub value: bool,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Scope {
    pub surface: String,
}

#[derive(Debug, Deserialize, Serialize)]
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
    Visible { visible: Selector },
    Device { device: DeviceState },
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

fn validate(step: &Step, aliases: &mut HashSet<String>) -> Result<()> {
    match step {
        Step::Remember { remember, alias } => {
            ensure!(
                remember.device == "default_output",
                "unknown device selector"
            );
            ensure!(
                valid_id(alias) && aliases.insert(alias.clone()),
                "invalid or duplicate alias"
            );
        }
        Step::Click { click } => validate_selector(click)?,
        Step::Activate { activate } => {
            ensure!(activate.action == "set_muted", "unsupported action");
            ensure!(
                aliases.contains(&activate.target),
                "unresolved device alias"
            );
        }
        Step::Wait { timeout_ms, .. } if *timeout_ms > 15000 => {
            anyhow::bail!("wait exceeds 15000 ms")
        }
        Step::Wait {
            wait: predicate, ..
        }
        | Step::Expect {
            expect: predicate, ..
        } => match predicate {
            Predicate::Visible { visible } => validate_selector(visible)?,
            Predicate::Device { device } => {
                ensure!(aliases.contains(&device.target), "unresolved device alias");
                ensure!(
                    device.muted.is_some() || device.volume_pct.is_some(),
                    "empty predicate"
                );
            }
        },
        Step::Tick { tick } => ensure!(tick.ms <= 15000, "tick exceeds 15000 ms"),
        Step::Fault { .. } => {}
    }
    Ok(())
}

pub(crate) fn parse(text: &str) -> Result<Vec<Run>> {
    let mut lines = text.lines();
    let header: Header =
        serde_json::from_str(lines.next().context("missing header")?).context("line 1")?;
    ensure!(
        header.host == "offline" && header.version == 1,
        "expected offline scenario version 1"
    );
    ensure!(valid_id(&header.scenario), "invalid scenario id");
    ensure!(
        (1..=64).contains(&header.variants.len()),
        "expected 1 to 64 variants"
    );
    let fixture = header.fixture.parse().map_err(anyhow::Error::msg)?;
    let mut aliases = HashSet::new();
    let mut steps = Vec::new();
    for (index, line) in lines.enumerate() {
        let context = || format!("{}:{}", header.scenario, index + 2);
        ensure!(
            line.len() <= 65536 && index < 4096,
            "{} exceeds scenario limits",
            context()
        );
        let step = serde_json::from_str(line).with_context(context)?;
        validate(&step, &mut aliases).with_context(context)?;
        steps.push(step);
    }
    ensure!(!steps.is_empty(), "missing commands");
    let steps: Arc<[Step]> = steps.into();
    let mut seen = HashSet::new();
    let mut runs = Vec::new();
    for variant in header.variants {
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
