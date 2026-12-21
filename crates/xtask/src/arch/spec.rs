// SPDX-License-Identifier: MIT

//! Canonical Arch metadata and deterministic PKGBUILD and .SRCINFO rendering.

use anyhow::{Result, bail};

use super::validate_arch_pkgver;
use crate::verify::{ARCH_PAM_BACKUP_PATH, ARCH_PKGNAME};

/// Canonical package description for `kylver-de`.
pub const ARCH_PKGDESC: &str =
    "Kylver Wayland Desktop Environment (compositor, portal, out-of-process shell, settings, CLI)";

/// Upstream repository URL for `kylver-de`.
pub const ARCH_URL: &str = "https://github.com/wmfeht/kylver-de";

/// Pacman install scriptlet filename referenced by `PKGBUILD` and `.SRCINFO`.
pub const ARCH_INSTALL_SCRIPTLET: &str = "kylver-de.install";

/// Canonical workspace release version used in checked-in `packaging/arch/PKGBUILD` and `.SRCINFO`.
pub const ARCH_CANONICAL_PKGVER: &str = "0.1.0";

/// Default Arch package release number.
pub const ARCH_CANONICAL_PKGREL: u32 = 1;

/// Supported CPU architectures for the Arch Linux package.
pub const ARCH_SUPPORTED_ARCHES: &[&str] = &["x86_64", "aarch64"];

/// SPDX license identifiers declared in `PKGBUILD` and `.SRCINFO`.
pub const ARCH_LICENSES: &[&str] = &["MIT"];

/// `makepkg` options declared in `PKGBUILD` and `.SRCINFO`.
pub const ARCH_OPTIONS: &[&str] = &["!lto"];

/// Virtual packages and binaries provided by `kylver-de`.
pub const ARCH_PROVIDES: &[&str] = &[
    "kylver",
    "kylver-broker",
    "kylver-portal",
    "kylver-shell",
    "kylver-settings",
    "kylverctl",
    "xdg-desktop-portal-impl",
];

/// Conflicting Arch packages.
pub const ARCH_CONFLICTS: &[&str] = &["kylver-de-git"];

/// Complete ELF-verified runtime `depends` list for `kylver-de`.
pub const ARCH_DEPENDS: &[&str] = &[
    "glibc",
    "gcc-libs",
    "mesa",
    "libdrm",
    "vulkan-icd-loader",
    "wayland",
    "libinput",
    "libxkbcommon",
    "seatd",
    "systemd-libs",
    "systemd",
    "pam",
    "pipewire",
    "wireplumber",
    "xdg-desktop-portal",
    "xorg-xwayland",
    "wl-clipboard",
    "polkit",
    "dbus",
];

/// Complete build-time `makedepends` list for `kylver-de`.
pub const ARCH_MAKEDEPENDS: &[&str] = &[
    "rust",
    "cargo",
    "clang",
    "pkgconf",
    "wayland-protocols",
    "vulkan-headers",
    "systemd",
];

/// Optional runtime integrations (`optdepends`) for `kylver-de`.
pub const ARCH_OPTDEPENDS: &[&str] = &[
    "bubblewrap: isolated client launcher for kylverctl drive --sandbox",
    "xdg-desktop-portal-gtk: FileChooser, OpenURI, Access, Background, and Notification portal fallback",
    "networkmanager: Wi-Fi, Ethernet, and VPN management in shell and settings",
    "bluez: Bluetooth adapter and device management",
    "upower: battery telemetry and keyboard backlight control",
    "power-profiles-daemon: power profile switching (Power Saver / Balanced / Performance)",
    "ddcutil: external monitor DDC/CI brightness control",
    "ffmpeg: screen recording and video capture",
    "fcitx5: input method editor (IME) support",
    "gnome-keyring: secret service and keyring integration",
    "udisks2: encrypted volume unlock via native Polkit agent",
    "ttf-jetbrains-mono-nerd: Nerd Font glyphs for status bar and shell UI",
    "foot: lightweight Wayland terminal emulator",
    "vulkan-virtio: hardware-accelerated Vulkan (virgl/Venus) inside QEMU VMs",
    "vulkan-swrast: software Vulkan (llvmpipe) fallback for headless or QEMU testing",
];

struct PackageSource {
    pkgver: String,
    pkgrel: u32,
    pkgbuild: &'static str,
    srcinfo: String,
    sha256sum: String,
}

/// Canonical Arch Linux package metadata used to render both `PKGBUILD` and `.SRCINFO`
/// deterministically from a single source of truth.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchPackageSpec {
    /// Arch package name (`kylver-de`).
    pub pkgname: String,
    /// Arch-valid package version matching `[A-Za-z0-9._+]+` with no `-` or leading `.`.
    pub pkgver: String,
    /// Arch package release number (`>= 1`).
    pub pkgrel: u32,
    /// Single-line package summary.
    pub pkgdesc: String,
    /// Target CPU architectures (`x86_64`, `aarch64`).
    pub arch: Vec<String>,
    /// Upstream project URL.
    pub url: String,
    /// SPDX license list.
    pub license: Vec<String>,
    /// Pacman scriptlet filename (`kylver-de.install`).
    pub install: String,
    /// Backup files preserved across upgrades (relative to `/`, no leading `/`).
    pub backup: Vec<String>,
    /// `makepkg` build options (`!lto`).
    pub options: Vec<String>,
    /// Provided commands and virtual packages.
    pub provides: Vec<String>,
    /// Conflicting packages.
    pub conflicts: Vec<String>,
    /// ELF-verified runtime dependencies.
    pub depends: Vec<String>,
    /// Build-time dependencies.
    pub makedepends: Vec<String>,
    /// Optional runtime integrations (`pkg: description`).
    pub optdepends: Vec<String>,
    /// `source=(...)` entry written into `PKGBUILD` (may reference `$pkgname`, `$pkgver`, `$url`).
    pub pkgbuild_source: String,
    /// Fully expanded `source = ...` entry written into `.SRCINFO`.
    pub srcinfo_source: String,
    /// SHA-256 checksum (64 lowercase hex characters or `SKIP`).
    pub sha256sum: String,
}

impl ArchPackageSpec {
    /// Returns the canonical checked-in Arch package specification for `packaging/arch/PKGBUILD`
    /// and `packaging/arch/.SRCINFO`.
    #[must_use]
    pub fn canonical() -> Self {
        Self::from_source(PackageSource {
            pkgver: ARCH_CANONICAL_PKGVER.to_owned(),
            pkgrel: ARCH_CANONICAL_PKGREL,
            pkgbuild: "$pkgname-$pkgver.tar.gz::$url/archive/refs/tags/v$pkgver.tar.gz",
            srcinfo: format!(
                "{ARCH_PKGNAME}-{ARCH_CANONICAL_PKGVER}.tar.gz::{ARCH_URL}/archive/refs/tags/v{ARCH_CANONICAL_PKGVER}.tar.gz"
            ),
            sha256sum: "SKIP".to_owned(),
        })
    }

    /// Creates a validated specification for a locally staged source snapshot tarball
    /// (`<pkgname>-<pkgver>.tar.gz`) with its computed SHA-256 digest.
    pub fn for_local_snapshot(pkgver: String, pkgrel: u32, sha256sum: String) -> Result<Self> {
        validate_arch_pkgver(&pkgver)?;
        if pkgrel == 0 {
            bail!("`--pkgrel` must be >= 1");
        }
        validate_sha256_entry(&sha256sum)?;

        let srcinfo_source = format!("{ARCH_PKGNAME}-{pkgver}.tar.gz");
        Ok(Self::from_source(PackageSource {
            pkgver,
            pkgrel,
            pkgbuild: "$pkgname-$pkgver.tar.gz",
            srcinfo: srcinfo_source,
            sha256sum,
        }))
    }

    fn from_source(source: PackageSource) -> Self {
        Self {
            pkgname: ARCH_PKGNAME.to_owned(),
            pkgver: source.pkgver,
            pkgrel: source.pkgrel,
            pkgdesc: ARCH_PKGDESC.to_owned(),
            arch: to_string_vec(ARCH_SUPPORTED_ARCHES),
            url: ARCH_URL.to_owned(),
            license: to_string_vec(ARCH_LICENSES),
            install: ARCH_INSTALL_SCRIPTLET.to_owned(),
            backup: vec![ARCH_PAM_BACKUP_PATH.to_owned()],
            options: to_string_vec(ARCH_OPTIONS),
            provides: to_string_vec(ARCH_PROVIDES),
            conflicts: to_string_vec(ARCH_CONFLICTS),
            depends: to_string_vec(ARCH_DEPENDS),
            makedepends: to_string_vec(ARCH_MAKEDEPENDS),
            optdepends: to_string_vec(ARCH_OPTDEPENDS),
            pkgbuild_source: source.pkgbuild.to_owned(),
            srcinfo_source: source.srcinfo,
            sha256sum: source.sha256sum,
        }
    }

    /// Renders a complete, deterministic Arch Linux `PKGBUILD` for this specification.
    #[must_use]
    pub fn render_pkgbuild(&self) -> String {
        let mut out = String::with_capacity(3072);
        out.push_str("# SPDX-License-Identifier: MIT\n\n");
        out.push_str("# Maintainer: Kylver Contributors <https://github.com/wmfeht/kylver-de>\n");
        out.push_str(&format!("pkgname={}\n", self.pkgname));
        out.push_str(&format!("pkgver={}\n", self.pkgver));
        out.push_str(&format!("pkgrel={}\n", self.pkgrel));
        out.push_str(&format!("pkgdesc=\"{}\"\n", self.pkgdesc));
        BashArray::Inline("arch", &self.arch).append_to(&mut out);
        out.push_str(&format!("url=\"{}\"\n", self.url));
        BashArray::Inline("license", &self.license).append_to(&mut out);
        out.push_str(&format!("install={}\n", self.install));
        BashArray::Inline("backup", &self.backup).append_to(&mut out);
        BashArray::Inline("options", &self.options).append_to(&mut out);
        BashArray::Multiline("provides", &self.provides).append_to(&mut out);
        BashArray::Inline("conflicts", &self.conflicts).append_to(&mut out);
        BashArray::Multiline("depends", &self.depends).append_to(&mut out);
        BashArray::Multiline("makedepends", &self.makedepends).append_to(&mut out);
        BashArray::Multiline("optdepends", &self.optdepends).append_to(&mut out);
        out.push_str(&format!("source=(\"{}\")\n", self.pkgbuild_source));
        out.push_str(&format!("sha256sums=('{}')\n", self.sha256sum));
        out.push_str(PKGBUILD_FUNCTIONS);
        out
    }

    /// Renders a complete, deterministic Arch Linux `.SRCINFO` matching `makepkg --printsrcinfo`.
    #[must_use]
    pub fn render_srcinfo(&self) -> String {
        let mut out = String::with_capacity(2048);
        out.push_str(&format!("pkgbase = {}\n", self.pkgname));
        out.push_str(&format!("\tpkgdesc = {}\n", self.pkgdesc));
        out.push_str(&format!("\tpkgver = {}\n", self.pkgver));
        out.push_str(&format!("\tpkgrel = {}\n", self.pkgrel));
        out.push_str(&format!("\turl = {}\n", self.url));
        out.push_str(&format!("\tinstall = {}\n", self.install));
        for (key, entries) in [
            ("arch", &self.arch),
            ("license", &self.license),
            ("makedepends", &self.makedepends),
            ("depends", &self.depends),
            ("optdepends", &self.optdepends),
            ("provides", &self.provides),
            ("conflicts", &self.conflicts),
            ("options", &self.options),
            ("backup", &self.backup),
        ] {
            for entry in entries {
                out.push_str(&format!("\t{key} = {entry}\n"));
            }
        }
        out.push_str(&format!("\tsource = {}\n", self.srcinfo_source));
        out.push_str(&format!("\tsha256sums = {}\n", self.sha256sum));
        out.push('\n');
        out.push_str(&format!("pkgname = {}\n", self.pkgname));
        out
    }
}

const PKGBUILD_FUNCTIONS: &str = r#"
# makepkg extracts the deterministic source tarball with every mtime at the epoch, so a kept
# $srcdir's cargo target dir would look newer than any edit and cargo would silently reuse stale
# binaries. After each successful build, record every source file's hash; before the next one,
# give the files that changed since a fresh mtime so cargo rebuilds exactly those crates.
_kylver_source_stamp() {
  printf '%s/.kylver-source-sha256' "${CARGO_TARGET_DIR:-target}"
}

_kylver_source_hashes() {
  local target_dir="${CARGO_TARGET_DIR:-target}" pwd_real target_real target_rel=""
  pwd_real="$(pwd -P)"
  target_real="$(realpath -m -- "$target_dir")"
  case "$target_real" in
    "$pwd_real"/*) target_rel="./${target_real#"$pwd_real"/}" ;;
  esac
  if [[ -n "$target_rel" && "$target_rel" != "./target" ]]; then
    find . \( -path ./target -o -path "$target_rel" \) -prune -o -type f -print0
  else
    find . -path ./target -prune -o -type f -print0
  fi | LC_ALL=C sort -z | xargs -0r sha256sum -z
}

_kylver_touch_changed_sources() {
  local stamp
  stamp="$(_kylver_source_stamp)"
  # No record (first build, or a target dir from before this check): treat every file as changed.
  [[ -f "$stamp" ]] || stamp=/dev/null
  _kylver_source_hashes | LC_ALL=C sort -z | LC_ALL=C comm -z -13 <(LC_ALL=C sort -z "$stamp") - \
    | cut -z -c67- | xargs -0r touch -c --
}

_kylver_record_source_hashes() {
  local stamp tmp
  stamp="$(_kylver_source_stamp)"
  mkdir -p "$(dirname "$stamp")"
  tmp="${stamp}.tmp.$$"
  if _kylver_source_hashes >"$tmp"; then
    mv -f "$tmp" "$stamp"
  else
    rm -f "$tmp"
    return 1
  fi
}

prepare() {
  cd "$pkgname-$pkgver"
  if command -v rustup >/dev/null 2>&1; then
    export RUSTUP_TOOLCHAIN="${RUSTUP_TOOLCHAIN:-stable}"
  fi
  cargo fetch --locked --target "$(rustc -vV | sed -n 's/host: //p')"
  _kylver_touch_changed_sources
}

build() {
  cd "$pkgname-$pkgver"
  if command -v rustup >/dev/null 2>&1; then
    export RUSTUP_TOOLCHAIN="${RUSTUP_TOOLCHAIN:-stable}"
  fi
  export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-target}"
  cargo build --release --locked --offline \
    -p kylver \
    -p kylver-broker \
    -p kylver-portal \
    -p kylver-shell \
    -p kylver-settings \
    -p kylverctl \
    -p xtask
  _kylver_record_source_hashes
}

check() {
  cd "$pkgname-$pkgver"
  if command -v rustup >/dev/null 2>&1; then
    export RUSTUP_TOOLCHAIN="${RUSTUP_TOOLCHAIN:-stable}"
  fi
  if [[ -z "${CARGO_HOME:-}" && -n "${HOME:-}" ]]; then
    export CARGO_HOME="$HOME/.cargo"
  fi
  if [[ -z "${RUSTUP_HOME:-}" && -n "${HOME:-}" ]]; then
    export RUSTUP_HOME="$HOME/.rustup"
  fi
  export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-target}"
  local tmp_xdg rc=0
  tmp_xdg="$(mktemp -d)"
  mkdir -p "$tmp_xdg/home" "$tmp_xdg/runtime"
  chmod 700 "$tmp_xdg/runtime"
  env \
    -u DISPLAY \
    -u WAYLAND_DISPLAY \
    -u WAYLAND_SOCKET \
    -u HYPRLAND_INSTANCE_SIGNATURE \
    -u SWAYSOCK \
    -u KYLVER_SOCKET \
    -u XDG_PICTURES_DIR \
    -u XDG_VIDEOS_DIR \
    -u BIN_DIR \
    DBUS_SESSION_BUS_ADDRESS=unix:path=/nonexistent/kylver-check-no-bus \
    NO_AT_BRIDGE=1 \
    HOME="$tmp_xdg/home" \
    XDG_RUNTIME_DIR="$tmp_xdg/runtime" \
    XDG_CONFIG_HOME="$tmp_xdg/config" \
    XDG_DATA_HOME="$tmp_xdg/data" \
    XDG_CACHE_HOME="$tmp_xdg/cache" \
    XDG_STATE_HOME="$tmp_xdg/state" \
    cargo test --release --locked --offline \
      -p xtask \
      -p kylver-protocol \
      -p kylver-tokens || rc=$?
  rm -rf "$tmp_xdg"
  return "$rc"
}

package() {
  cd "$pkgname-$pkgver"
  export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-target}"
  local xtask_bin="$CARGO_TARGET_DIR/release/xtask"
  "$xtask_bin" install \
    --destdir "$pkgdir" \
    --prefix /usr \
    --skip-build \
    --source-bin-dir "$CARGO_TARGET_DIR/release" \
    --repo-root "$PWD"
  "$xtask_bin" verify-staging \
    --destdir "$pkgdir" \
    --prefix /usr \
    --repo-root "$PWD"
}
"#;

fn to_string_vec(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_owned()).collect()
}

enum BashArray<'a> {
    Inline(&'a str, &'a [String]),
    Multiline(&'a str, &'a [String]),
}

impl BashArray<'_> {
    fn append_to(self, out: &mut String) {
        match self {
            Self::Inline(key, items) => {
                out.push_str(key);
                out.push_str("=(");
                for (idx, item) in items.iter().enumerate() {
                    if idx > 0 {
                        out.push(' ');
                    }
                    out.push('\'');
                    out.push_str(item);
                    out.push('\'');
                }
            }
            Self::Multiline(key, items) => {
                out.push_str(key);
                out.push_str("=(\n");
                for item in items {
                    out.push_str("  '");
                    out.push_str(item);
                    out.push_str("'\n");
                }
            }
        }
        out.push_str(")\n");
    }
}

fn validate_sha256_entry(value: &str) -> Result<()> {
    if value == "SKIP" {
        return Ok(());
    }
    if value.len() == 64
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Ok(());
    }
    bail!("invalid SHA-256 entry `{value}` (expected 64 lowercase hex chars or `SKIP`)");
}
