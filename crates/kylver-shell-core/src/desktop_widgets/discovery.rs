// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use kylver_luau::ManifestSource;
use kylver_luau::ext_manifest::{DESKTOP_API_VERSION, ExtensionKind, ExtensionManifest};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, PartialEq)]
pub struct DiscoveredDesktopPackage {
    pub id: String,
    pub manifest: ExtensionManifest,
    pub dir: PathBuf,
    pub source: ManifestSource,
    pub package_digest: String,
    pub overrides_bundled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveryError {
    pub dir: PathBuf,
    pub message: String,
}

#[derive(Debug, Clone, Default)]
pub struct DesktopCatalog {
    pub packages: BTreeMap<String, DiscoveredDesktopPackage>,
    pub errors: Vec<DiscoveryError>,
}

#[must_use]
pub fn discover_desktop_packages(
    bundled_dir: Option<&Path>,
    user_dir: Option<&Path>,
) -> DesktopCatalog {
    let mut catalog = DesktopCatalog::default();
    if let Some(root) = bundled_dir {
        scan_root(root, ManifestSource::Bundled, &mut catalog);
    }
    if let Some(root) = user_dir {
        scan_root(root, ManifestSource::User, &mut catalog);
    }
    catalog
}

fn scan_root(root: &Path, source: ManifestSource, catalog: &mut DesktopCatalog) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    let mut dirs: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    dirs.sort();

    for dir in dirs {
        scan_package_dir(&dir, source, catalog);
    }
}

fn scan_package_dir(dir: &Path, source: ManifestSource, catalog: &mut DesktopCatalog) {
    let manifest_path = dir.join("manifest.toml");
    if !manifest_path.is_file() {
        return;
    }
    let Ok(raw) = std::fs::read_to_string(&manifest_path) else {
        return;
    };
    if !raw_declares_desktop_kind(&raw) {
        return;
    }
    let manifest = match ExtensionManifest::from_toml_str(&raw, &manifest_path) {
        Ok(m) => m,
        Err(err) => {
            catalog.errors.push(DiscoveryError {
                dir: dir.to_path_buf(),
                message: err.to_string(),
            });
            return;
        }
    };
    if let Err(reason) = check_desktop_contract(&manifest) {
        catalog.errors.push(DiscoveryError {
            dir: dir.to_path_buf(),
            message: reason,
        });
        return;
    }
    let digest = compute_package_digest(dir, &raw, &manifest.entry);
    let overrides_bundled =
        source == ManifestSource::User && catalog.packages.contains_key(&manifest.id);
    let id = manifest.id.clone();
    catalog.packages.insert(
        id.clone(),
        DiscoveredDesktopPackage {
            id,
            manifest,
            dir: dir.to_path_buf(),
            source,
            package_digest: digest,
            overrides_bundled,
        },
    );
}

#[must_use]
pub fn raw_declares_desktop_kind(raw: &str) -> bool {
    let Ok(value) = raw.parse::<toml::Table>() else {
        return false;
    };
    let Some(kinds) = value.get("kinds").and_then(toml::Value::as_array) else {
        return false;
    };
    kinds.iter().any(|item| {
        item.as_str()
            .is_some_and(|s| s.eq_ignore_ascii_case("desktop"))
    })
}

fn check_desktop_contract(manifest: &ExtensionManifest) -> Result<(), String> {
    if manifest.kinds != [ExtensionKind::Desktop] {
        return Err("desktop widgets must declare kinds = [\"desktop\"] alone".to_owned());
    }
    let Some(spec) = &manifest.desktop else {
        return Err("missing [desktop] section".to_owned());
    };
    if spec.api != DESKTOP_API_VERSION {
        return Err(format!(
            "unsupported desktop API version {} (expected {DESKTOP_API_VERSION})",
            spec.api
        ));
    }
    Ok(())
}

#[must_use]
pub fn compute_package_digest(dir: &Path, manifest_raw: &str, entry: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(manifest_raw.as_bytes());
    hasher.update(b"\0");
    let entry_path = dir.join(entry);
    if let Ok(entry_bytes) = std::fs::read(&entry_path) {
        hasher.update(&entry_bytes);
    }
    let sum = hasher.finalize();
    sum.iter().map(|b| format!("{b:02x}")).collect()
}

#[must_use]
pub fn is_desktop_manifest_dir(dir: &Path) -> bool {
    let manifest_path = dir.join("manifest.toml");
    std::fs::read_to_string(manifest_path).is_ok_and(|raw| raw_declares_desktop_kind(&raw))
}

#[must_use]
pub fn collect_desktop_extension_ids(
    bundled_dir: Option<&Path>,
    user_dir: Option<&Path>,
) -> std::collections::BTreeSet<String> {
    discover_desktop_packages(bundled_dir, user_dir)
        .packages
        .into_keys()
        .collect()
}
