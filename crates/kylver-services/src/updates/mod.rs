// SPDX-License-Identifier: MIT

pub mod cache;
pub mod manifest;
pub mod probe;
pub mod service;

#[cfg(test)]
mod tests;

pub use cache::{UpdatePaths, read_check_cache, read_notes_cache, read_update_state};
pub use manifest::{
    MANIFEST_NAME, MAX_ARCHIVE_BYTES, MAX_MANIFEST_BYTES, MAX_SIGNATURES_BYTES, REPOSITORY,
    SIGNATURES_NAME, SignedArtifact, VerifiedRelease, authenticate, authenticate_with_keys,
    production_trusted_keys,
};
pub use probe::{
    CHECK_INTERVAL, FAILURE_RETRY_INTERVAL, ProbeEndpoints, ProbeOutcome, REQUEST_TIMEOUT,
    check_for_updates_blocking, fetch_nix_stable_version, fetch_release_notes_blocking,
    is_canonical_tag, outcome_from_cache, pacman_sync_repo_version, release_page_url,
};
pub use service::{
    DAILY_CHECK_INTERVAL, STARTUP_CHECK_DELAY, UPDATE_AVAILABLE_SYNC_TAG, UPDATE_CHECK_DISABLE_ENV,
    UPDATE_OPEN_ACTION_KEY, UPDATE_RESTART_SYNC_TAG, UPDATE_SKIP_ACTION_PREFIX, UpdateService,
    parse_update_skip_action_key, update_checks_disabled_by_env, update_skip_action_key,
};
