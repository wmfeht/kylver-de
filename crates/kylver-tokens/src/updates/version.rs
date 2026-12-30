// SPDX-License-Identifier: MIT

use std::cmp::Ordering;
use std::fmt;

use serde::{Deserialize, Serialize};

#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum BuildKind {
    #[default]
    Dev,
    Nightly,
    Alpha,
    Beta,
    Rc,
    Stable,
}

impl BuildKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Dev => "dev",
            Self::Nightly => "nightly",
            Self::Alpha => "alpha",
            Self::Beta => "beta",
            Self::Rc => "rc",
            Self::Stable => "stable",
        }
    }

    #[must_use]
    pub const fn display_label(self) -> &'static str {
        match self {
            Self::Dev => "Development",
            Self::Nightly => "Nightly",
            Self::Alpha => "Alpha",
            Self::Beta => "Beta",
            Self::Rc => "Release candidate",
            Self::Stable => "Stable",
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "dev" => Some(Self::Dev),
            "nightly" => Some(Self::Nightly),
            "alpha" => Some(Self::Alpha),
            "beta" => Some(Self::Beta),
            "rc" => Some(Self::Rc),
            "stable" => Some(Self::Stable),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Channel {
    #[default]
    Stable,
    Preview,
    Nightly,
}

impl Channel {
    pub const ALL: [Self; 3] = [Self::Stable, Self::Preview, Self::Nightly];

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Preview => "preview",
            Self::Nightly => "nightly",
        }
    }

    #[must_use]
    pub const fn display_label(self) -> &'static str {
        match self {
            Self::Stable => "Stable",
            Self::Preview => "Preview",
            Self::Nightly => "Nightly",
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "stable" => Some(Self::Stable),
            "preview" | "rc" => Some(Self::Preview),
            "nightly" => Some(Self::Nightly),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct Ordinal {
    primary: u64,
    suffix: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Prerelease {
    kind: BuildKind,
    ordinal: Ordinal,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Version {
    core: (u64, u64, u64),
    prerelease: Option<Prerelease>,
}

impl Version {
    #[must_use]
    pub fn parse(tag: &str) -> Option<Self> {
        let rest = tag.trim().strip_prefix('v').unwrap_or(tag.trim());
        if rest.is_empty() {
            return None;
        }
        let (core_str, prerelease_str) = match rest.split_once('-') {
            Some((core, suffix)) => (core, Some(suffix)),
            None => (rest, None),
        };
        let core = parse_core(core_str)?;
        let prerelease = match prerelease_str {
            Some(suffix) => Some(parse_prerelease(suffix)?),
            None => None,
        };
        Some(Self { core, prerelease })
    }

    #[must_use]
    pub fn parse_arch_pkgver(value: &str) -> Option<Self> {
        let line = value.lines().find(|line| !line.trim().is_empty())?.trim();
        let no_epoch = match line.split_once(':') {
            Some((epoch, rest)) => {
                if epoch.is_empty() || !epoch.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
                rest
            }
            None => line,
        };
        let upstream = match no_epoch.rsplit_once('-') {
            Some((up, pkgrel)) if is_numeric_pkgrel(pkgrel) => up,
            _ => no_epoch,
        };
        if upstream.is_empty() {
            return None;
        }
        if let Some(version) = Self::parse(upstream) {
            return Some(version);
        }
        if let Some(idx) = upstream.find("a0nightly") {
            let prefix = upstream[..idx].trim_end_matches('.');
            let suffix = &upstream[idx + 2..];
            let reconstructed = format!("{prefix}-{suffix}");
            if let Some(version) = Self::parse(&reconstructed) {
                return Some(version);
            }
        }
        for kind in ["alpha", "beta", "rc", "nightly"] {
            if let Some(idx) = upstream.find(kind) {
                let prefix = upstream[..idx].trim_end_matches('.');
                let suffix = &upstream[idx..];
                let reconstructed = format!("{prefix}-{suffix}");
                if let Some(version) = Self::parse(&reconstructed) {
                    return Some(version);
                }
            }
        }
        None
    }

    #[must_use]
    pub const fn core(&self) -> (u64, u64, u64) {
        self.core
    }

    #[must_use]
    pub fn build_kind(&self) -> BuildKind {
        self.prerelease.map_or(BuildKind::Stable, |pre| pre.kind)
    }

    #[must_use]
    pub const fn is_prerelease(&self) -> bool {
        self.prerelease.is_some()
    }

    #[must_use]
    pub fn tag(&self) -> String {
        format!("v{self}")
    }
}

fn is_numeric_pkgrel(raw: &str) -> bool {
    !raw.is_empty()
        && raw
            .split('.')
            .all(|seg| !seg.is_empty() && seg.bytes().all(|b| b.is_ascii_digit()))
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (major, minor, patch) = self.core;
        write!(f, "{major}.{minor}.{patch}")?;
        if let Some(pre) = self.prerelease {
            match pre.kind {
                BuildKind::Alpha => write!(f, "-alpha.{}", pre.ordinal.primary)?,
                BuildKind::Beta => write!(f, "-beta.{}", pre.ordinal.primary)?,
                BuildKind::Rc => write!(f, "-rc.{}", pre.ordinal.primary)?,
                BuildKind::Nightly => {
                    if pre.ordinal.suffix == 0 {
                        write!(f, "-nightly.{:08}", pre.ordinal.primary)?;
                    } else {
                        write!(
                            f,
                            "-nightly.{:08}.{}",
                            pre.ordinal.primary, pre.ordinal.suffix
                        )?;
                    }
                }
                BuildKind::Stable | BuildKind::Dev => {}
            }
        }
        Ok(())
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        self.core
            .cmp(&other.core)
            .then_with(|| match (self.prerelease, other.prerelease) {
                (None, None) => Ordering::Equal,
                (None, Some(_)) => Ordering::Greater,
                (Some(_), None) => Ordering::Less,
                (Some(a), Some(b)) => a.kind.cmp(&b.kind).then_with(|| a.ordinal.cmp(&b.ordinal)),
            })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseSummary {
    pub tag: String,
    pub version: Version,
    pub draft: bool,
    pub prerelease: bool,
    pub has_signed_manifest: bool,
    pub asset_name: Option<String>,
    pub download_url: Option<String>,
    pub published_at: Option<String>,
    pub notes: String,
}

#[must_use]
pub fn is_eligible(channel: Channel, release: &ReleaseSummary) -> bool {
    if release.draft || !release.has_signed_manifest || release.download_url.is_none() {
        return false;
    }
    match channel {
        Channel::Stable => !release.version.is_prerelease() && !release.prerelease,
        Channel::Preview => release.version.build_kind() != BuildKind::Nightly,
        Channel::Nightly => true,
    }
}

#[must_use]
pub fn best_update<'a>(
    channel: Channel,
    installed: &Version,
    releases: &'a [ReleaseSummary],
) -> Option<&'a ReleaseSummary> {
    let candidate = releases
        .iter()
        .filter(|release| is_eligible(channel, release))
        .max_by(|a, b| a.version.cmp(&b.version))?;
    (&candidate.version > installed).then_some(candidate)
}

#[must_use]
pub fn installable_releases(channel: Channel, releases: &[ReleaseSummary]) -> Vec<&ReleaseSummary> {
    let mut eligible: Vec<_> = releases
        .iter()
        .filter(|release| is_eligible(channel, release))
        .collect();
    eligible.sort_by(|a, b| b.version.cmp(&a.version));
    eligible.dedup_by(|a, b| a.version == b.version);
    eligible
}

#[must_use]
pub fn rollback_target(releases: &[ReleaseSummary]) -> Option<&ReleaseSummary> {
    releases
        .iter()
        .filter(|release| is_eligible(Channel::Stable, release))
        .max_by(|a, b| a.version.cmp(&b.version))
}

#[must_use]
pub fn select_candidate<'a>(
    channel: Channel,
    installed: &Version,
    releases: &'a [ReleaseSummary],
) -> Option<(&'a ReleaseSummary, bool)> {
    if channel == Channel::Stable && installed.is_prerelease() {
        let target = rollback_target(releases).filter(|release| release.version != *installed)?;
        let is_return_to_stable = target.version < *installed;
        return Some((target, is_return_to_stable));
    }
    best_update(channel, installed, releases).map(|release| (release, false))
}

fn parse_core(raw: &str) -> Option<(u64, u64, u64)> {
    let mut parts = raw.split('.');
    let major = parse_strict_u64(parts.next()?)?;
    let minor = parse_strict_u64(parts.next()?)?;
    let patch = parse_strict_u64(parts.next()?)?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

fn parse_prerelease(suffix: &str) -> Option<Prerelease> {
    let mut parts = suffix.split('.');
    let kind = parts.next()?;
    match kind {
        "alpha" | "beta" | "rc" => {
            let n = parse_strict_u64(parts.next()?)?;
            if n == 0 || parts.next().is_some() {
                return None;
            }
            let kind = match kind {
                "alpha" => BuildKind::Alpha,
                "beta" => BuildKind::Beta,
                _ => BuildKind::Rc,
            };
            Some(Prerelease {
                kind,
                ordinal: Ordinal {
                    primary: n,
                    suffix: 0,
                },
            })
        }
        "nightly" => {
            let date_str = parts.next()?;
            if date_str.len() != 8 || !date_str.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let date = date_str.parse::<u64>().ok()?;
            let suffix_n = match parts.next() {
                Some(n_str) => {
                    let n = parse_strict_u64(n_str)?;
                    if n == 0 {
                        return None;
                    }
                    n
                }
                None => 0,
            };
            if parts.next().is_some() {
                return None;
            }
            Some(Prerelease {
                kind: BuildKind::Nightly,
                ordinal: Ordinal {
                    primary: date,
                    suffix: suffix_n,
                },
            })
        }
        _ => None,
    }
}

fn parse_strict_u64(part: &str) -> Option<u64> {
    if part.is_empty()
        || (part.len() > 1 && part.starts_with('0'))
        || !part.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    part.parse::<u64>().ok()
}
