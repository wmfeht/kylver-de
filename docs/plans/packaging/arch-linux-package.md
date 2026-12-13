# Arch Linux Package Build Target & QEMU Test Plan (`kylver-de`)

## 1. Objective

Turn the complete **Kylver DE** workspace (`kylver`, `kylver-portal`, `kylver-shell`, `kylver-settings`, `kylverctl`, all 22 bundled Luau extensions, `data/emojis/emojis.json`, themes, layouts, decorations, workflows, Wayland session entry, systemd user units, D-Bus activation files, XDG Desktop Portal configuration, and PAM lock-screen policy) into a first-class, reproducible **Arch Linux package build target (`kylver-de`)** suitable for:

1. **Native Arch `makepkg` builds** (from either a tagged release or the local git working tree).
2. **Containerized Arch builds on non-Arch Linux hosts** (`docker` / `podman` running `archlinux:base-devel`, linking against Arch's exact `glibc` / `libpipewire` / `libinput` / `libxkbcommon` / `libseat` / `libpam` SONAMEs).
3. **Local `pacman` repository generation (`repo-add`) & QEMU VM image testing** (`pacstrap` / `mkarchiso` / custom QCOW2 image provisioning + VirtIO-GPU / software-Vulkan QEMU boot + in-guest smoke checks).

---

## 2. Current Packaging Gaps (Audit of `HEAD` after Components 01–09)

Auditing `crates/xtask/src/{lib.rs,render.rs}` and `packaging/arch/PKGBUILD` against the completed login-shell workspace reveals concrete gaps introduced by Components 02–09:

| Area | Current State | Required State |
| --- | --- | --- |
| **Binaries (`BINARIES`)** | 4 binaries (`kylver`, `kylver-shell`, `kylver-settings`, `kylverctl`) | All **5** binaries including **`kylver-portal`** |
| **Systemd user units** | 3 units (`kylver-session.target`, `kylver.service`, `kylver-shell.service`) | All **4** units including **`xdg-desktop-portal-kylver.service`** with prefix-rewritten `ExecStart=` |
| **D-Bus activation files** | 2 files (`org.kylver.Compositor`, `org.kylver.Notifications`) | All **3** files including **`org.freedesktop.impl.portal.desktop.kylver.service`** (`[D-BUS Service]`, prefix-rewritten `Exec=`) |
| **XDG Portal configs** | Not installed by `xtask` | Install `data/kylver.portal` → `<prefix>/share/xdg-desktop-portal/portals/kylver.portal` and `data/kylver-portals.conf` → `<prefix>/share/xdg-desktop-portal/kylver-portals.conf` (and XDG user paths in `--local` mode) |
| **PAM policy** | `data/pam/kylver-lock` not installed by `xtask` | Install `data/pam/kylver-lock` → `<destdir>/etc/pam.d/kylver-lock` (`0644`) in `--destdir` mode; list in Arch `backup=('etc/pam.d/kylver-lock')` |
| **Default input config** | `data/input.toml` not installed by `xtask` | Install reference default `data/input.toml` → `<prefix>/share/kylver/input.toml` (`0644`) |
| **Arch `PKGBUILD` deps** | Missing `kylver-portal`, `gcc-libs`, `pam`, `libdrm`, `libxkbcommon`, `wayland`, `xdg-desktop-portal`, `clang`, `vulkan-headers`, `dbus`; missing `kylver-de.install` & `.SRCINFO` | Complete ELF-verified `depends`, `makedepends`, `optdepends`, `backup`, `provides`, `install=kylver-de.install`, synced `.SRCINFO` |
| **Build & Verify targets** | Manual `makepkg` against GitHub tag URL only | Pure-Rust `xtask pkg-arch` (local snapshot tarball + SHA-256 + `PKGBUILD`/`.SRCINFO` + optional `makepkg` + `repo-add`), `xtask verify-staging`, `xtask verify-arch-pkg`, `mise` tasks, Arch container builder, and QEMU provisioning/boot helpers |

---

## 3. Verified ELF Shared-Library Audit (Ground Truth for Arch `depends`)

Direct `readelf -d` inspection of all 5 workspace binaries:

- **`kylver`**: `libstdc++.so.6` (`gcc-libs`), `libgbm.so.1` (`mesa`), `libseat.so.1` (`seatd`), `libudev.so.1` (`systemd-libs`), `libinput.so.10` (`libinput`), `libxkbcommon.so.0` (`libxkbcommon`), plus runtime `dlopen` of `libvulkan.so.1` (`vulkan-icd-loader`), `libwayland-server.so.0` (`wayland`), `libdrm.so.2` (`libdrm`).
- **`kylver-portal`**: `libpipewire-0.3.so.0` (`pipewire`) — strictly quarantined, zero GTK/GPU/Luau.
- **`kylver-shell`**: `libxkbcommon.so.0` (`libxkbcommon`), `libpam.so.0` (`pam`), `libstdc++.so.6` (`gcc-libs`) — zero GPU/Vulkan/PipeWire/GTK.
- **`kylver-settings`**: `libxkbcommon.so.0` (`libxkbcommon`), `libstdc++.so.6` (`gcc-libs`) — zero GPU/PipeWire/GTK.
- **`kylverctl`**: `libgcc_s.so.1`, `libm.so.6`, `libc.so.6` (`glibc`, `gcc-libs`).

---

## 4. Target FHS Package Layout (`kylver-de-<pkgver>-<pkgrel>-<arch>.pkg.tar.zst`)

```text
/etc/pam.d/kylver-lock                                        (0644, backup)
/usr/bin/kylver                                               (0755)
/usr/bin/kylver-portal                                        (0755)
/usr/bin/kylver-shell                                         (0755)
/usr/bin/kylver-settings                                      (0755)
/usr/bin/kylverctl                                            (0755)
/usr/lib/systemd/user/kylver-session.target                   (0644)
/usr/lib/systemd/user/kylver.service                          (0644)
/usr/lib/systemd/user/kylver-shell.service                    (0644)
/usr/lib/systemd/user/xdg-desktop-portal-kylver.service       (0644)
/usr/share/applications/kylver-settings.desktop               (0644)
/usr/share/dbus-1/services/org.kylver.Compositor.service      (0644)
/usr/share/dbus-1/services/org.kylver.Notifications.service   (0644)
/usr/share/dbus-1/services/org.freedesktop.impl.portal.desktop.kylver.service (0644)
/usr/share/kylver/decorations/...                             (0644)
/usr/share/kylver/emojis/emojis.json                          (0644)
/usr/share/kylver/extensions/kylver.*/...                     (22 extensions, 0644)
/usr/share/kylver/input.toml                                  (0644)
/usr/share/kylver/layouts/...                                 (0644)
/usr/share/kylver/themes/...                                  (0644)
/usr/share/kylver/types/...                                   (0644)
/usr/share/kylver/workflows/...                               (0644)
/usr/share/licenses/kylver-de/LICENSE                         (0644, if present)
/usr/share/wayland-sessions/kylver.desktop                    (0644)
/usr/share/xdg-desktop-portal/kylver-portals.conf             (0644)
/usr/share/xdg-desktop-portal/portals/kylver.portal           (0644)
```

---

## 5. Implementation Waves & Work Packages (4 WPs)

Every WP follows the mandatory isolated-worktree → tests/clippy/doc/fmt → independent adversarial review → fix & re-review until `VERDICT: APPROVED` → `--no-ff` merge workflow.

### Wave 1 — Complete `xtask` FHS & Local Installation

#### `WP-ARCH-1`: Complete `xtask install` / `uninstall` for All 5 Binaries, Portal Stack, PAM Policy & Reference `input.toml`
- **Owns:** `crates/xtask/src/{lib.rs,render.rs}`, `crates/xtask/tests/install_test.rs`
- **Tasks:**
  1. Expand `BINARIES` to all 5 binaries (`kylver`, `kylver-portal`, `kylver-shell`, `kylver-settings`, `kylverctl`).
  2. Add `systemd/xdg-desktop-portal-kylver.service` to `SYSTEMD_UNITS`; extend `render_systemd_unit` to substitute `@PORTAL_BIN@` and rewrite `ExecStart=/usr/bin/kylver-portal`.
  3. Add `data/org.freedesktop.impl.portal.desktop.kylver.service` to `DBUS_TEMPLATES`; extend `render_dbus_service` to substitute `@PORTAL_BIN@` and rewrite `Exec=/usr/bin/kylver-portal` (preserving exact `[D-BUS Service]` casing).
  4. Install portal descriptors:
     - `--destdir`: `<prefix>/share/xdg-desktop-portal/portals/kylver.portal` and `<prefix>/share/xdg-desktop-portal/kylver-portals.conf` (`0644`).
     - `--local`: `$XDG_DATA_HOME/xdg-desktop-portal/portals/kylver.portal` and `$XDG_CONFIG_HOME/xdg-desktop-portal/kylver-portals.conf` (managed with `# managed-by: kylver`).
  5. Install `data/pam/kylver-lock` → `<destdir>/etc/pam.d/kylver-lock` (`0644`) in `--destdir` mode (emitting an informative fallback note in `--local` mode).
  6. Install reference `data/input.toml` → `<install_kylver_data_dir>/input.toml` (`0644`).
  7. Update `run_uninstall` and `--dry-run` output to cover all new binaries, units, D-Bus services, and managed portal files cleanly.
  8. Expand `crates/xtask/tests/install_test.rs` to verify every installed artifact, mode, and custom-prefix Exec rewriting in both `--destdir` and `--local` modes.

### Wave 2 — Pure-Rust Verification & Arch Package Target

#### `WP-ARCH-2`: Staged FHS & Pacman Archive Manifest Verifier (`xtask verify-staging` & `xtask verify-arch-pkg`)
- **Owns:** `crates/xtask/src/verify.rs` (new), `crates/xtask/src/lib.rs`, `crates/xtask/tests/verify_test.rs` (new)
- **Depends on:** `WP-ARCH-1`
- **Tasks:**
  1. Add `xtask verify-staging --destdir <DIR> [--prefix /usr] [--repo-root <DIR>]`:
     - Verifies all 5 binaries exist at `<prefix>/bin/*` with mode `0755` and non-zero size.
     - Verifies every bundled extension under `extensions/kylver.*` (all 22) has its `manifest.toml` staged under `<prefix>/share/kylver/extensions/`, plus `emojis/emojis.json` (valid JSON) and `input.toml`.
     - Verifies all 4 systemd user units exist at `<prefix>/lib/systemd/user/`, contain `[Unit]` + `[Service]` (or `[Unit]` for `.target`), and leak zero staging/DESTDIR paths in `ExecStart=`.
     - Verifies all 3 D-Bus service files exist at `<prefix>/share/dbus-1/services/`, contain exact `[D-BUS Service]` header casing (rejecting `[D-Bus Service]`), and point `Exec=` cleanly at runtime paths.
     - Verifies `kylver.portal`, `kylver-portals.conf`, `kylver.desktop`, `kylver-settings.desktop`, and `<destdir>/etc/pam.d/kylver-lock` (`#%PAM-1.0`).
  2. Add `xtask verify-arch-pkg <PKG.pkg.tar.zst>` (using `tar` with `--zstd` / auto-decompression, zero new crates):
     - Parses `.PKGINFO` verifying `pkgname`, `pkgver`, `arch`, `backup = etc/pam.d/kylver-lock`, and required `depend` entries (`libinput`, `mesa`, `pam`, `pipewire`, `seatd`, `xdg-desktop-portal`, etc.).
     - Verifies `.INSTALL` is present and all required FHS payload paths exist inside the archive with zero `$pkgdir` / `/home/` path leaks.
  3. Add unit & integration tests in `crates/xtask/tests/verify_test.rs` covering valid staging trees, deliberate defect detection (missing binary, wrong mode `0644` on binary, wrong `[D-Bus Service]` casing, leaked `$DESTDIR` path, missing PAM file), and synthetic `.pkg.tar.zst` archive verification.

#### `WP-ARCH-3`: Canonical Arch `PKGBUILD`, `kylver-de.install`, `.SRCINFO`, Pure-Rust `xtask pkg-arch` & `mise.toml` Targets
- **Owns:** `packaging/arch/{PKGBUILD,kylver-de.install,.SRCINFO}`, `crates/xtask/src/arch.rs` (new), `crates/xtask/src/lib.rs`, `crates/xtask/tests/arch_pkg_test.rs` (new), `mise.toml`
- **Depends on:** `WP-ARCH-2`
- **Tasks:**
  1. Upgrade `packaging/arch/PKGBUILD` with complete ELF-verified `depends`, `makedepends`, `optdepends`, `provides`, `conflicts`, `backup=('etc/pam.d/kylver-lock')`, `install=kylver-de.install`, all 5 workspace binaries in `build()`, isolated headless smoke tests in `check()`, and `xtask install` + `xtask verify-staging` in `package()`.
  2. Create `packaging/arch/kylver-de.install` with clear `post_install`, `post_upgrade`, and `post_remove` operator notices (session launch, `seat`/`video`/`input`/`i2c` groups, `systemctl --user daemon-reload`, PAM `/etc/pam.d/kylver-lock`, QEMU Vulkan hints).
  3. Create matching `packaging/arch/.SRCINFO` and enforce exact `PKGBUILD` ↔ `.SRCINFO` consistency via automated tests.
  4. Implement pure-Rust `xtask pkg-arch` in `crates/xtask/src/arch.rs` (with pure-Rust SHA-256 — zero new `Cargo.toml` deps!):
     - `--out-dir <DIR>` (defaults to `${CARGO_TARGET_DIR:-target}/arch-pkg`)
     - `--source-mode <git-archive|worktree>` (default `worktree`, creating a deterministic `.tar.gz` excluding `target/`, `.git/`, and untracked build artifacts; `git-archive` uses `git archive HEAD`)
     - `--pkgver <VER>` (default auto-derived Arch-valid version `<cargo_version>.r<revcount>.g<shortsha>` with optional `.dirty` sanitization so `pkgver` strictly matches Arch's `[A-Za-z0-9._+]+` rules without `-`!)
     - `--pkgrel <N>` (default `1`)
     - `--stage-only` (renders self-contained `PKGBUILD`, `.SRCINFO`, `kylver-de.install`, and source tarball with verified `sha256sums` on any Linux host without needing `makepkg`)
     - `--makepkg` (invokes `makepkg -sf --noconfirm` with optional `--nocheck` / `--cleanbuild` on Arch hosts and runs `verify_arch_pkg` on the emitted `.pkg.tar.zst`)
     - `--repo-name <NAME>` (runs `repo-add` to generate `<out-dir>/<NAME>.db.tar.gz` local pacman repository)
     - `--dry-run` (prints planned staging/build actions with zero disk mutation)
  5. Wire ergonomic `mise.toml` tasks: `pkg:arch:stage`, `pkg:arch`, `pkg:arch:container`, `pkg:arch:verify`.

### Wave 3 — Containerized Arch Builder & QEMU VM Automation Hooks

#### `WP-ARCH-4`: Arch Container Builder (`Dockerfile.arch-builder`, `build-arch-pkg.sh`) & QEMU Image/Boot Automation (`packaging/arch/qemu/*`)
- **Owns:** `packaging/arch/{Dockerfile.arch-builder,build-arch-pkg.sh}`, `packaging/arch/qemu/{pacman-local.conf.in,kylver-qemu-provision.sh,run-qemu.sh,smoke-test-guest.sh,README.md}`
- **Depends on:** `WP-ARCH-3`
- **Tasks:**
  1. Author `packaging/arch/Dockerfile.arch-builder` (based on `archlinux:base-devel` with all `makedepends`, unprivileged `builder` user, and persistent Cargo cache mount points) and `packaging/arch/build-arch-pkg.sh` (auto-detects `docker` or `podman`, runs `xtask pkg-arch --stage-only`, executes `makepkg` inside the Arch container, runs `repo-add` for `kylver-local.db.tar.gz`, and verifies the resulting `.pkg.tar.zst` with `xtask verify-arch-pkg`).
  2. Author `packaging/arch/qemu/`:
     - `pacman-local.conf.in`: drop-in `[kylver-local]` pacman repository snippet for `pacstrap`, `mkarchiso`, or guest `pacman -Sy kylver-de`.
     - `kylver-qemu-provision.sh`: idempotent root/chroot provisioning script installing `kylver-de` + minimal QEMU desktop stack (`mesa`, `vulkan-virtio`, `vulkan-swrast`, `foot`, `ttf-jetbrains-mono-nerd`, `xdg-desktop-portal-gtk`, `seatd`, `polkit`, `pipewire`, `wireplumber`, `dbus-broker`), enabling `seatd.service`, configuring test user groups (`wheel,video,input,seat,render`), and optionally enabling TTY1 autologin into `kylver --session`.
     - `smoke-test-guest.sh`: non-interactive in-guest verification script checking `pacman -Q kylver-de`, all 5 binaries on `$PATH`, PAM policy, portal files, systemd user unit parsing (`systemd-analyze --user verify`), `kylverctl ping` (when session is active), and zero broken `ldd` links.
     - `run-qemu.sh`: parameterized QEMU launcher supporting VirtIO-GPU (`virtio-vga-gl` + SDL/GTK OR `--headless` `virtio-vga` + software Vulkan `lavapipe`), UEFI (OVMF auto-discovery) or BIOS, serial console logging, SSH port forwarding (`-p 2222`), and 9p/virtiofs host-to-guest mount of `target/arch-pkg` for zero-rebuild package updates inside the VM.
     - `README.md`: concise end-to-end guide for building the package, creating/provisioning an Arch QCOW2 image, and booting & smoke-testing in QEMU.
  3. Validate all scripts (`bash -n`, strict `set -euo pipefail`, zero unquoted variable expansion bugs) and run end-to-end `xtask pkg-arch --stage-only` + `xtask install --destdir` + `xtask verify-staging` verification tests.

---

## 6. Global Definition of Done

1. `cargo fmt --all -- --check` passes cleanly.
2. `cargo clippy --workspace --all-targets --all-features -- -D warnings` passes cleanly.
3. `RUSTDOCFLAGS='-D warnings' cargo doc --workspace --no-deps` passes cleanly.
4. All `xtask` unit + integration tests (`install_test`, `verify_test`, `arch_pkg_test`) pass cleanly with zero host filesystem side effects.
5. `bash -n` passes on every script under `packaging/arch/`.
6. Zero `unsafe`, zero `#[allow(...)]`, zero production `.unwrap()`/`.expect()`, zero new external Cargo crates required in `xtask`.
