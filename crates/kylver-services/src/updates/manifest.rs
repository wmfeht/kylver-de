// SPDX-License-Identifier: MIT

use std::collections::HashSet;
use std::fs::File;
use std::io::Read;
use std::path::Path;

use ring::signature;
use serde::Deserialize;
use sha2::{Digest, Sha256};

pub const MANIFEST_NAME: &str = "kylver-update-manifest.json";
pub const SIGNATURES_NAME: &str = "kylver-update-manifest.signatures.json";
pub const MAX_MANIFEST_BYTES: u64 = 32 * 1024;
pub const MAX_SIGNATURES_BYTES: u64 = 8 * 1024;
pub const MAX_ARCHIVE_BYTES: u64 = 256 * 1024 * 1024;
pub const REPOSITORY: &str = "wmfeht/kylver-de";

const DOMAIN: &[u8] = b"kylver-update-manifest-v1\0";
const TRUSTED_KEYS_JSON: &str = include_str!("../../../../data/update-keys.json");

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedArtifact {
    pub name: String,
    pub target: String,
    pub format: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema: u32,
    repository: String,
    tag: String,
    source_commit: String,
    artifacts: Vec<SignedArtifact>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Signatures {
    schema: u32,
    signatures: Vec<SignatureEntry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SignatureEntry {
    key_id: String,
    signature: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedRelease {
    pub tag: String,
    pub source_commit: String,
    pub artifact: SignedArtifact,
}

impl VerifiedRelease {
    pub fn verify_archive(&self, path: &Path) -> Result<(), String> {
        let mut file =
            File::open(path).map_err(|err| format!("Could not open update archive: {err}"))?;
        let mut hasher = Sha256::new();
        let mut size = 0_u64;
        let mut buf = [0_u8; 64 * 1024];
        loop {
            let count = file
                .read(&mut buf)
                .map_err(|err| format!("Could not read update archive: {err}"))?;
            if count == 0 {
                break;
            }
            size = size.saturating_add(count as u64);
            if size > self.artifact.size {
                return Err("The update archive exceeds its signed size".to_owned());
            }
            hasher.update(&buf[..count]);
        }
        let actual_sha = hex::encode(hasher.finalize());
        if size != self.artifact.size || actual_sha != self.artifact.sha256 {
            return Err("The update archive does not match its signed size and SHA-256".to_owned());
        }
        Ok(())
    }

    pub fn verify_source_commit(&self, commit_file: &Path) -> Result<(), String> {
        let mut contents = String::new();
        File::open(commit_file)
            .and_then(|file| file.take(128).read_to_string(&mut contents))
            .map_err(|err| format!("Could not read packaged SOURCE_COMMIT: {err}"))?;
        if contents.len() >= 128 || contents.trim() != self.source_commit {
            return Err("The packaged source commit does not match the signed manifest".to_owned());
        }
        Ok(())
    }
}

pub fn production_trusted_keys() -> Result<Vec<String>, String> {
    serde_json::from_str(TRUSTED_KEYS_JSON)
        .map_err(|err| format!("Invalid built-in release keys: {err}"))
}

pub fn authenticate(
    manifest_bytes: &[u8],
    signatures_bytes: &[u8],
    expected_tag: &str,
    expected_target: &str,
    expected_format: &str,
) -> Result<VerifiedRelease, String> {
    let keys = production_trusted_keys()?;
    let refs: Vec<&str> = keys.iter().map(String::as_str).collect();
    authenticate_with_keys(
        manifest_bytes,
        signatures_bytes,
        expected_tag,
        expected_target,
        expected_format,
        &refs,
    )
}

pub fn authenticate_with_keys(
    manifest_bytes: &[u8],
    signatures_bytes: &[u8],
    expected_tag: &str,
    expected_target: &str,
    expected_format: &str,
    keys: &[&str],
) -> Result<VerifiedRelease, String> {
    if manifest_bytes.len() as u64 > MAX_MANIFEST_BYTES
        || signatures_bytes.len() as u64 > MAX_SIGNATURES_BYTES
    {
        return Err("Signed update metadata exceeds size limits".to_owned());
    }
    verify_signatures(manifest_bytes, signatures_bytes, keys)?;

    // Parse the original authenticated bytes rather than re-serialized JSON.
    let manifest: Manifest = serde_json::from_slice(manifest_bytes)
        .map_err(|err| format!("Invalid signed update manifest: {err}"))?;
    validate_manifest(manifest, expected_tag, expected_target, expected_format)
}

fn verify_signatures(
    manifest_bytes: &[u8],
    signatures_bytes: &[u8],
    keys: &[&str],
) -> Result<(), String> {
    let envelope: Signatures = serde_json::from_slice(signatures_bytes)
        .map_err(|err| format!("Invalid update signature envelope: {err}"))?;
    if envelope.schema != 1 || envelope.signatures.is_empty() || envelope.signatures.len() > 8 {
        return Err("Unsupported update signature format".to_owned());
    }
    let message = [DOMAIN, manifest_bytes].concat();
    let verified = keys.iter().any(|key_hex| {
        let Ok(public_key) = hex::decode(key_hex.trim()) else {
            return false;
        };
        if public_key.len() != 32 {
            return false;
        }
        let key_id = hex::encode(Sha256::digest(&public_key));
        envelope.signatures.iter().any(|entry| {
            if entry.key_id != key_id {
                return false;
            }
            let Ok(sig_bytes) = hex::decode(&entry.signature) else {
                return false;
            };
            signature::UnparsedPublicKey::new(&signature::ED25519, &public_key)
                .verify(&message, &sig_bytes)
                .is_ok()
        })
    });
    if !verified {
        return Err("No trusted release key signed this update manifest".to_owned());
    }
    Ok(())
}

fn validate_manifest(
    manifest: Manifest,
    expected_tag: &str,
    expected_target: &str,
    expected_format: &str,
) -> Result<VerifiedRelease, String> {
    if manifest.schema != 1
        || manifest.repository != REPOSITORY
        || manifest.tag != expected_tag
        || !is_lower_hex(&manifest.source_commit, 40)
        || manifest.artifacts.is_empty()
        || manifest.artifacts.len() > 8
    {
        return Err("Signed manifest does not identify the requested Kylver release".to_owned());
    }
    let mut seen_names = HashSet::new();
    let mut seen_keys = HashSet::new();
    for artifact in &manifest.artifacts {
        if !matches!(
            artifact.target.as_str(),
            "x86_64-unknown-linux-gnu" | "aarch64-unknown-linux-gnu"
        ) || !matches!(artifact.format.as_str(), "arch-pkg" | "tarball")
            || artifact.name.is_empty()
            || artifact.name.contains('/')
            || artifact.name.contains("..")
            || artifact.size == 0
            || artifact.size > MAX_ARCHIVE_BYTES
            || !is_lower_hex(&artifact.sha256, 64)
            || !seen_names.insert(&artifact.name)
            || !seen_keys.insert((&artifact.target, &artifact.format))
        {
            return Err("Signed manifest contains invalid or duplicate artifacts".to_owned());
        }
    }
    let artifact = manifest
        .artifacts
        .into_iter()
        .find(|entry| entry.target == expected_target && entry.format == expected_format)
        .ok_or_else(|| {
            format!("Signed manifest does not contain an update for {expected_target} ({expected_format})")
        })?;
    Ok(VerifiedRelease {
        tag: manifest.tag,
        source_commit: manifest.source_commit,
        artifact,
    })
}

fn is_lower_hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}
