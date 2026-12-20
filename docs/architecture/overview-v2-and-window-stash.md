# Design Doc: Global Overview v2 (`Mod+O`), Window Stash (`Mod+S`), Fuzzy Filtering & Ghost App Launch

- **Status:** Proposed
- **Scope:** `kylver-core`, `kylver-luau`, `kylver-ssd`, `kylver-gpu`, `kylver-protocol`, `kylver-services`, `kylver-shell`, `kylver-compositor`, `kylverctl`, `protocols/kylver-shell-v1.xml`, `workflows/keybinds/keybinds.luau`, `layouts/scroll/layout.luau`
- **Related:** [Overview Filtering & Vertical Workspace Slide Animation](./overview-filtering-and-workspace-slide.md), [ADR-001: Shell Boundary & In-Compositor SSD](./adr-001-shell-boundary-and-protocol.md), [Workspace Architecture](./workspace.md), [Multi-Monitor Identity & Topology](./multi-monitor-identity-and-topology.md)

---

## 1. Summary & Goals

This document specifies a comprehensive redesign of `kylver-de`'s `Mod+O` overview workflow paired with a new `Mod+S` window stashing capability:

1. **Hidden Window Stash (`Mod+S`) with Hybrid Suspend:** Stash any window out of normal workspace circulation into a non-navigable hidden stash (accessible only via `Mod+O`). Stashed windows always receive Wayland `xdg_toplevel::State::Suspended` and, when isolated in a dedicated `systemd --user` app scope (`app-*.scope`), also receive atomic OS-level freezing via `systemd`'s `FreezeUnit`/`ThawUnit` D-Bus API (resolved via race-free `pidfd`, with **no raw `SIGSTOP` fallback**)—automatically exempting windows actively playing media, streaming/capturing audio or video (matched via kernel-verified PipeWire `pipewire.sec.pid`), owning D-Bus MPRIS2/SNI tray/portal services, inhibiting idle, undergoing screen capture, sharing a scope across multiple windows, or listed in `never_suspend` / `never_freeze`.
2. **Global All-Workspaces Wrapping Overview Grid (`Mod+O`):** Replace the single-workspace horizontal overview strip with a unified, vertically scrollable, multi-monitor overview showing all occupied workspaces (`1..N`, plus the current workspace if empty) segmented by crisp labeled divider rules, with the **Stash** section pinned at the bottom. On open, the **current workspace is vertically centered** in the viewport, and moving/swapping up or down smoothly glides the overview camera vertically to keep the active section/row centered. Every window preview fits inside a uniform square cell (preserving aspect ratio, vertically centered) and wraps across rows as needed. `Mod+O` always opens even with `0` open windows so the user can inspect Stash or immediately type to launch an app.
3. **Cross-Workspace Fuzzy Filtering in a Single Centered Row:** Typing in `Mod+O` runs fuzzy subsequence + prefix/token matching across **all** windows (all workspaces + Stash) and transitions cleanly into a **single vertically centered horizontal row** (hiding workspace dividers while searching), sorting matches left-to-right by score with the top match leftmost and auto-selected (and showing a compact workspace/stash tag on each card's label). Clearing the filter springs cards back into their full multi-workspace vertical layout.
4. **Actionable Confirm (`Enter`), Pull (`Shift+Enter`) & Close (`Mod+W`) with Pull Promotion:**
   - **`Enter` on a normal window:** Switch to that window's monitor + workspace and focus it **without rearranging its slot in `dwindle` or `master`** (for `floating` or floating windows, raising to top on focus; for `scroll`, scrolling the viewport to reveal it and focusing).
   - **`Shift+Enter` on a normal window:** Pull the window into the **current (origin) workspace** on the focused monitor and promote it to primary slot `0` in `dwindle`/`master` (shifting the previous primary to slot `1`), raise to top if floating, or insert as a new column next to focus and scroll into view in `scroll`.
   - **`Enter` (or `Shift+Enter`) on a stashed window:** Unstash, resume (`SIGCONT` / unfreeze + clear `Suspended`), and pull it into the current workspace as primary slot `0` / top / focused (identical to `Shift+Enter`).
   - **`Mod+W` (or `Delete` when filter empty / middle-click) in overview:** Attempt to close the selected window (`xdg_toplevel::close`, resuming first if frozen in Stash) while remaining in overview so the user can prune windows effortlessly.
5. **Ghost Launcher Window Cards:** When typing a filter query yields no strong open-window match (zero matches or only weak scattered-character matches) while one or more Start Menu applications match strongly, render up to `4` **"ghost" window cards** at the front of the centered filter row showing each app's icon in the same square preview footprint; pressing `Enter` launches the selected app directly into the current workspace.

### Locked UX & Architecture Decisions

| Topic | Decision |
|---|---|
| **Stash suspend mechanism** | **Hybrid (`WaylandSuspended` + `systemd` `FreezeUnit`/`ThawUnit` only):** Always set Wayland `xdg_toplevel::State::Suspended`; additionally freeze isolated `systemd --user` per-app scopes (`app-*.scope`) via `FreezeUnit`/`ThawUnit` D-Bus using race-free `pidfd` (`SO_PEERPIDFD` / `pidfd_open`), with **no raw `SIGSTOP` fallback** (eliminating terminal job-control `SIGTTOU` breakage, PID reuse races, and bypassing systemd). Non-scoped apps, terminals (`never_freeze`), tray/MPRIS/portal D-Bus servers, and clipboard owners stay cleanly on `WaylandSuspended`. |
| **Filtered view arrangement** | **Single centered horizontal row:** While typing a filter, hide workspace dividers and arrange matched items in a single vertically centered horizontal row sorted left-to-right by fuzzy score (best match leftmost & selected, with a compact workspace/stash tag on each card's label). Clearing the filter springs back to the multi-workspace vertical grid. |
| **Unfiltered workspace visibility & order** | **Occupied + Current, `1..N` + Stash:** Show workspaces with windows plus the current workspace (even if empty) in ascending `1..N` order; show `STASH` at the bottom only when non-empty. `Mod+O` always opens even when `0` windows exist across all workspaces. |
| **Ghost launcher cards** | **Top few apps (up to 4) on weak/no window match:** Trigger when no open window meets the good-match threshold; place up to 4 ghost app cards at the front of the centered filter row (ghost `0` selected) with any weak window matches to their right. |
| **Primary promotion & floating state** | **Focus in place on `Enter`; insert at slot `0` on `Shift+Enter` / Stash pull:** `Enter` on a normal window switches to its monitor + workspace and focuses it without rearranging `dwindle`/`master` slots (still raising floating windows and scrolling `scroll` to it). `Shift+Enter` or unstashing via `Enter` pulls the window into `origin_workspace` and inserts it at slot `0` in `dwindle`/`master` (shifting previous primary to slot `1`), keeps floating windows floating & raised to top, or inserts a new column next to focus in `scroll`. |
| **`Mod+O` toggle while active** | **Cancel back to origin:** Pressing `Mod+O` while already in overview cancels back to `origin_output`/`origin_workspace`/`origin_window` without rearranging `dwindle`/`master` slot `0`. |
| **`Mod+S` & `Mod+W` in overview** | **`Mod+S`** toggles stash on the selected window card; **`Mod+W`** (plus `Delete` / middle-click) attempts to close the selected window (resuming first if frozen) while staying in overview. Keep-active exemptions combine automatic media/PipeWire/inhibitor/capture/multi-PID detection with a user-configurable `app_id` allowlist. |
| **Vertical camera centering** | **Vertically center active workspace:** On open (unfiltered), the current workspace's section is centered vertically in the viewport (with earlier workspaces above and later workspaces + Stash below). Moving/swapping up or down glides the vertical camera to keep the focused section/row centered. |
| **Multi-monitor scope (`#292`)** | **Global, grouped by workspace `n` (not by monitor):** `Mod+O` groups windows into `WORKSPACE 1`, `WORKSPACE 2`, …, `STASH` across all independent outputs. Within each `WORKSPACE k` group, windows on the **current (focused) monitor appear at the top/front**, followed by windows on other monitors (deterministic output order) with per-card monitor badges (`WS k · <output>`) when `outputs.len() > 1`. `Enter` focuses that monitor and switches it to workspace `k` (or switches all monitors to `k` in Linked mode); `Shift+Enter` pulls into the focused monitor's active workspace. |

### Non-Goals

- Making the Stash directly focusable as a regular workspace (`Mod+1..9`, `Mod+PageUp/PageDown`, or touchpad workspace swipes must never land on Stash).
- Collapsible/expandable workspace sections in overview (dividers carry only the uppercase section label and hairline rule—no collapse chevron).
- Replacing `Mod+Space` (the full Rune Start Menu remains responsible for recent files, calculator, command runner, system actions, and browsing all categories).
- Allowing Luau layout plugins to override the global overview grid geometry (`compute_overview` is superseded by the native uniform-square grid; `overview_order` remains supported per workspace).

### Architectural Invariants Preserved

1. **Zero Wayland Client Reflow During Overview:** Opening, typing/filtering, scrolling, navigating, or cancelling `Mod+O` never emits `xdg_toplevel::configure` size changes. All uniform-square preview sizing runs strictly via `WindowPose::scale` and translation in `wgpu`. Size configures only fire *after* closing overview when a window is actually pulled into a new workspace or promoted in a tiling layout.
2. **Pure, Time-Independent `CompositorState`:** All stash membership, fuzzy matching, section ordering, ghost-card selection, and grid coordinate math live in pure Rust inside `kylver-core` (`(State, Action) -> (DesiredState, Effects[])`). Smooth scroll physics and card transitions live exclusively in `SpringReconciler`.
3. **Zero-Frame-Lag In-Compositor Overview Chrome (ADR-001):** Section headers, filter HUD, window labels, and ghost card frames render in-compositor via `kylver-ssd` (`rune::Runtime` + shared CPU `rune::text::Atlas`) and `kylver-gpu::DecorationRenderHost`.
4. **Strict `unsafe_code = "deny"`:** Process signaling uses safe `rustix::process::kill_process`; zero new `unsafe` code is introduced anywhere in the workspace.
5. **No Permanently Frozen Processes:** Every code path that destroys, closes, unstashes, or tears down a stashed window—including compositor shutdown and panic/drop guards—guarantees `SIGCONT` delivery before releasing the process handle.

---

## 2. Feature 1: Window Stash (`Mod+S`) & Hybrid Suspend Lifecycle

### 2.1 State Model (`kylver-core`)

Rather than overloading `workspace: u32` with a magic `0` sentinel (which could subtly violate `workspace >= 1` assumptions across workspace navigation, output ownership, and bar summaries), stashing is modeled explicitly on `WindowState`:

```rust
/// Effective suspension state tracked by the host compositor for a stashed window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StashSuspendState {
    /// Normal visible or off-workspace window (not stashed).
    #[default]
    Active,
    /// Stashed, kept active because an exemption matched (media, stream, inhibitor, allowlist).
    StashedExempt,
    /// Stashed with Wayland `xdg_toplevel::State::Suspended` only (e.g. multi-window PID or
    /// `stash_enable_sigstop = false`).
    WaylandSuspended,
    /// Stashed with both Wayland `xdg_toplevel::State::Suspended` and OS `SIGSTOP`.
    ProcessFrozen,
}
```

Extensions on `WindowState` (`crates/kylver-core/src/lib.rs`):

- `pub stashed: bool` — `true` while the window resides in the hidden Stash.
- `pub stash_origin_workspace: Option<u32>` — remembers the workspace the window came from (informational / useful for diagnostics; unstashing always pulls into the *current* active workspace per Requirement #6).
- `pub configured_suspended: bool` — tracks whether the last `xdg_toplevel::configure` advertised `xdg_toplevel::State::Suspended`.
- `pub stash_suspend_state: StashSuspendState` — pure mirror updated by host feedback (`Action::WindowSuspendStateChanged`) so overview UI badges and `kylverctl` snapshots reflect real suspend status.

Extensions on `CompositorState`:

- `stash_order: Vec<WindowId>` — ordered list of stashed windows (most-recently stashed at the end, or front—see below; default: **insertion order** so stashed cards remain stable, with newest appended at the end).
- Every regular workspace query (`workspace_window_order(ws)`, `active_workspace_window_order()`, `windows_back_to_front()`, `WorkspaceSummary` counts, `apply_layout` for normal workspaces, normal-mode `focus_next`/`focus_direction`) **strictly filters out `win.stashed == true`**.
- `CompositorState::stashed_window_order(&self) -> Vec<WindowId>` returns live stashed window IDs in `stash_order`.

### 2.2 Stash & Unstash Actions (`Mod+S`)

Add to `Action` (`crates/kylver-core/src/lib.rs`) and `workflows/keybinds/keybinds.luau` (`kylver.chord("window_stash_toggle", "Mod+S")`):

- `Action::StashFocused` — stashes the currently focused window (outside overview).
- `Action::StashWindow(WindowId)` — stashes a specific window (e.g., from overview or IPC).
- `Action::UnstashWindow { id: WindowId, target_workspace: u32 }` — unstashes `id`, assigns it to `target_workspace`, promotes it to primary/top/focused, and requests resume.
- `Action::ToggleStashSelectedInOverview` — dispatched when `Mod+S` is pressed while overview is active:
  - If the selected overview item is a normal window -> stashes it (card smoothly animates into the `STASH` section; overview remains open; selection moves to the next adjacent card or stays on the window depending on filter).
  - If the selected overview item is a stashed window -> unstashes it into `origin_workspace` (card moves into `origin_workspace`'s section while staying in overview, or—if user expects immediate return—stays in overview so `Mod+S` is cleanly symmetric with stashing, while `Enter` pulls & exits overview).
  - If the selected item is a ghost app card -> no-op.

**Outside-overview `Mod+S` behavior (`StashFocused`):**

1. If no window is focused, no-op.
2. Clear `fullscreen = false` (if stashing a fullscreen window so the workspace returns cleanly to normal layout and bar visibility).
3. Set `win.stashed = true`, `win.stash_origin_workspace = Some(win.workspace)`, `win.activated = false`, append `win.id` to `stash_order`, and remove `win.id` from `order`.
4. Emit `LayoutEvent::WindowRemoved { id }` to the origin workspace's `LayoutEngine` (Luau reducer) so stateful layouts (`layouts/scroll/layout.luau`, `layouts/floating/layout.luau`) cleanly drop the stashed ID from their column lists and MRU `z_order` stacks.
5. Transfer focus to the next eligible window on the active workspace (or `None` if empty).
6. Emit:
   - `Effect::ConfigureWindow { id, ..., activated: false, suspended: true }` (when not exempt; see §2.3).
   - `Effect::EvaluateWindowStashSuspend { id }` — tells `kylver-compositor` to evaluate keep-active criteria and apply Wayland `Suspended` + optional OS freeze.
7. Re-run `apply_layout` on the active workspace so remaining tiled windows smoothly reflow via spring animation.

**Unstash behavior (`UnstashWindow`):**

1. Remove `id` from `stash_order`, set `win.stashed = false`, `win.stash_origin_workspace = None`, `win.workspace = target_workspace`.
2. Insert `id` into `order` at the primary position for `target_workspace` (see §5.2 for per-layout promotion rules) and emit `LayoutEvent::WindowAdded` to `target_workspace`'s `LayoutEngine`.
3. Emit `Effect::ResumeStashedWindow { id }` **immediately** (thaws cgroup / sends `SIGCONT` synchronously if frozen, clears `xdg_toplevel::State::Suspended`, restores frame callbacks).
4. Focus `id` and re-run `apply_layout` on `target_workspace`.

### 2.3 Hybrid Suspend Policy & Keep-Active Criteria

```mermaid
flowchart TD
    Stash["Window enters Stash\n(Mod+S)"] --> CheckExempt{"Any Keep-Active\nExemption Matched?"}
    CheckExempt -- "Yes\n(media / PipeWire sec.pid / idle inhibitor /\ncapture / never_suspend)" --> Exempt["State: StashedExempt\nNo Suspended state, no OS freeze\n(hidden from workspace, stays alive)"]
    CheckExempt -- "No" --> WaylandSusp["Set xdg_toplevel::State::Suspended\n(if xdg-shell >= v6)\n+ throttle wl_surface frame callbacks"]
    WaylandSusp --> CheckFreeze{"Safe for systemd FreezeUnit?\n1. Native Wayland pidfd -> isolated app-*.scope unit\n2. Only 1 live managed window in that unit\n3. Not in stash.never_freeze (terminals, etc.) & no active child jobs\n4. Not D-Bus MPRIS / SNI tray / portal owner\n5. Not clipboard / primary-selection owner\n6. Explicit-sync acquire signaled (or thumbnail copied)"}
    CheckFreeze -- "No" --> WlOnly["State: WaylandSuspended\n(cooperative client throttle)"]
    CheckFreeze -- "Yes" --> Grace["Brief grace delay (250 ms)\nso client receives & ACKs\nxdg_toplevel::State::Suspended"]
    Grace --> ReCheck{"Still stashed, still safe,\n& explicit sync signaled?"}
    ReCheck -- "Yes" --> Freeze["Verify synced GPU preview / snapshot\nsystemd --user FreezeUnit(unit_name)\nState: ProcessFrozen"]
    ReCheck -- "No" --> WlOnly
```

#### Why `systemd --user` `FreezeUnit`/`ThawUnit` Only (Zero Raw `SIGSTOP` Fallback)?

Dropping raw `SIGSTOP` completely in favor of `systemd --user`'s `org.freedesktop.systemd1.Manager.{FreezeUnit,ThawUnit}` D-Bus API on isolated `app-*.scope` units eliminates four classic Linux footguns at once:
1. **No Job-Control Breakage:** Sending `SIGSTOP` to an app launched from a terminal notifies the parent shell (`Stopped`), drops the user back to a prompt, and leaves the resumed app backgrounded where terminal writes trigger `SIGTTOU`. Cgroup freezing via `FreezeUnit` is completely transparent to parent shells.
2. **No Bypassing `systemd`:** Writing `cgroup.freeze` directly leaves `systemd --user` out of sync with the unit's `FreezerState`. `FreezeUnit`/`ThawUnit` updates systemd's state machine cleanly and thaws cleanly on unit/session teardown.
3. **No PID-Reuse Race (`pidfd`):** Resolving the client via `SO_PEERPIDFD` (Linux 6.5+, via `rustix`) or `pidfd_open` + `GetUnitByPIDFD` guarantees a recycled PID from an exited launcher wrapper can never freeze an unrelated process.
4. **Atomic Multi-Process Freezing:** Freezes an app's entire scope tree (Electron/Chromium/Flatpak workers) atomically; apps that don't live in an isolated per-app scope cleanly stay at `WaylandSuspended` (zero risk).

#### Why the 250 ms Grace Delay Before `FreezeUnit`?

Delivering `xdg_toplevel::State::Suspended` first and waiting ~250 ms (or until the client ACKs the configure serial) before calling `FreezeUnit` ensures:
- Well-behaved toolkits (GTK4, Qt6, Chromium, Electron, SDL, Rune) cleanly pause GPU render loops and flush pending Wayland protocol messages before freezing.
- The compositor finishes importing the client's final committed buffer and verifies explicit-sync readiness before freezing.

#### Keep-Active Exemption Criteria (`StashedExempt`)

A stashed window is **exempt from suspension** (stays `StashedExempt`, receiving neither `Suspended` nor `FreezeUnit`) if **any** of the following hold:

| # | Criterion | Detection Source | Matching Strategy |
|---|---|---|---|
| 1 | **Active PipeWire Audio/Video Playback or Capture** | `kylver-services::pipewire` (in `kylver-shell`) pushed via `kylver_shell_v1.activity_snapshot` | Resolve each `running` `Stream/{Output,Input}/{Audio,Video}` node's `client.id` to its `PipeWire:Interface:Client` object's kernel-verified **`pipewire.sec.pid`** (never trusting client-supplied `application.process.id`!), matching against the client's PID/scope with secondary fallback on normalized `application.name` against `app_id`. |
| 2 | **Active MPRIS2 Media Playback** | `kylver-services::media` (in `kylver-shell`) pushed via `kylver_shell_v1.activity_snapshot` | Any player with `PlaybackStatus::Playing`, matched via D-Bus `GetConnectionUnixProcessID` (PID) or `DesktopEntry` against `app_id`. |
| 3 | **Active Wayland Idle Inhibitor** | Native in `kylver-compositor/src/idle.rs` (`zwp_idle_inhibitor_v1`) | Surface (or any subsurface/window owned by the same Wayland client) holds an active idle inhibitor (e.g., video conferencing, presentations, downloads/renders opting into keep-awake). |
| 4 | **Active Screen Capture / Recording** | Native in `kylver-compositor/src/capture.rs` & `image_copy_capture.rs` | Any active `ext-image-copy-capture-v1` toplevel session targeting this window, or an active screen recording capturing it. |
| 5 | **User `never_suspend` Allowlist** | Config `stash.never_suspend = [ ... ]` (`app_id` exact or glob patterns, e.g. `"obs"`, `"discord"`, `"*.zoom.*"`) | Case-insensitive match against `win.app_id`. |

#### Additional `FreezeUnit` Safety Guards (Falls Back to `WaylandSuspended`)

Even when a window is **not** exempt above, `systemd --user` `FreezeUnit` is only called if **all** of these safety invariants pass—otherwise the window remains cleanly in `WaylandSuspended`:

1. **Native Wayland `pidfd` Only — NEVER Freeze XWayland via `_NET_WM_PID`:**
   - Resolve the client's host PID/unit using native Wayland socket credentials (`SO_PEERPIDFD` via `rustix`, or `pidfd_open` + `GetUnitByPIDFD` / `GetUnitByPID` verified against the live client fd) so stale/recycled PIDs and container-local XWayland `_NET_WM_PID` values (Flatpak, `bwrap`, Steam Pressure Vessel) can never target the wrong process.
   - XWayland windows never receive OS-level freezing (only cooperative throttling).
2. **Dedicated Isolated `app-*.scope` Unit with Single-Window Ownership:**
   - Only units matching a dedicated per-app user scope (e.g., `app-*.scope` or `app-*.service` created for that app—never `session-*.scope`, `kylver.service`, `kylver-shell.service`, or shared desktop scopes) are eligible for `FreezeUnit`.
   - Count all live managed windows belonging to that unit; if `count > 1` (e.g., two Firefox or VS Code windows in the same scope), **do not freeze**—only apply `xdg_toplevel::State::Suspended` to the stashed toplevel.
3. **D-Bus Service Owner Protection (Preventing 25 s Shell & Portal Hangs):**
   - **Never freeze any client registered as an MPRIS2 player (even when `Paused` or `Stopped`!), a StatusNotifierItem (`tray`) icon owner, or an active XDG Desktop Portal client.** Freezing a D-Bus server causes `kylver-shell`'s own media/tray widgets (and portal callers) to block until D-Bus's ~25-second default timeout! `kylver-shell` includes all live MPRIS player PIDs and SNI tray owner PIDs in `activity_snapshot.dbus_service_pids` so those clients automatically cap at `WaylandSuspended`.
4. **`never_freeze` Default Allowlist (Terminals, Shared Locks, Databases, Sync Daemons):**
   - Separate from `stash.never_suspend`, config `stash.never_freeze` defaults to common terminal emulators (`foot`, `footclient`, `alacritty`, `kitty`, `com.mitchellh.ghostty`, `org.wezfurlong.wezterm`, `org.kde.konsole`, `org.gnome.Terminal`, `xterm`, `rio`, `st`) so stashed terminals still get `WaylandSuspended` (throttling rendering) without freezing running builds, SSH sessions, or background agents.
   - Users can also add apps that hold shared SQLite/`flock` locks or long-lived remote transactions to `stash.never_freeze` (or disable OS freezing globally with `stash.enable_freeze = false` while keeping `WaylandSuspended`).
   - Additionally, skip `FreezeUnit` if the scope shows active non-idle child CPU usage or active foreground PTY jobs.
5. **Clipboard / Primary Selection Owner Protection & Socket Backpressure Thaw:**
   - **Never freeze the active clipboard or primary-selection owner:** If a client owns the current `wl_data_source` or `zwp_primary_selection_source_v1`, keep it in `WaylandSuspended` so pasting into another app never deadlocks waiting on a frozen pipe. When clipboard ownership transfers elsewhere, the window becomes freeze-eligible; if a frozen client is ever requested for data transfer, call `ThawUnit` immediately first.
   - **Wayland send-buffer backpressure protection:** If flushing outbound Wayland events (output hotplugs, keymaps, clipboard offers) to a `ProcessFrozen` client hits sustained `EAGAIN` backpressure, proactively call `ThawUnit` (downgrading to `WaylandSuspended` so it drains its socket) instead of letting `wayland-server` disconnect and kill the app.
6. **Explicit-Sync Verification (`linux-drm-syncobj-v1`) Before Freezing:**
   - Before calling `FreezeUnit`, verify that the window's last committed buffer either has no pending explicit-sync acquire timeline point or its `linux-drm-syncobj-v1` acquire point is **already signaled**—or perform a one-shot GPU blit into a compositor-owned `wgpu::Texture` thumbnail so sampling the preview in `Mod+O` can never stall the Vulkan queue waiting on a frozen client thread.
7. **Live Re-Evaluation & Guaranteed `ThawUnit` Cleanup:**
   - When `kylver_shell_v1.activity_snapshot` updates (PipeWire `pipewire.sec.pid`, MPRIS/tray PIDs), or clipboard ownership changes, re-evaluate stashed windows dynamically (newly active -> `ThawUnit` + `StashedExempt`; newly idle -> `WaylandSuspended` -> grace -> `FreezeUnit`).
   - **Shell restart fail-safe for `sync_activity_snapshot`:** If `kylver-shell` disconnects or restarts, mark the activity snapshot as stale/unknown and **hold all new `FreezeUnit` transitions** (capping newly stashed windows at `WaylandSuspended`) until a fresh `sync_activity_snapshot` arrives—never treat a missing/disconnected shell snapshot as "no media/tray/audio active".
   - If a unit that is `ProcessFrozen` maps a second window or receives an activation/urgent request (`xdg_activation_v1`), immediately call `ThawUnit` and downgrade/resume.
   - Before sending `xdg_toplevel::close` (e.g., middle-click or `Mod+W` on a stashed card in overview), always call `ThawUnit` first so the client can process the close gracefully.
   - **Close-triggered "Save changes?" modal rescue:** If a stashed or off-workspace window responds to `xdg_toplevel::close` while overview is open by mapping a transient child (`xdg_toplevel::set_parent`) or firing `xdg_activation_v1` instead of closing, automatically unstash the parent (if stashed), exit overview directly onto that workspace/monitor, and focus the modal dialog so it is never stranded behind overview or hidden in Stash.
   - `StashSuspendManager` maintains a `HashSet<String>` of all currently frozen systemd unit names and implements `Drop` to issue synchronous `ThawUnit` for every tracked unit on compositor exit, reload, or unexpected unwind.
   - Skip Wayland `xdg_wm_base::ping` hung-client checks for `ProcessFrozen` windows so frozen windows are never falsely flagged as unresponsive.

### 2.4 Preview Preservation for Stashed & Off-Workspace Windows

In `kylver-compositor`, a window's last committed GPU texture (imported DMA-BUF or SHM `wgpu::Texture` in the surface cache—or a one-shot compositor-owned snapshot copy taken prior to OS freeze when explicit-sync acquire points are involved) must remain retained while the window is off-workspace or stashed—do **not** evict cached surface textures simply because a window moved off the active workspace or stopped committing frames while `ProcessFrozen`. When `Mod+O` opens:
- Unfrozen off-workspace and `StashedExempt` windows render live.
- `WaylandSuspended` and `ProcessFrozen` windows render their crisp last-committed GPU texture (or compositor-owned snapshot) immediately with zero wake-up flicker, zero Vulkan sync stalls, and zero CPU cost!
- When a window is destroyed (`WindowRemoved`), its cached texture/snapshot is evicted immediately as today.

---

## 3. Feature 2: Global Multi-Workspace Overview Grid (`Mod+O`)

### 3.1 Section Structure & Visual Anatomy

Opening `Mod+O` enters a full-screen dimmed overview stage on the focused monitor displaying **all workspaces across all independent monitors**, vertically stacked into sections grouped by **workspace number (`WORKSPACE 1`, `WORKSPACE 2`, …, `STASH`)** — not grouped by monitor. Under per-monitor workspaces ([`#292`](https://github.com/wmfeht/kylver-de/issues/292)), windows sharing workspace index `k` across multiple monitors appear in the same `WORKSPACE k` group with the **current (focused) monitor's windows ordered at the top/front**, followed by other monitors' windows (in deterministic output order):

```text
┌────────────────────────────────────────────────────────────────────────────┐
│  [🔍 filter query...                                         3 / 12]       │  ← Filter HUD (shown when query non-empty)
│                                                                            │
│  WORKSPACE 1  (ACTIVE) ─────────────────────────────────────────────────── │  ← Section divider grouped by workspace n
│  ┌──────────────┐   ┌──────────────┐   ┌──────────────┐   ┌──────────────┐ │
│  │  ┌────────┐  │   │              │   │  ┌────────┐  │   │   ┌──────┐   │ │  ← Uniform square preview slots
│  │  │  16:9  │  │   │    1:1       │   │  │  16:9  │  │   │   │ 9:16 │   │ │    (focused monitor first,
│  │  └────────┘  │   │              │   │  └────────┘  │   │   └──────┘   │ │     then other monitors)
│  └──────────────┘   └──────────────┘   └──────────────┘   └──────────────┘ │
│  Firefox · DP-1     Foot · DP-1        Code · DP-1        Notes · DP-2     │  ← Per-card monitor badge when >1 output
│  ┌──────────────┐   ┌──────────────┐                                       │
│  │  ┌────────┐  │   │  ┌────────┐  │                                       │  ← Wrapped row 2 for WS 1
│  │  │  16:9  │  │   │  │  16:9  │  │                                       │
│  │  └────────┘  │   │  └────────┘  │                                       │
│  └──────────────┘   └──────────────┘                                       │
│  Slack · DP-2       Spotify · DP-2                                         │
│                                                                            │
│  WORKSPACE 2 ───────────────────────────────────────────────────────────── │
│  ┌──────────────┐   ┌──────────────┐                                       │
│  │  ┌────────┐  │   │  ┌────────┐  │                                       │
│  │  │  16:9  │  │   │  │  16:9  │  │                                       │
│  │  └────────┘  │   │  └────────┘  │                                       │
│  └──────────────┘   └──────────────┘                                       │
│  Blender · DP-1     GIMP · DP-2                                            │
│                                                                            │
│  STASH ─────────────────────────────────────────────────────────────────── │  ← Always last (hidden when empty)
│  ┌──────────────┐                                                          │
│  │  ┌────────┐  │                                                          │
│  │  │  16:9  │  │  [❄ Frozen]                                             │
│  │  └────────┘  │                                                          │
│  └──────────────┘                                                          │
│   [icon] Discord                                                           │
└────────────────────────────────────────────────────────────────────────────┘
```

#### Section Header Styling (Matching Reference Aesthetic)

Each section divider (shown in unfiltered browse mode) mirrors the reference aesthetic (`PINNED ──────────` without any collapse/uncollapse chevron):
- **Left:** Uppercase tracked label (`11px`, weight `600`, letter-spacing `+0.08em`, `look.text_muted`, or `look.text_accent` for the active workspace):
  - `WORKSPACE 1`, `WORKSPACE 2`, ..., `STASH`.
  - Active workspace suffix (focused monitor's active index): subtle muted dot/pill `ACTIVE` (or accent tint on the label).
  - Multi-monitor (`outputs.len() > 1`): keep section headers grouped by workspace number and show the per-card monitor badge (`WS k · <output>`) on each card's label pill.
- **Right:** A `1px` horizontal hairline divider (`look.border_subtle.alpha(0.55)`) stretching cleanly from `12px` after the label to the right edge of the grid container.
- **No collapse/uncollapse button or chevron.**

#### Unfiltered Workspace Inclusion & Ordering (Including Empty Desktop)

1. **`Mod+O` always opens even when `0` windows exist** across all workspaces and Stash—removing the legacy empty-overview early return / auto-close guard—so the user can always view Stash or start typing to launch a ghost app card.
2. Collect all 1-based workspace IDs that currently contain at least one non-stashed window on any independent monitor, **plus** the focused monitor's active workspace (`origin_workspace`) even if it currently has `0` windows.
3. Sort workspace sections in **ascending numeric order** (`1, 2, 3, ...`).
4. If `origin_workspace` is empty and no filter is active, render its section header (`WORKSPACE N · ACTIVE`) followed by a subtle compact inline empty-state strip (`"Empty workspace — type to search windows or launch an app"`).
5. Append the `STASH` section at the very bottom **iff** `!stash_order.is_empty()`.
6. Within each `WORKSPACE k` section, place windows from the **current (focused) monitor at the top/front**, followed by windows from other independent monitors in deterministic output order. Within each `(output, k)` slice, order windows using `LayoutEngine::overview_order(ws, &input)` with fallback to that output's workspace window order. Confirming (`Enter`) a window on another monitor focuses that monitor and switches it to workspace `k` (or switches all monitors to `k` in Linked mode).

### 3.2 Uniform Square Preview Cells & Wrapping Grid Geometry

All geometry is computed purely in `crates/kylver-core/src/overview.rs` (`compute_global_overview_layout`):

- **Container Bounds:**
  - `avail_w = (output_w - 2.0 * OVERVIEW_SIDE_MARGIN).clamp(320.0, OVERVIEW_MAX_CONTAINER_WIDTH)` (e.g., `OVERVIEW_SIDE_MARGIN = 56.0`, `OVERVIEW_MAX_CONTAINER_WIDTH = 1680.0`, horizontally centered on the output).
  - `avail_top = top_inset + top_hud_inset + OVERVIEW_TOP_MARGIN` (`top_hud_inset = 56.0` when filter bar is visible, `0.0` otherwise).
  - `avail_h = output_h - OVERVIEW_BOTTOM_MARGIN - avail_top`.
- **Uniform Square Cell Size & Column Count:**
  - Target cell side `target_cell = DEFAULT_OVERVIEW_CELL_SIZE` (default `260.0` logical px, configurable within `160.0..=400.0`).
  - `cols = ((avail_w + cell_gap_x) / (target_cell + cell_gap_x)).floor().max(1.0) as usize`.
  - Compute actual `cell_size = ((avail_w - (cols - 1) * cell_gap_x) / cols).min(MAX_OVERVIEW_CELL_SIZE)` so every row fills the grid width crisply (e.g., 4–5 columns on 1920×1080, 6 columns on 2560×1440).
  - Every card slot—whether a wide 21:9 browser, tall 9:16 terminal, small floating dialog, or ghost launcher card—occupies an identical `cell_size × cell_size` square (`cell_rect`), with its label pill (`cell_size × label_height`) placed cleanly at `y = cell_rect.bottom() + label_gap`.
- **Aspect-Ratio-Preserving Zero-Reflow Fit Inside the Square:**
  - Given a window's preserved logical dimensions `(w, h)`:
    - Inner padding inside the square slot: `inner = cell_size - 2.0 * CELL_INNER_PAD` (e.g. `CELL_INNER_PAD = 10.0`).
    - `base_scale = (inner / w).min(inner / h).min(1.0)`.
    - If selected, apply subtle scale lift: `scale = (base_scale * OVERVIEW_SELECTED_SCALE_BOOST).min((cell_size - 4.0) / w.max(h)).min(1.0)` (keeping it cleanly within the square slot without clipping neighbors).
    - `vis_w = w * scale`, `vis_h = h * scale`.
    - **Center vertically & horizontally inside `cell_rect`:**
      - `vis_x = cell_rect.x + (cell_size - vis_w) * 0.5`
      - `vis_y = cell_rect.y + (cell_size - vis_h) * 0.5`
    - Solve center-anchored `WindowPose` (`anchor = (0.5, 0.5)`) preserving exact `(w, h)` so **zero `xdg_toplevel::configure` size changes are ever emitted**:
      - `rect.x = vis_x - (w - vis_w) * 0.5`
      - `rect.y = vis_y - (h - vis_h) * 0.5`
- **Preview outlines:**
  - Selection and hover outlines follow the fitted window. Only ghost launcher cards draw a square backdrop.
- **Wrapping Rows & Vertical Centering Camera (`camera_y`):**
  - Within each section of `M` items, rows are laid out left-to-right with `cols` items per row (`row = idx / cols`, `col = idx % cols`), wrapping naturally onto as many rows as needed.
  - Sections stack vertically with `SECTION_HEADER_HEIGHT` (`28px`), `SECTION_HEADER_GAP` (`12px`), `ROW_GAP` (`20px`), and `SECTION_GAP` (`28px`).
  - **Vertically Centering the Active Workspace & Focused Row:**
    - Let `viewport_mid_y = avail_top + avail_h * 0.5`.
    - **On initial open (unfiltered):** Compute `camera_y` so the **current (`origin_workspace`) section** is centered vertically in the viewport:
      - If the current workspace section's full height (header + rows) fits within `avail_h`, center the entire section vertically (`section_mid_y - camera_y == viewport_mid_y`)—meaning earlier workspaces (`1..origin-1`) sit above it and later workspaces (`origin+1..N` + `STASH`) sit below it.
      - If the current workspace section itself is taller than `avail_h` (many wrapped rows), center the **row containing the selected window** vertically in the viewport (`row_mid_y - camera_y == viewport_mid_y`).
    - **Overscroll Padding for True Centering:** Unlike a hard `[0, content_h - avail_h]` clamp (which would pin Workspace 1 to the top edge and Stash to the bottom edge), allow symmetric virtual vertical padding around the first and last sections so **any** focused workspace/row—including Workspace 1 and Stash—can glide cleanly to the vertical center of the viewport!
    - **Tracking `Up` / `Down` Navigation & Workspace Swaps (Unfiltered):**
      - Whenever keyboard navigation moves `Up` or `Down` across rows or workspace sections (or when a workspace-step chord like `Mod+PageUp`/`Mod+PageDown` jumps up/down a section), clear `manual_scroll = false` and set `camera_y` to vertically center the newly focused section (if it fits in `avail_h`) or its newly focused row (if taller than `avail_h`).
      - `SpringReconciler::overview_scroll_y` animates `camera_y` smoothly with `overview_omega`, so swapping/moving up and down glides the entire multi-workspace view smoothly up and down like a vertical ribbon!
    - **Manual Mouse/Touchpad Vertical Scroll:**
      - Mouse wheel / vertical touchpad scroll sets `manual_scroll = true` and translates `camera_y` directly within `[min_center_camera_y, max_center_camera_y]` (clamped between centering the first section and centering the last section so the user can never scroll everything off-screen).
      - While a filter query is active (single centered horizontal row; see §4.2), mouse wheel / horizontal swipe pans the filtered row horizontally (`camera_x`) when matches overflow `avail_w`.

### 3.3 2D Spatial Keyboard Navigation

With wrapping multi-row sections, `Left` / `Right` / `Up` / `Down` navigate the 2D grid intuitively and drive the vertical camera:

- **`Left` / `Right`:** Move to previous/next card in linear reading order across rows and sections (clamped at ends to avoid disorienting jumps across long multi-workspace lists). Resets `preferred_col = Some(new_col)`. If stepping across a wrapped row or section boundary changes the active row/section, the vertical camera glides to re-center it.
- **`Up` / `Down`:** Move to the row immediately above/below (crossing section boundaries seamlessly!), targeting `min(preferred_col, target_row.len() - 1)` so moving `Down` from column 3 through a 1-item section into a 4-item section below lands back on column 3—and smoothly glides the overview view up/down to keep the focused section/row vertically centered.
- **`Mod+PageUp` / `Mod+PageDown` (and `Mod+U` / `Mod+I` / 3-finger vertical swipe):** Jump selection directly to the previous/next **workspace section** (or `STASH`), gliding the overview camera up/down to vertically center that section!
- **`Tab` / `Shift+Tab`:** Linear next / previous card across all sections (wraps around) and re-centers vertically.
- **`Home` / `End`:** First card in first section / last card in last section.
- **`PageUp` / `PageDown`:** Jump selection up/down by one visible viewport height (or previous/next section).

---

## 4. Feature 3: Fuzzy Matching, Single Centered Filter Row & Ghost Launcher Cards

### 4.1 Pure Fuzzy Matcher (`kylver-core::overview`)

Upgrade `crates/kylver-core/src/overview.rs` from strict substring matching to a unified, multi-tier fuzzy scorer modeled directly on `kylver-services::launcher::search::fuzzy_subsequence_score` (keeping `kylver-core` zero-dependency and deterministic):

For a normalized lowercase query `q` (with whitespace-separated tokens `t_1 .. t_k`) against a candidate's searchable fields `(title, app_id, app_tokens, desktop_name)`:

| Match Tier | Score Range (Higher = Better) | Description |
|---|---|---|
| **Exact** | `1000` | Exact match on `title`, `app_id`, `app_id` leaf (`org.mozilla.firefox` -> `firefox`), or `desktop_name`. |
| **Prefix** | `850..=950` | Field starts with `q` (bonus for shorter length ratio & `app_id` / `desktop_name` match). |
| **Word-Prefix (All Tokens)** | `700..=840` | Every query token is a prefix of a word in `title`, `desktop_name`, or delimiter-normalized `app_id`. |
| **Substring (All Tokens)** | `500..=690` | Every query token appears as a contiguous substring (title match outranks `app_id`-only match; earlier position scores higher). |
| **Fuzzy Subsequence** | `100..=450` | Every non-whitespace char of `q` appears in order inside a field (requiring `q.chars().count() >= 2` to prevent 1-letter noise). Score rewards consecutive runs, word-boundary hits, and early start, and penalizes wide gaps between matched characters. |

Define **`GOOD_WINDOW_MATCH_THRESHOLD: i32 = 300`**:
- Exact, prefix, word-prefix, substring, and tight/word-boundary fuzzy matches (e.g., `"ffox"` -> `"Firefox"`, `"vsc"` -> `"Visual Studio Code"`, `"alac"` -> `"Alacritty"`) all score `>= 300`.
- Loose, sparse accidental character subsequences across long window titles (e.g., `"gimp"` matching `"G**itHub** - **i**ssue **m**erge **p**r"`) score `< 300` (classified as *weak matches*).

### 4.2 Single Vertically Centered Filter Row

When `!filter_query.trim().is_empty()`, overview switches seamlessly from the multi-workspace vertical grid into a **single vertically centered horizontal row** (hiding workspace dividers so search results stay crisp and uncluttered):

```text
┌────────────────────────────────────────────────────────────────────────────┐
│  [🔍 fire                                                        3 / 12]   │
│                                                                            │
│                                                                            │
│          ┌──────────────┐   ┌──────────────┐   ┌──────────────┐            │
│          │  ┌────────┐  │   │  ┌────────┐  │   │  ┌────────┐  │            │
│          │  │  16:9  │  │   │  │  16:9  │  │   │  │  16:9  │  │            │
│          │  └────────┘  │   │  └────────┘  │   │  └────────┘  │            │
│          └──────────────┘   └──────────────┘   └──────────────┘            │
│          [icon] Firefox     [icon] Firefox     [icon] Firefox              │
│            WS 2 · DP-1         WS 1               STASH                    │
│                                                                            │
└────────────────────────────────────────────────────────────────────────────┘
```

1. **Global Ranking:** Score **every** open window across all workspaces AND the Stash. Discard non-matching windows (`score == None`). Sort all matched windows left-to-right by **`(score DESC, is_stash ASC, workspace_id ASC, canonical_order ASC)`** so the #1 global match sits at index `0` (leftmost).
2. **Uniform Square Cells, Vertically & Horizontally Centered:**
   - Every matched card uses the exact same `cell_size × cell_size` uniform square footprint, vertically centered in `[avail_top, output_h - OVERVIEW_BOTTOM_MARGIN]`.
   - When the row's total width `row_w <= avail_w`, center the row horizontally on screen (`camera_x = (row_w - output_w) * 0.5`).
   - When `row_w > avail_w`, pan `camera_x` smoothly to keep the selected card centered horizontally (and allow mouse wheel / horizontal swipe panning).
3. **Origin Context Badge on Labels:** Because workspace dividers are hidden in filter mode, each window card's underneath label pill displays a compact muted subtitle/tag showing its origin (e.g., `WS 2`, `WS 2 · DP-2`, or `STASH`) so the user immediately knows whether `Enter` will switch workspaces or `Shift+Enter` will pull it here.
4. **Auto-Selection on Query Edit:** Whenever `filter_query` changes, automatically select index `0` (the top-ranked match—either ghost card `0` when ghost mode triggers, or the #1 global matching window). Navigating with `Left` / `Right` (or `Tab` / `Shift+Tab`) moves along the single row and preserves manual selection until the query changes again.
5. **Spring Transition Back to Grid:** Clearing `filter_query` (`Esc` / `Ctrl+U` / `BackSpace` to empty) smoothly springs all windows back into their canonical `1..N + STASH` multi-workspace vertical layout with the current workspace vertically centered.

### 4.3 Ghost Launcher Window Cards

#### Trigger & Ranking Rules

1. Run the same multi-tier fuzzy scorer against the synced Start Menu application catalog (`AppCatalogEntry`: `name`, `generic_name`, `app_id`, `keywords`, `exec_basename`).
2. Keep apps scoring `>= GOOD_APP_MATCH_THRESHOLD` (`350`), sorted by `(score DESC, pinned DESC, recent_use DESC, name ASC)`, capped at `MAX_GHOST_CARDS` (`4`).
3. Let `best_window_score = max score across all open windows` (or `0` if none matched).
4. **Ghost trigger condition:**
   ```rust
   let show_ghosts = !trimmed_query.is_empty()
       && best_window_score < GOOD_WINDOW_MATCH_THRESHOLD
       && !matched_apps.is_empty();
   ```
5. When `show_ghosts == true`:
   - Prepend the top `1..=4` ghost app cards at the **front (left) of the single centered filter row**, auto-selecting ghost card `0` (so typing `"gimp"` + `Enter` launches GIMP directly into the current workspace in one fluid keystroke!).
   - Any weak window matches (`score < GOOD_WINDOW_MATCH_THRESHOLD`) remain in the same centered row immediately to the right of the ghost cards, reachable with `Right` arrow if the user actually wanted one of them.
   - If `0` windows matched AND `0` apps matched, show the centered empty-state pill (`No windows or apps matching "<query>"`).

#### Ghost Card Visual Design

Each ghost card shares the **exact same square `cell_size × cell_size` footprint and label pill** as real window cards so arrow navigation and grid alignment feel native:
- **Square frame:** Slightly more translucent glass fill (`bg_elevated` at lower opacity) with a subtle `1.5px` accent/muted outline (dashed or subtle double-ring treatment when unselected, glowing `border.accent` when selected) to communicate "not yet running / will launch".
- **Center icon:** High-resolution `64×64` logical px app icon centered vertically & horizontally inside the square:
  - Primary: rasterized icon decoded from the `.desktop` entry's resolved `icon_path` (PNG or SVG rasterized once on load via `image` / `resvg` or cached RGBA texture uploaded to `wgpu`).
  - Instant fallback: `kylver_kit::icons::resolve_app_icon` branded tile / Lucide SVG rendered directly into Rune's shared `R8` atlas (zero flicker even before disk icon load or for icon-less apps).
- **Subtle action chip:** Compact bottom-right or top-right pill inside the square (`+ Launch` in `look.text_accent` when selected, muted when unselected).
- **Label pill underneath:** App display name (e.g., `"GIMP"`) + muted subtitle (`"Launch on Workspace N"`).

#### Shell <-> Compositor App Catalog & Activity Bridge (`kylver_shell_v1` v6)

`kylver-shell` already hosts `kylver-services::launcher` (desktop app discovery, pins, recent history, icon lookup), `kylver-services::pipewire`, and `kylver-services::media`. Keeping `kylver-compositor` decoupled from `kylver-services` while achieving **0 ms synchronous typing latency** in `Mod+O` works cleanly via three lightweight `kylver_shell_v1` v6 messages:

```xml
<!-- protocols/kylver-shell-v1.xml (interface kylver_shell_manager_v1 version="6") -->

<!-- Shell -> Compositor: sync compact Start Menu app catalog (on connect + .desktop fs-watch change) -->
<request name="sync_app_catalog_fd" since="6">
  <arg name="memfd" type="fd" summary="UTF-8 JSON array of AppCatalogEntry"/>
  <arg name="byte_size" type="uint"/>
</request>

<!-- Shell -> Compositor: sync active media/stream PIDs & app names for Stash keep-active exemptions -->
<request name="sync_activity_snapshot" since="6">
  <arg name="json_payload" type="string" summary="JSON ActivitySnapshot { active_pids, active_app_ids, active_app_names }"/>
</request>

<!-- Compositor -> Shell: request launch of a ghost card desktop app (uses shell's startup-notification & .desktop exec parser) -->
<event name="launch_desktop_app" since="6">
  <arg name="desktop_id" type="string" summary="Desktop entry ID from AppCatalogEntry"/>
  <arg name="target_workspace" type="uint" summary="1-based workspace where the newly mapped window should open"/>
</event>
```

**Why push-sync rather than query-per-keystroke?**
- An entire desktop's `.desktop` catalog is ~100–300 entries (~25–60 KB of JSON), synced **once** on shell connect and only when `.desktop` directories change.
- Typing in `Mod+O` runs 100% synchronously in `kylver-core` at <0.2 ms per keystroke—zero IPC round-trip latency, zero race conditions with `Enter`, and resilient if `kylver-shell` briefly restarts (compositor retains last synced catalog).
- Launching via `launch_desktop_app` reuses `kylver-shell`'s existing `.desktop` Exec parser, terminal-app handling, XDG activation tokens (`xdg_activation_v1`), and recent-app frequency tracking—with workspace affinity ensured via the compositor's minted activation token (`target_workspace`)! (If `kylver-shell` is disconnected, `kylver-compositor` falls back to spawning the cached `exec_argv` directly via `Effect::SpawnProcess`.)

---

## 5. Feature 4: Confirm (`Enter`), Pull (`Shift+Enter`) & Layout Promotion

### 5.1 Action Matrix

| Selected Item in `Mod+O` | `Enter` / Left-Click | `Shift+Enter` / `Shift`+Left-Click | `Mod+S` | `Mod+W` / `Delete` / Middle-Click |
|---|---|---|---|---|
| **Normal Window** (on workspace `W`, monitor `M`) | Close overview -> focus monitor `M` & switch to workspace `W` -> focus window in place (preserving `dwindle`/`master` slot; raising if floating; scrolling viewport in `scroll`). | Close overview -> **pull window into `origin_workspace` on focused monitor** -> **promote to primary slot `0` / raise / scroll-to** -> focus window. | **Stash** window (stay in overview; card moves to `STASH` section; suspend evaluated). | Close window (`xdg_toplevel::close`; stay in overview). |
| **Stashed Window** | Close overview -> **unstash & resume** -> **pull into `origin_workspace` on focused monitor** -> **promote to primary slot `0` / raise / scroll-to** -> focus window. | *(Same as `Enter`)* | **Unstash** window into `origin_workspace` (resume & move card to `origin_workspace` section; stay in overview). | `SIGCONT` (if frozen) -> close window (stay in overview). |
| **Ghost App Card** | Close overview -> **launch app into `origin_workspace` on focused monitor** (returning to `origin_workspace`). | *(Same as `Enter`)* | No-op. | No-op. |

### 5.2 Exact Per-Layout Confirm & Pull Promotion Semantics

- **On `Enter` (`Confirm`) for a normal window:** Switch to `(M, W)` and focus `win_id` **without changing its `state.order` position** in `dwindle`/`master`. (`kylver.floating` and floating windows still raise to top on focus; `kylver.scroll` still activates the window's tab if stacked and scrolls the viewport to reveal its column.)
- **On `Shift+Enter` (`PullToCurrent`) or `Enter` on a stashed window (pulling/unstashing into `dest_ws = origin_workspace`):**

| Target Layout `L` | Window `floating == false` (Tiled) | Window `floating == true` (Floating) |
|---|---|---|
| **`kylver.master`** | **Insert at slot `0`:** Remove `win_id` from `state.order` and re-insert it *before* the first window belonging to `dest_ws` (pushing the previous master to slot `1` and preserving relative order of all remaining tiled windows). Focus `win_id`. | Keep `floating == true`; raise `win_id` to top of floating z-order on `dest_ws` and focus `win_id`. |
| **`kylver.dwindle`** | **Insert at slot `0`:** Identical slot-`0` insertion in `state.order` so `dwindle`'s binary-space-partitioning tree places `win_id` in the primary largest left/top partition and cascades previous windows cleanly downward. Focus `win_id`. | Keep `floating == true`; raise `win_id` to top of floating z-order on `dest_ws` and focus `win_id`. |
| **`kylver.floating`** | Raise `win_id` to top of `layouts/floating/layout.luau`'s MRU `z_order` stack (via `window_focused` event) and focus `win_id`. | Same: raise to top of MRU `z_order` stack and focus `win_id`. |
| **`kylver.scroll`** | Emit `window_added` on `dest_ws` so `layouts/scroll` inserts `win_id` as a new column immediately adjacent to the previously focused column (or column 1 if empty), scrolls viewport to reveal it, and focuses `win_id`. | Keep `floating == true`; raise `win_id` above tiled scroll columns and focus `win_id`. |

#### New Core Helper (`crates/kylver-core/src/lib.rs`)

```rust
/// Moves `id` to the front (primary slot 0) of its workspace's canonical `order`,
/// shifting the previous primary window to slot 1 while preserving the relative order
/// of all other windows on that workspace.
fn promote_window_to_primary_slot(state: &mut CompositorState, id: WindowId) {
    let Some(ws) = state.windows.get(&id).filter(|w| !w.stashed).map(|w| w.workspace) else {
        return;
    };
    state.order.retain(|&w| w != id);
    let insert_idx = state
        .order
        .iter()
        .position(|&w| state.windows.get(&w).is_some_and(|win| !win.stashed && win.workspace == ws))
        .unwrap_or(state.order.len());
    state.order.insert(insert_idx, id);
}
```

#### Multi-Monitor Semantics

- **Opening `Mod+O`:** Records `origin_output = state.focused_output`, `origin_workspace = state.active_workspace_for(origin_output)`, and `origin_window = state.focused`. Overview renders on `origin_output` (other outputs keep their normal view gently dimmed or untouched until confirmation).
- **`Enter` on a window on monitor `M`, workspace `W`:**
  - If `M != origin_output`: emit `FocusOutput(M)` and switch `M` to workspace `W` (if not already active on `M`), promote `win_id`, and focus it.
  - If `M == origin_output`: switch `origin_output` to workspace `W` (triggering the existing vertical workspace slide animation when `W != origin_workspace`!), promote `win_id`, and focus it.
- **`Shift+Enter` (or `Enter` on a Stashed window):**
  - Re-assigns `win.workspace = origin_workspace` (implicitly migrating it to `origin_output` if it was on another monitor), clears `stashed = false`, promotes `win_id` on `origin_workspace`, and focuses `win_id` on `origin_output`.
  - If `win.floating == true` and the window moved across monitors of different sizes/positions, clamp its `floating_rect` into `origin_output`'s usable area so it never lands off-screen.
- **`Enter` on a Ghost App Card:**
  - Closes overview returning to `origin_output` + `origin_workspace` and emits `Effect::LaunchDesktopApp { desktop_id, target_workspace: origin_workspace, target_output: origin_output }`.

---

## 6. Complete Keymap & Pointer Interaction Table (`Mod+O`)

| Input | Condition | Action / Outcome |
|---|---|---|
| Printable character (incl. digits, symbols) | `!ctrl && !mod_key` | `Action::OverviewFilterAppend(ch)` |
| `Space` | `!filter_query.is_empty()` | `Action::OverviewFilterAppend(" ")` |
| `Space` | `filter_query.is_empty()` | Swallow (avoids accidental confirm/space prefix) |
| `BackSpace` | `!ctrl && !mod_key` | `Action::OverviewFilterPop` |
| `Ctrl+BackSpace` / `Ctrl+W` | `ctrl && !mod_key` | `Action::OverviewFilterPopWord` |
| `Ctrl+U` | `ctrl && !mod_key` | `Action::OverviewFilterClear` |
| `Escape` | `!filter_query.is_empty()` | `Action::OverviewFilterClear` (stays in overview) |
| `Escape` | `filter_query.is_empty()` | `Action::CloseOverview { mode: Cancel }` (restores origin output/workspace/focus) |
| `Left` / `Right` | any | `Action::OverviewMoveSelection(Left / Right)` (2D reading-order step in grid mode; previous/next match in filtered centered row) |
| `Up` / `Down` | unfiltered | `Action::OverviewMoveSelection(Up / Down)` (2D row step with column affinity across sections; glides vertical camera to re-center focused section/row) |
| `Up` / `Down` | filtered | Mapped to `Left` / `Right` along the single centered filter row (optional ergonomic fallback) |
| `Mod+Page_Up` / `Mod+Page_Down` / `Mod+U` / `Mod+I` | `mod_key`, unfiltered | `Action::OverviewJumpSection(-1 / +1)` (jumps to previous/next workspace or Stash section and glides vertical camera to center it) |
| `Tab` / `Shift+Tab` | any | `Action::OverviewSelectDelta(+1 / -1)` (linear cycle) |
| `Ctrl+H` / `Ctrl+L` / `Ctrl+K` / `Ctrl+J` | `ctrl` | 2D grid / row navigation aliases (`Left`/`Right`/`Up`/`Down`) |
| `Home` / `End` | any | Select first / last item in overview |
| `Page_Up` / `Page_Down` | unfiltered | Jump selection up/down by ~1 viewport page |
| `Return` / `KP_Enter` | `!shift`, item selected | `Action::CloseOverview { mode: Confirm }` (switch + promote; or unstash+pull; or launch ghost) |
| `Shift+Return` / `Shift+KP_Enter` | `shift`, item selected | `Action::CloseOverview { mode: PullToCurrent }` (pull into `origin_workspace` + promote; or launch ghost) |
| `Mod+O` | any | `Action::CloseOverview { mode: Cancel }` (cleanly cancels back to origin output/workspace/focus without rearranging `dwindle`/`master` slot `0`) |
| `Mod+S` | window item selected | `Action::ToggleStashSelectedInOverview` |
| `Mod+W` | window item selected | Attempt to close selected window (`xdg_toplevel::close`, resuming first if frozen in Stash; stays in overview even if `0` windows remain; if the window maps a transient `"Save changes?"` dialog or fires `xdg_activation_v1` instead of closing, auto-unstash and exit overview straight onto it) |
| `Delete` | `filter_query.is_empty()` && window item selected | Same as `Mod+W` (gated on empty filter query so reflex text-editing taps while filtering never accidentally close a window) |
| **Mouse wheel / 2-finger scroll** | pointer in overview | `Action::OverviewScrollY(delta_px)` in unfiltered vertical grid (moves view vertically), or horizontal pan `OverviewPanX(delta_px)` in filtered single centered row |
| **3-finger vertical touchpad swipe** | unfiltered | `Action::OverviewJumpSection(-1 / +1)` (glides view up/down to adjacent workspace section) |
| **Pointer hover** | over card/label | `Action::OverviewHoverItem(Some(item))` |
| **Left-click** | on card/label | Confirm clicked item (`Confirm`, or `PullToCurrent` if `Shift` held) |
| **Middle-click** | on window card/label | Close clicked window (after `SIGCONT` if frozen) |
| **Left-click** | on empty backdrop | `Action::CloseOverview { mode: Cancel }` |

---

## 7. Data Structures, Rendering & Spring Reconciler Architecture

### 7.1 Unified Overview Item & Section Model (`crates/kylver-core/src/overview.rs`)

```rust
/// Identifies a selectable card inside the global `Mod+O` overview.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum OverviewItemId {
    /// An open compositor window (either on a regular workspace or in Stash).
    Window(WindowId),
    /// A ghost launcher card offering to launch a desktop application.
    GhostApp(String), // desktop_id
}

/// Identifies a labeled divider section in the unfiltered global `Mod+O` overview.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum OverviewSectionKind {
    /// A regular 1-based workspace (optionally annotated with its owning output name).
    Workspace {
        workspace: u32,
        output_name: Option<String>,
        is_active: bool,
    },
    /// Hidden Stash section pinned at the bottom.
    Stash,
}

/// Pure visual layout of a single section divider header.
#[derive(Debug, Clone, PartialEq)]
pub struct OverviewSectionHeaderGeometry {
    pub kind: OverviewSectionKind,
    pub label: String,
    pub badge: Option<String>,
    /// Bounding rect of the full-width header row in output logical space (with scroll applied).
    pub rect: Rect,
    pub is_empty_placeholder: bool,
}

/// Visual bounding boxes for a single uniform-square overview card (window or ghost app).
#[derive(Debug, Clone, PartialEq)]
pub struct OverviewCardGeometry {
    pub item: OverviewItemId,
    /// Uniform `cell_size × cell_size` square card slot in output logical space.
    pub cell_rect: Rect,
    /// Actual aspect-preserving centered preview rect inside `cell_rect` (for windows) or
    /// icon rect (for ghost cards).
    pub preview_rect: Rect,
    /// Aligned underneath label pill rect (`cell_size × label_height`).
    pub label_rect: Rect,
    pub section_idx: usize,
    pub row_in_section: usize,
    pub col_in_row: usize,
    pub selected: bool,
    pub hovered: bool,
    pub stashed: bool,
    pub suspend_state: StashSuspendState,
}
```

### 7.2 Cross-Workspace Rendering in `SpringReconciler` (`crates/kylver-core/src/spring.rs`)

Today, `SpringReconciler::visible_windows` only reconciles windows on `active_workspace` (plus outgoing slide slots). To render **all workspaces + Stash** simultaneously in `Mod+O` with smooth entry/exit and vertical scroll physics:

1. **Overview Active Window Set:** When `state.is_overview_active()`:
   - `reconcile` tracks **every** window present in `state.overview.visible_window_ids()` across all workspaces and Stash.
   - Windows on `origin_workspace` animate seamlessly from their live desktop `WindowPose` into their uniform-square overview `WindowPose` via `overview_omega` spring!
   - Windows from **other workspaces and Stash** spawn directly into their target overview square cell with a fast, subtle fade-in (`scale` already at target square scale, `opacity: 0.0 -> target_opacity`) so they don't fly wildly across the screen from unrelated coordinates.
2. **Smooth Overview Scroll Springs (`overview_scroll_y` & `overview_scroll_x`):**
   - Add `overview_scroll_y: SpringScalar` and `overview_scroll_x: SpringScalar` to `SpringReconciler` (stepped at `overview_omega` toward `state.overview.camera_y` and `state.overview.camera_x`, snapped when `!animations_enabled`).
   - Keeping `OverviewLayout` geometry in **content-space `(X, Y)`** and applying `(-overview_scroll_x.value, -overview_scroll_y.value)` in one central transform when composing `ReconciledWindow` / `render_scene` / hit-testing guarantees 0-frame lockstep and smooth spring glide for both vertical multi-workspace scrolling and horizontal panning in the single centered filter row!
3. **Viewport Culling & Clipping:**
   - Any section header, card frame, window surface, ghost card, or label pill whose scrolled Y range falls completely outside `[avail_top, output_h]` is skipped during GPU rendering and decoration sync (`O(visible_cards)` GPU cost even with 50+ open windows across 9 workspaces!).
   - Clip the overview scroll viewport cleanly below `top_inset + top_hud_inset` so scrolled cards glide neatly underneath the status bar and filter HUD pill without overlapping them.
4. **Overview Exit Transition:**
   - On `Confirm` to a *different* workspace on the same monitor: `WorkspaceSlide` slides into the target workspace while the promoted window settles into primary slot `0`.
   - On `Confirm` / `PullToCurrent` / `Cancel` staying on `origin_workspace`: non-origin workspace & stashed overview cards drop out cleanly while `origin_workspace`'s windows (including any newly pulled/unstashed window!) spring smoothly from their overview square positions directly into their final desktop layout poses!

### 7.3 In-Compositor Rune Chrome (`kylver-ssd` & `kylver-gpu`)

Extend `SsdEngine` (`crates/kylver-ssd`) and `DecorationRenderHost` (`crates/kylver-gpu`) reusing the single shared CPU `rune::text::Atlas`:

1. **`OverviewSectionHeader` (`crates/kylver-ssd/src/overview_section.rs`, new):**
   - Renders uppercase label + optional subtle badge (`ACTIVE`, `DP-2`) + `1px` full-width trailing hairline rule, cached by `(label, badge, width_bucket, theme_revision)`.
2. **Window previews:**
   - The square `cell_rect` controls layout and hit testing only. Live and stashed windows keep their aspect-fit outline and label without a second square backdrop. Stash status appears in the label.
3. **`OverviewGhostCard` (`crates/kylver-ssd/src/overview_ghost.rs`, new):**
   - Renders the ghost square frame (`cell_size × cell_size`), dashed/accent border, `+ Launch` chip, and centered fallback `kylver_kit` icon (or transparent center slot when a decoded `.desktop` PNG/SVG `wgpu::Texture` is composited over it).
4. **Updated `OverviewFilterBar` & `OverviewLabel`:**
   - `OverviewFilterBar` match badge displays `"<matched> / <total>"` across all workspaces (or `"Launch · <N>"` in accent color when ghost cards are active).
   - `OverviewLabel` renders centered below each square `cell_rect` (width `cell_size`), showing app icon badge + title + optional compact subtitle (e.g., `"Launch on Workspace 1"` for ghosts, or `"Stashed"` muted badge).
5. **Render Z-Order in `crates/kylver-compositor/src/backend/scene.rs` / `render.rs`:**
   1. Wallpaper + dark overview backdrop scrim.
   2. *(Clipped to overview scroll viewport `[avail_top, output_h]`):*
      - Section divider headers (`OverviewSectionHeader`).
       - Ghost launcher cards (`OverviewGhostCard` + optional decoded icon texture).
      - Scaled, vertically centered client window surfaces (culled when off-screen or `opacity <= 0.01`).
      - Per-card underneath label pills (`OverviewLabel`).
   3. Unclipped top-layer overview HUD: `OverviewFilterBar` (top-center) and `OverviewEmptyState` (center, when 0 windows and 0 ghost apps match).
   4. Top status bar (`PanelLayer::Bar`), notifications, and hardware/software cursor.

---

## 8. Configuration, IPC & CLI Extensions

### 8.1 Configuration (`kylver-tokens` / `kylver-compositor` config)

```toml
[overview]
# Target logical side length (px) of each uniform square preview cell (160..=400).
cell_size = 260.0
# Maximum number of ghost app cards displayed when no window matches well (0..=8).
max_ghost_cards = 4

[stash]
# Enable atomic OS-level freezing via systemd --user FreezeUnit/ThawUnit for isolated native
# Wayland app-*.scope units (no raw SIGSTOP fallback).
# Wayland xdg_toplevel::State::Suspended is always sent regardless of this flag.
enable_freeze = true
# Grace period (ms) between sending Wayland Suspended and calling FreezeUnit.
freeze_grace_ms = 250
# App IDs (exact or glob, case-insensitive) that should never be suspended OR frozen when stashed.
never_suspend = []
# App IDs that still receive Wayland Suspended (throttling rendering) but are NEVER OS-frozen
# (defaults include common terminal emulators so running builds, SSH, and agents keep running;
# add apps holding shared SQLite/flock locks or long-lived remote transactions here as needed).
never_freeze = [
  "foot", "footclient", "alacritty", "kitty", "com.mitchellh.ghostty",
  "org.wezfurlong.wezterm", "org.kde.konsole", "org.gnome.Terminal", "xterm", "rio",
]
```

### 8.2 IPC & CLI (`kylver-protocol`, `kylverctl`)

- **`WindowSnapshot` additions (`#[serde(default)]`):**
  - `stashed: bool`
  - `suspend_state: String` (`"active" | "stashed_exempt" | "wayland_suspended" | "process_frozen"`)
- **`OverviewSnapshot` additions (`#[serde(default)]`):**
  - `sections: Vec<OverviewSectionSnapshot>` (section kind, workspace/output, matched window IDs)
  - `ghost_app_ids: Vec<String>`
  - `selected_ghost_app_id: Option<String>`
  - `scroll_y: f32`
- **`OverviewAction` additions:**
  - `ConfirmPull` (programmatic `Shift+Enter`)
  - `MoveSelection { direction: Direction }`
  - `Scroll { delta_y: f32 }`
- **`WindowAction` & `kylverctl` CLI:**
  - `kylverctl window stash [<window-id>]`
  - `kylverctl window unstash [<window-id>]`
  - `kylverctl windows` displays a `[stashed: frozen|suspended|active]` indicator column.

---

## 9. Crate-by-Crate File Touchpoints

| Crate / Path | Key Changes |
|---|---|
| `crates/kylver-core/src/overview.rs` | Replace horizontal strip with `compute_global_overview_layout` (unfiltered multi-workspace uniform-square wrapping grid with dividers & active-workspace/row vertical-centering camera; filtered single vertically centered horizontal row with horizontal pan); add multi-tier fuzzy scorer (`score_fuzzy_candidate`), ghost app matching (`AppCatalogEntry`, `GOOD_WINDOW_MATCH_THRESHOLD`), and 2D spatial grid navigation (`OverviewDirection` + `preferred_col`). |
| `crates/kylver-core/src/lib.rs` | Add `WindowState::{stashed, stash_origin_workspace, configured_suspended, stash_suspend_state}`, `StashSuspendState`, `CompositorState::{stash_order, app_catalog}`; exclude stashed windows from normal workspace queries; allow `Mod+O` to open and stay open even on `0` windows; lock `Mod+O` re-press to `CloseOverviewMode::Cancel`; add `Action::{StashFocused, StashWindow, UnstashWindow, ToggleStashSelectedInOverview, SyncAppCatalog, WindowSuspendStateChanged, OverviewMoveSelection, OverviewJumpSection, OverviewScrollY}` and `CloseOverviewMode::{Cancel, Confirm, PullToCurrent}`; add `Effect::{EvaluateWindowStashSuspend, ResumeStashedWindow, LaunchDesktopApp}` and `ConfigureWindow::suspended`; add `promote_window_to_primary_slot`. |
| `crates/kylver-core/src/spring.rs` | Track all overview-visible windows across workspaces & Stash when overview is active; add `overview_scroll_y: SpringScalar` for smooth vertical scroll; expose scrolled overview poses and hit-test helper. |
| `workflows/keybinds/keybinds.luau` & `types/kylver-workflow.d.luau` | Bind `kylver.chord("window_stash_toggle", "Mod+S")` -> `kylver.action.stash_focused()`; add `stash_focused` action constructor. |
| `layouts/scroll/layout.luau` | Verify/ensure `window_added` on a `scroll` workspace inserts pulled/unstashed windows as a new column adjacent to the focused column and scrolls viewport to reveal them when immediately focused. |
| `protocols/kylver-shell-v1.xml` & `crates/kylver-protocol` | Bump `kylver_shell_manager_v1` to `version="6"` adding `sync_app_catalog_fd`, `sync_activity_snapshot`, `launch_desktop_app`; extend IPC `WindowSnapshot`, `OverviewSnapshot`, `WindowAction`, `OverviewAction`. |
| `crates/kylver-services/src/{pipewire,media,tray}.rs` | Resolve PipeWire stream `client.id` -> `PipeWire:Interface:Client` **`pipewire.sec.pid`** (never client-supplied `application.process.id`), and expose D-Bus owner PIDs on all MPRIS2 players (`Playing`, `Paused`, `Stopped`) and StatusNotifierItem (`tray`) owners for freeze exemption matching. |
| `crates/kylver-shell` | Push `sync_app_catalog_fd` on connect & desktop-entry watch changes; push `sync_activity_snapshot` (PipeWire `pipewire.sec.pid`, MPRIS playing PIDs, and all D-Bus MPRIS/SNI tray/portal service PIDs) whenever streams, players, or tray items change; handle `launch_desktop_app` event with workspace activation token (launching into dedicated `systemd --user` `app-*.scope` units when available). |
| `crates/kylver-ssd/src/` | Add `overview_section.rs` (divider header), `overview_card.rs` (uniform square slot frame + stash status badge), `overview_ghost.rs` (ghost app card); update `overview_filter.rs` and `label.rs` (including origin workspace/stash badge in filtered row mode). |
| `crates/kylver-gpu/src/decoration_host.rs` | Host pooled/cached `OverviewSectionHeader`, `OverviewCardFrame`, and `OverviewGhostCard` decoration surfaces plus a small LRU texture cache for decoded `.desktop` PNG/SVG ghost icons. |
| `crates/kylver-compositor/src/stash.rs` (new) | `StashSuspendManager`: race-free native Wayland `pidfd` (`SO_PEERPIDFD` / `pidfd_open`) -> `systemd --user` `GetUnitByPIDFD` isolated `app-*.scope` resolution (no raw `SIGSTOP`, never XWayland `_NET_WM_PID`), multi-window scope isolation guard, `never_freeze` (default terminals) & active child check, D-Bus MPRIS/SNI tray/portal owner exemption, clipboard/primary-selection owner protection & socket-backpressure thaw, shell-restart stale-activity fail-safe, explicit-sync (`linux-drm-syncobj-v1`) readiness check / snapshot copy before freeze, keep-active exemption evaluator (activity snapshot + idle inhibitors + active captures + `never_suspend`), 250 ms grace timer, `systemd --user` `FreezeUnit`/`ThawUnit` D-Bus calls, and `Drop` `ThawUnit` guard. |
| `crates/kylver-compositor/src/{state,shell_protocol,ipc}.rs` & `backend/{render,scene}.rs` | Wire `xdg_toplevel::State::Suspended`, `StashSuspendManager`, `kylver_shell_v1` v6 handlers, updated overview keymap (`Up`/`Down`/`Left`/`Right`, `Mod+PageUp`/`PageDown`, `Enter`, `Shift+Enter`, `Mod+O` cancel, `Mod+S`, `Mod+W`, wheel scroll), off-workspace/stashed GPU texture retention, clipped overview scroll rendering, and ghost card icon compositing. |
| `crates/kylverctl` | Add `kylverctl window stash/unstash`, update `kylverctl windows` & `kylverctl status` output. |
| `tests/tear/src/core_overview.rs` | Update & expand property/state-machine tests for global multi-workspace grid, single centered filter row, stash invariants, empty-desktop open, ghost card threshold, 2D spatial nav, and slot-0 promotion. |

---

## 10. Phased Implementation Plan & Verification Strategy

### Phase 1 — Core Window Stash & Primary Promotion (`kylver-core`, `workflows/keybinds/`, `layouts/scroll/`)
- Implement `stashed`, `stash_order`, `StashFocused`/`StashWindow`/`UnstashWindow`, `promote_window_to_primary_slot`, and `CloseOverviewMode::{Cancel, Confirm, PullToCurrent}`.
- Bind `Mod+S` in `workflows/keybinds/keybinds.luau`.
- Verify `dwindle`/`master` slot-0 insertion, `floating` raise-to-top + keep-float, and `scroll` viewport focus/pull insertion.

### Phase 2 — Global Multi-Workspace Grid, Single Centered Filter Row & 2D Navigation (`kylver-core`, `SpringReconciler`)
- Implement `compute_global_overview_layout` with uniform square cells, aspect-fit vertical centering, row wrapping, ascending `1..N` + `STASH` sections, active-workspace vertical centering (`camera_y` + `overview_scroll_y` spring), and always-open support for `0`-window desktops.
- Replace snippet filter with multi-tier fuzzy scorer transitioning into a single vertically centered horizontal row (top match leftmost & selected, horizontal pan on overflow) and 2D spatial arrow navigation (`preferred_col`) in unfiltered grid mode.
- Update `SpringReconciler::visible_windows` to expose all overview-visible windows across workspaces & Stash simultaneously.

### Phase 3 — In-Compositor Overview Chrome, Dividers & Rendering (`kylver-ssd`, `kylver-gpu`, `kylver-compositor`)
- Build `OverviewSectionHeader` (reference divider style), window labels with stash status, and clipped vertical-scroll rendering in `render.rs` / `scene.rs`.
- Retain last-committed GPU textures for off-workspace and stashed windows so previews are instant and never blank.
- Wire full overview keymap (`Up`/`Down`/`Left`/`Right`, `Mod+PageUp`/`PageDown`, `Enter`, `Shift+Enter`, `Mod+O` cancel, `Mod+S`, `Mod+W`, wheel scroll, `Shift+Click`).

### Phase 4 — Hybrid Stash Suspend Engine & Activity Sync (`kylver-services`, `kylver-shell`, `kylver-protocol`, `kylver-compositor`)
- Wire `xdg_toplevel::State::Suspended` in `ConfigureWindow`.
- Resolve PipeWire stream `client.id` -> `pipewire.sec.pid` and collect D-Bus owner PIDs for all MPRIS2 players (`Playing`/`Paused`/`Stopped`) and SNI tray icons in `kylver-services`; push `sync_activity_snapshot` over `kylver_shell_v1` v6.
- Implement `StashSuspendManager` (race-free `pidfd` -> `GetUnitByPIDFD` isolated `app-*.scope` resolution, `FreezeUnit`/`ThawUnit` via `systemd --user` D-Bus with zero raw `SIGSTOP`, multi-window/D-Bus-service/clipboard/terminal/`never_freeze`/explicit-sync/shell-restart guards, 250 ms grace timer, live re-evaluation, close-triggered modal rescue, and guaranteed `Drop` `ThawUnit`).

### Phase 5 — Ghost Launcher Cards & CLI/IPC Polish (`kylver-protocol`, `kylver-shell`, `kylver-ssd`, `kylver-gpu`, `kylver-compositor`, `kylverctl`)
- Implement `sync_app_catalog_fd` and `launch_desktop_app` over `kylver_shell_v1` v6.
- Implement ghost app fuzzy matching at the front of the single centered filter row in `kylver-core`, and `OverviewGhostCard` + icon texture cache in `kylver-ssd`/`kylver-gpu`.
- Wire `kylverctl window stash/unstash`, config options, and documentation.

### Verification Plan

- **Pure Unit & Property Tests (`kylver-core`, `tests/tear`):**
  - Stashed windows never appear in `workspace_window_order`, `active_workspaces`, or normal workspace navigation, and `Mod+1..9` / `focus_workspace_delta` can never reach Stash.
  - Empty desktop open: `Mod+O` opens and stays open cleanly with `0` open windows (showing the empty active workspace strip and accepting filter input for ghost app launch); pressing `Mod+O` again cancels back to origin without rearranging `dwindle`/`master` slot `0`.
  - Uniform square layout invariants: every card has identical `cell_rect.width == cell_rect.height`; `preview_rect` fits within `cell_rect` preserving aspect ratio (`|preview_w/preview_h - orig_w/orig_h| < 1e-3`) and is vertically centered (`|(preview_top - cell_top) - (cell_bottom - preview_bottom)| < 0.5`); **zero `Effect::ConfigureWindow` size changes** during overview open, filter, scroll, or cancel.
  - Vertical centering & camera glide: opening `Mod+O` (unfiltered) vertically centers the current (`origin_workspace`) section (or its selected row when taller than the viewport); pressing `Up`/`Down` or `Mod+PageUp`/`Mod+PageDown` shifts `camera_y` vertically to center the newly focused section/row.
  - Overview `Mod+W` close: pressing `Mod+W` on a normal or stashed window emits thaw/`SIGCONT` (if frozen) + `CloseWindow`, keeps overview open (advancing selection cleanly, or remaining open at `0` windows), and is a no-op on ghost app cards.
  - Filtered centered row: typing a non-empty query hides workspace dividers, arranges matched cards in a single vertically centered horizontal row sorted descending by fuzzy score with index `0` auto-selected; clearing the query restores the `1..N + STASH` multi-workspace vertical grid.
  - Ghost trigger: strong app match + 0 or weak (`< 300`) window matches prepends up to `4` ghost cards at the left of the centered filter row and selects ghost `0`, placing weak window matches to their right; strong window match (`>= 300`) suppresses ghost cards.
  - Promotion: `Enter` (`Confirm`) on a normal window switches to its workspace and focuses it **without** reordering `dwindle`/`master` slots; `Shift+Enter` (`PullToCurrent`) and unstashing via `Enter` insert the target at slot `0` in `dwindle`/`master` (shifting previous slot `0` to slot `1`), preserve `floating == true` and raise to top, and scroll/insert properly in `scroll`.
  - 2D spatial navigation: `Up`/`Down` preserves `preferred_col` across variable-width rows and workspace section boundaries.
- **Suspend Safety Tests (`kylver-compositor`):**
  - Isolated `app-*.scope` native Wayland window receives Wayland `Suspended` then `systemd` `FreezeUnit` after grace period; unstash or close issues `ThawUnit` immediately; `Drop` calls `ThawUnit` on all frozen units; non-scoped clients stay on `WaylandSuspended` (never raw `SIGSTOP`).
  - XWayland `_NET_WM_PID` & `pidfd` guard: XWayland windows never receive OS-level freezing; `pidfd` prevents stale/recycled PID freezes.
  - `never_freeze`, D-Bus service owner & multi-window guards: terminals in `never_freeze`, paused/stopped MPRIS players, SNI tray owners, portal clients, or two windows sharing a scope -> stashing sends `Suspended` only and **never** calls `FreezeUnit`.
  - Clipboard/primary-selection owner, shell-restart & explicit-sync guards: active clipboard/primary-selection owner is exempted from `FreezeUnit` until ownership transfers (or thawed immediately on paste/socket backpressure); disconnected `kylver-shell` holds new freezes until fresh `sync_activity_snapshot`; freeze defers or copies a compositor-owned thumbnail until `linux-drm-syncobj-v1` acquire point is signaled.
  - Keep-active exemptions: matching PipeWire `pipewire.sec.pid` (not client-supplied `application.process.id`), MPRIS `Playing`, active `zwp_idle_inhibitor_v1`, active `ext-image-copy-capture-v1` toplevel session, or `stash.never_suspend` allowlist -> `StashedExempt` (no `Suspended`, no `FreezeUnit`); dynamic activity transition toggles suspend state cleanly.
- **Headless Wayland E2E Tests (`mise run test-compositor`):**
  - Multi-workspace + Stash overview open -> type fuzzy query -> verify single centered row ordering -> `Enter` vs `Shift+Enter` -> verify workspace switch, slot-0 layout geometry, and focus.
  - Sync mock app catalog over `kylver_shell_v1` -> open `Mod+O` on empty workspace -> type app query -> verify ghost card selection -> `Enter` emits `launch_desktop_app` targeting `origin_workspace`.
  - `mise run check` passes cleanly (fmt, compile, clippy, doc, headless tests, deny, typos, luau-check).
