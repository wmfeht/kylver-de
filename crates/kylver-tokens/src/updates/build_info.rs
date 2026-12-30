// SPDX-License-Identifier: MIT

use serde::{Deserialize, Serialize};

use super::version::{BuildKind, Version};

const COMPILED_VERSION: &str = env!("CARGO_PKG_VERSION");
const COMPILED_RELEASE_TAG: &str = env!("KYLVER_COMPILED_RELEASE_TAG");
const COMPILED_BUILD_COMMIT: &str = env!("KYLVER_COMPILED_BUILD_COMMIT");
const COMPILED_BUILD_KIND: &str = env!("KYLVER_COMPILED_BUILD_KIND");
const COMPILED_UPDATER: &str = env!("KYLVER_COMPILED_UPDATER");

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildInfo {
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_tag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    pub build_kind: BuildKind,
    pub updater_enabled: bool,
}

impl BuildInfo {
    #[must_use]
    pub fn current() -> Self {
        let release_tag = non_empty(COMPILED_RELEASE_TAG).map(str::to_owned);
        let version = release_tag
            .as_deref()
            .and_then(Version::parse)
            .map_or_else(|| COMPILED_VERSION.to_owned(), |v| v.to_string());
        Self {
            version,
            release_tag,
            commit: non_empty(COMPILED_BUILD_COMMIT).map(str::to_owned),
            build_kind: BuildKind::parse(COMPILED_BUILD_KIND).unwrap_or(BuildKind::Dev),
            updater_enabled: updater_enabled(),
        }
    }

    #[must_use]
    pub fn short_commit(&self) -> Option<&str> {
        let commit = self.commit.as_deref()?;
        commit.get(..7).or(Some(commit))
    }

    #[must_use]
    pub fn installed_version(&self) -> Version {
        self.release_tag
            .as_deref()
            .and_then(Version::parse)
            .or_else(|| Version::parse(&self.version))
            .unwrap_or_else(|| {
                Version::parse("0.0.0").unwrap_or_else(|| unreachable!("static version 0.0.0"))
            })
    }

    #[must_use]
    pub fn is_tagged_release(&self) -> bool {
        self.release_tag.is_some()
    }
}

#[must_use]
pub const fn updater_enabled() -> bool {
    matches!(COMPILED_UPDATER.as_bytes(), b"enabled")
}

#[must_use]
pub fn release_tag() -> Option<&'static str> {
    non_empty(COMPILED_RELEASE_TAG)
}

#[must_use]
pub fn build_commit() -> Option<&'static str> {
    non_empty(COMPILED_BUILD_COMMIT)
}

#[must_use]
pub fn build_kind() -> BuildKind {
    BuildKind::parse(COMPILED_BUILD_KIND).unwrap_or(BuildKind::Dev)
}

#[must_use]
pub fn installed_version() -> Version {
    BuildInfo::current().installed_version()
}

fn non_empty(value: &str) -> Option<&str> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then_some(trimmed)
}
