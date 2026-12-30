// SPDX-License-Identifier: MIT

use std::io::Read as _;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use kylver_tokens::updates::{
    AvailableReleaseInfo, BuildKind, CachedRelease, CachedReleaseNotes, Channel, InstallSource,
    ReleaseSummary, UpdateCheckCache, UpdateNetworkError, UpdateProbeKind, Version,
    select_candidate,
};
use serde::Deserialize;

use super::cache::{
    read_check_cache, read_notes_cache, unix_seconds_now, write_check_cache, write_notes_cache,
};
use super::manifest::{MANIFEST_NAME, REPOSITORY, SIGNATURES_NAME};

pub const CHECK_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);
pub const FAILURE_RETRY_INTERVAL: Duration = Duration::from_secs(15 * 60);
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

const GITHUB_API_ROOT: &str = "https://api.github.com/repos/wmfeht/kylver-de/releases";
const GITHUB_COMMITS_ROOT: &str = "https://api.github.com/repos/wmfeht/kylver-de/commits";
const GITHUB_RELEASES_URL: &str = "https://github.com/wmfeht/kylver-de/releases";
const NIX_STABLE_MANIFEST_URL: &str =
    "https://raw.githubusercontent.com/wmfeht/kylver-de/stable/Cargo.toml";
const PREVIEW_PAGE_SIZE: u32 = 30;
const MAX_JSON_RESPONSE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_NIX_MANIFEST_BYTES: u64 = 256 * 1024;
const MAX_REDIRECTS: u32 = 5;

#[derive(Clone, Debug)]
pub struct ProbeEndpoints {
    pub api_root: String,
    pub commits_root: String,
    pub releases_url: String,
    pub nix_manifest_url: String,
}

impl Default for ProbeEndpoints {
    fn default() -> Self {
        Self {
            api_root: GITHUB_API_ROOT.to_owned(),
            commits_root: GITHUB_COMMITS_ROOT.to_owned(),
            releases_url: GITHUB_RELEASES_URL.to_owned(),
            nix_manifest_url: NIX_STABLE_MANIFEST_URL.to_owned(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProbeOutcome {
    UpToDate {
        checked_at: u64,
    },
    Available {
        release: Box<AvailableReleaseInfo>,
        checked_at: u64,
    },
    Failed {
        message: String,
        checked_at: u64,
    },
}

#[derive(Deserialize)]
struct ReleaseResponse {
    tag_name: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    assets: Vec<ReleaseAsset>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    published_at: Option<String>,
}

#[derive(Deserialize)]
struct ReleaseAsset {
    name: String,
    browser_download_url: String,
}

#[derive(Deserialize)]
struct CommitResponse {
    sha: String,
}

#[derive(Deserialize)]
struct WorkspaceManifest {
    workspace: Option<WorkspaceSection>,
    package: Option<PackageSection>,
}

#[derive(Deserialize)]
struct WorkspaceSection {
    package: Option<PackageSection>,
}

#[derive(Deserialize)]
struct PackageSection {
    version: String,
}

struct RequestFailure {
    error: UpdateNetworkError,
    retry_after_unix_secs: Option<u64>,
}

enum ChannelFetch {
    Fetched {
        releases: Vec<ReleaseSummary>,
        etag: Option<String>,
    },
    Unchanged,
    Failed(RequestFailure),
}

#[must_use]
pub fn is_canonical_tag(tag: &str) -> bool {
    Version::parse(tag).is_some_and(|version| version.tag() == tag)
}

#[must_use]
pub fn release_page_url(releases_url: &str, tag: &str) -> String {
    format!("{releases_url}/tag/{tag}")
}

#[must_use]
pub fn check_for_updates_blocking(
    source: &InstallSource,
    channel: Channel,
    installed: &Version,
    cache_path: Option<&Path>,
    force: bool,
    endpoints: &ProbeEndpoints,
) -> ProbeOutcome {
    let now = unix_seconds_now();
    let cached = cache_path.and_then(read_check_cache);
    if let Some(cache) = cached.as_ref()
        && cache_is_fresh(cache, channel, force, now)
    {
        return outcome_from_cache(source, cache, channel, installed, &endpoints.releases_url);
    }

    match source.probe_kind() {
        UpdateProbeKind::NixStable => {
            check_package_version(channel, installed, cache_path, now, endpoints, || {
                fetch_nix_stable_version_inner(&endpoints.nix_manifest_url, now)
            })
        }
        UpdateProbeKind::PacmanSync { package } => {
            check_package_version(channel, installed, cache_path, now, endpoints, || {
                pacman_sync_repo_version(Path::new("/usr/bin/pacman"), &package).map_err(|error| {
                    RequestFailure {
                        error,
                        retry_after_unix_secs: None,
                    }
                })
            })
        }
        UpdateProbeKind::GithubReleases => fetch_github_update(
            channel,
            installed,
            cached.as_ref(),
            cache_path,
            now,
            endpoints,
        ),
    }
}

#[must_use]
pub fn fetch_release_notes_blocking(
    tag: &str,
    cache_path: Option<&Path>,
    endpoints: &ProbeEndpoints,
) -> Option<String> {
    if !is_canonical_tag(tag) {
        return None;
    }
    let now = unix_seconds_now();
    if let Some(cached) = cache_path.and_then(read_notes_cache)
        && cached.tag == tag
    {
        if let Some(notes) = cached.notes {
            return Some(notes);
        }
        if let Some(unavail_at) = cached.unavailable_at
            && unavail_at <= now
            && now.saturating_sub(unavail_at) < CHECK_INTERVAL.as_secs()
        {
            return None;
        }
    }

    let url = format!("{}/tags/{tag}", endpoints.api_root);
    match request_json_bounded::<ReleaseResponse>(&url, None, now) {
        Ok(Some((release, _))) => {
            let notes = release.body.unwrap_or_default();
            if let Some(path) = cache_path {
                write_notes_cache(
                    path,
                    &CachedReleaseNotes {
                        tag: tag.to_owned(),
                        notes: Some(notes.clone()),
                        published_at: release.published_at,
                        unavailable_at: None,
                    },
                );
            }
            Some(notes)
        }
        Ok(None)
        | Err(RequestFailure {
            error: UpdateNetworkError::Status { code: 404 },
            ..
        }) => {
            if let Some(path) = cache_path {
                write_notes_cache(
                    path,
                    &CachedReleaseNotes {
                        tag: tag.to_owned(),
                        notes: None,
                        published_at: None,
                        unavailable_at: Some(now),
                    },
                );
            }
            None
        }
        Err(_) => None,
    }
}

pub fn fetch_nix_stable_version(url: &str) -> Result<Option<Version>, UpdateNetworkError> {
    fetch_nix_stable_version_inner(url, unix_seconds_now()).map_err(|failure| failure.error)
}

fn fetch_nix_stable_version_inner(url: &str, now: u64) -> Result<Option<Version>, RequestFailure> {
    let mut response = agent_for_url(url)
        .get(url)
        .header("User-Agent", user_agent())
        .call()
        .map_err(|err| RequestFailure {
            error: map_ureq_error(&err),
            retry_after_unix_secs: None,
        })?;
    let status = response.status().as_u16();
    if status == 404 {
        return Ok(None);
    }
    if !(200..300).contains(&status) {
        return Err(RequestFailure {
            error: UpdateNetworkError::Status { code: status },
            retry_after_unix_secs: parse_retry_after(response.headers(), status, now),
        });
    }
    let mut body = String::new();
    response
        .body_mut()
        .as_reader()
        .take(MAX_NIX_MANIFEST_BYTES + 1)
        .read_to_string(&mut body)
        .map_err(|err| RequestFailure {
            error: UpdateNetworkError::Transport {
                detail: err.to_string(),
            },
            retry_after_unix_secs: None,
        })?;
    if body.len() as u64 > MAX_NIX_MANIFEST_BYTES {
        return Err(RequestFailure {
            error: UpdateNetworkError::Transport {
                detail: "Nix stable manifest exceeded size limit".to_owned(),
            },
            retry_after_unix_secs: None,
        });
    }
    let parsed: WorkspaceManifest = toml::from_str(&body).map_err(|err| RequestFailure {
        error: UpdateNetworkError::Transport {
            detail: format!("invalid Nix Cargo.toml: {err}"),
        },
        retry_after_unix_secs: None,
    })?;
    let raw_version = parsed
        .workspace
        .and_then(|w| w.package)
        .or(parsed.package)
        .map(|p| p.version);
    Ok(raw_version.as_deref().and_then(Version::parse))
}

pub fn pacman_sync_repo_version(
    pacman: &Path,
    package: &str,
) -> Result<Option<Version>, UpdateNetworkError> {
    let output = Command::new(pacman)
        .args([
            "--sync",
            "--print",
            "--print-format",
            "%n %v",
            "--",
            package,
        ])
        .output()
        .map_err(|err| UpdateNetworkError::Transport {
            detail: format!("could not query pacman: {err}"),
        })?;
    if !output.status.success() {
        return Err(UpdateNetworkError::Transport {
            detail: format!("{package} is not available in configured pacman repositories"),
        });
    }
    let stdout = String::from_utf8(output.stdout).map_err(|_| UpdateNetworkError::Transport {
        detail: "pacman returned non-UTF-8 output".to_owned(),
    })?;
    let found = stdout
        .lines()
        .filter_map(|line| line.trim().split_once(char::is_whitespace))
        .find(|(name, _)| *name == package)
        .and_then(|(_, ver)| Version::parse_arch_pkgver(ver.trim()));
    Ok(found)
}

fn check_package_version(
    channel: Channel,
    installed: &Version,
    cache_path: Option<&Path>,
    now: u64,
    endpoints: &ProbeEndpoints,
    probe: impl FnOnce() -> Result<Option<Version>, RequestFailure>,
) -> ProbeOutcome {
    let available = match probe() {
        Ok(Some(version)) if version > *installed => version,
        Ok(_) => {
            if let Some(path) = cache_path {
                write_check_cache(
                    path,
                    &UpdateCheckCache {
                        channel: channel.as_str().to_owned(),
                        checked_at: now,
                        etag: None,
                        releases: Vec::new(),
                        failure: None,
                        retry_after_unix_secs: None,
                    },
                );
            }
            return ProbeOutcome::UpToDate { checked_at: now };
        }
        Err(failure) => {
            let message = failure.error.user_message();
            if let Some(path) = cache_path {
                write_check_cache(
                    path,
                    &UpdateCheckCache {
                        channel: channel.as_str().to_owned(),
                        checked_at: now,
                        etag: None,
                        releases: Vec::new(),
                        failure: Some(failure.error),
                        retry_after_unix_secs: failure.retry_after_unix_secs,
                    },
                );
            }
            return ProbeOutcome::Failed {
                message,
                checked_at: now,
            };
        }
    };

    let tag = available.tag();
    let url = format!("{}/tags/{tag}", endpoints.api_root);
    let info = match request_json_bounded::<ReleaseResponse>(&url, None, now) {
        Ok(Some((release, _))) => {
            let accepts_prerelease = available.build_kind() != BuildKind::Stable;
            if let Some(summary) = to_release_summary(&release)
                && summary.version == available
                && (!summary.prerelease || accepts_prerelease)
            {
                let mut info = to_available_info(&summary, false, &endpoints.releases_url);
                info.commit = fetch_commit(&endpoints.commits_root, &summary.tag, now);
                info
            } else {
                fallback_package_available(&available, &tag, &endpoints.releases_url)
            }
        }
        Ok(None) | Err(_) => fallback_package_available(&available, &tag, &endpoints.releases_url),
    };

    if let Some(path) = cache_path {
        let entry = CachedRelease {
            tag: info.tag.clone(),
            draft: false,
            prerelease: info.kind != BuildKind::Stable,
            has_signed_manifest: true,
            asset_name: info.asset_name.clone(),
            download_url: info.download_url.clone(),
            published_at: info.published_at.clone(),
            notes: info.notes.clone(),
            commit: info.commit.clone(),
        };
        write_check_cache(
            path,
            &UpdateCheckCache {
                channel: channel.as_str().to_owned(),
                checked_at: now,
                etag: None,
                releases: vec![entry],
                failure: None,
                retry_after_unix_secs: None,
            },
        );
    }

    ProbeOutcome::Available {
        release: Box::new(info),
        checked_at: now,
    }
}

fn fallback_package_available(
    available: &Version,
    tag: &str,
    releases_url: &str,
) -> AvailableReleaseInfo {
    AvailableReleaseInfo {
        version: available.to_string(),
        tag: tag.to_owned(),
        url: release_page_url(releases_url, tag),
        kind: available.build_kind(),
        published_at: None,
        commit: None,
        asset_name: None,
        download_url: None,
        notes: String::new(),
        returns_to_stable: false,
    }
}

fn fetch_github_update(
    channel: Channel,
    installed: &Version,
    cached: Option<&UpdateCheckCache>,
    cache_path: Option<&Path>,
    now: u64,
    endpoints: &ProbeEndpoints,
) -> ProbeOutcome {
    let same_channel = cached.filter(|cache| cache.channel == channel.as_str());
    let etag = same_channel.and_then(|cache| cache.etag.as_deref());
    let fetched = match channel {
        Channel::Stable => fetch_stable_feed(&endpoints.api_root, etag, now),
        Channel::Preview | Channel::Nightly => fetch_list_feed(&endpoints.api_root, etag, now),
    };

    match fetched {
        ChannelFetch::Fetched { releases, etag } => {
            let outcome = resolve_selection(channel, installed, &releases, now, endpoints);
            let cached_entries = to_cached_entries(&releases, &outcome);
            if let Some(path) = cache_path {
                write_check_cache(
                    path,
                    &UpdateCheckCache {
                        channel: channel.as_str().to_owned(),
                        checked_at: now,
                        etag,
                        releases: cached_entries,
                        failure: None,
                        retry_after_unix_secs: None,
                    },
                );
            }
            outcome
        }
        ChannelFetch::Unchanged => {
            let releases = same_channel.map(|c| c.releases.clone()).unwrap_or_default();
            let cache = UpdateCheckCache {
                channel: channel.as_str().to_owned(),
                checked_at: now,
                etag: same_channel.and_then(|c| c.etag.clone()),
                releases,
                failure: None,
                retry_after_unix_secs: None,
            };
            if let Some(path) = cache_path {
                write_check_cache(path, &cache);
            }
            outcome_from_cache(
                &InstallSource::Unmanaged,
                &cache,
                channel,
                installed,
                &endpoints.releases_url,
            )
        }
        ChannelFetch::Failed(failure) => {
            let message = failure.error.user_message();
            if let Some(path) = cache_path {
                write_check_cache(
                    path,
                    &UpdateCheckCache {
                        channel: channel.as_str().to_owned(),
                        checked_at: now,
                        etag: same_channel.and_then(|c| c.etag.clone()),
                        releases: same_channel.map(|c| c.releases.clone()).unwrap_or_default(),
                        failure: Some(failure.error),
                        retry_after_unix_secs: failure.retry_after_unix_secs,
                    },
                );
            }
            ProbeOutcome::Failed {
                message,
                checked_at: now,
            }
        }
    }
}

fn cache_is_fresh(cache: &UpdateCheckCache, channel: Channel, force: bool, now: u64) -> bool {
    if force || cache.channel != channel.as_str() || cache.checked_at > now {
        return false;
    }
    if cache.failure.is_some() {
        if let Some(retry_at) = cache.retry_after_unix_secs {
            let capped = retry_at.min(cache.checked_at.saturating_add(CHECK_INTERVAL.as_secs()));
            return now < capped;
        }
        return now.saturating_sub(cache.checked_at) < FAILURE_RETRY_INTERVAL.as_secs();
    }
    now.saturating_sub(cache.checked_at) < CHECK_INTERVAL.as_secs()
}

#[must_use]
pub fn outcome_from_cache(
    source: &InstallSource,
    cache: &UpdateCheckCache,
    channel: Channel,
    installed: &Version,
    releases_url: &str,
) -> ProbeOutcome {
    if let Some(failure) = &cache.failure {
        return ProbeOutcome::Failed {
            message: failure.user_message(),
            checked_at: cache.checked_at,
        };
    }
    let summaries: Vec<ReleaseSummary> = cache
        .releases
        .iter()
        .filter_map(summary_from_cached)
        .collect();
    let selection = match source.probe_kind() {
        UpdateProbeKind::NixStable | UpdateProbeKind::PacmanSync { .. } => summaries
            .iter()
            .filter(|summary| !summary.draft && summary.version > *installed)
            .max_by(|a, b| a.version.cmp(&b.version))
            .map(|summary| (summary, false)),
        UpdateProbeKind::GithubReleases => select_candidate(channel, installed, &summaries),
    };
    match selection {
        Some((summary, rollback)) => {
            let mut info = to_available_info(summary, rollback, releases_url);
            info.commit = cache
                .releases
                .iter()
                .find(|entry| entry.tag == summary.tag)
                .and_then(|entry| entry.commit.clone());
            ProbeOutcome::Available {
                release: Box::new(info),
                checked_at: cache.checked_at,
            }
        }
        None => ProbeOutcome::UpToDate {
            checked_at: cache.checked_at,
        },
    }
}

fn resolve_selection(
    channel: Channel,
    installed: &Version,
    releases: &[ReleaseSummary],
    now: u64,
    endpoints: &ProbeEndpoints,
) -> ProbeOutcome {
    let Some((summary, rollback)) = select_candidate(channel, installed, releases) else {
        return ProbeOutcome::UpToDate { checked_at: now };
    };
    let mut info = to_available_info(summary, rollback, &endpoints.releases_url);
    info.commit = fetch_commit(&endpoints.commits_root, &summary.tag, now);
    ProbeOutcome::Available {
        release: Box::new(info),
        checked_at: now,
    }
}

fn to_cached_entries(releases: &[ReleaseSummary], outcome: &ProbeOutcome) -> Vec<CachedRelease> {
    let resolved_commit = match outcome {
        ProbeOutcome::Available { release, .. } => Some((&release.tag, &release.commit)),
        _ => None,
    };
    releases
        .iter()
        .map(|rel| CachedRelease {
            tag: rel.tag.clone(),
            draft: rel.draft,
            prerelease: rel.prerelease,
            has_signed_manifest: rel.has_signed_manifest,
            asset_name: rel.asset_name.clone(),
            download_url: rel.download_url.clone(),
            published_at: rel.published_at.clone(),
            notes: rel.notes.clone(),
            commit: resolved_commit
                .filter(|(tag, _)| **tag == rel.tag)
                .and_then(|(_, commit)| commit.clone()),
        })
        .collect()
}

fn summary_from_cached(entry: &CachedRelease) -> Option<ReleaseSummary> {
    let version = Version::parse(&entry.tag)?;
    if version.tag() != entry.tag {
        return None;
    }
    Some(ReleaseSummary {
        tag: version.tag(),
        version,
        draft: entry.draft,
        prerelease: entry.prerelease,
        has_signed_manifest: entry.has_signed_manifest,
        asset_name: entry.asset_name.clone(),
        download_url: entry.download_url.clone(),
        published_at: entry.published_at.clone(),
        notes: entry.notes.clone(),
    })
}

fn to_available_info(
    summary: &ReleaseSummary,
    returns_to_stable: bool,
    releases_url: &str,
) -> AvailableReleaseInfo {
    AvailableReleaseInfo {
        version: summary.version.to_string(),
        tag: summary.tag.clone(),
        url: release_page_url(releases_url, &summary.tag),
        kind: summary.version.build_kind(),
        published_at: summary.published_at.clone(),
        commit: None,
        asset_name: summary.asset_name.clone(),
        download_url: summary.download_url.clone(),
        notes: summary.notes.clone(),
        returns_to_stable,
    }
}

fn fetch_stable_feed(api_root: &str, etag: Option<&str>, now: u64) -> ChannelFetch {
    match request_json_bounded::<ReleaseResponse>(&format!("{api_root}/latest"), etag, now) {
        Ok(Some((release, etag))) => ChannelFetch::Fetched {
            releases: to_release_summary(&release).into_iter().collect(),
            etag,
        },
        Ok(None) => ChannelFetch::Unchanged,
        Err(RequestFailure {
            error: UpdateNetworkError::Status { code: 404 },
            ..
        }) => ChannelFetch::Fetched {
            releases: Vec::new(),
            etag: None,
        },
        Err(failure) => ChannelFetch::Failed(failure),
    }
}

fn fetch_list_feed(api_root: &str, etag: Option<&str>, now: u64) -> ChannelFetch {
    let url = format!("{api_root}?per_page={PREVIEW_PAGE_SIZE}");
    match request_json_bounded::<Vec<ReleaseResponse>>(&url, etag, now) {
        Ok(Some((releases, etag))) => ChannelFetch::Fetched {
            releases: releases.iter().filter_map(to_release_summary).collect(),
            etag,
        },
        Ok(None) => ChannelFetch::Unchanged,
        Err(failure) => ChannelFetch::Failed(failure),
    }
}

fn fetch_commit(commits_root: &str, tag: &str, now: u64) -> Option<String> {
    if !is_canonical_tag(tag) {
        return None;
    }
    request_json_bounded::<CommitResponse>(&format!("{commits_root}/{tag}"), None, now)
        .ok()
        .flatten()
        .map(|(resp, _)| resp.sha)
}

fn to_release_summary(release: &ReleaseResponse) -> Option<ReleaseSummary> {
    let version = Version::parse(&release.tag_name)?;
    let canonical_tag = version.tag();
    if release.tag_name != canonical_tag {
        return None;
    }
    let has_manifest = release.assets.iter().any(|a| a.name == MANIFEST_NAME);
    let has_sigs = release.assets.iter().any(|a| a.name == SIGNATURES_NAME);
    let arch_suffix = format!("-{}.pkg.tar.zst", std::env::consts::ARCH);
    let pkg_asset = release.assets.iter().find(|asset| {
        asset.name.starts_with("kylver-de-")
            && !asset.name.starts_with("kylver-de-debug-")
            && asset.name.ends_with(&arch_suffix)
    });
    Some(ReleaseSummary {
        tag: canonical_tag,
        version,
        draft: release.draft,
        prerelease: release.prerelease,
        has_signed_manifest: has_manifest && has_sigs,
        asset_name: pkg_asset.map(|a| a.name.clone()),
        download_url: pkg_asset.map(|a| a.browser_download_url.clone()),
        published_at: release.published_at.clone(),
        notes: release.body.clone().unwrap_or_default(),
    })
}

fn agent_for_url(url: &str) -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(REQUEST_TIMEOUT))
        .https_only(url.starts_with("https://"))
        .max_redirects(MAX_REDIRECTS)
        .http_status_as_error(false)
        .build()
        .into()
}

fn user_agent() -> String {
    format!("kylver-de/{}", env!("CARGO_PKG_VERSION"))
}

fn parse_retry_after(headers: &ureq::http::HeaderMap, status: u16, now: u64) -> Option<u64> {
    if !matches!(status, 403 | 429 | 503) {
        return None;
    }
    let cap = now.saturating_add(CHECK_INTERVAL.as_secs());
    if let Some(secs) = headers
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .and_then(|raw| raw.trim().parse::<u64>().ok())
    {
        return Some(now.saturating_add(secs).min(cap));
    }
    if let Some(reset) = headers
        .get("x-ratelimit-reset")
        .and_then(|v| v.to_str().ok())
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .filter(|&ts| ts > now)
    {
        return Some(reset.min(cap));
    }
    None
}

fn request_json_bounded<T: serde::de::DeserializeOwned>(
    url: &str,
    etag: Option<&str>,
    now: u64,
) -> Result<Option<(T, Option<String>)>, RequestFailure> {
    let mut req = agent_for_url(url)
        .get(url)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .header("User-Agent", user_agent());
    if let Some(tag) = etag {
        req = req.header("If-None-Match", tag);
    }
    let mut response = req.call().map_err(|err| RequestFailure {
        error: map_ureq_error(&err),
        retry_after_unix_secs: None,
    })?;
    let status = response.status().as_u16();
    if status == 304 {
        return Ok(None);
    }
    if !(200..300).contains(&status) {
        return Err(RequestFailure {
            error: UpdateNetworkError::Status { code: status },
            retry_after_unix_secs: parse_retry_after(response.headers(), status, now),
        });
    }
    let next_etag = response
        .headers()
        .get("etag")
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let mut buf = Vec::new();
    response
        .body_mut()
        .as_reader()
        .take(MAX_JSON_RESPONSE_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(|err| RequestFailure {
            error: UpdateNetworkError::Transport {
                detail: err.to_string(),
            },
            retry_after_unix_secs: None,
        })?;
    if buf.len() as u64 > MAX_JSON_RESPONSE_BYTES {
        return Err(RequestFailure {
            error: UpdateNetworkError::Transport {
                detail: "response exceeded size limit".to_owned(),
            },
            retry_after_unix_secs: None,
        });
    }
    let parsed: T = serde_json::from_slice(&buf).map_err(|err| RequestFailure {
        error: UpdateNetworkError::Transport {
            detail: format!("invalid JSON from {REPOSITORY}: {err}"),
        },
        retry_after_unix_secs: None,
    })?;
    Ok(Some((parsed, next_etag)))
}

fn map_ureq_error(err: &ureq::Error) -> UpdateNetworkError {
    match err {
        ureq::Error::StatusCode(code) => UpdateNetworkError::Status { code: *code },
        ureq::Error::Timeout(_) => UpdateNetworkError::Timeout,
        other => UpdateNetworkError::Transport {
            detail: other.to_string(),
        },
    }
}
