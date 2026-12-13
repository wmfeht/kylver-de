//! Pure-Rust Arch Linux packaging, deterministic source tarball staging, FIPS 180-4 SHA-256
//! hashing, `PKGBUILD`/`.SRCINFO` rendering, and optional `makepkg` / `repo-add` orchestration.
//!
//! Zero external crate dependencies beyond `xtask`'s existing `anyhow` and `clap` dependencies are
//! used; SHA-256 hashing is implemented directly in safe Rust and verified against official NIST
//! FIPS 180-4 test vectors.

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{ErrorKind, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result, bail};
use clap::{Args, ValueEnum};

use crate::fs_ops::{MODE_DATA_FILE, atomic_write_file};
use crate::verify::{ARCH_PAM_BACKUP_PATH, ARCH_PKGNAME, VerifyArchPkgArgs, run_verify_arch_pkg};
use crate::{EnvPaths, resolve_repo_root};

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

static ARCH_TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

// ---------------------------------------------------------------------------
// Pure-Rust FIPS 180-4 SHA-256
// ---------------------------------------------------------------------------

const SHA256_INIT: [u32; 8] = [
    0x6a09_e667,
    0xbb67_ae85,
    0x3c6e_f372,
    0xa54f_f53a,
    0x510e_527f,
    0x9b05_688c,
    0x1f83_d9ab,
    0x5be0_cd19,
];

const SHA256_K: [u32; 64] = [
    0x428a_2f98,
    0x7137_4491,
    0xb5c0_fbcf,
    0xe9b5_dba5,
    0x3956_c25b,
    0x59f1_11f1,
    0x923f_82a4,
    0xab1c_5ed5,
    0xd807_aa98,
    0x1283_5b01,
    0x2431_85be,
    0x550c_7dc3,
    0x72be_5d74,
    0x80de_b1fe,
    0x9bdc_06a7,
    0xc19b_f174,
    0xe49b_69c1,
    0xefbe_4786,
    0x0fc1_9dc6,
    0x240c_a1cc,
    0x2de9_2c6f,
    0x4a74_84aa,
    0x5cb0_a9dc,
    0x76f9_88da,
    0x983e_5152,
    0xa831_c66d,
    0xb003_27c8,
    0xbf59_7fc7,
    0xc6e0_0bf3,
    0xd5a7_9147,
    0x06ca_6351,
    0x1429_2967,
    0x27b7_0a85,
    0x2e1b_2138,
    0x4d2c_6dfc,
    0x5338_0d13,
    0x650a_7354,
    0x766a_0abb,
    0x81c2_c92e,
    0x9272_2c85,
    0xa2bf_e8a1,
    0xa81a_664b,
    0xc24b_8b70,
    0xc76c_51a3,
    0xd192_e819,
    0xd699_0624,
    0xf40e_3585,
    0x106a_a070,
    0x19a4_c116,
    0x1e37_6c08,
    0x2748_774c,
    0x34b0_bcb5,
    0x391c_0cb3,
    0x4ed8_aa4a,
    0x5b9c_ca4f,
    0x682e_6ff3,
    0x748f_82ee,
    0x78a5_636f,
    0x84c8_7814,
    0x8cc7_0208,
    0x90be_fffa,
    0xa450_6ceb,
    0xbef9_a3f7,
    0xc671_78f2,
];

/// Streaming FIPS 180-4 SHA-256 hasher implemented in pure safe Rust.
#[derive(Debug, Clone)]
pub struct Sha256 {
    state: [u32; 8],
    buffer: [u8; 64],
    buffer_len: usize,
    total_bytes: u64,
}

impl Default for Sha256 {
    fn default() -> Self {
        Self::new()
    }
}

impl Sha256 {
    /// Creates a new SHA-256 hasher initialized to the FIPS 180-4 IV.
    #[must_use]
    pub fn new() -> Self {
        Self {
            state: SHA256_INIT,
            buffer: [0u8; 64],
            buffer_len: 0,
            total_bytes: 0,
        }
    }

    /// Feeds `data` into the SHA-256 state.
    pub fn update(&mut self, mut data: &[u8]) {
        self.total_bytes = self.total_bytes.wrapping_add(data.len() as u64);

        if self.buffer_len > 0 {
            let needed = 64 - self.buffer_len;
            let take = data.len().min(needed);
            if let (Some(dst), Some(src)) = (
                self.buffer.get_mut(self.buffer_len..self.buffer_len + take),
                data.get(..take),
            ) {
                dst.copy_from_slice(src);
            }
            self.buffer_len += take;
            data = data.get(take..).unwrap_or(&[]);

            if self.buffer_len == 64 {
                let block = self.buffer;
                self.compress(&block);
                self.buffer_len = 0;
            }
        }

        while data.len() >= 64 {
            let mut block = [0u8; 64];
            if let Some(src) = data.get(..64) {
                block.copy_from_slice(src);
            }
            self.compress(&block);
            data = data.get(64..).unwrap_or(&[]);
        }

        if !data.is_empty() {
            if let Some(dst) = self.buffer.get_mut(..data.len()) {
                dst.copy_from_slice(data);
            }
            self.buffer_len = data.len();
        }
    }

    /// Consumes the hasher and returns the 32-byte SHA-256 digest.
    #[must_use]
    pub fn finalize(mut self) -> [u8; 32] {
        let total_bits = self.total_bytes.wrapping_mul(8);

        let mut pad = [0u8; 64];
        pad[0] = 0x80;

        let pad_len = if self.buffer_len < 56 {
            56 - self.buffer_len
        } else {
            120 - self.buffer_len
        };

        let mut remaining = pad_len;
        let mut first = true;
        while remaining > 0 {
            let chunk = remaining.min(64);
            let slice = if first {
                first = false;
                pad.get(..chunk).unwrap_or(&[])
            } else {
                // Subsequent padding bytes are all zeros.
                &[0u8; 64][..chunk]
            };
            self.update_without_len(slice);
            remaining -= chunk;
        }

        let len_bytes = total_bits.to_be_bytes();
        self.update_without_len(&len_bytes);

        let mut digest = [0u8; 32];
        for (idx, word) in self.state.iter().enumerate() {
            let bytes = word.to_be_bytes();
            if let Some(dst) = digest.get_mut(idx * 4..idx * 4 + 4) {
                dst.copy_from_slice(&bytes);
            }
        }
        digest
    }

    /// Consumes the hasher and returns the 64-character lowercase hex SHA-256 digest.
    #[must_use]
    pub fn finalize_hex(self) -> String {
        let digest = self.finalize();
        encode_lower_hex(&digest)
    }

    fn update_without_len(&mut self, mut data: &[u8]) {
        while !data.is_empty() {
            let space = 64 - self.buffer_len;
            let take = data.len().min(space);
            if let (Some(dst), Some(src)) = (
                self.buffer.get_mut(self.buffer_len..self.buffer_len + take),
                data.get(..take),
            ) {
                dst.copy_from_slice(src);
            }
            self.buffer_len += take;
            data = data.get(take..).unwrap_or(&[]);

            if self.buffer_len == 64 {
                let block = self.buffer;
                self.compress(&block);
                self.buffer_len = 0;
            }
        }
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        let (chunks, _) = block.as_chunks::<4>();
        for (slot, chunk) in w.iter_mut().take(16).zip(chunks) {
            *slot = u32::from_be_bytes(*chunk);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let mut a = self.state[0];
        let mut b = self.state[1];
        let mut c = self.state[2];
        let mut d = self.state[3];
        let mut e = self.state[4];
        let mut f = self.state[5];
        let mut g = self.state[6];
        let mut h = self.state[7];

        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
        self.state[4] = self.state[4].wrapping_add(e);
        self.state[5] = self.state[5].wrapping_add(f);
        self.state[6] = self.state[6].wrapping_add(g);
        self.state[7] = self.state[7].wrapping_add(h);
    }
}

fn encode_lower_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(char::from(HEX[usize::from(byte >> 4)]));
        out.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    out
}

/// Computes the lowercase hexadecimal SHA-256 digest of `data`.
#[must_use]
pub fn sha256_bytes(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hasher.finalize_hex()
}

/// Streams a file from disk in 64 KiB chunks and returns its lowercase hexadecimal SHA-256 digest.
pub fn sha256_file(path: &Path) -> Result<String> {
    let mut file =
        File::open(path).with_context(|| format!("open {} for SHA-256", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let read = file
            .read(&mut buf)
            .with_context(|| format!("read {} for SHA-256", path.display()))?;
        if read == 0 {
            break;
        }
        if let Some(chunk) = buf.get(..read) {
            hasher.update(chunk);
        }
    }
    Ok(hasher.finalize_hex())
}

// ---------------------------------------------------------------------------
// Canonical Arch Package Spec & Rendering
// ---------------------------------------------------------------------------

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
        Self::base(
            ARCH_CANONICAL_PKGVER.to_owned(),
            ARCH_CANONICAL_PKGREL,
            "$pkgname-$pkgver.tar.gz::$url/archive/refs/tags/v$pkgver.tar.gz".to_owned(),
            format!(
                "{ARCH_PKGNAME}-{ARCH_CANONICAL_PKGVER}.tar.gz::{ARCH_URL}/archive/refs/tags/v{ARCH_CANONICAL_PKGVER}.tar.gz"
            ),
            "SKIP".to_owned(),
        )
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
        Ok(Self::base(
            pkgver,
            pkgrel,
            "$pkgname-$pkgver.tar.gz".to_owned(),
            srcinfo_source,
            sha256sum,
        ))
    }

    fn base(
        pkgver: String,
        pkgrel: u32,
        pkgbuild_source: String,
        srcinfo_source: String,
        sha256sum: String,
    ) -> Self {
        Self {
            pkgname: ARCH_PKGNAME.to_owned(),
            pkgver,
            pkgrel,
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
            pkgbuild_source,
            srcinfo_source,
            sha256sum,
        }
    }

    /// Renders a complete, deterministic Arch Linux `PKGBUILD` for this specification.
    #[must_use]
    pub fn render_pkgbuild(&self) -> String {
        let mut out = String::with_capacity(3072);
        out.push_str("# Maintainer: Kylver Contributors <https://github.com/wmfeht/kylver-de>\n");
        out.push_str(&format!("pkgname={}\n", self.pkgname));
        out.push_str(&format!("pkgver={}\n", self.pkgver));
        out.push_str(&format!("pkgrel={}\n", self.pkgrel));
        out.push_str(&format!("pkgdesc=\"{}\"\n", self.pkgdesc));
        push_inline_bash_array(&mut out, "arch", &self.arch);
        out.push_str(&format!("url=\"{}\"\n", self.url));
        push_inline_bash_array(&mut out, "license", &self.license);
        out.push_str(&format!("install={}\n", self.install));
        push_inline_bash_array(&mut out, "backup", &self.backup);
        push_inline_bash_array(&mut out, "options", &self.options);
        push_multiline_bash_array(&mut out, "provides", &self.provides);
        push_inline_bash_array(&mut out, "conflicts", &self.conflicts);
        push_multiline_bash_array(&mut out, "depends", &self.depends);
        push_multiline_bash_array(&mut out, "makedepends", &self.makedepends);
        push_multiline_bash_array(&mut out, "optdepends", &self.optdepends);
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
        for entry in &self.arch {
            out.push_str(&format!("\tarch = {entry}\n"));
        }
        for entry in &self.license {
            out.push_str(&format!("\tlicense = {entry}\n"));
        }
        for entry in &self.makedepends {
            out.push_str(&format!("\tmakedepends = {entry}\n"));
        }
        for entry in &self.depends {
            out.push_str(&format!("\tdepends = {entry}\n"));
        }
        for entry in &self.optdepends {
            out.push_str(&format!("\toptdepends = {entry}\n"));
        }
        for entry in &self.provides {
            out.push_str(&format!("\tprovides = {entry}\n"));
        }
        for entry in &self.conflicts {
            out.push_str(&format!("\tconflicts = {entry}\n"));
        }
        for entry in &self.options {
            out.push_str(&format!("\toptions = {entry}\n"));
        }
        for entry in &self.backup {
            out.push_str(&format!("\tbackup = {entry}\n"));
        }
        out.push_str(&format!("\tsource = {}\n", self.srcinfo_source));
        out.push_str(&format!("\tsha256sums = {}\n", self.sha256sum));
        out.push('\n');
        out.push_str(&format!("pkgname = {}\n", self.pkgname));
        out
    }
}

const PKGBUILD_FUNCTIONS: &str = r#"
prepare() {
  cd "$pkgname-$pkgver"
  if command -v rustup >/dev/null 2>&1; then
    export RUSTUP_TOOLCHAIN="${RUSTUP_TOOLCHAIN:-stable}"
  fi
  cargo fetch --locked --target "$(rustc -vV | sed -n 's/host: //p')"
}

build() {
  cd "$pkgname-$pkgver"
  if command -v rustup >/dev/null 2>&1; then
    export RUSTUP_TOOLCHAIN="${RUSTUP_TOOLCHAIN:-stable}"
  fi
  export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-target}"
  cargo build --release --locked --offline \
    -p kylver \
    -p kylver-portal \
    -p kylver-shell \
    -p kylver-settings \
    -p kylverctl \
    -p xtask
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
  if [[ -f LICENSE ]]; then
    install -Dm644 LICENSE "$pkgdir/usr/share/licenses/$pkgname/LICENSE"
  fi
}
"#;

fn to_string_vec(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_owned()).collect()
}

fn push_inline_bash_array(out: &mut String, key: &str, items: &[String]) {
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
    out.push_str(")\n");
}

fn push_multiline_bash_array(out: &mut String, key: &str, items: &[String]) {
    out.push_str(key);
    out.push_str("=(\n");
    for item in items {
        out.push_str("  '");
        out.push_str(item);
        out.push_str("'\n");
    }
    out.push_str(")\n");
}

// ---------------------------------------------------------------------------
// Version & Identifier Validation / Derivation
// ---------------------------------------------------------------------------

/// Validates that `pkgver` conforms to Arch Linux `makepkg` rules (`[A-Za-z0-9._+]+`, starting
/// with an ASCII alphanumeric character, with zero `-`, `:`, `/`, or whitespace).
pub fn validate_arch_pkgver(pkgver: &str) -> Result<()> {
    if pkgver.is_empty() {
        bail!("invalid Arch pkgver: must not be empty");
    }
    if let Some(first) = pkgver.chars().next()
        && !first.is_ascii_alphanumeric()
    {
        bail!(
            "invalid Arch pkgver `{pkgver}`: must start with an ASCII alphanumeric character (got `{first}`)"
        );
    }
    for ch in pkgver.chars() {
        if !(ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '+')) {
            bail!(
                "invalid Arch pkgver `{pkgver}`: disallowed character `{ch}` (allowed: [A-Za-z0-9._+])"
            );
        }
    }
    Ok(())
}

/// Validates a local pacman repository name (`--repo-name`), rejecting path separators, leading
/// `.` or `-`, and shell-unsafe characters.
pub fn validate_arch_repo_name(name: &str) -> Result<()> {
    if name.is_empty() {
        bail!("invalid `--repo-name`: must not be empty");
    }
    if let Some(first) = name.chars().next()
        && !first.is_ascii_alphanumeric()
    {
        bail!("invalid `--repo-name` `{name}`: must start with an ASCII alphanumeric character");
    }
    for ch in name.chars() {
        if !(ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-')) {
            bail!(
                "invalid `--repo-name` `{name}`: disallowed character `{ch}` (allowed: [A-Za-z0-9._-])"
            );
        }
    }
    Ok(())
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

/// Sanitizes a Cargo semver string (for example `0.1.0-rc.1`) into an Arch-compliant version
/// component containing only `[A-Za-z0-9._+]` and zero `-`.
pub fn sanitize_cargo_version_for_arch(raw: &str) -> Result<String> {
    let mut sanitized = String::with_capacity(raw.len());
    let mut prev_dot = false;
    for ch in raw.trim().chars() {
        let mapped = if ch == '-' {
            Some('.')
        } else if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '+') {
            Some(ch)
        } else {
            None
        };
        if let Some(c) = mapped {
            if c == '.' {
                if !prev_dot && !sanitized.is_empty() {
                    sanitized.push('.');
                    prev_dot = true;
                }
            } else {
                sanitized.push(c);
                prev_dot = false;
            }
        }
    }
    let trimmed = sanitized.trim_matches('.');
    validate_arch_pkgver(trimmed)?;
    Ok(trimmed.to_owned())
}

/// Reads the workspace version from `<repo_root>/Cargo.toml` (`[workspace.package].version`, with
/// fallback to `[package].version`).
pub fn read_workspace_version(repo_root: &Path) -> Result<String> {
    let cargo_toml_path = repo_root.join("Cargo.toml");
    let content = fs::read_to_string(&cargo_toml_path)
        .with_context(|| format!("read {}", cargo_toml_path.display()))?;
    parse_workspace_version_from_cargo_toml(&content)
        .with_context(|| format!("parse workspace version from {}", cargo_toml_path.display()))
}

fn parse_workspace_version_from_cargo_toml(content: &str) -> Result<String> {
    let mut current_section = String::new();
    let mut package_fallback: Option<String> = None;

    for raw_line in content.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with('[') {
            if let Some(end) = trimmed.find(']') {
                current_section = trimmed[1..end].trim().to_owned();
            }
            continue;
        }

        if current_section != "workspace.package" && current_section != "package" {
            continue;
        }

        if let Some((key, raw_val)) = trimmed.split_once('=')
            && key.trim() == "version"
            && let Some(version) = parse_toml_string_literal(raw_val.trim())
        {
            if current_section == "workspace.package" {
                return Ok(version);
            }
            package_fallback = Some(version);
        }
    }

    package_fallback.ok_or_else(|| {
        anyhow::anyhow!("missing `version = \"...\"` under `[workspace.package]` in Cargo.toml")
    })
}

fn parse_toml_string_literal(raw: &str) -> Option<String> {
    let quote = raw.chars().next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    let rest = raw.get(1..)?;
    let end = rest.find(quote)?;
    let value = rest.get(..end)?.trim();
    if value.is_empty() {
        None
    } else {
        Some(value.to_owned())
    }
}

/// Derives an Arch-compliant snapshot version `<ver>.r<revcount>.g<shortsha>` from the workspace
/// `Cargo.toml` and `git` history at `repo_root`.
pub fn derive_arch_pkgver(repo_root: &Path) -> Result<String> {
    let raw_version = read_workspace_version(repo_root)?;
    let base_ver = sanitize_cargo_version_for_arch(&raw_version)?;

    let rev_count = run_git_capture(repo_root, &["rev-list", "--count", "HEAD"])?;
    let rev_count = rev_count.trim();
    if rev_count.is_empty() || !rev_count.bytes().all(|b| b.is_ascii_digit()) {
        bail!("unexpected `git rev-list --count HEAD` output: `{rev_count}`");
    }

    let short_sha = run_git_capture(repo_root, &["rev-parse", "--short=7", "HEAD"])?;
    let short_sha = short_sha.trim();
    if short_sha.is_empty() || !short_sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("unexpected `git rev-parse --short=7 HEAD` output: `{short_sha}`");
    }

    let derived = format!("{base_ver}.r{rev_count}.g{short_sha}");
    validate_arch_pkgver(&derived)?;
    Ok(derived)
}

fn run_git_capture(repo_root: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(args)
        .output()
        .with_context(|| format!("spawn `git {}` in {}", args.join(" "), repo_root.display()))?;
    if !output.status.success() {
        bail!(
            "`git {}` failed in {}: {}",
            args.join(" "),
            repo_root.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    String::from_utf8(output.stdout)
        .with_context(|| format!("decode UTF-8 output from `git {}`", args.join(" ")))
}

// ---------------------------------------------------------------------------
// CLI Arguments & Injectable Runner
// ---------------------------------------------------------------------------

/// Strategy used to assemble the `<pkgname>-<pkgver>.tar.gz` source archive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
pub enum ArchSourceMode {
    /// Pack tracked and non-ignored untracked working-tree files deterministically via `git ls-files`
    /// and GNU `tar` (excluding `.git/`, `target/`, and `--out-dir`).
    #[default]
    Worktree,
    /// Pack the committed `HEAD` tree via `git archive`.
    GitArchive,
}

impl ArchSourceMode {
    /// Returns the human-readable CLI spelling of the source mode.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Worktree => "worktree",
            Self::GitArchive => "git-archive",
        }
    }
}

/// CLI arguments for `xtask pkg-arch`.
#[derive(Debug, Clone, Args)]
pub struct PkgArchArgs {
    /// Output staging directory for the source tarball, `PKGBUILD`, `.SRCINFO`, install scriptlet,
    /// built package archive, and optional local pacman repository database (defaults to
    /// `${CARGO_TARGET_DIR:-<repo>/target}/arch-pkg`).
    #[arg(long, value_name = "DIR")]
    pub out_dir: Option<PathBuf>,

    /// Source snapshot mode (`worktree` includes local non-ignored edits; `git-archive` packs `HEAD`).
    #[arg(long, value_enum, default_value_t = ArchSourceMode::Worktree)]
    pub source_mode: ArchSourceMode,

    /// Explicit Arch `pkgver` override (defaults to `<workspace_ver>.r<revcount>.g<shortsha>`).
    #[arg(long, value_name = "VER")]
    pub pkgver: Option<String>,

    /// Arch `pkgrel` integer (`>= 1`, defaults to `1`).
    #[arg(long, value_name = "N", default_value_t = ARCH_CANONICAL_PKGREL)]
    pub pkgrel: u32,

    /// Only stage `PKGBUILD`, `.SRCINFO`, `kylver-de.install`, and `<pkgname>-<pkgver>.tar.gz`
    /// without invoking `makepkg` (this is also the default when `--makepkg` is omitted).
    #[arg(long, conflicts_with = "makepkg")]
    pub stage_only: bool,

    /// Invoke `makepkg` in `--out-dir` after staging and verify the resulting `.pkg.tar.*` archive
    /// with `xtask verify-arch-pkg`.
    #[arg(long, conflicts_with = "stage_only")]
    pub makepkg: bool,

    /// Pass `--nocheck` to `makepkg` (skip `check()`).
    #[arg(long, requires = "makepkg")]
    pub nocheck: bool,

    /// Pass `--cleanbuild` to `makepkg` (clean `$srcdir` before building).
    #[arg(long, requires = "makepkg")]
    pub cleanbuild: bool,

    /// Pass `--syncdeps` to `makepkg` (install missing dependencies with `pacman`).
    #[arg(long, requires = "makepkg")]
    pub syncdeps: bool,

    /// Optional local pacman repository name (for example `kylver-local`). Runs `repo-add` to
    /// create or update `<out-dir>/<NAME>.db.tar.gz` from the built or existing `.pkg.tar.*`.
    #[arg(long, value_name = "NAME")]
    pub repo_name: Option<String>,

    /// Print every planned staging, tarball, `makepkg`, and `repo-add` action without modifying
    /// disk or executing build tools.
    #[arg(long)]
    pub dry_run: bool,

    /// Override workspace root directory containing `Cargo.toml` and `packaging/arch/`.
    #[arg(long, value_name = "DIR")]
    pub repo_root: Option<PathBuf>,
}

/// Injectable abstraction for Arch Linux host packaging commands (`makepkg` and `repo-add`).
pub trait ArchToolRunner {
    /// Executes `makepkg <args...>` inside `work_dir`.
    fn run_makepkg(&mut self, work_dir: &Path, args: &[&str]) -> Result<()>;

    /// Executes `repo-add <db_path> <packages...>`.
    fn run_repo_add(&mut self, db_path: &Path, packages: &[PathBuf]) -> Result<()>;
}

/// Production [`ArchToolRunner`] that spawns `makepkg` and `repo-add` from `PATH`.
#[derive(Debug, Default)]
pub struct ProcessArchToolRunner;

impl ArchToolRunner for ProcessArchToolRunner {
    fn run_makepkg(&mut self, work_dir: &Path, args: &[&str]) -> Result<()> {
        let status = match Command::new("makepkg")
            .current_dir(work_dir)
            .env("PKGDEST", work_dir)
            .args(args)
            .status()
        {
            Ok(status) => status,
            Err(err) if err.kind() == ErrorKind::NotFound => {
                bail!(
                    "`makepkg` not found on PATH; run on Arch Linux, pass `--stage-only`, or use `mise run pkg:arch:container`"
                );
            }
            Err(err) => {
                return Err(err).with_context(|| {
                    format!(
                        "spawn `makepkg {}` in {}",
                        args.join(" "),
                        work_dir.display()
                    )
                });
            }
        };
        if !status.success() {
            bail!(
                "`makepkg {}` exited with status {}",
                args.join(" "),
                format_exit_status(status.code())
            );
        }
        Ok(())
    }

    fn run_repo_add(&mut self, db_path: &Path, packages: &[PathBuf]) -> Result<()> {
        let status = match Command::new("repo-add")
            .arg(db_path)
            .args(packages)
            .status()
        {
            Ok(status) => status,
            Err(err) if err.kind() == ErrorKind::NotFound => {
                bail!(
                    "`repo-add` not found on PATH; install Arch `pacman` tools or use `mise run pkg:arch:container`"
                );
            }
            Err(err) => {
                return Err(err).with_context(|| format!("spawn `repo-add {}`", db_path.display()));
            }
        };
        if !status.success() {
            bail!(
                "`repo-add {}` exited with status {}",
                db_path.display(),
                format_exit_status(status.code())
            );
        }
        Ok(())
    }
}

fn format_exit_status(code: Option<i32>) -> String {
    code.map_or_else(|| "signal".to_owned(), |c| c.to_string())
}

// ---------------------------------------------------------------------------
// Execution Entry Points
// ---------------------------------------------------------------------------

/// Executes `xtask pkg-arch` using [`ProcessArchToolRunner`].
pub fn run_pkg_arch(args: &PkgArchArgs, env_paths: &EnvPaths, out: &mut dyn Write) -> Result<()> {
    let mut runner = ProcessArchToolRunner;
    run_pkg_arch_with_runner(args, env_paths, &mut runner, out)
}

/// Executes `xtask pkg-arch` using a caller-supplied [`ArchToolRunner`] (for hermetic testing of
/// `--makepkg` and `--repo-name` flows on non-Arch hosts).
pub fn run_pkg_arch_with_runner(
    args: &PkgArchArgs,
    env_paths: &EnvPaths,
    runner: &mut dyn ArchToolRunner,
    out: &mut dyn Write,
) -> Result<()> {
    if args.pkgrel == 0 {
        bail!("`--pkgrel` must be >= 1");
    }
    if let Some(repo_name) = &args.repo_name {
        validate_arch_repo_name(repo_name)?;
    }

    let repo_root = resolve_absolute_path(&resolve_repo_root(args.repo_root.as_deref())?)?;
    let out_dir = resolve_absolute_path(&resolve_out_dir(args, &repo_root, env_paths))?;
    if out_dir == repo_root {
        bail!(
            "`--out-dir` must not be the repository root itself ({})",
            repo_root.display()
        );
    }

    let install_src_path = repo_root
        .join("packaging/arch")
        .join(ARCH_INSTALL_SCRIPTLET);
    if !install_src_path.is_file() {
        bail!(
            "required Arch install scriptlet not found at {}",
            install_src_path.display()
        );
    }

    let pkgver = match &args.pkgver {
        Some(explicit) => {
            validate_arch_pkgver(explicit)?;
            explicit.clone()
        }
        None => derive_arch_pkgver(&repo_root)?,
    };

    let tarball_name = format!("{ARCH_PKGNAME}-{pkgver}.tar.gz");
    let tarball_path = out_dir.join(&tarball_name);
    let pkgbuild_path = out_dir.join("PKGBUILD");
    let srcinfo_path = out_dir.join(".SRCINFO");
    let install_dst_path = out_dir.join(ARCH_INSTALL_SCRIPTLET);
    let makepkg_args = build_makepkg_args(args);

    if args.dry_run {
        writeln!(
            out,
            "[dry-run] Would stage Arch package `{ARCH_PKGNAME}` version `{pkgver}-{}` in {}",
            args.pkgrel,
            out_dir.display()
        )?;
        match args.source_mode {
            ArchSourceMode::Worktree => writeln!(
                out,
                "[dry-run] Would build deterministic worktree source tarball: {} (from {}, excluding .git/, target/, and output dir)",
                tarball_path.display(),
                repo_root.display()
            )?,
            ArchSourceMode::GitArchive => writeln!(
                out,
                "[dry-run] Would run: git -C {} archive --format=tar.gz --prefix={ARCH_PKGNAME}-{pkgver}/ -o {} HEAD",
                repo_root.display(),
                tarball_path.display()
            )?,
        }
        writeln!(
            out,
            "[dry-run] Would compute pure-Rust SHA-256 of {}",
            tarball_path.display()
        )?;
        writeln!(
            out,
            "[dry-run] Would write {} (0644)",
            pkgbuild_path.display()
        )?;
        writeln!(
            out,
            "[dry-run] Would write {} (0644)",
            srcinfo_path.display()
        )?;
        writeln!(
            out,
            "[dry-run] Would stage {} -> {} (0644)",
            install_src_path.display(),
            install_dst_path.display()
        )?;
        if args.makepkg {
            writeln!(
                out,
                "[dry-run] Would run: PKGDEST={} makepkg {} (in {})",
                out_dir.display(),
                makepkg_args.join(" "),
                out_dir.display()
            )?;
            writeln!(
                out,
                "[dry-run] Would verify emitted archive matching {ARCH_PKGNAME}-{pkgver}-{}-<arch>.pkg.tar.* via `xtask verify-arch-pkg`",
                args.pkgrel
            )?;
        }
        if let Some(repo_name) = &args.repo_name {
            let db_path = out_dir.join(format!("{repo_name}.db.tar.gz"));
            writeln!(
                out,
                "[dry-run] Would verify packages and run: repo-add {} <built-or-existing .pkg.tar.*>",
                db_path.display()
            )?;
        }
        writeln!(out, "[dry-run] Dry run complete; no changes were made.")?;
        return Ok(());
    }

    let install_bytes = fs::read(&install_src_path)
        .with_context(|| format!("read {}", install_src_path.display()))?;
    fs::create_dir_all(&out_dir)
        .with_context(|| format!("create Arch staging directory {}", out_dir.display()))?;

    let prefix_dir = format!("{ARCH_PKGNAME}-{pkgver}");
    match args.source_mode {
        ArchSourceMode::Worktree => {
            create_worktree_tarball(&repo_root, &out_dir, &tarball_path, &prefix_dir)?;
        }
        ArchSourceMode::GitArchive => {
            create_git_archive_tarball(&repo_root, &tarball_path, &prefix_dir)?;
        }
    }

    let sha256 = sha256_file(&tarball_path)?;
    let spec = ArchPackageSpec::for_local_snapshot(pkgver.clone(), args.pkgrel, sha256.clone())?;
    let pkgbuild_content = spec.render_pkgbuild();
    let srcinfo_content = spec.render_srcinfo();

    atomic_write_file(&pkgbuild_path, pkgbuild_content.as_bytes(), MODE_DATA_FILE)?;
    atomic_write_file(&srcinfo_path, srcinfo_content.as_bytes(), MODE_DATA_FILE)?;
    atomic_write_file(&install_dst_path, &install_bytes, MODE_DATA_FILE)?;

    writeln!(
        out,
        "Staged Arch package sources for `{ARCH_PKGNAME}` {pkgver}-{} ({}) in {}:",
        args.pkgrel,
        args.source_mode.as_str(),
        out_dir.display()
    )?;
    writeln!(out, "  tarball : {}", tarball_path.display())?;
    writeln!(out, "  sha256  : {sha256}")?;
    writeln!(out, "  PKGBUILD: {}", pkgbuild_path.display())?;
    writeln!(out, "  .SRCINFO: {}", srcinfo_path.display())?;
    writeln!(out, "  install : {}", install_dst_path.display())?;

    if args.makepkg {
        // Remove any stale matching archives (for example from a prior build with a different
        // `PKGEXT`) so post-build discovery uniquely identifies the freshly built package.
        let stale_pkgs = find_built_packages(&out_dir, Some((&pkgver, args.pkgrel)))?;
        for stale in &stale_pkgs {
            writeln!(out, "Removing stale package archive {}", stale.display())?;
            fs::remove_file(stale).with_context(|| {
                format!("remove stale Arch package archive {}", stale.display())
            })?;
        }

        writeln!(
            out,
            "Running `makepkg {}` in {}...",
            makepkg_args.join(" "),
            out_dir.display()
        )?;
        runner.run_makepkg(&out_dir, &makepkg_args)?;

        let built_pkgs = find_built_packages(&out_dir, Some((&pkgver, args.pkgrel)))?;
        if built_pkgs.is_empty() {
            bail!(
                "`makepkg` succeeded but no built package matching `{ARCH_PKGNAME}-{pkgver}-{}-<arch>.pkg.tar.*` was found in {}",
                args.pkgrel,
                out_dir.display()
            );
        }
        if built_pkgs.len() != 1 {
            let found: Vec<String> = built_pkgs
                .iter()
                .map(|path| path.display().to_string())
                .collect();
            bail!(
                "`makepkg` produced {} matching packages for `{ARCH_PKGNAME}-{pkgver}-{}` in {} (expected exactly 1): {}",
                built_pkgs.len(),
                args.pkgrel,
                out_dir.display(),
                found.join(", ")
            );
        }

        for pkg in &built_pkgs {
            run_verify_arch_pkg(
                &VerifyArchPkgArgs {
                    package: pkg.clone(),
                    repo_root: Some(repo_root.clone()),
                },
                out,
            )?;
        }

        if let Some(repo_name) = &args.repo_name {
            let db_path = out_dir.join(format!("{repo_name}.db.tar.gz"));
            writeln!(
                out,
                "Updating local pacman repository {} with {} package(s)...",
                db_path.display(),
                built_pkgs.len()
            )?;
            runner.run_repo_add(&db_path, &built_pkgs)?;
        }
    } else if let Some(repo_name) = &args.repo_name {
        let existing_pkgs = find_built_packages(&out_dir, None)?;
        if existing_pkgs.is_empty() {
            bail!(
                "`--repo-name {repo_name}` requested without `--makepkg`, but no built `{ARCH_PKGNAME}-<pkgver>-<pkgrel>-<arch>.pkg.tar.*` archive exists in {} (run with `--makepkg` or build the package first)",
                out_dir.display()
            );
        }
        for pkg in &existing_pkgs {
            run_verify_arch_pkg(
                &VerifyArchPkgArgs {
                    package: pkg.clone(),
                    repo_root: Some(repo_root.clone()),
                },
                out,
            )?;
        }
        let db_path = out_dir.join(format!("{repo_name}.db.tar.gz"));
        writeln!(
            out,
            "Updating local pacman repository {} with {} verified existing package(s)...",
            db_path.display(),
            existing_pkgs.len()
        )?;
        runner.run_repo_add(&db_path, &existing_pkgs)?;
    }

    Ok(())
}

fn resolve_out_dir(args: &PkgArchArgs, repo_root: &Path, env_paths: &EnvPaths) -> PathBuf {
    if let Some(dir) = &args.out_dir {
        return dir.clone();
    }
    let target_root = env_paths
        .cargo_target_dir
        .clone()
        .unwrap_or_else(|| repo_root.join("target"));
    target_root.join("arch-pkg")
}

fn build_makepkg_args(args: &PkgArchArgs) -> Vec<&'static str> {
    let mut cmd_args = vec!["--force", "--noconfirm"];
    if args.syncdeps {
        cmd_args.push("--syncdeps");
    }
    if args.nocheck {
        cmd_args.push("--nocheck");
    }
    if args.cleanbuild {
        cmd_args.push("--cleanbuild");
    }
    cmd_args
}

fn resolve_absolute_path(path: &Path) -> Result<PathBuf> {
    if let Ok(canon) = fs::canonicalize(path) {
        return Ok(canon);
    }

    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .context("resolve current working directory")?
            .join(path)
    };

    // Walk up until we find an existing ancestor to canonicalize (handles symlinks like
    // `/var -> /private/var` or temp dirs when the leaf directory has not yet been created).
    let mut tail = Vec::new();
    let mut cursor = abs.as_path();
    while !cursor.exists() {
        if let Some(name) = cursor.file_name() {
            tail.push(name.to_os_string());
        } else {
            break;
        }
        match cursor.parent() {
            Some(parent) => cursor = parent,
            None => break,
        }
    }

    let mut base = fs::canonicalize(cursor).unwrap_or_else(|_| normalize_components(cursor));
    for segment in tail.into_iter().rev() {
        base.push(segment);
    }
    Ok(normalize_components(&base))
}

fn normalize_components(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

// ---------------------------------------------------------------------------
// Deterministic Tarball Builders
// ---------------------------------------------------------------------------

struct TempFileGuard {
    path: PathBuf,
    armed: bool,
}

impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn sibling_temp_tarball_path(final_path: &Path) -> Result<PathBuf> {
    let parent = final_path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("tarball path has no parent: {}", final_path.display()))?;
    let stem = final_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("archive");
    let pid = std::process::id();
    let seq = ARCH_TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    Ok(parent.join(format!(".{stem}.tmp.{pid}.{seq}")))
}

fn collect_worktree_files(repo_root: &Path, out_dir: &Path) -> Result<Vec<String>> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args([
            "ls-files",
            "--cached",
            "--others",
            "--exclude-standard",
            "-z",
        ])
        .output()
        .with_context(|| format!("spawn `git ls-files` in {}", repo_root.display()))?;
    if !output.status.success() {
        bail!(
            "`git ls-files` failed in {}: {}",
            repo_root.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }

    let resolved_repo = resolve_absolute_path(repo_root)?;
    let resolved_out = resolve_absolute_path(out_dir)?;
    let excluded_out_rel = resolved_out
        .strip_prefix(&resolved_repo)
        .ok()
        .map(|rel| rel.to_string_lossy().trim_matches('/').to_owned())
        .filter(|rel| !rel.is_empty());

    let mut files = BTreeSet::new();
    for raw_entry in output.stdout.split(|&b| b == 0) {
        if raw_entry.is_empty() {
            continue;
        }
        let rel = std::str::from_utf8(raw_entry).with_context(|| {
            format!(
                "non-UTF-8 path in `git ls-files` output under {}",
                repo_root.display()
            )
        })?;
        let rel = rel.trim_start_matches("./");
        if should_exclude_worktree_path(rel, excluded_out_rel.as_deref()) {
            continue;
        }

        let full_path = repo_root.join(rel);
        let Ok(meta) = fs::symlink_metadata(&full_path) else {
            // Skip tracked files deleted in the working tree.
            continue;
        };
        if meta.is_file() || meta.file_type().is_symlink() {
            files.insert(rel.to_owned());
        }
    }

    if files.is_empty() {
        bail!(
            "no source files collected from git working tree at {}",
            repo_root.display()
        );
    }
    Ok(files.into_iter().collect())
}

fn should_exclude_worktree_path(rel: &str, excluded_out_rel: Option<&str>) -> bool {
    if rel.is_empty()
        || rel == ".git"
        || rel.starts_with(".git/")
        || rel == "target"
        || rel.starts_with("target/")
    {
        return true;
    }
    if let Some(out_rel) = excluded_out_rel
        && (rel == out_rel
            || rel
                .strip_prefix(out_rel)
                .is_some_and(|rest| rest.starts_with('/')))
    {
        return true;
    }
    false
}

fn create_worktree_tarball(
    repo_root: &Path,
    out_dir: &Path,
    tarball_path: &Path,
    prefix_dir: &str,
) -> Result<()> {
    let files = collect_worktree_files(repo_root, out_dir)?;
    let tmp_tarball = sibling_temp_tarball_path(tarball_path)?;
    let mut guard = TempFileGuard::new(tmp_tarball.clone());

    let transform = format!("flags=r;s|^|{prefix_dir}/|");
    let mut child = Command::new("tar")
        .arg("--force-local")
        .arg("--sort=name")
        .arg("--mtime=@0")
        .arg("--owner=0")
        .arg("--group=0")
        .arg("--numeric-owner")
        .arg("--no-recursion")
        .arg(format!("--transform={transform}"))
        .arg("-C")
        .arg(repo_root)
        .arg("--null")
        .arg("-T")
        .arg("-")
        .arg("-I")
        .arg("gzip -n")
        .arg("-cf")
        .arg(&tmp_tarball)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| {
            format!(
                "spawn `tar` to build deterministic source tarball {}",
                tarball_path.display()
            )
        })?;

    let mut payload = Vec::new();
    for rel in &files {
        payload.extend_from_slice(rel.as_bytes());
        payload.push(0);
    }

    let mut stdin_pipe = child
        .stdin
        .take()
        .ok_or_else(|| anyhow::anyhow!("failed to capture stdin for `tar`"))?;

    let (write_result, output_result) = std::thread::scope(|scope| {
        let writer = scope.spawn(move || -> std::io::Result<()> {
            stdin_pipe.write_all(&payload)?;
            stdin_pipe.flush()?;
            drop(stdin_pipe);
            Ok(())
        });
        let output = child.wait_with_output();
        let write_res = match writer.join() {
            Ok(res) => res,
            Err(_) => Err(std::io::Error::other("tar stdin writer thread panicked")),
        };
        (write_res, output)
    });

    let output = output_result.context("wait for `tar` process")?;
    if !output.status.success() {
        bail!(
            "`tar` failed creating {}: {}",
            tarball_path.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    write_result.context("write NUL-delimited file list to `tar` stdin")?;

    fs::rename(&tmp_tarball, tarball_path).with_context(|| {
        format!(
            "move staged tarball {} -> {}",
            tmp_tarball.display(),
            tarball_path.display()
        )
    })?;
    guard.disarm();
    Ok(())
}

fn create_git_archive_tarball(
    repo_root: &Path,
    tarball_path: &Path,
    prefix_dir: &str,
) -> Result<()> {
    let tmp_tarball = sibling_temp_tarball_path(tarball_path)?;
    let mut guard = TempFileGuard::new(tmp_tarball.clone());

    let output = Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .arg("archive")
        .arg("--format=tar.gz")
        .arg(format!("--prefix={prefix_dir}/"))
        .arg("-o")
        .arg(&tmp_tarball)
        .arg("HEAD")
        .output()
        .with_context(|| format!("spawn `git archive` in {}", repo_root.display()))?;

    if !output.status.success() {
        bail!(
            "`git archive` failed creating {}: {}",
            tarball_path.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }

    fs::rename(&tmp_tarball, tarball_path).with_context(|| {
        format!(
            "move staged git archive {} -> {}",
            tmp_tarball.display(),
            tarball_path.display()
        )
    })?;
    guard.disarm();
    Ok(())
}

// ---------------------------------------------------------------------------
// Built Package Discovery
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ParsedPacmanPkgName<'a> {
    pkgname: &'a str,
    pkgver: &'a str,
    pkgrel: &'a str,
    arch: &'a str,
}

fn find_built_packages(out_dir: &Path, exact_ver: Option<(&str, u32)>) -> Result<Vec<PathBuf>> {
    let entries = fs::read_dir(out_dir)
        .with_context(|| format!("read Arch output directory {}", out_dir.display()))?;

    let expected_rel = exact_ver.map(|(_, rel)| rel.to_string());
    let mut matches = Vec::new();
    for entry in entries {
        let entry = entry
            .with_context(|| format!("iterate Arch output directory {}", out_dir.display()))?;
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.is_file() || meta.file_type().is_symlink() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(parsed) = parse_pacman_pkg_filename(&name) else {
            continue;
        };
        if parsed.pkgname != ARCH_PKGNAME {
            continue;
        }
        if let (Some((expected_ver, _)), Some(rel_str)) = (exact_ver, expected_rel.as_deref())
            && (parsed.pkgver != expected_ver || parsed.pkgrel != rel_str)
        {
            continue;
        }
        matches.push(path);
    }

    matches.sort();
    Ok(matches)
}

fn strip_pacman_pkg_ext(name: &str) -> Option<&str> {
    if name.ends_with(".sig") {
        return None;
    }
    let (stem, ext) = name.rsplit_once(".pkg.tar")?;
    if stem.is_empty()
        || !matches!(
            ext,
            "" | ".zst" | ".xz" | ".gz" | ".bz2" | ".lz4" | ".lzo" | ".lz" | ".Z"
        )
    {
        return None;
    }
    Some(stem)
}

fn is_valid_pacman_pkgrel(pkgrel: &str) -> bool {
    let mut parts = pkgrel.split('.');
    let Some(first) = parts.next() else {
        return false;
    };
    if first.is_empty() || !first.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    parts.all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
}

fn is_valid_pacman_arch(arch: &str) -> bool {
    let Some(first) = arch.bytes().next() else {
        return false;
    };
    first.is_ascii_alphabetic() && arch.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// Strictly parses `<pkgname>-<pkgver>-<pkgrel>-<arch>.pkg.tar*` from the right via
/// `rsplitn(4, '-')`, rejecting `.sig` files, malformed arch tails containing `-`, and
/// non-numeric `pkgrel` components.
fn parse_pacman_pkg_filename(name: &str) -> Option<ParsedPacmanPkgName<'_>> {
    let stem = strip_pacman_pkg_ext(name)?;
    let mut parts = stem.rsplitn(4, '-');
    let arch = parts.next()?;
    let pkgrel = parts.next()?;
    let pkgver = parts.next()?;
    let pkgname = parts.next()?;

    if pkgname.is_empty()
        || !is_valid_pacman_arch(arch)
        || !is_valid_pacman_pkgrel(pkgrel)
        || validate_arch_pkgver(pkgver).is_err()
    {
        return None;
    }

    Some(ParsedPacmanPkgName {
        pkgname,
        pkgver,
        pkgrel,
        arch,
    })
}

// ---------------------------------------------------------------------------
// Unit Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::verify::REQUIRED_ARCH_DEPENDS;

    #[test]
    fn sha256_matches_official_nist_fips_180_4_vectors() {
        // Empty string
        assert_eq!(
            sha256_bytes(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        // "abc"
        assert_eq!(
            sha256_bytes(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        // 56-byte exact block-padding wrap boundary (448 bits)
        assert_eq!(
            sha256_bytes(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
        // Exact 64-byte single block (512 bits)
        assert_eq!(
            sha256_bytes(&[b'a'; 64]),
            "ffe054fe7ae0cb6dc65c3af9b61d5209f439851db43d0ba5997337df154668eb"
        );
        // 112-byte multi-block NIST vector
        assert_eq!(
            sha256_bytes(
                b"abcdefghbcdefghicdefghijdefghijkefghijklfghijklmghijklmnhijklmno\
                  ijklmnopjklmnopqklmnopqrlmnopqrsmnopqrstnopqrstu"
            ),
            "cf5b16a778af8380036ce59e7b0492370b249b11e8f07a51afac45037afee9d1"
        );
        // 1,000,000 repetitions of 'a'
        let million_a = vec![b'a'; 1_000_000];
        assert_eq!(
            sha256_bytes(&million_a),
            "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
        );
    }

    #[test]
    fn sha256_streaming_chunks_and_file_match_single_shot() {
        let payload: Vec<u8> = (0..10_000usize)
            .map(|i| ((i * 31 + 7) % 256) as u8)
            .collect();
        let expected = sha256_bytes(&payload);

        for chunk_size in [1usize, 3, 7, 55, 56, 63, 64, 65, 128, 1024] {
            let mut hasher = Sha256::new();
            for chunk in payload.chunks(chunk_size) {
                hasher.update(chunk);
            }
            assert_eq!(
                hasher.finalize_hex(),
                expected,
                "streaming mismatch for chunk_size={chunk_size}"
            );
        }

        let temp = tempfile::tempdir().expect("tempdir");
        let file_path = temp.path().join("blob.bin");
        fs::write(&file_path, &payload).expect("write test file");
        let file_hash = sha256_file(&file_path).expect("hash file");
        assert_eq!(file_hash, expected);
    }

    #[test]
    fn pkgver_validation_accepts_valid_and_rejects_invalid_arch_versions() {
        for valid in [
            "0.1.0",
            "0.1.0.r42.g1a2b3c4",
            "0.1.0.r0.gabcdef1",
            "1.2.3+git_4",
            "20261213",
        ] {
            validate_arch_pkgver(valid)
                .unwrap_or_else(|err| panic!("expected `{valid}` to be valid: {err}"));
        }

        for invalid in [
            "",
            ".0.1.0",
            "-0.1.0",
            "_0.1.0",
            "+0.1.0",
            "0.1.0-1",
            "0.1.0-rc1",
            "0.1.0 beta",
            "0.1:0",
            "0.1/0",
            "0.1.0\nfoo",
            "0.1.0;rm",
        ] {
            assert!(
                validate_arch_pkgver(invalid).is_err(),
                "expected `{invalid}` to be rejected"
            );
        }
    }

    #[test]
    fn sanitize_cargo_version_converts_hyphens_and_strips_disallowed_chars() {
        assert_eq!(
            sanitize_cargo_version_for_arch("0.1.0").expect("sanitize 0.1.0"),
            "0.1.0"
        );
        assert_eq!(
            sanitize_cargo_version_for_arch("0.1.0-rc.1").expect("sanitize prerelease"),
            "0.1.0.rc.1"
        );
        assert_eq!(
            sanitize_cargo_version_for_arch("1.2.3-alpha--2+meta").expect("sanitize complex"),
            "1.2.3.alpha.2+meta"
        );
    }

    #[test]
    fn repo_name_validation_rejects_traversal_and_flags() {
        assert!(validate_arch_repo_name("kylver-local").is_ok());
        assert!(validate_arch_repo_name("kylver_test.1").is_ok());
        for bad in ["", "-rf", ".hidden", "../escape", "a/b", "repo name"] {
            assert!(
                validate_arch_repo_name(bad).is_err(),
                "expected `{bad}` to be rejected"
            );
        }
    }

    #[test]
    fn parse_workspace_version_ignores_dependency_versions() {
        let sample = r#"
[workspace]
members = ["crates/xtask"]

[workspace.package]
version = "0.2.5"
edition = "2024"

[workspace.dependencies]
anyhow = { version = "1.0" }
"#;
        assert_eq!(
            parse_workspace_version_from_cargo_toml(sample).expect("parse version"),
            "0.2.5"
        );
    }

    #[test]
    fn canonical_depends_covers_every_required_verify_arch_depend() {
        for required in REQUIRED_ARCH_DEPENDS {
            assert!(
                ARCH_DEPENDS.contains(required),
                "ARCH_DEPENDS missing required dependency `{required}` from verify::REQUIRED_ARCH_DEPENDS"
            );
        }
    }

    #[test]
    fn pacman_pkg_filename_parser_strictly_validates_components() {
        assert_eq!(
            parse_pacman_pkg_filename("kylver-de-0.1.0-1-x86_64.pkg.tar.zst"),
            Some(ParsedPacmanPkgName {
                pkgname: "kylver-de",
                pkgver: "0.1.0",
                pkgrel: "1",
                arch: "x86_64",
            })
        );
        assert_eq!(
            parse_pacman_pkg_filename("kylver-de-0.1.0.r42.g1234abc-1.1-aarch64.pkg.tar.xz"),
            Some(ParsedPacmanPkgName {
                pkgname: "kylver-de",
                pkgver: "0.1.0.r42.g1234abc",
                pkgrel: "1.1",
                arch: "aarch64",
            })
        );
        assert_eq!(
            parse_pacman_pkg_filename("kylver-de-0.1.0-1-x86_64.pkg.tar.gz")
                .map(|parsed| parsed.pkgname),
            Some("kylver-de")
        );
        assert_eq!(
            parse_pacman_pkg_filename("kylver-de-0.1.0-1-x86_64.pkg.tar")
                .map(|parsed| parsed.pkgname),
            Some("kylver-de")
        );

        // Distinct package names (such as -git or -debug) parse to their real pkgname and therefore
        // never match `ARCH_PKGNAME` (`kylver-de`).
        assert_eq!(
            parse_pacman_pkg_filename("kylver-de-git-0.1.0-1-x86_64.pkg.tar.zst")
                .map(|parsed| parsed.pkgname),
            Some("kylver-de-git")
        );
        assert_eq!(
            parse_pacman_pkg_filename("kylver-de-debug-0.1.0-1-x86_64.pkg.tar.zst")
                .map(|parsed| parsed.pkgname),
            Some("kylver-de-debug")
        );

        // Signatures, source tarballs, repo DBs, and malformed arch/pkgrel tails are rejected.
        for rejected in [
            "kylver-de-0.1.0-1-x86_64.pkg.tar.zst.sig",
            "kylver-de-0.1.0.tar.gz",
            "kylver-local.db.tar.gz",
            "kylver-de-0.1.0-1-x86_64-extra.pkg.tar.zst",
            "kylver-de-0.1.0-1-x86-64.pkg.tar.zst",
            "kylver-de-0.1.0-abc-x86_64.pkg.tar.zst",
            "kylver-de-0.1.0-1-1234.pkg.tar.zst",
            "-0.1.0-1-x86_64.pkg.tar.zst",
        ] {
            assert!(
                parse_pacman_pkg_filename(rejected).is_none(),
                "expected `{rejected}` to be rejected"
            );
        }
    }

    #[test]
    fn worktree_exclusion_filters_git_target_and_nested_out_dir() {
        assert!(should_exclude_worktree_path(".git/HEAD", None));
        assert!(should_exclude_worktree_path("target/debug/kylver", None));
        assert!(should_exclude_worktree_path(
            "custom-stage/PKGBUILD",
            Some("custom-stage")
        ));
        assert!(!should_exclude_worktree_path(
            "custom-stage-other/file.txt",
            Some("custom-stage")
        ));
        assert!(!should_exclude_worktree_path(
            "Cargo.toml",
            Some("custom-stage")
        ));
    }
}
