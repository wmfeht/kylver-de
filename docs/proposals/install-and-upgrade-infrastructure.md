# Architecture: Install, Upgrade & Update-Notification Infrastructure

- **Status:** Proposed (Design Draft — Decisions Confirmed)
- **Scope:** `kylver-tokens`, `kylver-core`, `kylver-protocol`, `kylver-services`, `kylver-shell-core`, `kylver-shell-ui`, `kylver-settings`, `kylverctl`, `xtask`, `install.sh`, `packaging/`, `data/`, `scripts/`, `.github/workflows/`
- **Related:** [Workspace Architecture](../architecture/workspace.md), [Session Lifecycle, Security, Portals & Packaging](../architecture/session-and-portals.md), [Kylver UI Style Guide](../ui-style-guide/README.md), [Service Restart Resilience & Session Recovery](./service-restart-and-session-recovery.md)
- **Reference Implementation:** [`lgse/strata`](https://github.com/lgse/strata) (`install_source`, `release_channel`, `update_check`, `update_install`, signed Ed25519 release manifests, and Nix/COPR packaging)

---

## 1. Summary & Motivation

`kylver-de` currently ships an early Arch Linux / Omarchy installation script ([`install.sh`](../../install.sh)), an `x86_64` GitHub Release workflow ([`.github/workflows/release.yml`](../../.github/workflows/release.yml)), and pure-Rust staging/packaging tooling in [`crates/xtask`](../../crates/xtask/src/lib.rs). As distribution expands across prebuilt GitHub releases, Omarchy, Nix flakes, Fedora COPR, and local source builds, several gaps prevent safe, predictable upgrades:

1. **No installation-origin awareness:** Neither `kylver-shell`, `kylver-settings`, nor `kylverctl doctor` knows *how* `kylver-de` was installed (GitHub release via `install.sh`, Omarchy/pacman repo, Fedora COPR/RPM, Nix store, `xtask install --local`, a third-party package, or a `target/` developer checkout). Without origin awareness, an updater risks fighting the system package manager, corrupting `pacman -Qkk` / `rpm -V` verification, or notifying users about GitHub tags that have not yet reached their distribution repository.
2. **Unsigned release verification:** `.github/workflows/release.yml` currently publishes an unsigned `SHA256SUMS` file alongside `kylver-de-*.pkg.tar.zst`, and `install.sh` trusts checksums fetched from the same mutable release endpoint. There is no embedded cryptographic root of trust or source-commit binding.
3. **Broken Arch prerelease version ordering:** `crates/xtask/src/arch/version.rs` and `.github/workflows/release.yml` currently sanitize `v0.1.0-alpha.1` to `pkgver=0.1.0.alpha.1`. Under Arch Linux `vercmp`, `0.1.0.alpha.1` sorts **newer** than `0.1.0`, which would block upgrades from prereleases to a final release on the same minor version.
4. **No update checks, desktop notifications, or Settings UI:** Users have no in-desktop visibility into available releases, release notes, channel selection, or pending post-upgrade restarts (when on-disk binaries have been upgraded underneath an active Wayland session).
5. **No compile-time updater kill-switch or build identity:** Binaries expose only `CARGO_PKG_VERSION` (`0.1.0`), without compiled release tag, source commit SHA, build kind, or a build-time `KYLVER_UPDATER=disabled` switch required by downstream distro repositories (e.g., Fedora COPR).

This proposal adapts the proven install, packaging, cryptographic verification, and update-notification architecture from [`lgse/strata`](https://github.com/lgse/strata) to the distinct constraints of a multi-binary, privilege-sensitive Wayland desktop environment.

### Design Goals

1. **Deterministic Install-Source Detection:** Identify exactly how `kylver-de` was installed using a declarative `install-source.toml` marker first, with bounded off-UI fallback probes (`pacman`, `rpm`, `dpkg`, `/nix/store`, local prefix, Cargo checkout).
2. **Source-Matched, Opt-In Update Checks:** Make automatic background update checks **opt-in by default** (`[updates].auto_check = false`) so fresh installations make zero unrequested network calls. Once opted in (or on manual **Check now**), only report updates that are actually deliverable through the user's installation source (GitHub Releases for `install.sh` installs, Omarchy/pacman sync DBs for repo packages, Nix `stable` branch after Cachix population).
3. **Fail-Closed Signed Metadata (`x86_64`):** Authenticate release manifests with embedded Ed25519 public keys (`data/update-keys.json`) in both Rust and `install.sh` before downloading or installing any release archive; never fall back to unsigned `SHA256SUMS`.
4. **Safe, Package-Manager-Respecting Upgrades:** Never overwrite root-owned `/usr` binaries behind a package manager's back. Match upgrade execution to the install source (interactive terminal/CLI handoff or verified `install.sh --upgrade`), and report clear post-upgrade restart guidance.
5. **Calm, Native Update Notifications & Settings UX:** Run opt-in background checks once per session inside `kylver-shell` (`ServiceHub`), notify once per version via `NotificationService` with skip/dismiss persistence, and expose a `Settings → Updates` page adhering strictly to the [Kylver UI Style Guide](../ui-style-guide/README.md).
6. **Workspace Invariants Preserved:** Keep pure version/channel/policy state machines in Layer 0 (`unsafe_code = "deny"`), keep `kylverctl` free of `tokio`/`zbus`/Rune/GPU crates, and introduce zero `unsafe` code.

### Key Differences from `lgse/strata`

While `lgse/strata` is a strong architectural blueprint, `kylver-de` is a full desktop environment rather than a single-binary application:

| Dimension | `lgse/strata` | `kylver-de` Adaptation |
| --- | --- | --- |
| **Binary topology** | Single user-space `strata` binary + `share/strata/plugins` | 7 cooperating binaries (`kylver`, `kylver-shell`, `kylver-portal`, `kylver-recorder`, `kylver-settings`, `kylver-broker`, `kylverctl`), systemd user units, D-Bus templates, PAM policy, and 10 bundled asset trees |
| **In-place binary self-swap** | Atomic `rename()` of `~/.local/bin/strata` + self-restart | **Not used for `/usr` system installs.** System upgrades flow through the owning package manager (`pacman -U` via verified `install.sh --upgrade`, `omarchy-update`, `pacman -Syu`, `dnf`, `apt`, or `nixos-rebuild`) |
| **`pacman -Qo` ambiguity** | `pacman -Qo` implies repo or AUR | `kylver-de`'s `install.sh` installs GitHub Release `.pkg.tar.zst` via `pacman -U` (foreign package). Detection must distinguish sync-repo (`pacman -Qn`), `install.sh` (`/var/lib/kylver-installer/install-source.toml`), and third-party foreign packages (`pacman -Qm`) |
| **Background check default** | Automatic checks enabled by default | **Opt-in by default** (`auto_check = false`); zero background network requests until the user enables automatic checks or clicks **Check now** |
| **Background coordinator** | Thread-local coordinator inside the app window | Always-on `UpdateService` in `kylver-services` (`ServiceHub` inside `kylver-shell`), shared with `kylver-settings` and `kylverctl` |
| **Restart after upgrade** | Re-executes `strata` window | Distinguishes shell-only restart (`systemctl --user restart kylver-shell.service`) vs compositor restart (logout/login today; live `systemctl --user restart kylver.service` once [session recovery](./service-restart-and-session-recovery.md) lands) |

---

## 2. System Overview

```mermaid
flowchart TB
    subgraph Build["Build & Release Pipeline (x86_64)"]
        CI[".github/workflows/release.yml\n(x86_64 Arch package build)"]
        Sign["Protected release-signing job\n(Ed25519 manifest signing)"]
        GH["GitHub Releases\n(.pkg.tar.zst + manifest + .signatures.json)"]
        Downstream["Downstream Publishers\n(COPR SRPM / Nix Cachix + stable)"]
        CI --> Sign --> GH --> Downstream
    end

    subgraph Runtime["Desktop Session (kylver-shell + kylver-settings)"]
        BuildInfo["Compile-time BuildInfo\n(tag, commit, kind, updater_enabled)"]
        Detect["InstallSource Detector\n(marker -> installer state -> pkg DB -> heuristic)"]
        Svc["UpdateService in ServiceHub\n(opt-in scheduler, ETag cache, source probe)"]
        Notif["NotificationService\n(sync_tag toast + View/Skip actions)"]
        ShellUI["Shell Indicator\n(Start Menu / Bar subtle badge)"]
        Settings["kylver-settings\n(Updates page + System Diagnostics)"]
        BuildInfo --> Svc
        Detect --> Svc
        GH -. "HTTPS (ETag / signed manifest)" .-> Svc
        Downstream -. "omarchy.db / pacman / flake" .-> Svc
        Svc --> Notif
        Svc --> ShellUI
        Svc --> Settings
    end

    subgraph Upgrade["Upgrade Execution"]
        CLI["kylverctl update / doctor"]
        Script["install.sh --upgrade\n(Ed25519 verify + pacman -U)"]
        Term["Preferred Terminal Handoff\n(omarchy / pacman / dnf / apt)"]
        Settings --> Term
        Settings --> Script
        CLI --> Svc
        CLI --> Script
    end
```

---

## 3. Compile-Time Build Identity & Feature Gates

Add a shared build-metadata convention (a tiny `build.rs` in `kylver-tokens` or a dedicated Layer-0 `kylver-build-info` module included by `kylver-tokens`) so every binary (`kylver`, `kylver-shell`, `kylver-settings`, `kylverctl`) reports identical, tamper-evident build metadata:

| Environment Variable | Valid Values | Default (Dev / Unset) | Purpose |
| --- | --- | --- | --- |
| `KYLVER_RELEASE_TAG` | Strict semver tag `vX.Y.Z[-(alpha\|beta\|rc).N\|-nightly.YYYYMMDD[.N]]` | `None` (source build) | Distinguishes tagged releases from arbitrary source checkouts |
| `KYLVER_BUILD_COMMIT` | 40-char lowercase hex SHA | `git rev-parse HEAD` (fallback `None`) | Displayed in Settings → System/Updates and `kylverctl doctor`; checked against signed manifests |
| `KYLVER_BUILD_KIND` | `stable`, `alpha`, `beta`, `rc`, `nightly`, `dev` | Derived from tag, or `dev` | Controls UI badges and return-to-stable eligibility |
| `KYLVER_UPDATER` | `enabled`, `disabled` | `enabled` | Hard compile-time switch for distro packages (e.g. Fedora COPR, Debian). **Any other value fails `build.rs`** so a typo can never accidentally ship an updater |

When `KYLVER_UPDATER=disabled`:

- `UpdateService` never performs network requests or schedules timers.
- `kylver-settings` omits the **Updates** page from navigation and Settings search (matching Strata's behavior).
- `kylver-shell` never shows update notifications or bar/menu update badges.
- `kylver-settings` → **System & Diagnostics** and `kylverctl doctor` explicitly report `Updates: disabled at build time (managed by distribution)`.
- `kylverctl update check` exits with a clear explanation rather than hitting the network.

---

## 4. Install-Source Detection

### 4.1 Executable Path Resolution

On Linux, replacing an executable on disk while a desktop session is running causes `/proc/self/exe` to resolve with a `" (deleted)"` suffix (e.g., `/usr/bin/kylver-shell (deleted)`). Following Strata's `installed_executable()` helper:

1. Read `std::env::current_exe()`.
2. If the path does not exist and its raw bytes end with `b" (deleted)"`, strip that suffix; if the resulting path is a regular file, record both:
   - `resolved_exe`: the canonical path on disk (used to locate sibling `../share/kylver/install-source.toml` and query package ownership).
   - `binary_replaced_on_disk = true`: a direct signal that an upgrade occurred while this process was running, driving the **"Restart required to apply update"** state.

### 4.2 Declarative Marker Schema (`install-source.toml`)

Every official packaging artifact writes a small read-only TOML marker at `<prefix>/share/kylver/install-source.toml` relative to the binary directory (`<prefix>/bin/<binary>`):

```toml
schema = 1
provider = "github-release"  # github-release | omarchy | pacman | copr | rpm | dpkg | nix | local-source | other
manager = "install.sh"       # human-readable manager name
package = "kylver-de"        # owning package name (optional for non-package installs)
channel = "stable"           # stable | preview | nightly | git (pins channel when managed)
update_command = ""          # optional explicit command override (useful for third-party/community packages)
alternate_package = ""       # optional companion package name for other release channels
```

The generic `provider = "other"` + `manager` + `update_command` fields ensure any third-party or community packager (such as an external distribution repository or a future community package) can declare its ownership and upgrade instructions cleanly without requiring first-party code changes.

#### Keeping `pacman -Qkk` Clean for `install.sh`

In `kylver-de`, `install.sh` downloads a CI-built Arch `.pkg.tar.zst` (or builds one via `--from-source`) and installs it via `pacman -U`. Modifying `/usr/share/kylver/install-source.toml` *after* `pacman -U` would break `pacman -Qkk` file-checksum verification.

To keep package integrity spotless:

1. **Package-embedded marker (`/usr/share/kylver/install-source.toml`):** Written during `package()` by `xtask install` / `PKGBUILD` / RPM spec / Nix derivation:
   - CI release `.pkg.tar.zst`: `provider = "github-release"`, `manager = "install.sh"`, `package = "kylver-de"`, `channel = "stable"` (or `"preview"` for prerelease tags).
   - Nix flake (`package.nix`): `provider = "nix"`, `manager = "Nix"`, `channel = "stable"`.
   - `xtask install --local` (`~/.local/share/kylver/install-source.toml`): `provider = "local-source"`, `manager = "xtask"`.
2. **Installer state file (`/var/lib/kylver-installer/install-source.toml`):** Written by `install.sh` outside pacman's tracked file list to record installation-time context when installed via `install.sh`:
   - `origin = "release-pkg" | "from-source" | "local-pkg"`
   - `target = "arch" | "omarchy"`
   - `channel = "stable" | "preview" | "nightly"`
   - `installed_tag = "v0.2.0"`
   - `installed_pkg = "kylver-de-0.2.0-1-x86_64.pkg.tar.zst"`

### 4.3 Precedence & Fallback Detection Order

Detection runs **off the UI thread**, caches its result in a `OnceLock` (re-probed only if a manual refresh detects a marker mtime change or binary replacement), and evaluates in strict precedence order:

| Priority | Signal | Resolved `InstallSource` | Update Check Source | Upgrade Action |
| --- | --- | --- | --- | --- |
| **1** | Executable inside a Cargo build dir (`.../target/{debug,release,release-fast}/kylver*` with ancestor `Cargo.toml`) | `DevCheckout` | Disabled for auto-check (manual `--force` allowed) | Rebuild from checkout |
| **2** | `<prefix>/share/kylver/install-source.toml` exists | `Managed(marker)` or `InstallScript` (when `provider == "github-release"`) | Per `provider` (see §5.2) | Per `provider` (see §7) |
| **3** | `/var/lib/kylver-installer/install-source.toml` exists and `pacman -Qo <exe>` owns `kylver-de` | `InstallScript` | GitHub Releases (if `release-pkg`) or Notify-only (if `from-source`) | `install.sh --upgrade` |
| **4** | `pacman --query --owns --quiet -- <exe>` succeeds (no marker; e.g. legacy `v0.1.0-alpha.1` or downstream distro repo) | Check `pacman -Qn <pkg>` vs `pacman -Qm <pkg>`:<br>• Sync repo `omarchy` → `Omarchy`<br>• Other sync repo → `PacmanRepo`<br>• Foreign (`-Qm`) + no installer state → `LocalPacman` | `omarchy.db` / `pacman -Sp` / GitHub Releases (notify-only) | `omarchy-update` / `sudo pacman -Syu` / copy command |
| **5** | `rpm -qf --queryformat '%{NAME}\n' -- <exe>` succeeds | `Rpm { package }` | Notify-only (or compiled out via `KYLVER_UPDATER=disabled`) | `sudo dnf upgrade <package>` |
| **6** | `dpkg-query -S -- <exe>` succeeds | `Dpkg { package }` | Notify-only | `sudo apt update && sudo apt upgrade <package>` |
| **7** | Executable path begins with `/nix/store/` | `Nix` | `raw.githubusercontent.com/wmfeht/kylver-de/stable/Cargo.toml` | Update flake input & rebuild |
| **8** | Executable under `$HOME/.local/bin` (user-writable, unowned by system pkg DB) | `LocalSource` | GitHub Releases (notify-only) | `git pull && mise run install-local` |
| **9** | Fallback (unreadable/malformed marker or unknown path) | `Unmanaged` (fail-safe: never offers destructive/in-place mutation) | GitHub Releases (notify-only) | Link to GitHub Releases |

**Fail-safe rule:** If a marker file exists at `<prefix>/share/kylver/install-source.toml` but cannot be read or parsed, treat it as `Managed(unknown)` (notify-only) rather than falling back to self-managed mutation—matching Strata's fail-closed design.

---

## 5. Versioning, Channels & Update Checking

### 5.1 Pure Version & Channel Model (Layer 0)

Place pure, dependency-free release types in `kylver-tokens::updates` (or `kylver-core::updates`, Layer 0, `unsafe_code = "deny"`):

- **`BuildKind`:** `Nightly < Alpha < Beta < Rc < Stable`.
- **`Channel`:** `Stable`, `Preview`, `Nightly`.
- **`Version`:** Parsed strictly from `vX.Y.Z`, `vX.Y.Z-alpha.N`, `vX.Y.Z-beta.N`, `vX.Y.Z-rc.N`, `vX.Y.Z-nightly.YYYYMMDD[.N]` (rejecting leading zeros or extra segments), with total `Ord` ordering:
  ```text
  0.2.0-nightly.20260901 < 0.2.0-nightly.20260901.2 < 0.2.0-alpha.1 < 0.2.0-beta.1 < 0.2.0-rc.1 < 0.2.0
  ```
- **Eligibility rules (`is_eligible`, `best_update`, `rollback_target`):**
  - Reject drafts, releases missing a signed manifest asset pair (`kylver-update-manifest.json` + `.signatures.json`), or releases lacking an artifact for the current CPU architecture (`std::env::consts::ARCH`).
  - `Stable`: `prerelease == false` and `version.build_kind() == BuildKind::Stable`.
  - `Preview`: `Alpha`, `Beta`, `Rc`, and `Stable` (excludes `Nightly`).
  - `Nightly`: all signed releases.
  - **Return to Stable:** If the user switches from `Preview`/`Nightly` back to `Stable`, `rollback_target` selects the highest signed `Stable` release even when its version is lower than the currently installed prerelease (labeled clearly as *"Return to stable vX.Y.Z"*).

#### Fixing Arch `pkgver` Ordering (`vercmp`) & Clean `0.2.0` Stable Cutover

`crates/xtask/src/arch/version.rs` (`sanitize_cargo_version_for_arch`) and `.github/workflows/release.yml` currently map `-` to `.`, turning `0.1.0-alpha.1` into `0.1.0.alpha.1`. Under pacman's `vercmp`:

- `vercmp 0.1.0.alpha.1 0.1.0` returns **`1`** (`0.1.0.alpha.1 > 0.1.0` — wrong!).
- `vercmp 0.2.0alpha.1 0.2.0` returns **`-1`** (`0.2.0alpha.1 < 0.2.0` — right!).
- `vercmp 0.1.0.alpha.1 0.2.0` returns **`-1`** (`0.1.0.alpha.1 < 0.2.0` — upgrades cleanly without needing `epoch=1`!).

Because **`0.2.0` will be the first stable release**:

1. Adopt Strata's mangling rule in `xtask` and `release.yml` immediately (remove only the hyphen introducing the prerelease while keeping dots between numeric components):
   ```text
   0.1.0.alpha.1 < 0.2.0a0nightly.20260901 < 0.2.0a0nightly.20260901.2 < 0.2.0alpha.1 < 0.2.0beta.1 < 0.2.0rc.1 < 0.2.0rc.2 < 0.2.0
   ```
2. No `epoch` bump is required: existing `0.1.0.alpha.1` installs upgrade monotonically to any `0.2.0-*` prerelease and to `0.2.0` stable.
3. Add an `xtask` unit test (and Arch container CI check running `vercmp` directly) validating monotonicity across the full sequence.

### 5.2 Update Sources by Install Origin

Each install origin checks the repository that actually delivers updates to that user:

| `InstallSource` | Version Probe | Release Notes Source |
| --- | --- | --- |
| `InstallScript` (`release-pkg`) / `LocalSource` / `Unmanaged` | GitHub Releases API (`/releases/latest` for `Stable`; `/releases?per_page=30` for `Preview`/`Nightly`) with `If-None-Match` ETag | Included in release response + tag commit lookup |
| `Omarchy` | Fetch `omarchy.db` from `pacman-conf --repo omarchy Server` (zstd-tar, capped at 4 MiB, parses `%NAME%`/`%VERSION%` in `*/desc`) | Exact GitHub tag lookup when repo version > installed |
| `PacmanRepo` | Local sync DB query `pacman --sync --print --print-format "%n %v" -- <package>` | Exact GitHub tag lookup when repo version > installed |
| `Nix` | `https://raw.githubusercontent.com/wmfeht/kylver-de/stable/Cargo.toml` (capped at 256 KiB; reads `[workspace.package].version`) | Exact GitHub tag lookup when `stable` branch version > installed |
| `Rpm` / `Dpkg` / `Managed(other)` (when updater not disabled) | GitHub Releases API (notify-only) | GitHub release response |
| `DevCheckout` | Skipped for automatic checks; manual check queries GitHub Releases | GitHub release response |

### 5.3 Opt-In Policy, Caching, Rate-Limit Discipline & Offline Hygiene

Mirroring Strata's `update-check.toml` cache with **strict opt-in by default** and desktop-session awareness:

- **Opt-in guarantee (`auto_check = false` by default):**
  - On a clean installation, `kylver-shell` makes **zero** outbound update HTTP requests and schedules no background update timer until the user explicitly turns on **Check for updates automatically** in **Settings → Updates** (or sets `[updates].auto_check = true` in `~/.config/kylver/shell.toml`).
  - Manual checks (**Check now** in Settings or `kylverctl update check`) remain available on demand regardless of `auto_check` (unless `KYLVER_UPDATER=disabled` at compile time).
  - Turning `auto_check` back off immediately cancels any in-flight automatic check, disarms the daily timer, and clears any stale update badge/toast.
- **Cache paths:**
  - `$XDG_CACHE_HOME/kylver/update-check.toml` — stores `channel`, `checked_at` (Unix secs), `etag`, `releases`, and structured `failure` (never pre-localized strings). Written atomically (`write_file_atomic`).
  - `$XDG_CACHE_HOME/kylver/release-notes.toml` — caches release notes per tag (including negative `unavailable_at` cache so missing tags are not re-fetched on every Settings open).
  - `$XDG_STATE_HOME/kylver/update-state.toml` — stores user dismissal state: `last_notified_tag`, `skipped_tag`, `last_installed_tag`.
- **Cadence & Network Gating (when opted in):**
  - Minimum cache TTL for automatic checks: **6 hours** (`CHECK_INTERVAL = 21_600 s`); daily timer re-evaluates every **24 hours** (manual **Check now** bypasses TTL with `force = true` while still sending `If-None-Match`).
  - Startup automatic check waits **30 seconds** after `kylver-shell` initializes and checks `NetworkService` connectivity first; if offline, it defers until the next `NetworkService` online transition instead of surfacing spurious boot-time network errors.
  - Hard request timeout: **10 seconds**; `User-Agent: kylver-de/<version>`; bounded response readers (`Read::take(LIMIT + 1)`) on every HTTP body, even without `Content-Length`.
  - Respects `XDG_CACHE_HOME` / headless test isolation: when `KYLVER_DISABLE_UPDATE_CHECK=1` (set automatically in `mise run test` and dev harnesses), network probes never fire.

---

## 6. Signed Release Metadata & Cryptographic Verification

Replace unsigned `SHA256SUMS` verification with Strata's fail-closed Ed25519 manifest protocol so neither a compromised CDN/mirror nor a tampered GitHub Release asset can deliver an unverified package.

### 6.1 Manifest & Signature Formats

Every published release uploads two small JSON assets alongside the release packages:

1. **`kylver-update-manifest.json`** (max **32 KiB**):
   ```json
   {
     "schema": 1,
     "repository": "wmfeht/kylver-de",
     "tag": "v0.2.0",
     "source_commit": "0123456789abcdef0123456789abcdef01234567",
     "artifacts": [
       {
         "name": "kylver-de-0.2.0-1-x86_64.pkg.tar.zst",
         "target": "x86_64-unknown-linux-gnu",
         "format": "arch-pkg",
         "size": 18452910,
         "sha256": "a3f5...64 lowercase hex..."
       }
     ]
   }
   ```
   - **Initial architecture scope (`x86_64` only):** The CI signing publisher requires `x86_64-unknown-linux-gnu` today. The consumer schema already allows up to 8 unique `(name, target, format)` entries and recognizes both `x86_64-unknown-linux-gnu` and `aarch64-unknown-linux-gnu`, so adding `aarch64` builds later requires no schema bump or client protocol change.
   - Strict `#[serde(deny_unknown_fields)]` parsing in Rust; `source_commit` must be 40-char lowercase hex; `size` bounded (`1..=256 MiB`).

2. **`kylver-update-manifest.signatures.json`** (max **8 KiB**):
   ```json
   {
     "schema": 1,
     "signatures": [
       {
         "key_id": "<sha256 hex of 32-byte raw Ed25519 public key>",
         "signature": "<128 lowercase hex chars>"
       }
     ]
   }
   ```
   - **Signed message:** exact bytes `b"kylver-update-manifest-v1\0"` concatenated with the **exact raw bytes** of `kylver-update-manifest.json` (never re-serialized JSON).
   - **Trust store:** `data/update-keys.json` (array of 64-char hex raw Ed25519 public keys), compiled into `kylver-services` via `include_str!` and pinned verbatim in `install.sh` (`RELEASE_PUBLIC_KEYS`). A CI unit test asserts exact equality between `data/update-keys.json` and `install.sh` so key rotation PRs cannot drift.
   - **Verification primitive:**
     - **Rust (`kylver-services`):** `ring::signature::ED25519` + `sha2` (both `ring` and `hex` are already present in `Cargo.lock` via `ureq`/`rustls`, adding zero new native toolchains or `deny.toml` exceptions).
     - **`install.sh`:** `openssl pkeyutl -verify -rawin` (DER-wrapping the 32-byte raw key with ASN.1 prefix `302a300506032b6570032100`), capping downloads at `32 KiB`, `8 KiB`, and the manifest's signed `size`, then verifying `sha256sum` before passing the `.pkg.tar.zst` to `pacman -U`.
   - **Source-commit verification:** Packages embed `/usr/share/kylver/SOURCE_COMMIT` (and `kylver --version` reports the commit), verified against `manifest.source_commit`.

### 6.2 Signing Job & Key Rotation in CI

Mirroring Strata's `release-signing` workflow discipline:

1. The `build-arch` job compiles and packages the `x86_64` release artifact with `KYLVER_RELEASE_TAG`, `KYLVER_BUILD_COMMIT`, `KYLVER_BUILD_KIND`, and `KYLVER_UPDATER=enabled`.
2. A dedicated **`sign` job** runs in the protected **`release-signing`** GitHub Environment:
   - Restricted to `master` (never runs on PRs or untrusted forks).
   - Requires maintainer approval before executing.
   - Runs `scripts/sign_update_manifest.py` checked out strictly at `github.workflow_sha` (never from an arbitrary release ref).
   - Reads `UPDATE_SIGNING_KEY` (and optional `UPDATE_SIGNING_KEY_NEXT` during rotation), scrubs secrets from child env, writes `0600` temp key files in a private tmpdir, verifies its own signatures against `data/update-keys.json`, cleans up the tmpdir, and uploads only the two public JSON files.
3. The **`release` job** depends on `sign` succeeding and publishes packages + `kylver-update-manifest.json` + `kylver-update-manifest.signatures.json` + `SHA256SUMS` (kept for human/packaging reference, never as a client fallback).
4. **Planned key rotation:** Add new public key to `data/update-keys.json` + `install.sh` → set `UPDATE_SIGNING_KEY_NEXT` → ship dual-signed bridge releases → later promote primary key and retire old key once bridge adoption is sufficient.
5. **Compromise recovery:** Revoke `UPDATE_SIGNING_KEY`, pause release publishing, and ship a replacement through independently verified distro/manual channels (explicitly documented: no online key-revocation override can repair a compromised embedded root key).

---

## 7. Upgrade Execution & Post-Upgrade Session Continuity

### 7.1 `install.sh` Upgrade Mode & Verification

Extend [`install.sh`](../../install.sh) to act as both the first-time installer and the verified upgrader for GitHub Release installs:

- **New flags:**
  - `--upgrade`: Reuses the existing target profile (`arch` / `omarchy`), skips display-manager / group / service prompts, checks the currently installed version via `pacman -Q kylver-de`, downloads the latest eligible signed `x86_64` release for the selected channel, refuses downgrades unless `--version` or `--allow-downgrade` is passed, installs via `pacman -U`, runs `systemctl --user daemon-reload`, and prints restart instructions.
  - `--channel=stable|preview|nightly`: Selects which GitHub Release feed to inspect (default: `stable`, or current installed channel during `--upgrade`).
- **Signed download pipeline:** Replaces `verify_sha256_file` against unsigned `SHA256SUMS` with fail-closed `kylver-update-manifest.json` + `kylver-update-manifest.signatures.json` Ed25519 verification via `openssl`, failing closed if a release lacks a signed manifest (with `--from-source` remaining available for unsigned developer builds).
- **Installer state persistence:** Writes `/var/lib/kylver-installer/install-source.toml` (mode `0644`, owned by root, outside pacman tracking) alongside existing SDDM/greetd backup manifests in `/var/lib/kylver-installer/`.

### 7.2 Upgrade Handoff by Install Source (From Settings or CLI)

Because system upgrades require package-manager transactions and privilege elevation, `kylver-settings` never runs hidden background `sudo` commands. Instead, every install source gets a transparent, safe handoff:

| `InstallSource` | Primary Action in Settings → Updates | Execution Behavior |
| --- | --- | --- |
| **`InstallScript` (`release-pkg`)** | **Upgrade in Terminal** (plus **Copy Command**) | Pre-verifies signed manifest metadata, then opens the user's configured terminal (`[general].terminal` from `shell.toml`, with fallback detection already in `kylver-services::editor`) running `kylverctl update apply --tag <tag>` (or verified `install.sh --upgrade --version <tag>`), showing live verification + `pacman -U` output and pausing on error |
| **`Omarchy`** | **Open Omarchy Update** + **Copy Command** | Launches preferred terminal running `omarchy-update` (or copies command if launcher unavailable) |
| **`PacmanRepo` / `Rpm` / `Dpkg`** | **Copy Update Command** (optional **Open in Terminal**) | Displays exact command (`sudo pacman -Syu`, `sudo dnf upgrade kylver-de`, `sudo apt update && sudo apt upgrade kylver-de`) |
| **`Managed(other)`** (with `update_command`) | **Copy Update Command** + **View Release** | Displays the marker's `update_command` (validated read-only display, never silently executed) |
| **`Nix`** | **Copy Instructions** + **View Release** | Explains *"Update the `kylver-de` flake input and rebuild (`nix flake update kylver-de`)."* |
| **`LocalSource` / `DevCheckout`** | **View Release** + **Copy Command** | Shows `git pull && mise run install-local` |

### 7.3 Post-Upgrade Restart Detection & Session Continuity

When binaries under `/usr/bin/kylver*` are upgraded while a user is logged into Kylver:

1. **Stale-binary detection:** `UpdateService` watches `/usr/bin/kylver` and `/usr/bin/kylver-shell` (via `inotify` on parent dir or periodic check after an upgrade trigger) and checks `installed_executable()` for the `" (deleted)"` suffix or version mismatch against the running `BuildInfo`.
2. **Differentiated restart guidance:**
   - **Shell / Settings / Portal updated (or anytime post-upgrade):** `kylver-shell` and `kylver-portal` can be restarted safely without closing user apps (`systemctl --user daemon-reload && systemctl --user restart kylver-shell.service xdg-desktop-portal-kylver.service`).
   - **Compositor (`kylver`) updated:**
     - **Before [Service Restart Resilience & Session Recovery](./service-restart-and-session-recovery.md) lands:** Display a calm, persistent status banner in **Settings → Updates** and a single desktop notification: *"Kylver vX.Y.Z is installed. Log out and back in to run the new compositor."* with **Log Out…** (routed through the existing logout confirmation dialog) and **Later** actions.
     - **After session recovery (`LISTEN_FDS` socket handover) lands:** Offer **Restart Compositor Now** (`systemctl --user daemon-reload && systemctl --user restart kylver.service`) directly without logging the user out.

---

## 8. Upgrade Notifications & UI Design

All UI surfaces follow the [Kylver UI Style Guide](../ui-style-guide/README.md) (`KylverLook` tokens, `space.*` mapping, 4.5:1 body / 3:1 icon contrast across dark, light, and high-contrast themes, zero-radius square-mode legibility, and Settings responsive breakpoints).

### 8.1 Configuration Schema (`~/.config/kylver/shell.toml`)

Add an `[updates]` section to `ShellConfig` (`crates/kylver-services/src/config/updates.rs`, persisted atomically alongside existing `[notifications]`, `[bar]`, `[launcher]` sections):

```toml
[updates]
auto_check = false         # Opt-in by default; when true, checks 30s after online login and every 24h
notify = true              # Show a desktop notification once per newly available release (active when auto_check = true)
show_indicator = true      # Show subtle update dot/chip in Start Menu / bar when an update is ready
channel = "stable"         # "stable" | "preview" | "nightly" (advisory when pinned by package marker)
```

### 8.2 Native Desktop Notifications (`NotificationService`)

`UpdateService` (hosted inside `ServiceHub` in `kylver-shell`) emits desktop notifications directly through `NotificationService` using the same internal action pattern as `STASH_RESUME_RETRY_ACTION_PREFIX` and `SCREENSHOT_ANNOTATE_ACTION_KEY`:

- **Deduplication & Anti-Nagging:**
  - Uses deterministic `sync_tag = "kylver-update-available"` so a recheck replaces any lingering toast instead of stacking duplicates.
  - Checks `$XDG_STATE_HOME/kylver/update-state.toml`:
    - If `available.tag == state.skipped_tag` → **suppress** both toast and indicator until a strictly newer version appears.
    - If `available.tag == state.last_notified_tag` → **suppress** toast (avoid repeating on every login), while keeping the subtle Settings/Start Menu indicator visible until upgraded or skipped.
  - Honors active Do Not Disturb (`NotificationService` DND rules) and pauses toast expiry on pointer hover or keyboard focus (per UI style guide §Notifications).
- **Toast Content & Actions:**
  - **Summary:** `Kylver v0.2.0 available` (concise, stable heading; never pushed out by long package names).
  - **Body:** Tailored to install source, e.g., `Signed release ready to install via install.sh` or `Available via Omarchy repository`.
  - **Actions:**
    - `kylver-update-open`: **"View Update"** → activates or launches `kylver-settings --page updates` via `ShellHost`'s existing `kylver-settings.sock` single-instance focus bridge.
    - `kylver-update-skip:<tag>`: **"Skip Version"** → writes `skipped_tag = "<tag>"` atomically and clears the indicator.

### 8.3 Subtle Shell Indicator

To mirror Strata's non-intrusive sidebar notice without cluttering Kylver's 30 px status bar:

- **Start Menu footer / Quick Settings header:** When an unskipped update is available and `[updates].show_indicator = true`, show a compact accent pill/row (*"Update available · v0.2.0"*) with a 6 px circular accent dot (circular dot preserved even at `roundness = 0%`, per UI style guide §Shape) and a clear tooltip naming the version and install source. Clicking opens `kylver-settings --page updates`.
- **Optional Bar widget / System indicator:** If exposed on the status bar, reserve a fixed 24 px minimum hit target with a 16 px icon centered vertically on the 30 px bar axis (`y = 7`) so adjacent clock and battery widgets never shift.

### 8.4 `Settings → Updates` Page (`kylver-settings`)

Add `SettingsPage::Updates` under `NavSection::System` (directly beside `System & Diagnostics`, and deep-linkable via `kylver-settings --page updates` and `kylverctl settings updates`). Following the Updates reference layout in the [Kylver UI Style Guide](../ui-style-guide/README.md#eight-reference-pages):

1. **Section `STATUS`** (always separated from policy):
   - **Restart-required callout** (only when `binary_replaced_on_disk == true`): Explains that a newer Kylver version is installed on disk, with **Restart Shell** / **Log Out…** (or **Restart Compositor** once session recovery ships).
   - **Install-source card** (when managed or `install.sh`): States ownership clearly on two lines (title: *"Package-managed installation"* or *"Installed via install.sh"*, body: *"Installed by Omarchy as `kylver-de`. Update with: `omarchy-update`."*), selectable text with a **Copy** icon button.
   - **Version & check status row:**
     - Title: Current installed version (`Kylver v0.2.0`, build kind pill, short commit SHA).
     - Description: Effective state — *"Automatic checks are off · Never checked"* (explicit first-use opt-in state, never an empty success state!), *"Up to date · Checked 12m ago"*, *"Checking for updates…"* (spinner delayed 120 ms per UI style guide §Timing), *"v0.3.0 available · Released Apr 12"*, or *"Couldn't check for updates: GitHub API rate limit reached"* (preserving last successful timestamp and offering **Retry**).
     - Trailing actions (matched height, right-aligned on the shared Settings control edge): **Check now** (or **Upgrade in Terminal** / **Open Omarchy Update** / **Copy Command** + **Skip** when an update is available).
2. **Section `PREFERENCES`:**
   - **Check for updates automatically** — switch (`[updates].auto_check`, off by default), with a one-line explanation stating what is contacted (e.g., *"Checks GitHub Releases once a day when online."*).
   - **Show update notifications** — switch (`[updates].notify`), indented and disabled with a clear prerequisite when automatic checks are off.
   - **Show update indicator in shell** — switch (`[updates].show_indicator`).
   - **Release channel** — segmented choice (`Stable` / `Preview` / `Nightly`). When pinned by a package marker, the control is disabled with an inline prerequisite explaining which package owns the channel (and naming `alternate_package` if set).
   - **Install specific release…** — searchable release picker popover (shown only for `InstallScript` installs; lists signed `x86_64` releases for the active channel).
3. **Section `RELEASE NOTES`:**
   - Expandable card with its **own bounded scroll region** (never forcing the outer page to scroll past actions), showing Markdown-parsed release notes for the available update (when present) and for the currently installed release, plus an **"Open on GitHub"** link button.
4. **Settings Search & System Diagnostics integration:**
   - Register `SearchMeta` entries for every row (`updates`, `upgrade`, `channel`, `release notes`, `check now`, `install source`, `pacman`, `omarchy`, `nix`).
   - On **System & Diagnostics**, display the detected **Install source** and **Build commit** in the identity card and include them in the redacted **Copy diagnostics report** output (for bug reports).
   - Verify all states against the [UI Style Guide Review Checklist](../ui-style-guide/README.md#review-checklist) across 0% / 60% / 100% / 200% roundness, dark/light/high-contrast themes, and all four Settings viewport widths (`1440`, `1200`, `860`, `620`).

---

## 9. Inter-Process Coordination & `kylverctl` Integration

Because `kylver-shell`, `kylver-settings`, and `kylverctl` are separate processes:

1. **Pure Layer-0 shared logic (`kylver-tokens::updates` + `kylver-core::updates`):**
   - `BuildInfo`, `Version`, `BuildKind`, `Channel`, `InstallSource`, `ManagedInstall`, `UpdateConfig`, `UpdateState`, `UpdateCheckCache`, and pure Elm reducer transitions `(UpdateUiState, UpdateAction) -> (UpdateUiState, Vec<UpdateEffect>)`.
   - Zero `tokio`, zero `zbus`, zero HTTP, zero `unsafe`.
2. **Session-wide coordinator (`kylver-services::updates::UpdateService`):**
   - Owned by `ServiceHub` inside `kylver-shell`.
   - Publishes an `UpdateSnapshot` slice (`ServiceSlice::Updates`) into `ShellSnapshot` so `kylver-shell-ui` renders indicators reactively and `NotificationService` fires toasts on `None -> Available` transitions.
   - Exposes a minimal same-UID D-Bus interface `org.kylver.Shell.Updates` (matching `org.kylver.Shell.PortalPicker`'s `GetConnectionUnixUser` same-UID check) with methods: `GetStatus()`, `CheckNow(force: bool)`, `SkipVersion(tag: String)`, and signal `StatusChanged`.
   - `kylver-settings` connects to `org.kylver.Shell.Updates` when running inside a live Kylver session, and falls back to reading `$XDG_CACHE_HOME/kylver/update-check.toml` + running local `kylver-services::updates` queries when launched standalone or offline.
3. **`kylverctl` (preserving Workspace Invariant #4 — tiny CLI, no `tokio`/`zbus`/Rune/GPU):**
   - **`kylverctl doctor`:** Adds an `install_source` check reporting `version`, `release_tag`, `build_commit`, `updater_enabled`, detected `InstallSource`, and warning (`CheckStatus::Warn`) if running binaries differ from on-disk binaries (`binary_replaced_on_disk` / pending restart). Uses only Layer-0 `kylver-tokens` + existing `std::process::Command` probes.
   - **`kylverctl update status [--json]`:** Reads `BuildInfo`, `InstallSource`, and `$XDG_CACHE_HOME/kylver/update-check.toml` directly (zero async/HTTP dependencies).
   - **`kylverctl update check [--force] [--json]`:** Delegates to `kylver-shell` when running; for headless/TTY upgrade execution (`kylverctl update apply`), invokes the verified `install.sh --upgrade` workflow (or prints the exact package-manager command for managed installs).

---

## 10. Multi-Distribution Packaging Plan

Adapting Strata's packaging discipline ([`lgse/strata` `docs/packaging.md`](https://github.com/lgse/strata/blob/main/docs/packaging.md)) to `kylver-de`:

| Distribution / Channel | Artifact & Packaging Source | `KYLVER_UPDATER` | `install-source.toml` | Automation Workflow |
| --- | --- | --- | --- | --- |
| **GitHub Release (Arch / Omarchy via `install.sh`)** | `kylver-de-<ver>-<rel>-x86_64.pkg.tar.zst` + Ed25519 manifests | `enabled` (opt-in checks) | `provider = "github-release"` (in pkg) + `/var/lib/kylver-installer/install-source.toml` | `.github/workflows/release.yml` (`build-arch` → `sign` → `release`) |
| **Omarchy Repo** | Downstream pacman repo (`omarchy.db`) | `enabled` (opt-in checks) | Optional marker (`provider = "omarchy"`) or auto-detected via `pacman -Qn` + `/etc/os-release` | Downstream repo |
| **Nix Flake (`flake.nix`, `nix/`)** | `packages.x86_64-linux.default`, `nixosModules.default`, `homeManagerModules.default` | `enabled` (opt-in, notify-only) | `provider = "nix"`, `manager = "Nix"`, `channel = "stable"` | `.github/workflows/nix.yml` pushes to Cachix, then fast-forwards `stable` branch |
| **Fedora COPR (`packaging/rpm/kylver-de.spec.in`)** | Offline vendored SRPM (`scripts/build_srpm.py`), RPM `~` prerelease ordering | `disabled` | None (`dnf` owns updates; updater compiled out) | `.github/workflows/publish-copr.yml` (gated by `COPR_PUBLISH_ENABLED=true` + `copr-production` env) |
| **Local Developer Install (`mise run install-local`)** | `crates/xtask` into `~/.local/` | `enabled` (opt-in, notify-only) | `~/.local/share/kylver/install-source.toml` (`provider = "local-source"`) | Local `xtask` |

---

## 11. Implementation Order & Crate Boundaries

Each deliverable below can land, compile, and pass `mise run check` and `mise run test` independently:

| Order | Deliverable | Primary Crates / Files |
| --- | --- | --- |
| **1** | **Build Identity, Pure Versioning & `pkgver` Ordering Fix** — `BuildInfo` (`KYLVER_RELEASE_TAG`, `KYLVER_BUILD_COMMIT`, `KYLVER_BUILD_KIND`, `KYLVER_UPDATER`), pure `Version`/`Channel`/`BuildKind` + `is_eligible`/`best_update`/`rollback_target`, and Arch `vercmp`-safe `pkgver` mangling (`0.2.0alpha.1 < 0.2.0`) ahead of the `0.2.0` first stable release. | `crates/kylver-tokens/`, `crates/kylver-core/`, `crates/xtask/src/arch/version.rs`, `.github/workflows/release.yml` |
| **2** | **Install-Source Marker & Detector** — `install-source.toml` schema, `/proc/self/exe` ` (deleted)` handling, marker + `/var/lib/kylver-installer/` + `pacman`/`rpm`/`dpkg`/`/nix/store`/dev-checkout detection, `xtask` marker staging, and `kylverctl doctor` reporting. | `crates/kylver-tokens/`, `crates/xtask/`, `crates/kylverctl/src/doctor/`, `packaging/arch/PKGBUILD` |
| **3** | **Signed Release Manifest Protocol & CI Signing (`x86_64`)** — `data/update-keys.json`, `scripts/sign_update_manifest.py`, protected `release-signing` job in `release.yml`, Rust `ring` Ed25519 + SHA-256 verifier, and `install.sh --upgrade` / `--channel` with `openssl` signature verification + installer state persistence. | `data/update-keys.json`, `scripts/`, `.github/workflows/release.yml`, `install.sh`, `scripts/test-install-sh.sh`, `crates/kylver-services/src/updates/manifest.rs` |
| **4** | **Opt-In Background `UpdateService` & Source-Specific Probers** — `[updates]` in `ShellConfig` (`auto_check = false` default), ETag-cached GitHub Releases probe, `omarchy.db`, `pacman -Sp`, Nix `stable` probe, offline-aware scheduler inside `ServiceHub`, `update-state.toml` skip/notified persistence, and same-UID `org.kylver.Shell.Updates` D-Bus interface. | `crates/kylver-services/src/config/`, `crates/kylver-services/src/updates/`, `crates/kylver-services/src/hub/` |
| **5** | **Desktop Notifications, Shell Indicator & `Settings → Updates` UI** — `NotificationService` toast with `View Update` / `Skip Version` actions, stale-binary restart notice, Start Menu/bar indicator, `SettingsPage::Updates` (including clear opt-in first-use state) + search entries + System diagnostics integration + terminal upgrade handoff, and `kylverctl update`. | `crates/kylver-shell-core/`, `crates/kylver-shell-ui/`, `crates/kylver-settings/src/pages/updates/`, `crates/kylver-settings/src/pages/system/`, `crates/kylverctl/` |
| **6** | **Automated Downstream Packaging (Nix, COPR)** — `flake.nix` + `nix/` + `nix.yml`, and `packaging/rpm/kylver-de.spec.in` + `build_srpm.py` + `publish-copr.yml`. | `packaging/`, `flake.nix`, `nix/`, `scripts/`, `.github/workflows/` |

### Layering, `deny.toml` & `unsafe` Invariants

- **Zero `unsafe` code:** Every module in this design obeys workspace `unsafe_code = "deny"`.
- **Zero forbidden dependencies:** Uses `ureq`, `sha2`, `ring`, `hex`, `toml`, `serde_json`, `zbus`, and `tokio`—all already approved in `Cargo.lock` and `deny.toml` (only adding a lightweight `zstd` + `tar` reader in `kylver-services` if `omarchy.db` parsing is enabled, both MIT/Apache-2.0).
- **`kylverctl` stays lightweight:** Never pulls in `tokio`, `zbus`, Rune, Smithay, `mlua`, PipeWire, or GPU crates.

---

## 12. Verification Strategy

All automated tests run headlessly and offline via `mise run test` and `mise run check` (no live network requests in unit or integration tests):

1. **Pure Layer-0 tests (`kylver-tokens` / `kylver-core`):**
   - Version parsing, strict rejection of malformed tags, total ordering across `nightly`/`alpha`/`beta`/`rc`/`stable`, channel filtering, and return-to-stable rollback selection.
   - Pure Elm reducer tests for `UpdateUiState` transitions (opt-in disabled → checking → available → skipped / launching / restart-required / error → retry).
2. **Install-source detection tests (`kylver-tokens` / `kylver-services`):**
   - Mock filesystem trees covering every priority level: Cargo `target/` checkout, valid/malformed `install-source.toml`, `/var/lib/kylver-installer/install-source.toml`, fake `pacman`/`rpm`/`dpkg` binaries, `/nix/store/` paths, `~/.local/bin`, and `" (deleted)"` `/proc/self/exe` suffix handling.
   - Assert `pacman -Qkk` stays clean when `install.sh` writes installer state under `/var/lib/kylver-installer/`.
3. **Signed manifest & `install.sh` tests:**
   - Committed deterministic OpenSSL-generated Ed25519 test vectors (`tests/fixtures/signed-update/`) shared between Python (`scripts/test_sign_update_manifest.py`), Rust (`crates/kylver-services/src/updates/manifest.rs`), and Bash (`scripts/test-install-sh.sh`): cover valid `x86_64` signatures, dual-key rotation overlap, tampered manifest bytes, wrong tag/repo/arch/commit, oversized responses, unknown keys, missing signatures, and verify the test key is absent from `data/update-keys.json`.
   - Assert `install.sh`'s pinned `RELEASE_PUBLIC_KEYS` matches `data/update-keys.json` byte-for-byte.
4. **Update-check & notification integration tests (`kylver-services` / `kylver-shell-core`):**
   - Assert zero background HTTP calls occur under default config (`auto_check = false`) and that disabling `auto_check` cancels in-flight checks and clears indicators.
   - Local loopback HTTP fixtures verifying `ETag`/`304 Not Modified`, 6-hour cache TTL, `403`/`429` rate-limit handling, `omarchy.db` zstd-tar parsing, Nix `Cargo.toml` parsing, and response size caps.
   - Verify toast deduplication (`sync_tag`), `skipped_tag` suppression, `last_notified_tag` single-fire behavior across restarts, and `View Update` action routing to `kylver-settings --page updates`.
5. **UI & build-flag verification (`kylver-settings`, `kylver-dev-driver`, `xtask`):**
   - Verify `KYLVER_UPDATER=disabled` compiles cleanly (`cargo check --workspace`), removes the Updates page from navigation/search, and reports disabled in `kylverctl doctor --json`.
   - Verify `Settings → Updates` renders cleanly in headless `kylver-shell-harness` / `kylver-dev-driver` across all four widths (`1440`, `1200`, `860`, `620`), `0%`/`60%`/`100%` roundness, and dark/light/high-contrast themes.
   - Verify Arch `vercmp` monotonicity (`0.1.0.alpha.1 < 0.2.0alpha.1 < 0.2.0`) and full upgrade flow inside the Arch QEMU VM (`mise run qemu:arch:verify`).

---

## 13. Recorded Decisions & Deferred Scope

| Decision | Choice | Rationale / Impact |
| --- | --- | --- |
| **First stable version** | **`0.2.0`** | Cleanly supersedes the early `0.1.0.alpha.1` pre-release under `vercmp` (`0.1.0.alpha.1 < 0.2.0`) without introducing an Arch `epoch=1`. All `0.2.0-*` prereleases use hyphen-free mangling (`0.2.0alpha.1`, `0.2.0rc.1`). |
| **Automatic update checks** | **Opt-in by default (`auto_check = false`)** | Zero unrequested network traffic on fresh installs. Users can manually click **Check now** or opt in to daily checks + desktop notifications in **Settings → Updates**. |
| **Release architectures** | **`x86_64` only for now** | CI builds and signs `x86_64-unknown-linux-gnu` only; the manifest schema remains multi-arch ready so `aarch64` can be added without breaking existing clients. |
| **AUR publishing & AUR RPC** | **Tabled indefinitely** | No first-party AUR templates, `publish-aur.yml`, or AUR RPC v5 probing will be maintained. Any future third-party/community package can still ship a generic `install-source.toml` (`provider = "other"`, `manager`, `update_command`) for clean notify-only integration. |
