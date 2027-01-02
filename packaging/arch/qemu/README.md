# Arch Linux Package & QEMU VM Testing Guide (`kylver-de`)

End-to-end workflow for building the `kylver-de` Arch Linux package, indexing a
local `pacman` repository (`kylver-local.db.tar.gz`), provisioning an Arch
Linux QEMU QCOW2 image, and verifying the installation in a booted VM.

---

## Quick Start: Automated Arch VM via `strata-qemu-testing`

If [`~/dev/strata-qemu-testing`](~/dev/strata-qemu-testing) is available on your
host, one command builds `kylver-de`, installs it onto a throwaway CoW overlay
of `strata-qemu-testing`'s read-only `arch` golden image, configures `greetd` +
`agreety` on VT1 so logging in as `test` / `password` launches
`kylver --session`, and opens an interactive graphical QEMU window:

```bash
mise run qemu:arch
# Automated headless login verification (types test/password via QMP):
mise run qemu:arch:verify
# Equivalent direct command:
./packaging/arch/qemu/launch-arch-vm.py
```

Useful flags:
- `--skip-build`: reuse an already-built `target/arch-pkg` repository.
- `--nocheck`: pass `--nocheck` to `makepkg` for faster inner-loop rebuilds.
- `--build-mode auto|native|container|skip`: override automatic builder selection.
- `--user <USER> --password <PASS>`: override login credentials (default: `test` / `password`).
- `--autologin`: auto-login into `kylver --session` on first boot instead of stopping at the login prompt.
- `--gpu virgl|venus|swrast`: select VirtIO-GPU mode (default: `virgl`).
- `--verify-login`: headless automated check that types login credentials over QMP `send-key` and verifies `kylverctl ping`, `kylver-shell`, and `kylver-portal`.
- `--keep` / `--provision-only` / `--overlay <QCOW2>`: retain and re-boot a provisioned overlay without re-installing.
- `--build-golden`: automatically build `strata-qemu-testing`'s `arch` golden image if it is missing.
- `--dry-run`: print planned build, provisioning, and launch steps without mutating disk.

---

## 1. Build the Arch Package & Local Pacman Repository

### Option A: Native Arch Linux Host

```bash
mise run pkg:arch
# Equivalent direct command:
cargo run -p xtask -- pkg-arch --makepkg --repo-name kylver-local
```

### Option B: Any Linux Host via Docker or Podman

```bash
mise run pkg:arch:container
# Equivalent direct command:
./packaging/arch/build-arch-pkg.sh
```

Useful flags for `build-arch-pkg.sh`:
- `--engine docker|podman`: override auto-detected container runtime.
- `--out-dir <DIR>`: custom output directory (default: `target/arch-pkg`).
- `--source-mode worktree|git-archive`: package local edits or committed `HEAD`.
- `--nocheck`: skip `PKGBUILD` `check()` during rapid iteration.
- `--rebuild-image`: refresh `kylver-arch-builder:latest` with `--no-cache`.
- `USE_RUSTUP=1 ./packaging/arch/build-arch-pkg.sh --rebuild-image`: install a
  pinned Rust toolchain (`RUST_TOOLCHAIN=1.100.1`) via `rustup` if the base
  `archlinux:base-devel` system `rust` package is older than the workspace MSRV.

Both options emit and verify:
- `target/arch-pkg/kylver-de-<pkgver>-<pkgrel>-<arch>.pkg.tar.zst`
- `target/arch-pkg/kylver-local.db.tar.gz`

---

## 2. Provision an Arch Linux QEMU QCOW2 Image

### Path 1: Official Arch Linux Cloud Image (Fastest)

1. Download the official Arch Linux QCOW2 cloud image (`Arch-Linux-x86_64-basic.qcow2`
   from https://geo.mirror.pkgbuild.com/images/latest/) and resize it for room
   to install the desktop stack:

   ```bash
   qemu-img create -f qcow2 -b Arch-Linux-x86_64-basic.qcow2 -F qcow2 kylver-test.qcow2 20G
   ```

2. Boot the image once with your local package repo shared over 9p:

   ```bash
   ./packaging/arch/qemu/run-qemu.sh \
     --image kylver-test.qcow2 \
     --repo-dir target/arch-pkg \
     --gpu headless
   ```

3. Inside the VM (via serial console or SSH as `arch`/`root`), mount the 9p
   repository and run the idempotent provisioning script:

   ```bash
   sudo mkdir -p /mnt/kylver-repo
   sudo mount -t 9p -o trans=virtio,version=9p2000.L,ro kylver-repo /mnt/kylver-repo
   # Copy or run packaging/arch/qemu/kylver-qemu-provision.sh as root:
   sudo ./kylver-qemu-provision.sh --repo-dir /mnt/kylver-repo --autologin
   # To verify PKGBUILD depends strictly without extra desktop packages:
   # sudo ./kylver-qemu-provision.sh --repo-dir /mnt/kylver-repo --stock --autologin
   sudo reboot
   ```

### Path 2: Offline `pacstrap` / `arch-chroot` Image Build (Arch Host)

When building a custom QCOW2 image via `qemu-nbd` + `pacstrap`:

1. Render `packaging/arch/qemu/pacman-local.conf.in` with your host repo path:

   ```bash
   sed "s|@REPO_DIR@|$(realpath target/arch-pkg)|g" \
     packaging/arch/qemu/pacman-local.conf.in > /tmp/kylver-local.conf
   ```

2. After running `pacstrap` for the base system (`base linux linux-firmware grub`
   or `systemd-boot`), bind-mount `target/arch-pkg` into `/mnt/mnt/kylver-repo`
   and run `kylver-qemu-provision.sh` inside `arch-chroot /mnt`:

   ```bash
   arch-chroot /mnt /root/kylver-qemu-provision.sh \
     --repo-dir /mnt/kylver-repo \
     --user kylver \
     --password kylver \
     --autologin
   ```

---

## 3. Boot in QEMU & Run In-Guest Smoke Tests

### Graphical VirtIO-GPU (`virgl` / Venus Vulkan)

```bash
./packaging/arch/qemu/run-qemu.sh \
  --image kylver-test.qcow2 \
  --repo-dir target/arch-pkg \
  --gpu virgl
```

### Software Vulkan Fallback (`swrast` / Mesa `lavapipe`)

```bash
./packaging/arch/qemu/run-qemu.sh \
  --image kylver-test.qcow2 \
  --repo-dir target/arch-pkg \
  --gpu swrast
```

### Headless CI Mode (Serial Console + SSH Only)

```bash
./packaging/arch/qemu/run-qemu.sh \
  --image kylver-test.qcow2 \
  --repo-dir target/arch-pkg \
  --gpu headless \
  --serial-log /tmp/kylver-qemu-serial.log
```

### Run `smoke-test-guest.sh` Over SSH

```bash
scp -P 2222 packaging/arch/qemu/smoke-test-guest.sh kylver@127.0.0.1:/tmp/
ssh -p 2222 kylver@127.0.0.1 /tmp/smoke-test-guest.sh

# Enforce that a live Kylver session is active (kylverctl ping + shell + portal):
ssh -p 2222 kylver@127.0.0.1 /tmp/smoke-test-guest.sh --require-session
```

`smoke-test-guest.sh` validates:
- `pacman -Q kylver-de` and `pacman -Qk kylver-de` (zero missing files).
- All 9 binaries (`kylver`, `kylver-broker`, `kylver-plugin-preview`, `kylver-portal`, `kylver-recorder`,
  `kylver-shell`, `kylver-dock`, `kylver-settings`, `kylverctl`) in `/usr/bin`, on `$PATH`, and clean under `ldd`.
- `/etc/pam.d/kylver-lock`, Wayland session `.desktop`, portal descriptors,
  all 3 D-Bus service files (`[D-BUS Service]`), all 5 systemd user units
  (`systemd-analyze verify`), preset, NVIDIA profile, license, `emojis.json`,
  `input.toml`, `rules/kylver-settings.toml`, `>= 18` bundled Luau extensions,
  `>= 5` search providers, and `>= 17` sync targets.
- `kylver --version`, `kylverctl --help`, `kylverctl login-manager status --root <tmp>`,
  and (when active or `--require-session`) `kylverctl ping` + running `kylver-shell` and `kylver-portal`.

---

## 4. Rapid Inner Loop (Update Package Without Rebuilding Disk Image)

When the VM is booted with `--repo-dir target/arch-pkg`, updating `kylver-de`
after code changes requires zero disk-image rebuilds:

1. On the host, rebuild the package and refresh `kylver-local.db.tar.gz`:

   ```bash
   mise run pkg:arch:container -- --nocheck
   # (or `mise run pkg:arch -- --nocheck` on an Arch host)
   ```

2. Inside the running VM, mount the 9p share (once per boot) and upgrade:

   ```bash
   sudo mkdir -p /mnt/kylver-repo
   mountpoint -q /mnt/kylver-repo || \
     sudo mount -t 9p -o trans=virtio,version=9p2000.L,ro kylver-repo /mnt/kylver-repo

   # Use a temporary config inside sudo bash so process-substitution FDs are preserved:
   sudo bash -c 'pacman --config <(cat /etc/pacman.conf; printf "\n[kylver-local]\nSigLevel = Optional TrustAll\nServer = file:///mnt/kylver-repo\n") -Syu --noconfirm kylver-de'
   ```

3. Restart the session (or re-run `/tmp/smoke-test-guest.sh`).
