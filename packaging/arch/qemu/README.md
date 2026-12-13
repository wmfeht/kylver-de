# Arch Linux Package & QEMU VM Testing Guide (`kylver-de`)

End-to-end workflow for building the `kylver-de` Arch Linux package, indexing a
local `pacman` repository (`kylver-local.db.tar.gz`), provisioning an Arch
Linux QEMU QCOW2 image, and verifying the installation in a booted VM.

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
- All 5 binaries (`kylver`, `kylver-portal`, `kylver-shell`, `kylver-settings`,
  `kylverctl`) in `/usr/bin`, on `$PATH`, and clean under `ldd`.
- `/etc/pam.d/kylver-lock`, Wayland session `.desktop`, portal descriptors,
  all 3 D-Bus service files (`[D-BUS Service]`), all 4 systemd user units
  (`systemd-analyze verify`), `emojis.json`, `input.toml`, and `>= 22` bundled
  Luau extensions.
- `kylver --version`, `kylverctl --help`, and (when active or `--require-session`)
  `kylverctl ping` + running `kylver-shell` and `kylver-portal`.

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
