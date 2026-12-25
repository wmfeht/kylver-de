# Architecture: Computer Use for UI Testing and Desktop Automation

- **Status:** Proposed (Design Finalized)
- **Scope:** `kylver-protocol`, `kylver-kit`, `kylver-luau`, `kylver-services`, `kylver-shell-core`, `kylver-shell-ui`, `kylver-settings`, `kylver-compositor`, `kylver-portal`, `kylver-broker`, `kylverctl`, `kylver-shell-harness`, `kylver-dev-driver`, `protocols/`, `systemd/`, `xtask`
- **Related:** [Workspace Architecture](../architecture/workspace.md), [Shell & Protocols](../architecture/shell-and-protocols.md), [Compositor & Rendering](../architecture/compositor-and-rendering.md), [Session Lifecycle & Portals](../architecture/session-and-portals.md), [Multi-Monitor Identity & Topology](./multi-monitor-identity-and-topology.md), [Service Restart & Session Recovery](./service-restart-and-session-recovery.md), [#376](https://github.com/wmfeht/kylver-de/issues/376), [#420](https://github.com/wmfeht/kylver-de/issues/420), [#421](https://github.com/wmfeht/kylver-de/issues/421), [#432](https://github.com/wmfeht/kylver-de/issues/432), [#436](https://github.com/wmfeht/kylver-de/issues/436)

---

## 1. Summary and motivation

A developer asks an agent to **test the Mute button**. A desktop user asks it to **mute the speakers**. Both need to know which output is selected, whether it is muted, and what changed. They need different ways to perform the action.

- **UI test:** Open Audio, locate the button, deliver a pointer click through the production view, and verify both the resulting device state and the visible feedback. Calling the audio service directly would miss a broken button.
- **Desktop task:** Resolve the intended device and request `muted = true`. If it is already muted, return success without changing it. Clicking a toggle twice can leave the speakers on.

**Finalized Architecture:** Give both end-user desktop agents and automated UI test suites one versioned, capability-gated JSON Lines automation protocol (`kylver-protocol::automation`) spanning three explicit execution environments (`offline`, `isolated`, `live`):

1. **First-class user desktop feature:** Ship **`kylver-broker`** (an out-of-process user daemon under `kylver-session.target`) and **`kylverctl drive`** (`--stdio`, shell verbs, `--dry-run`, `--journal`, plus `kylverctl doctor --automation --json`) alongside `kylver`, `kylver-shell`, `kylver-portal`, and `kylver-settings`, with an optional `kylver-mcp` adapter speaking the same broker protocol.
2. **Production-faithful offline & isolated test host:** Ship a dev-only binary crate (**`kylver-dev-driver`**, excluded from `xtask` install and distribution packages) composing `kylver-shell-ui` and `kylver-settings` (`InMemorySettingsHost`) production views, virtual clock, intercepted effects, and `.jsonl` regression scenario runner over the same wire protocol, while keeping `kylver-shell-harness` focused on Rune visual snapshot/strip/video tooling.
3. **Defense-in-depth enforcement:** `kylver-broker` owns grant lifetimes, redaction, opaque reference tables, file exports, rehearsal, journal, AT-SPI, and opt-in Decisions API ranking; `kylver-shell` renders the compositor-marked protected consent modal; `kylver` compositor remains the final enforcement point for protected surfaces, structural revisions, activity indicator, hit-testing, and explicit STOP revocation.

### Evidence from the walkthrough

The following observations come from offline fixtures at [980df28f](https://github.com/wmfeht/kylver-de/tree/980df28f) and direct codebase inspection. Live desktop behavior and screen-reader announcements remain gated on integration tests.

| Observation | Root cause in codebase | Design consequence |
| --- | --- | --- |
| The same two keyed taps opened Audio and muted the output at 1440 × 900, 800 × 600, and 1024 × 768 with a left bar. Repeating the second tap unmuted it. | Audio UI button toggles; `HostRuntime::handle_settings_audio_command` (`crates/kylver-shell-core/src/host/audio.rs`) already accepts desired-state `muted: bool` but silently no-ops on missing IDs in offline mode and does not report `unchanged`. | Keep stable selectors for UI tests. Give task-oriented clients explicit desired-state operations with existence/precondition validation and `applied` vs. `unchanged` outcomes. |
| The muted Audio dump contained 230 layout elements and 173 accessibility nodes in 309,351 bytes of JSON. | Unscoped full-tree serialization includes layout/decorative nodes. | Return a compact, scoped view first. Allow subtree expansion, changes since a revision cursor, and matching image crops. |
| Across 26 scenes, 19 of 222 distinct clickable button keys had no accessible name (6) or only private-use glyphs (13). All nine Audio, Monitor, and Media sliders advertised only `scroll-into-view`. | `CompactButton` (`crates/kylver-shell-ui/src/luau_renderer/buttons.rs`) and `panel_action_button_frame` (`crates/kylver-kit/src/panel_ui.rs`) do not fall back to `tooltip` when `label` is empty/PUA; `render_panel_glyph`/`render_inline_glyph` omit `.a11y_hidden()`; `extensions/kylver.audio/panel.luau` omits `a11y_label`; `panel_slider_styled_with_phase` (`crates/kylver-kit/src/panel_ui.rs`) attaches only `.on_drag(...)` without `.focusable(true)`/`.on_step(...)` (unlike `crates/kylver-settings/src/controls/numeric/slider.rs`). | Fix accessibility names, PUA hiding, and slider semantic actions (`Increment`, `Decrement`, `SetValue`) at the shared kit/renderer layer and audit every scene in CI. |
| The [harness launcher layer](../../crates/kylver-shell-harness/src/layers.rs) uses `RenderMode::Component`, whose [pin renderer](../../crates/kylver-shell-ui/src/start_menu/view/pinned.rs) selects `pinned_grid` before checking `PinnedLayout::List`. Testing production launcher and Settings required separate drivers. | `layers.rs` calls `StartMenu::view` instead of `StartMenu::into_rune_panel()`; `pinned.rs` checks `mode == RenderMode::Component` ahead of `PinnedLayout::List`; `kylver-shell-harness` does not link `kylver-settings`. | Mount production `PanelDriver`s (`StartMenu::into_rune_panel`, `CpuPanelRuntime<SettingsState>`) in `kylver-dev-driver`, fix `pinned.rs` List handling, and record the active view/renderer in every trace. |
| Removing a window above the selected result redirected Enter. One pixel of pointer movement also changed the keyboard target ([#420](https://github.com/wmfeht/kylver-de/issues/420), [#421](https://github.com/wmfeht/kylver-de/issues/421)). | Focus, selection, and Enter target were not separated cleanly; row indices shifted on refresh. | Expose `focused_window`, `keyboard_owner`, `pointer_target`, `selected_item`, and `blocking_modal` independently. Bind references to stable item identity, never row index or pointer position. |
| Compositor cannot distinguish security modals (`kylver.polkit`, `kylver.portal-picker`) from non-security modals (e.g. wallpaper picker), and `CaptureManager` only blocks on full session lock. | All Luau modals share the single `luau-modal` panel with `PanelRole::Modal` and no `protected` protocol bit. | Add `kylver_shell_panel_v1.set_protected(uint)` so the compositor enforces capture exclusion, inspection denial, and input isolation on Polkit, PortalPicker, and agent consent modals identically to `ext-session-lock-v1`. |

### Boundaries and non-goals

This architecture covers Kylver first-party surfaces, compositor-owned objects, and explicitly authorized integration with third-party applications. It does **not**:

- Grant arbitrary shell execution or expose raw `ControlRequest` verbs over agent stdio/MCP.
- Embed an LLM planner, HTTP client, PipeWire, or test fixtures inside `kylver` compositor or `kylverctl`.
- Enable live control by default: `kylver-broker` starts with zero active grants and denies every live request until trusted human consent is obtained.
- Break existing one-shot `kylverctl` commands, `--json` output, or `kylver-shell-harness` CLI flags.

---

## 2. Finalized architectural decisions

This section resolves all four open design questions from the initial draft and establishes the exact process, crate, and protocol boundaries.

### 2.1 First-class user feature vs. dev-only test driver packaging

Separate the **user-facing automation stack** (shipped in standard installations and Arch packages) from the **dev-only offline fixture & scenario driver** (uninstalled workspace dev crate), while unifying both behind the exact same `kylver-protocol::automation` JSONL contract:

```mermaid
flowchart LR
    Agent["User / Agent / Script / MCP"] --> Ctl["kylverctl drive (--stdio | <verb>)\n(Layer 4, tiny sync CLI)"]
    Mcp["kylver-mcp (optional adapter)"] --> BrokerSock

    subgraph Shipped["Shipped User Session (xtask / PKGBUILD)"]
        Ctl -->|"Unix JSONL"| BrokerSock["Broker Session Socket\n(0600, sandbox-mountable)"]
        BrokerSock --> Broker["kylver-broker\n(systemd/kylver-broker.service)"]
        Broker <-->|"Privileged broker IPC"| Comp["kylver Compositor"]
        Broker <-->|"Consent modal & semantic bridge"| Shell["kylver-shell"]
        Broker <-->|"AT-SPI / Portal"| Apps["kylver-settings & 3rd-party apps"]
    end

    subgraph DevOnly["Dev-Only Testing (not installed by xtask)"]
        Ctl -.->|"--socket (offline/isolated)"| DevDriver["kylver-dev-driver\n(Shell + Settings offline fixtures,\nvirtual clock, .jsonl scenarios)"]
        Harness["kylver-shell-harness\n(--snap, --tree, --strip, --video)"]
    end
```

| Binary / Crate | Shipped to users? | Role | Dependency & layering rule |
| --- | --- | --- | --- |
| `kylver-protocol` (`automation` module) | Library (Layer 0) | Canonical versioned JSONL wire types (`Hello`, `Request`, `Reply`, `ErrorCode`, `TargetRef`, `Observation`, `ControlMap`, `DoctorAutomationReport`, `OutcomeStrength`). | Pure Rust, `unsafe_code = "deny"`, zero Rune / Wayland / Smithay / `tokio` / `zbus`. |
| `kylverctl` | **Yes** | First-class user CLI: `kylverctl drive --stdio`, `kylverctl drive <verb>`, `kylverctl doctor --automation --json`. | Tiny synchronous CLI (`clap`, `serde_json`, `kylver-protocol` `default-features = false`, `kylver-tokens`). Never adds `tokio`, `zbus`, Rune, or Wayland client crates. |
| `kylver-broker` | **Yes** | First-class user session daemon (`systemd/kylver-broker.service`) mediating live grants, opaque references, redaction, file exports, `--dry-run` rehearsal, `--journal`, AT-SPI, and optional Decisions API. | Layer 4 binary: `tokio`, `zbus`, `kylver-protocol`, `kylver-tokens`, `image`/`png`, optional HTTP client for Decisions API. Never links `kylver-gpu`, `kylver-ssd`, `kylver-compositor`, `pipewire`, `libspa`, `kylver-shell-ui`, or test fixtures. |
| `kylver-mcp` *(optional)* | Opt-in user binary | Thin stdio MCP adapter mapping MCP tool calls 1:1 onto `kylver-broker` JSONL operations (`desktop.snapshot`, `ui.inspect`, `ui.act`, `ui.screenshot` via `delivery: "handle"` + `image.read`, etc.). | Stateless protocol translator; holds zero authority beyond its broker session socket. |
| `kylver-dev-driver` | **No** (dev-only) | Persistent offline & isolated scenario driver composing `kylver-shell-ui` production `PanelDriver`s (`StartMenu::into_rune_panel`, `LuauPanelSurface`, `StatusBar`) and `kylver-settings` (`SettingsState` + `InMemorySettingsHost`), virtual clock, intercepted effects, and `.jsonl` scenario runner. | Added to workspace `Cargo.toml` and `deny.toml` wrapper lists; excluded from `xtask` and `PKGBUILD`. `kylver-settings` gates its `wayland_app` module behind a default `wayland` feature so offline consumers stay lean. |
| `kylver-shell-harness` | **No** (dev-only) | Existing Rune headless visual tooling (`--snap`, `--tree`, `--script`, `--crop`, `--strip`, `--video`, `--trace`, `--scene`). | Unchanged CLI and zero `kylver-settings` dependency. Shares fixture builders cleanly with `kylver-dev-driver`. |

### 2.2 Live trust boundary, broker ownership, and client isolation

Same-UID checks (`SO_PEERCRED` on `$KYLVER_SOCKET`, `GetConnectionUnixUser` on session D-Bus) cannot confine an untrusted agent running with ambient access to the user's runtime directory. Live authority is therefore split across four explicit boundaries:

1. **Trusted Broker (`kylver-broker`):**
   - Runs as a dedicated `systemd --user` service (`systemd/kylver-broker.service`, `PartOf=kylver-session.target`, `After=kylver.service kylver-shell.service`).
   - Exposes two distinct endpoints:
     - **User-local control socket** (`$XDG_RUNTIME_DIR/kylver-broker.sock`, `0o600`, same-UID `SO_PEERCRED`): used by `kylverctl drive` and `kylverctl doctor --automation` for user-initiated sessions and to **mint confined per-session sockets** (`$XDG_RUNTIME_DIR/kylver-agent/<session-id>/broker.sock`, `0o600` inside a `0o700` session dir) for sandboxed agents.
     - **Confined per-session socket**: mounted alone into a sandboxed agent's mount namespace (alongside an optional per-session `exports/` dir for `delivery: "file"`). Bound at creation to a single `session_id`, caller metadata, and initial grant ceiling; closing or revoking unlinks the socket and export dir immediately.
   - Connects to `kylver` compositor over a dedicated authenticated **broker channel** (verified by compositor via `SO_PEERCRED` same-UID + canonical `/proc/<pid>/exe` match against `--broker-bin`, mirroring `ExternalSystemd` shell authentication in `crates/kylver-compositor/src/shell_protocol/peer.rs`). Regular `$KYLVER_SOCKET` clients cannot forge broker commands.
   - Connects to `kylver-shell` (via session D-Bus `org.kylver.Shell.AgentConsent` / compositor-relayed channel) to present consent prompts and query first-party Rune semantic trees & authoritative `ServiceHub` state.
   - Owns the opaque session-bound reference table, capability enforcement, response redaction, `delivery: "file"` export cleanup, rehearsal engine, allowlisted NDJSON `--journal`, AT-SPI client, and optional Decisions API client.

2. **Trusted Consent UI (`kylver-shell`):**
   - Adds `AgentConsentService` in `kylver-services` (mirroring `PortalPickerService` in `crates/kylver-services/src/portal_picker.rs` with caller UID + broker peer verification) and auto-modal `kylver.agent-consent` in `kylver-shell-core` (`auto_modal.rs`).
   - Before showing any security modal (`kylver.polkit`, `kylver.portal-picker`, `kylver.agent-consent`), `kylver-shell-core` invokes `kylver_shell_panel_v1.set_protected(1)` and clears it (`set_protected(0)`) only after the modal closes and a non-sensitive frame commits.
   - Consent dialog displays: caller identity, client isolation class (`sandboxed` vs. `local-unconfined`), requested capabilities grouped by risk (`inspect`, `capture`, `semantic_act`, `window_manage`, `foreground_input`), target scope (surface/window/device), duration/TTL, and explicit **Allow** / **Deny** buttons with keyboard-safe focus (defaulting to Deny, never auto-approvable by synthetic input). Wire comprehensive grants end-to-end while keeping the initial approval UX coarse until revisited.

3. **Final Enforcement Point (`kylver` compositor):**
   - Enforces **protected surface exclusion** across all capture paths (`CaptureManager`, `wgpu_readback`, `zwlr_screencopy`, `ext-image-copy-capture-v1`), inspection snapshots, and synthetic input whenever `core.is_locked()` or any `protected == true` shell panel (or protected client dialog) is mapped/occluding.
   - Tracks a monotonic **`structural_revision: u64`** incremented on every window map/unmap/move/resize/z-order/modal/workspace/output-topology/lock transition.
   - Displays a **compositor-owned activity indicator** (reserved status badge + subtle border/pill rendered in the compositor's trusted overlay pass or protected bar indicator) whenever `kylver-broker` reports an active live grant, wired to an unconditional **physical stop trigger** (clicking the indicator or pressing the compositor-handled emergency stop chord, e.g. `Super+Escape` while a grant is active) that immediately revokes all active grants and drops synthetic grabs.
   - Distinguishes **physical input** (DRM `libinput` / nested `winit` events) from **broker-injected synthetic input** so STOP badge clicks and `Super+Escape` are strictly human-triggered and synthetic input never fires live global shortcuts. Do not abort sequences on physical pointer jitter or unrelated user input so the model stays compatible with future hidden agent workspaces where the user works concurrently. Explicit STOP revocation, session lock, focus/modal/topology violation, disconnect, or expiry immediately cancels active `input.perform` or `sequence` execution, releases all synthetically held keys/buttons (reusing `prepare_seat_for_exclusive_overlay` cleanup in `crates/kylver-compositor/src/state/shell_panels.rs`), and notifies `kylver-broker`.

4. **Client Isolation Model (`sandboxed` vs. `local-unconfined`):**
   - **Confined live agent (`isolation: "sandboxed"`):** Launched via a helper (`kylverctl drive --sandbox -- <cmd>` or external sandbox such as `bwrap` / Flatpak / `systemd-run` private mount+IPC namespace) receiving **only** the broker-minted session socket (`KYLVER_BROKER_SOCKET`) and optional per-session `exports/` mount, with `$WAYLAND_DISPLAY`, `$KYLVER_SOCKET`, `$DBUS_SESSION_BUS_ADDRESS`, and user `$HOME` absent from the sandbox namespace.
   - **Local developer/user CLI (`isolation: "local-unconfined"`):** Direct `kylverctl drive --stdio` in the user's ambient session. Still requires user consent, enforces protected surfaces, displays the activity indicator, supports revocation, `--dry-run`, and `--journal`, and refuses `foreground_input` grants unless explicitly enabled for local debugging via an opt-in consent warning or confined sandbox.

### 2.3 Backend presentation evidence matrix

Every mutation and observation reports an explicit **`OutcomeStrength`** drawn from a strict ordering, and the initial `hello` handshake advertises `max_outcome_strength` for the active environment and backend. Requesting `require_strength` stronger than the backend supports fails preflight with `{"code": "unsupported", "max_strength": "..."}`—never silently downgrading.

| Environment / Backend | Max `OutcomeStrength` | Exact evidence in `kylver-de` | Pixel screenshot support | Requesting stronger guarantee |
| --- | --- | --- | --- | --- |
| **Live / Isolated DRM** (`backend/drm`) | **`presented`** | Hardware `DrmEvent::VBlank` in `promote_vblank_slot_frame` (`backend/drm/session_events.rs`) with `(vblank_seq, vblank_ts)`, `wp_presentation_feedback` (`HwClock \| HwCompletion \| Vsync`), and per-output `PresentedFrame` correlation of included `(PanelId, frame_seq)` and `(WindowId, surface_commit)`. | Real GPU `wgpu_readback` / `ext-image-copy-capture-v1` correlated to `vblank_seq`. | N/A (strongest level). |
| **Live / Isolated Nested** (`backend/nested`) | **`composited`** | Single-pass `wgpu` scene render (`backend/nested/render.rs`) + `wgpu_readback` + `wgpu::Surface::present()` + `flush_frame_dones()`. Host compositor scanout is opaque (`wp_presentation_feedback` has `Kind::empty()`, `seq = 0`). | Real GPU `wgpu_readback` correlated to `composited_frame_id`. | `require: "presented"` → `unsupported` (`max_strength: "composited"`). |
| **Isolated Headless** (`backend/headless`) | **`committed`** | Wayland protocol commit + `KylverState` routing/focus/modal/hit-test state + `ack_headless_shell_frames()`. No GPU pass runs; `capture/headless.rs` returns a solid slate placeholder. | `unsupported` (solid placeholder is never returned as real UI pixels). | `require: "composited"` or `"presented"` → `unsupported` (`max_strength: "committed"`). |
| **Offline Driver** (`kylver-dev-driver`) | **`rendered_offline`** | Deterministic CPU Rune runtime (`FontSmoothing::Off`), real offscreen RGBA buffer, and intercepted `ShellAction` / `InMemorySettingsHost` / offline `ServiceHub` state. Tagged `environment: "offline"`. | Real CPU Rune RGBA PNG correlated to `(semantic_revision, offline_frame_id)`. | Live `presented` / `composited` → `unsupported`. |

**Required DRM backend fix:** `flush_panel_frame_dones_for_output` currently flushes `state.shell.flush_frame_dones()` and `state.rune_surfaces.flush_frame_dones()` globally across all outputs. Extend `PresentedFrame` (`crates/kylver-compositor/src/backend/drm/runtime.rs`) to carry the output-scoped list of `(PanelId, frame_seq)` and `(WindowId, surface_commit)` included in that CRTC flip, and flush/report presentation records per `OutputId`.

### 2.4 Staged live rollout and foreground-input promotion criteria

Live capabilities unlock strictly in order, each gated by automated verification:

1. **Read-only single-surface inspection:** `hello`, `desktop.snapshot`, `ui.inspect`, `ui.find`, `ui.wait`, `doctor --automation`, consent modal, protected-surface exclusion, and instant revocation. Zero mutations, zero screenshots.
2. **Narrow semantic mutations:** `window.manage` (explicit target window + destination only) and `ui.act` for `audio.set_muted` (desired-state on one bound device ref with `unchanged` detection), plus `observe_after`, `--dry-run` rehearsal, and allowlisted `--journal`.
3. **Scoped pixel capture & annotation:** `ui.screenshot` (`file` / `inline` / `handle`), `image.read`, `ui.zoom`, `interactive` and `accessibility` annotations with `raw`/`deterministic` strategies and core opt-in `adaptive` Decisions API ranking (when configured, behind separate consent).
4. **Foreground synthetic input (`input.perform`, `sequence`) & third-party integration:** Unlocked **only** after all four promotion gates pass in automated tests:
   - Confined sandbox isolation verified (client cannot open `$KYLVER_SOCKET`, `$WAYLAND_DISPLAY`, or `$DBUS_SESSION_BUS_ADDRESS`).
   - Compositor activity indicator, emergency stop chord/badge revocation, and atomic key/button release proven on nested and DRM backends.
   - Zero wrong-target deliveries and zero protected-content disclosures across all isolated compositor, modal, hotplug, fractional-scale, rotation, and stale-frame suites.
   - Third-party AT-SPI window binding verified (`kylver-broker` remains the sole live path for both semantic and non-semantic clients; external `RemoteDesktop` + `libei` portal support is deferred separately).

---

## 3. Execution environments & scenario format

Choose the environment when opening a session. Return its `environment`, `session`, `version`, `max_outcome_strength`, negotiated `limits`, and `granted` capabilities in the `hello` reply. Bind every request, reference, capture, subscription cursor, and export file to that session. Changing environment requires opening a new session.

| Environment | What runs | What it proves |
| --- | --- | --- |
| **`offline`** | `kylver-dev-driver` hosting production Rune `PanelDriver`s (`StatusBar`, `LuauPanelSurface`, `LuauModalSurface`, `StartMenu::into_rune_panel`, `CpuPanelRuntime<SettingsState>`), fixture-backed `ServiceHub`, `InMemorySettingsHost`, virtual clock, and intercepted outgoing effects. | Layout, input handling, keyboard/pointer routing, accessibility names & actions, emitted actions, and simulated state transitions. |
| **`isolated`** | Headless or nested `kylver` instance in a private `TempDir` with its own Wayland display, control socket, broker socket, `kylver-shell`, disposable clients (e.g. `kylver-settings`), and test config. | Real multi-process routing, focus, stacking, `xdg_dialog_v1` modals, grabs, workspace/output transitions, `kylver_shell_v1` / `kylver_rune_surface_v1` lifetimes, and GPU readback/presentation (on nested). |
| **`live`** | `kylver-broker` mediating an expiring, revocable grant to the active user session. | Only outcomes confirmed by the granted services, surfaces, and compositor. |

**Strict isolation invariant:** Offline and isolated runs create private `0o700` runtime, config, data, cache, and state directories and strip `DISPLAY`, `WAYLAND_DISPLAY`, `WAYLAND_SOCKET`, `KYLVER_SOCKET`, `KYLVER_BROKER_SOCKET`, and `DBUS_SESSION_BUS_ADDRESS` (keeping a nested host window's parent display connection strictly inside the embedding process). A missing test socket, child crash, or unsupported operation fails immediately—never falling back to the user's live desktop. `kylver-shell-harness --live` remains outside this isolation guarantee.

### 3.1 Production view parity in `kylver-dev-driver`

`kylver-dev-driver` must eliminate the view divergence observed in the walkthrough:

- **Launcher:** Mount `StartMenu::into_rune_panel()` (`crates/kylver-shell-ui/src/start_menu/mod.rs`) using `RenderMode::Interactive` with Omacast / List pins ([#376](https://github.com/wmfeht/kylver-de/issues/376)), native `text_input`, `context_menu`, `ScrollBar`, and `StartMenuState::handle_fallback_key`. Also fix `crates/kylver-shell-ui/src/start_menu/view/pinned.rs` so `PinnedLayout::List` is honored even if a visual snapshot uses `RenderMode::Component`.
- **Settings:** Mount `(SettingsState, kylver_settings::view)` inside `CpuPanelRuntime<SettingsState>` backed by `InMemorySettingsHost`, exposing the host's recorded calls (`monitor_commands`, `hdr_commands`, etc.) as intercepted effects in traces.
- **Renderer telemetry:** Every snapshot and trace records `renderer: "production-panel-driver" | "component-visual"` and `view_mode` so component-only snapshots cannot be mistaken for behavioral tests.
- **Trace & replay:** Record fixture name, viewport, scale, bar edge, theme preset, virtual timestamps, input events, target resolutions, semantic revisions, observed deltas, and intercepted effects. `harness.replay` resets to a clean fixture, replays deterministically (with an optional timing-preserving mode for animations/hover/races), and reports the first divergence.

### 3.2 Scenario file format (`.jsonl`)

Adopt [Strata's JSON Lines scenario pattern](https://github.com/wmfeht/strata/blob/f1e0c73792835b311f3468b7ff7bf390735b0822/.agents/skills/qa-scenarios/reference.md) for regression tests stored under `tests/scenarios/<domain>/<name>.jsonl`. One behavior per file.

#### Header line (line 1, required)

```json
{
  "version": 1,
  "scenario": "mute-preserves-volume",
  "host": "offline",
  "fixture": "rich",
  "variants": [
    {"id": "wide", "size": [1440, 900], "scale": 1.0, "edge": "top"},
    {"id": "compact", "size": [800, 600], "scale": 1.0, "edge": "top"},
    {"id": "left", "size": [1024, 768], "scale": 1.0, "edge": "left"}
  ]
}
```

- **`host`:** Only `"offline"` and `"isolated"` (with `"backend": "headless" | "nested"`) are valid. Preflight **rejects `"live"`** before opening any socket.
- **`variants`:** Optional array of variant overrides (`id`, `size`, `scale`, `edge`, `theme`, `outputs`, `launcher_pins`). Each variant expands into an independently selectable `<scenario>/<id>` run on a clean fixture. Duplicate variant IDs fail preflight.

#### Command vocabulary (lines 2..N, frozen minimal core)

Keep the initial scenario vocabulary small and Kylver-specific:

| Command | Semantics |
| --- | --- |
| `remember` | Bind a run-local alias (`as`) to a resolved entity (`device`, `window`, `output`, `control`) before mutations; resolved afresh on replay. |
| `click` | Deliver pointer click through the production input path (`input.perform`). Requires a unique target; never falls back to semantic `activate`. |
| `activate` | Invoke a semantic action (`ui.act`: `click`, `set_muted`, `set_value`, `set_checked`, `select`, `reveal`). Never synthesizes pointer input. |
| `type` / `key` / `pointer` / `drag` / `scroll` | Bounded low-level input through `input.perform`, including modifier chords (`{"key": "s", "mods": ["ctrl"]}`) and pointer jitter tests ([#421](https://github.com/wmfeht/kylver-de/issues/421)). |
| `window` | Explicit `window.manage` action (`focus`, `close`, `move_workspace`, `move_output`, `toggle_float`, `stash`, `unstash`) naming a remembered window alias. |
| `desktop` | Explicit `desktop.manage` action (`switch_workspace`, `set_layout`, `cycle_layout`, `overview`, `launcher`) for deterministic layout and navigation tests. |
| `wait` | Bounded poll until predicate holds (including `settled: true` for spring reconciler completion, with `timeout_ms` and diagnostic `message`). Fails and stops dependent steps on timeout. |
| `expect` | Single-shot assertion recording failure without aborting independent subsequent assertions (including `desired_bounds_logical` / `visual_bounds_logical` layout geometry checks). |
| `settle` | Advance virtual clock / wait for animations only when hit targets are moving (never used as a blind sleep). |
| `tick` | Advance offline virtual clock by explicit `ms` (offline-only; rejected in isolated). |
| `fault` | Inject deterministic test fault (`suppress_service_update`, `remove_window`, `hotplug_output`, `change_default_device`, `open_modal`, `delay_reply`) — offline/isolated only. |
| `snap` | Capture annotated or plain screenshot/crop for visual/control-map assertions. |

#### Example: `tests/scenarios/audio/mute-preserves-volume.jsonl`

```jsonl
{"version":1,"scenario":"mute-preserves-volume","host":"offline","fixture":"rich","variants":[{"id":"wide","size":[1440,900]},{"id":"compact","size":[800,600]},{"id":"left","size":[1024,768],"edge":"left"}]}
{"remember":{"device":"default_output"},"as":"speakers"}
{"wait":{"device":{"ref":"speakers","muted":false,"volume_pct":68}},"message":"the fixture starts with audible speakers at 68%"}
{"click":{"key":"luau-bar:kylver.audio:audio_bar_btn","within":{"surface":"bar"}}}
{"wait":{"visible":{"role":"button","name":"Mute default output","within":{"surface":"audio"}}},"message":"Audio offers Mute"}
{"click":{"role":"button","name":"Mute default output","within":{"surface":"audio"}}}
{"wait":{"device":{"ref":"speakers","muted":true}},"message":"the original speakers become muted"}
{"wait":{"visible":{"role":"button","name":"Unmute default output","within":{"surface":"audio"}}},"message":"Audio reflects the muted state"}
{"expect":{"device":{"ref":"speakers","volume_pct":68}},"message":"muting preserves the volume"}
```

#### Preflight validation & failure evidence

- Validate the entire `.jsonl` file before starting any host: reject unknown keys (`#[serde(deny_unknown_fields)]`), duplicate scenario/variant IDs, unresolved alias references, `host: "live"`, and empty selections.
- On failure, emit `<scenario>/<variant>:<line>` plus a self-contained failure bundle under `target/scenario-failures/<scenario>/<variant>/` containing: failing command & diagnostic `message`, expected vs. actual predicate state, resolved target & last input recipient, intercepted effects log, and relevant PNG crop (when rendered).
- Negative-control verification: every critical scenario is verified by fault-injecting a suppressed backend update (e.g. `fault: suppress_service_update`) to prove line 7 fails even if the button label updates optimistically.

---

## 4. Observation, target identity & coordinate geometry

Combine compositor state (`KylverState` / `CompositorSnapshot`), first-party shell/Settings semantic trees (Rune `Runtime::accessibility_tree()` + `SemanticRevision`), `ServiceHub` state, and (for third-party windows) AT-SPI strictly within the granted scope.

### 4.1 Observation schemas

| Record | Required fields |
| --- | --- |
| **Desktop** | `session`, `environment`, `max_outcome_strength`, `structural_revision`, `active_output`, `active_workspace`, `active_layout` (per output/workspace), `settling` (spring reconciler active), `focused_window` (nullable ref), `keyboard_owner` (`{kind, ref, surface}`), `pointer_target` (`{ref, surface}`), `blocking_modal` (nullable `{ref, protected}`), `locked`, `granted` capabilities. |
| **Surface** | Opaque `ref`, `owner` (`shell` \| `settings` \| `client` \| `compositor`), `panel_id` or `app_id`, `instance_gen`, `output` (ref + `output_epoch`), `workspace`, `bounds_logical` (`[x,y,w,h]`), `desired_bounds_logical` & `visual_bounds_logical` (for managed windows), `clipped_bounds_logical`, `floating`, `fullscreen`, `stashed`, `tab_group` (optional), `stacking_layer`, `modal_parent` (nullable ref), `input_eligible`, `protected` (never exposed with content; redacted as blocker), `semantic_revision`, `frame_id`, `renderer`. |
| **Control** | Opaque `ref`, `revision`, `role`, `name` (nullable), `name_status` (`ok` \| `missing` \| `icon-only` \| `redacted`), `value` / `range` (`{min, max, step, unit}`), `states` (`disabled`, `checked`, `selected`, `expanded`, `focused`, `offscreen`), `actions` (advertised & permitted subset), `scroll_parent` (nullable ref), `bounds_logical` / `bounds_px`, optional `test_key` (offline/isolated dev sessions only). |
| **Image** | `capture` ID, optional `parent` capture ID, `frame_id`, `source_semantic_revision`, `origin_logical` (`[x,y]`), `scale_120` (and float `scale`), `transform` (`normal` \| `90` \| `180` \| `270` \| `flipped` \| `flipped-90` \| `flipped-180` \| `flipped-270`), `preview_scale` (when downscaled via `max_width_px`), `size_px` (`[w,h]`), `image` delivery descriptor. |

Keep **focused window**, **keyboard owner**, **list selection**, and **blocking modal** strictly separate. For example, with the launcher open over a focused editor, `focused_window` remains the editor (or null if exclusive), `keyboard_owner` is the launcher search input, `selected_item` identifies the highlighted launcher result by item ID, and an open confirmation sets `blocking_modal`. Exposing both `desired_bounds_logical` and `visual_bounds_logical` alongside `settling` lets layout integration tests assert final layout placement after `ui.wait { settled: true }` without timing sleeps.

### 4.2 Opaque references & "resolve once, validate at delivery"

`kylver-broker` (and `kylver-dev-driver` in offline mode) maintains a **session-local opaque reference table**:

```rust
struct RefBinding {
    session_id: SessionId,
    owner_kind: OwnerKind,        // CompositorWindow | Output | ShellPanel | RuneControl | ServiceDevice | AtSpiNode
    owner_generation: u64,        // Bumped on surface recreate, panel remount, shell restart, device re-enum
    internal_key: InternalKey,    // WindowId | OutputId | (PanelId, AkNodeId/ItemId) | PipeWireNodeId | AtSpiPath
    bound_revision: u64,          // Semantic or object revision at resolution time
    created_at_structural: u64,   // Compositor structural_revision at bind time
}
```

Short opaque IDs (`w4`, `o1`, `s3`, `b7`, `d7`, `c8`) are allocated sequentially per session and carry **zero authority** outside their session.

1. **Find (`ui.find`):** Match within a granted scope by `{role, name}`, container/device/window predicate, or `{key}` (development sessions only). Require a unique match (`count == 1`); on `count > 1` return `ambiguous` with bounded permitted candidates; on `count == 0` return `not_found`.
2. **Bind:** Mint an opaque `ref` bound to `(session_id, owner_generation, internal_key)`. For virtualized lists (launcher results, Settings lists), bind to the underlying stable item ID, never row index. A reused row, PipeWire ID, connector name, or window title never revives an expired reference.
3. **Validate at delivery:**
   - Re-check session liveness, grant scope, and protected-surface exclusion.
   - Re-check `owner_generation` and `expected_revision` (returning `stale_target` on mismatch).
   - For first-party Rune semantic actions, enforce Rune's `SemanticActionFence::Generation(SemanticRevision)` (`crates/rune/src/a11y/semantic.rs`) so unmounted/replaced/disabled controls reject cleanly before mutating state.
   - For foreground pointer/key input, validate expected keyboard owner or compositor hit-test target (`surface_under_point_with_window` in `crates/kylver-compositor/src/state/input_hit_test.rs`), clipping, occlusion, and modal state (`state/modals.rs`). Refuse delivery if the compositor cannot guarantee the recipient.
4. **Report:** Return the actual recipient ref, outcome status, and updated revision. Semantic actions may follow a moved control whose identity and generation match; coordinate actions bound to an old capture/frame must revalidate geometry and hit target or return `stale_frame`. Reveal offscreen targets explicitly (`ui.act` `reveal`) and re-observe before clicking.

### 4.3 Coordinate mapping & native zoom geometry

All coordinate conversions share one pure Layer-0 math module (`kylver-protocol::automation::geometry`) tested across integer scales, fractional `scale_120` (125%, 150%, 175%, 200%), all eight `wl_output::Transform` orientations, multi-monitor negative/offset logical origins, and `xdg_surface::set_window_geometry` insets:

- **Capture pixel → logical desktop point:**
  1. Undo preview downscaling (`preview_scale` from `max_width_px`) to recover native crop pixel coordinates.
  2. Apply inverse `wl_output::Transform` relative to the crop/output orientation.
  3. Divide by `scale_120 / 120.0` and add `origin_logical`.
- **AT-SPI window-relative point → logical desktop point** (for third-party windows using `crates/kylver-compositor/src/state/surface_geometry.rs` `window_geometry_offset`):
  ```text
  desktop_logical = compositor_window_origin + atspi_window_relative - wayland_window_geometry_offset
  ```
- **Invalidation:** Any change to output `output_epoch`, `scale_120`, `transform`, window position/size, or `window_geometry_offset` invalidates prior captures (`stale_frame` / `stale_capture`).

### 4.4 Consistency, revisions & size caps

- **Per-surface semantic revision** (`SemanticRevision` from Rune, or per-domain service revision for audio/network/etc.) isolates unrelated ticks: a status-bar clock tick increments only the clock/bar revision and never invalidates an Audio device edit (`d7`).
- **Compositor `structural_revision: u64`** tracks scene topology (window map/unmap/move/resize/z-order/modal/workspace/output/lock). Even if a modal opens and closes between two checks, `structural_revision` advances.
- **Stream cursor:** Incremental `changes_since` queries use a per-session monotonic cursor with bounded retention; overflow or gap returns `cursor_expired`, requiring a fresh scoped snapshot.
- **Frame correlation:** Associate each shell/Settings `commit_frame(frame_seq)` with the Rune `SemanticRevision` rendered into that slot; on DRM/nested, record which `(PanelId, frame_seq)` / `(WindowId, surface_commit)` tuples entered each `frame_id`. Report both revisions if a snapshot samples them at different ticks.

---

## 5. Wire protocol (`kylver-protocol::automation`) & operations

All environments share one versioned JSON Lines protocol (`version: 1`). Every client sees only operations allowed for its environment, isolation class, and active grant.

### 5.1 Transport & framing (`kylverctl drive --stdio`)

- **Framing:** Strict UTF-8, one JSON object per `\n`. Requests execute sequentially in arrival order; one compact JSON reply flushes immediately per request. Diagnostics go exclusively to `stderr`. Unsolicited events never interleave with `stdout` replies (use `ui.wait` or `changes_since` cursor).
- **Negotiated limits** (advertised in `hello` reply):
  - `max_request_bytes`: default `65,536` (64 KiB).
  - `max_reply_bytes`: default `262,144` (256 KiB).
  - `max_inline_png_bytes`: **`49,152`** (48 KiB → at most `65,536` base64 chars; total reply including map and `\n` must also fit `max_reply_bytes`).
  - `max_sequence_steps`: default `16`; `max_sequence_ms`: default `5,000`.
  - `max_wait_ms`: default `15,000`.
- **Error envelope:** `{"id": <id|null>, "ok": false, "error": {"code": "<ErrorCode>", "message": "...", "details": {...}}}`.
  - Stable enumerated `ErrorCode` values: `malformed_frame`, `frame_too_large`, `unsupported_version`, `invalid_argument`, `unsupported`, `denied`, `revoked`, `session_locked`, `protected_surface`, `not_found`, `ambiguous`, `stale_target`, `stale_capture`, `stale_frame`, `cursor_expired`, `disabled`, `blocked`, `interrupted`, `timeout`, `image_too_large`, `request_conflict`, `unavailable`, `internal`.
- **Fatal termination:** Framing overflow, incompatible `hello` version, or loss of broker authority closes the session cleanly and exits nonzero. Normal EOF closes the session; a trailing partial line without `\n` is discarded unexecuted. Broken pipe, stalled reader, signal, or revocation cancels pending waits/input and releases all held devices on the broker/compositor side even if `kylverctl` dies (`SIGKILL`). Never reconnect or replay automatically.
- **Scenario boundary:** Live `kylver-broker` rejects scenario headers, fixture selection, virtual clock `tick`, `fault` injection, and `harness.replay` with `unsupported`.

### 5.2 Operation contract

| Operation | Contract & key parameters |
| --- | --- |
| `hello` | Handshake (`version`, optional `request: [...]` capabilities, optional `client_name`). Returns `session`, `environment`, `isolation`, `version`, `max_outcome_strength`, `limits`, `granted`, `expires_in_s`, `delivery_modes`. |
| `desktop.snapshot` | Scoped desktop overview (`scope`, optional `changes_since` cursor, optional `max_items`). |
| `ui.inspect` | Inspect a granted surface, device scope (`audio.default_output`), control `ref`, or `(capture, mark)`. Supports `depth`, `cursor`, `include_non_actionable: false` (default). |
| `ui.find` | Resolve a unique control/window/device within a granted scope (`within`, `role`, `name`, `key` in dev). Returns `ref` + `revision`, or `ambiguous` / `not_found`. |
| `ui.act` | Invoke an advertised semantic action (`activate`/`click`, `reveal`, `set_checked`, `set_value`, `increment`, `decrement`, `select`, `set_muted`). Validates `expected_revision`, optional `preconditions` (e.g. `still_default: true`), and `request_id`. Returns `accepted` / `applied` / `unchanged` plus numeric constraints/units on invalid range. Never synthesizes pointer fallback. |
| `desktop.manage` | Explicit grantable compositor navigation & layout control (`switch_workspace`, `set_layout`, `cycle_layout`, `overview` `open\|close\|toggle\|set_filter\|move_selection\|confirm_pull`, `launcher` `open\|close\|toggle`) with explicit target `output` / `workspace` where applicable. Replaces blind global `Super+...` hotkey injection without granting session power or arbitrary shell execution. |
| `window.manage` | Explicit window operation (`focus`, `close`, `move_workspace`, `move_output`, `toggle_float`, `stash`, `unstash`) requiring explicit `window` ref and explicit destination. No implicit "currently focused" fallback. |
| `input.perform` | Deliver a bounded sequence of pointer (`click`, `click_px`, `move`, `down`, `up`, `wheel`, `drag`), `text`, or `key` events—including explicit **modifier chords** (`{"key": "s", "mods": ["ctrl"], "action": "press" \| "down" \| "up"}`)—directly through the compositor's seat to any granted Wayland/XWayland window or control (`ref` or `capture`). In `live` sessions, synthetic key/chord events route strictly to the target window and never invoke compositor-intercepted global shortcuts (`Super+...` workflows, lock, power); in `isolated` tests only, `"route": "compositor"` may explicitly test keybind/workflow dispatch (rejected in `live` with `unsupported`). Revalidates before every event; stops and releases all held keys/modifiers/buttons on interruption. |
| `sequence` | Flat, bounded list of `ui.act` and `input.perform` steps against existing refs with preflight validation, inter-step `structural_revision` + focus guards, single `observe_after`, and exact zero-based completion prefix on interruption. No loops, nesting, setup, or retries. |
| `ui.wait` | Wait up to `timeout_ms` for a typed predicate (`until`, including `settled: true` for layout spring completion) or completion of an earlier `request_id`. |
| `ui.screenshot` | Capture a granted surface/window/region with optional `max_width_px`, `annotate` (`mode`, `strategy`, `labels`, `intent`, `max_marks`), and explicit `delivery` (`handle` default, `file`, `inline`). |
| `ui.zoom` | Request native source pixels for `region_px: [x,y,w,h]` relative to an earlier `capture` ID, returning a new `capture` ID, `parent`, transform metadata, and chosen `delivery`. |
| `image.read` | Bounded chunk read (`handle`, `offset`, optional `max_bytes`) for `delivery: "handle"` PNGs. Rechecks grant on every chunk; returns `next_offset: null` at EOF. |
| `doctor.automation` | Structured readiness report (broker version, protocol, AT-SPI bus/registry, granted capabilities, image delivery, input restrictions, per-window coverage). |
| `harness.replay` | Offline/isolated only: reset fixture and replay recorded trace. Rejected in live sessions. |

### 5.3 Example live stdio exchange

Stdin (sent line-by-line after reading each reply):

```jsonl
{"id":1,"op":"hello","version":1,"request":["audio.inspect","audio.set_muted"]}
{"id":2,"op":"ui.inspect","scope":"audio.default_output"}
{"id":3,"op":"ui.act","request_id":"m1","ref":"d7","expected_revision":18,"action":"set_muted","value":true}
{"id":4,"op":"ui.wait","request_id":"m1","until":{"ref":"d7","muted":true},"timeout_ms":1500}
```

Stdout:

```jsonl
{"id":1,"ok":true,"session":"s2","environment":"live","isolation":"sandboxed","version":1,"max_outcome_strength":"presented","granted":["audio.inspect","audio.set_muted"],"expires_in_s":120,"limits":{"max_request_bytes":65536,"max_reply_bytes":262144,"max_inline_png_bytes":49152}}
{"id":2,"ok":true,"ref":"d7","revision":18,"muted":false,"volume_pct":68,"actions":["set_muted"]}
{"id":3,"ok":true,"request_id":"m1","status":"accepted"}
{"id":4,"ok":true,"request_id":"m1","status":"applied","ref":"d7","revision":19,"muted":true,"volume_pct":68}
```

A read-only grant omits `set_muted` from `actions` and rejects line 3 with `{"id":3,"ok":false,"error":{"code":"denied"}}`. Repeating a fresh `set_muted(true)` on an already-muted `d7` returns `status: "unchanged"` with zero side effects.

### 5.4 Outcomes, idempotency & `observe_after`

- **Statuses:**
  - `accepted`: owner received request (never proves state changed).
  - `applied`: authoritative owner confirmed state change (e.g. PipeWire/ServiceHub/compositor state updated).
  - `unchanged`: desired-state request already satisfied; zero mutation performed.
  - `committed` / `composited` / `presented` / `rendered_offline`: visual/frame confirmation per Section 2.3.
  - `rehearsed`: `--dry-run` / `dry_run: true` completed validation with `delivered: false`.
  - `rejected`: no operation started (returns specific `ErrorCode`).
  - `interrupted`: partial prefix completed (`completed: [...]`, `stopped_before`, optional partial event count); held input released; no rollback or auto-resume.
  - `unknown`: deadline or disconnect left effect uncertain; caller must query by `request_id` and re-observe.
- **Deduplication (`request_id`):** Bounded per-session history (e.g. 256 entries, TTL = session lifetime). Re-submitting an identical `(request_id, canonical_args)` rechecks authorization before returning the cached result. Reusing a `request_id` with different arguments returns `request_conflict`. Never automatically repeat a click, toggle, launch, or deletion.
- **Combined mutation + observation (`observe_after`):** Every mutation (`ui.act`, `input.perform`, `window.manage`, `desktop.manage`, `sequence`) accepts `observe_after: "none" | "desktop" | "ui" | "screenshot"`, optional `until` + `timeout_ms`, and optional `observation` settings:
  1. Preflight both mutation and observation grants before mutating.
  2. Bind observation scope to the original target before delivery so a focus jump cannot redirect a screenshot.
  3. After delivery, wait within `timeout_ms` for optional `until` and sample resulting state (requiring matching presented/composited frame for pixels).
  4. Recheck grants before returning observation data. If observation fails or is revoked after mutation succeeded, preserve `"status": "applied"` and return `"observation_error": {"code": "..."}`—never triggering a retry.

### 5.5 Guarded short sequences (`sequence`)

```jsonl
{"id":41,"op":"sequence","request_id":"q1","window":"w4","timeout_ms":1500,"steps":[{"op":"input.perform","ref":"field7","events":[{"click":true}],"expect_focus":"field7"},{"op":"input.perform","ref":"field7","events":[{"text":"Cedar Ridge"}]},{"op":"input.perform","ref":"field7","events":[{"key":"Enter"}]}],"observe_after":"ui"}
{"id":41,"ok":false,"request_id":"q1","status":"interrupted","completed":[0,1],"stopped_before":2,"reason":"modal_opened","observation":{"kind":"ui","blocked":true}}
```

1. **Preflight:** Validate every step, ref, grant, deadline, step cap, and declared transition before sending any input. Any invalid step rejects the entire request with empty prefix and zero input delivered.
2. **Inter-step & pre-event fence:** Bind target window, `structural_revision`, modal chain, input owner, and output mapping. Between steps and before each event, verify `structural_revision` is unchanged, declared `expect_focus` holds, and the grant has not been revoked or locked. Ordinary text edits and declared focus transitions proceed; any unexpected window open/close/move/resize, modal, focus change, lock, or STOP activation interrupts immediately.
3. **Interruption:** Release held input immediately, return exact zero-based `completed` indices, `stopped_before`, partial event count if mid-step, and one final observation only if still authorized. Deduplicate the entire sequence by `request_id`.

### 5.6 Annotated screenshots, control maps, delivery & zoom

#### Annotation modes & candidate selection

- `ui.screenshot` with `annotate` draws numbered outlines and leader lines onto a **private copy** (distinct from `kylverctl capture screenshot --annotate`, which launches the interactive editor) without touching desktop, clipboard, or user screenshot folders.
- [Follow-on task for numbered tags](../plans/computer-use-automation.md#scoped-capture). Place each number and its background clear of every visible control zone and other tags. If no placement fits, report the omitted tag in the control map and preserve its target binding.
- **Modes:** `interactive` (visible controls with permitted actions, optional role/action filter), `accessibility` (also flags missing/icon-only names, disabled controls, action gaps), `focus` (keyboard owner, focused control, selected item, modal blocker), `layout` (bounds, clipping, hit regions), `windows` (granted window refs, output, workspace), `diff` (changes since a prior `capture` ID in the same scope, matched by identity). Start with `interactive` and `accessibility`.
- **Strategies (`annotate.strategy`):**
  - `raw`: all permitted candidates in scope (paginated); provider auditing.
  - `deterministic` *(default)*: visibility, clipping, role, and action filtering; deduplicates redundant labels with controls; deterministic reading order; works 100% offline.
  - `adaptive` *(opt-in)*: invokes an out-of-compositor provider-independent **Decisions API** from `kylver-broker` with a redacted crop, frame/scope revisions, `max_marks` budget, optional `intent`, and compact candidate list (`id`, `role`, `name`, `state`, `bounds`, `actions`, `parent`). Broker validates returned rankings strictly against the exact input candidate IDs (rejecting forged/duplicate IDs, excess marks, or model-supplied actions/geometry), keeps `suggested_label` separate from accessible `name` and tagged `source: "model"`, reports keyboard focus/selection/blockers independent of `max_marks`, and falls back seamlessly to `deterministic` on timeout, error, or invalid output. Remote inference requires separate explicit consent; local inference is preferred. Cache only within a grant, keyed by `(scope, visual_hash, semantic_revision, intent, max_marks, provider, model, prompt_version)` with identity revalidation on reuse.

#### Image delivery modes (`delivery`)

| `delivery` | Intended caller | `image` field in reply | Rules |
| --- | --- | --- | --- |
| `handle` *(default)* | Client libraries, `kylver-mcp`, harnesses | `{"type":"image/png","delivery":"handle","handle":"p8","bytes":23615}` | Caller reads chunks via `image.read` (`offset` → `next_offset` until `null`). Grant rechecked per chunk; cached bytes purged on expiry/revocation. |
| `file` | Local driver / sandbox with private broker export dir | `{"type":"image/png","delivery":"file","path":"...","bytes":23615,"expires_in_s":30}` | Offered only when broker confines export to a broker-managed `0o700` session dir; exclusive `O_CREAT \| O_EXCL` `0o600` random filename, symlink refusal, no caller-supplied path. Published only after complete write, size check, and grant recheck. Unlinked on expiry, revocation, disconnect, and startup crash sweep (reusing `kylver-portal`'s `ThumbnailDirGuard` / `restore_tokens` atomic file patterns). |
| `inline` | Clients decoding small crops in one exchange | `{"type":"image/png","delivery":"inline","encoding":"base64","bytes":23615,"data":"..."}` | Hard cap **`49,152` PNG bytes** (`<= 65,536` base64 chars) AND total UTF-8 reply `<= max_reply_bytes`. Exceeding either returns `image_too_large` with `{bytes, limit}` and zero partial data. Never silently switches modes. |

All three modes encode identical PNG bytes away from the compositor render loop. Omitting `delivery` defaults to `handle`. Unsupported modes return `unsupported`.

#### Mark targeting & native zoom

- Each `(capture, mark)` binds to `(session_id, surface_instance, owner_generation, internal_key, revision)`. A bare integer mark without `capture` is invalid. Resolves strictly via the broker's stored map—never OCR or app-drawn numbers. Either `(capture, mark)` or the returned `ref` targets the same control with identical preconditions; `stale_capture`, `stale_target`, and `stale_frame` reject before delivery.
- `ui.zoom` accepts `capture` + `region_px: [x,y,w,h]` in pixels of that returned image, maps through stored `(preview_scale, transform, scale_120, origin_logical)`, and reads **native source pixels** (from retained source frame or verified unchanged fresh capture), issuing a new `capture` ID and transform. Rejects out-of-bounds crops, expired parent captures, moved windows, changed content/transforms (`stale_capture` / `stale_frame`). Capture never authorizes input; `input.perform` with `click_px` rechecks foreground input grant, protected regions, and live hit target.

---

## 6. Consent, security, rehearsal, journal & readiness

### 6.1 Security invariants

| Rule | Enforcement mechanism |
| --- | --- |
| **Independent grants** | `inspect`, `capture`, `semantic_act`, `window_manage`, `desktop_manage`, `foreground_input`, and `remote_decisions_api` are granted independently with explicit scope (surface/window/device) and TTL. No implicit escalation or fallback after denial. |
| **Visibility & revocation** | Compositor displays a non-spoofable activity indicator whenever any live grant exists. Clicking STOP, pressing the emergency stop chord, or locking immediately cancels queued/active work, releases held keys/buttons, and reports in-flight status (without physical pointer-jitter interrupts, preserving compatibility with future hidden agent workspaces). |
| **Fail-closed revocation** | Expiry, user stop, client disconnect, session lock (`ext-session-lock-v1`), or broker/compositor restart immediately stops delivery, purges cached images/export files, invalidates all refs and cursors, and requires a fresh grant. Never replays pending input across unlock or restart. |
| **Protected UI** | Lock screen (`ext-session-lock-v1`), `kylver.polkit`, `kylver.portal-picker`, `kylver.agent-consent` (all marked via `kylver_shell_panel_v1.set_protected(1)`), and any surface whose protection cannot be guaranteed are excluded from inspection, capture, and input. An agent can never approve its own consent modal. |
| **Consequential actions** | Session power (`QuitSession`, suspend, poweroff), destructive file/config edits, overwrites, and grant expansion are excluded from the live operation set. |
| **Privacy & redaction** | Filter before serialization across snapshots, errors, diffs, control maps, and pixels. Withhold clipboard contents, private window titles outside granted scope, notification bodies, password/secret fields (`Rune` `secure` text inputs), and raw typed content. Treat all observed UI text and pixels as untrusted data. |

### 6.2 Rehearsal (`--dry-run`) and private NDJSON journal (`--journal`)

- **Rehearsal:** `kylverctl drive --stdio --dry-run` (session-wide, cannot be weakened by a request) or per-request `dry_run: true` runs the full validation, targeting, policy, focus, and hit-test pipeline, enforces `dry_run` again at the effect delivery boundary, and returns `status: "rehearsed"`, `delivered: false`, `would_act`, refusals, and `pending_dependent_checks` (for multi-step sequences). Returns only the authorized current observation (`phase: "current"`). Grants no approval; live execution requires a new `request_id` and full re-validation.
- **Private journal (`--journal`):** Opt-in, local, append-only NDJSON file (`0o600` in private `0o700` state dir, bounded retention + explicit delete), strictly separated from `stdout` and scenario replay. Records `observe`, `act`, and `refuse` as distinct entries correlated by a broker-generated integer `call` ID.
  - **Strict field allowlist:** `at_ms`, `call`, `kind` (`observe` \| `act` \| `refuse`), `op`, `outcome`, `dry_run`, `completed_steps`, `reason` (enumerated `ErrorCode`).
  - **Forbidden fields:** Pixels, observed/typed text, keystrokes, prompts, clipboard, window titles, file paths, raw arguments, caller-supplied `request_id`, and free-form error strings.
  - Journal write failures are reported out-of-band (`journal_error`) and never convert a completed action into a failure or retry.

### 6.3 First-party & third-party accessibility integration

- **First-party Rune surfaces (`kylver-shell`, `kylver-settings`):**
  1. Enable Rune's `accessibility` Cargo feature (`rune-a11y/linux`) in `kylver-shell` and `kylver-settings` (`CpuPanelRuntime`), verifying AT-SPI registration and action delivery so screen readers work natively independent of agent grants.
  2. Wire direct internal semantic inspection & `SemanticActionFence::Generation(SemanticRevision)` action dispatch inside `kylver-shell` (over `kylver_shell_v1` / broker channel) so first-party shell panels provide exact `(surface_id, frame_seq, semantic_revision)` correlation even when AT-SPI is disabled.
  3. Fix shared control semantics in `kylver-kit`, `kylver-shell-ui`, and bundled Luau extensions:
     - `PanelSliderSpec` / `panel_slider_styled_with_phase` (`crates/kylver-kit/src/panel_ui.rs`): add `.focusable(true)`, `.on_step(...)`, `.on_step_limit(...)` (matching `crates/kylver-settings/src/controls/numeric/slider.rs`) so Rune automatically advertises `Increment`, `Decrement`, and `SetValue` whenever `range_step` is set, preserving `on_change` preview and `on_commit` semantics.
     - `CompactButton::ghost` / `pill` (`crates/kylver-shell-ui/src/luau_renderer/buttons.rs`) & `panel_action_button_frame` (`crates/kylver-kit/src/panel_ui.rs`): fall back to `tooltip` when `label` is empty or PUA-only; mark `render_panel_glyph` and `render_inline_glyph` PUA nodes `.a11y_hidden()`.
     - `extensions/kylver.audio/panel.luau` (and any other scene-audited extensions): supply explicit `a11y_label`s on icon-only buttons, stream mute toggles, and device rows.
     - `HostRuntime::handle_settings_audio_command` (`crates/kylver-shell-core/src/host/audio.rs`): verify device/stream ID existence, honor optional `require_default` precondition, and distinguish `applied` vs. `unchanged`.
- **Third-party applications (AT-SPI, compositor seat input & future `RemoteDesktop` + `libei`):**
  - `kylver-broker` binds AT-SPI applications to granted Wayland windows using PID/process metadata (`SO_PEERPIDFD` / compositor `WindowSummary.pid`), `app_id`, and `surface_geometry.rs` `window_geometry_offset` verification. Unmatched or ambiguous bindings are reported explicitly (`coverage: "ambiguous"`) and omitted from actionable marks.
  - Browser walkthrough findings (Chromium 159 / Firefox 162): frame-only coverage in Chromium without `--force-renderer-accessibility=complete` is reported honestly to the caller; Kylver never relaunches user apps or edits launchers automatically.
  - Because `kylver` owns the Wayland seat, `kylver-broker` is the sole live path for Kylver automation (with `kylver-dev-driver` for development/QA) and delivers granted `input.perform` events (pointer, text, and window-scoped modifier chords) directly to any granted Wayland/XWayland client (including non-semantic clients such as terminals, games, and WebGL paired with scaled preview + `ui.zoom`) without depending on `kylver-portal`. A default consented `org.freedesktop.impl.portal.RemoteDesktop` + `libei` implementation in `kylver-portal` is deferred independently for external XDG portal consumers and does not gate foreground input.

### 6.4 Readiness diagnostics (`kylverctl doctor --automation`) & agent ergonomics

- Extend `crates/kylverctl/src/doctor.rs` (`DoctorOptions`) with `--automation` (combinable with `--json` and `--strict`, preserving existing `pass` / `warn` / `fail` semantics).
- To keep `kylverctl` tiny (zero `tokio`/`zbus`), `doctor --automation` queries `kylver-broker` over its Unix socket via the injectable `DoctorContext` (reporting `warn` if the broker is stopped/uninstalled and `fail` on protocol mismatch or broken runtime permissions). Diagnostics never request elevated grants to complete a check.
- Checks emitted:
  - `automation.broker`: broker reachability, protocol version, isolation mode.
  - `automation.grants`: active grant summary (opaque scopes & expiry, never secrets).
  - `automation.atspi`: AT-SPI bus & registry reachability (reported by broker).
  - `automation.delivery`: supported `delivery` modes, `max_inline_png_bytes`, and private export directory health.
  - `automation.input`: foreground input gate status and STOP/release readiness.
  - `automation.windows`: per granted window, opaque ref, permitted `app_id`, provider, `coverage` (`complete` \| `frame-only` \| `unreachable` \| `ambiguous`), `bounds_usable`, supported paths (`semantic`, `annotated_capture`, `pointer`), and conditional remedies (e.g. `ACCESSIBILITY_ENABLED=1` or `--force-renderer-accessibility` for Chromium/Electron apps without dumping argv, env, titles, or page text).
- **Consistent CLI / JSONL / MCP verbs:** `kylverctl drive snapshot`, `kylverctl drive inspect`, `kylverctl drive act`, `kylverctl drive window`, `kylverctl drive desktop`, `kylverctl drive screenshot`, `kylverctl drive zoom`, and `kylverctl drive --stdio` share the exact `kylver-protocol::automation` operations (with one-shot shell verbs scoped to an explicit `--session` or ephemeral session so references never cross sessions). Ship a concise bundled agent skill covering `doctor --automation`, grants, semantic lookup, `--dry-run`, `observe_after`, `ui.zoom`, and interruption recovery.

---

## 7. Protocol & crate ownership details

Follow [Workspace Architecture](../architecture/workspace.md) and `deny.toml` layering strictly:

| Crate / Component | Concrete additions & responsibilities |
| --- | --- |
| `protocols/kylver-shell-v1.xml` | Bump `kylver_shell_manager_v1` (v10) and `kylver_shell_panel_v1` (v8): add `kylver_shell_panel_v1.set_protected(uint)`, `shell_command_fd` (for >3072 B automation payloads), and presentation `frame_id` event/ack correlation. |
| `kylver-protocol` | New Layer-0 `automation` module: versioned wire structs/enums (`desktop.manage`, `window.manage`, `input.perform` modifier chords, layout `desired`/`visual` poses), `ErrorCode`, `OutcomeStrength`, `CoordinateMapper` (`scale_120`, `wl_output::Transform`, `window_geometry_offset`), `DoctorAutomationReport`, and `ScenarioFile` schema. Keep `default-features = false` zero-Wayland/zero-tokio for `kylverctl`. |
| `kylver-kit`, `kylver-luau`, `kylver-shell-ui`, `kylver-settings` | Accessible names & PUA `.a11y_hidden()`, slider `.focusable(true)`/`.on_step`/`.on_step_limit`, `pinned.rs` List fix, Rune `accessibility` feature (`rune-a11y/linux`) in `kylver-shell` and `kylver-settings`, and optional `wayland` default feature on `kylver-settings`. |
| `kylver-shell-core`, `kylver-services` | `AgentConsentService` (`org.kylver.Shell.AgentConsent`) + `kylver.agent-consent` auto-modal; `set_protected(1)` lifecycle on `kylver.polkit`, `kylver.portal-picker`, `kylver.agent-consent`; first-party Rune semantic inspect/act dispatcher using `SemanticRevision` + `SemanticActionFence`; audio host existence/precondition/`unchanged` hardening. |
| `kylver-compositor` | `structural_revision: u64`, separated `focused_window`/`keyboard_owner`/`pointer_target`/`blocking_modal` + `desired_bounds_logical`/`visual_bounds_logical`/`settling` snapshot fields, per-panel `protected` capture/input exclusion, per-output `PresentedFrame` `(PanelId, frame_seq)` / `(WindowId, surface_commit)` tracking on DRM, compositor-owned activity indicator + emergency stop chord, STOP revocation & synthetic grab/modifier release, authenticated broker IPC channel, explicit-target `window.manage` & `desktop.manage`, and window-scoped modifier-chord injection bypassing live global shortcuts. |
| `kylver-broker` *(new Layer 4 binary)* | Standalone out-of-process daemon (`systemd/kylver-broker.service`, installed by `xtask` & `PKGBUILD`): session & grant manager, confined per-session socket minting, opaque `RefBinding` table, `request_id` dedup history, `observe_after` orchestrator, `sequence` guard, private `delivery: "file" \| "inline" \| "handle"` & `ui.zoom`, `raw`/`deterministic` annotation renderer, core opt-in `adaptive` Decisions API client, `--dry-run` rehearsal, allowlisted NDJSON `--journal`, AT-SPI bridge, and `doctor.automation` diagnostics. |
| `kylverctl` & optional `kylver-mcp` | `kylverctl drive` (`--stdio`, shell verbs, `--dry-run`, `--journal`, `--sandbox`) and `kylverctl doctor --automation --json` over sync Unix sockets; optional stateless `kylver-mcp` stdio adapter. |
| `kylver-dev-driver` *(new dev-only crate)* | Uninstalled workspace dev binary composing `kylver-shell-ui` (`StartMenu::into_rune_panel`, `LuauPanelSurface`, `StatusBar`) + `kylver-settings` (`InMemorySettingsHost`) + offline `ServiceHub` fixtures + virtual clock + `.jsonl` scenario runner + isolated compositor launcher + failure bundle writer. |
| `kylver-portal` | Retains strict `pipewire`/`libspa` quarantine; default consented `RemoteDesktop` + `libei` for external portal consumers deferred independently. |

---

## 8. Verification strategy & release gates

Pure unit tests and Tear model-based tests (`mise run test`, `mise run test-tear-all`) remain the **primary verification layer** for `kylver-core` reducer logic and Luau layout invariants. The automation driver adds end-to-end integration verification (real Wayland surfaces, SSD insets, `xdg_toplevel` configure/ack cycles, spring settling, and input/focus routing) runnable headlessly via `mise run test-compositor` and `mise run test-scenarios` (plus nested/DRM verification where GPU presentation applies):

| Area | Required acceptance evidence |
| --- | --- |
| **Accessibility & controls** | Automated audit across all 26+ shell harness scenes asserting zero clickable buttons with missing or PUA-only names and all 9 Audio/Monitor/Media sliders advertising `Increment`, `Decrement`, and `SetValue`. |
| **Audio** | Replay `mute-preserves-volume.jsonl` across `wide`, `compact`, and `left` variants; assert mute state, preserved 68% volume, Unmute label, negative-control failure when service update is suppressed, and `unchanged` on repeated `set_muted(true)`. |
| **Launcher** | In `kylver-dev-driver` (`StartMenu::into_rune_panel` with List pins), search windows, select target, fault-inject removal of an above window and pointer jitter ([#420](https://github.com/wmfeht/kylver-de/issues/420), [#421](https://github.com/wmfeht/kylver-de/issues/421)); assert `keyboard_owner`, `selected_item`, and emitted `FocusWindow` all match original window ID. |
| **Settings** | Open named display in `kylver-dev-driver` (`InMemorySettingsHost`), stage HDR, reset it; assert target ref, pending state, focus, and zero hardware writes recorded on the host. |
| **Layout integration** | In an isolated compositor (`headless` & `nested`) with 2–4 disposable Wayland clients and 1–2 outputs: drive `desktop.manage` (`set_layout` across `dwindle`, `master`, `scroll`, `floating`; `switch_workspace`; `overview`) and `window.manage` (`toggle_float`, `move_workspace`, `move_output`, `stash`/`unstash`), wait for `settled: true`, and verify `desired_bounds_logical` matches `visual_bounds_logical`, SSD insets and exclusive bar zones are respected, tiled windows do not overlap, and pointer hit-testing/focus lands on the intended window after layout transitions. |
| **Compositor & presentation** | Two disposable windows + two outputs in headless & nested compositor: workspace switch, explicit `window.manage` focus (and rejection of omitted ID), Overview selection, `xdg_dialog_v1` modal blocking, fractional scale, hotplug, replaced surface, and `structural_revision` increment on open+close. Verify backend `OutcomeStrength` ceilings (headless rejects `composited`/`presented`; nested rejects `presented`; DRM correlates `vblank_seq` per output). |
| **Hotkeys & text input** | Deliver `text` and window-scoped modifier chords (`Ctrl+...`, `Ctrl+Shift+...`) via `input.perform` to a granted Wayland client and verify the client receives exact keysyms/text while `live` synthetic `Super+...` chords never trigger compositor global shortcuts; verify isolated `"route": "compositor"` dispatch works in isolated tests and is rejected with `unsupported` in `live`. |
| **Protected surfaces & consent** | Open `kylver.polkit`, `kylver.portal-picker`, `kylver.agent-consent`, and session lock; verify compositor excludes them from screenshots, `ext-image-copy-capture-v1`, snapshots, and synthetic input. Revoke mid-drag or mid-chord via STOP, lock session: verify instant modifier/button release, stopped cursors, zero leaked bytes. |
| **Annotated capture, marks & zoom** | At 2×, verify Audio crop and 3 marks against Rune tree; activate mark 1 once, verify `d7` + Unmute, reject `set_value` on unsupported control; repeat under fractional `scale_120` and 90°/180°/270° transforms. Verify `ui.zoom` native pixels; reject stale parent, out-of-bounds crop, and post-move click. |
| **Image delivery** | Identical PNG bytes across `file`, `inline`, `handle`. Boundary tests at `49,152` and `49,153` bytes, oversized map, unavailable private dir, no silent fallback, and guaranteed file unlink on expiry, disconnect, revocation, and crash sweep. |
| **Stale refs & post-action observation** | Reuse mark 1 after second capture (`stale_capture`), replace panel (`stale_target`), change default output, revoke between `image.read` chunks (zero further bytes). Revoke capture right after successful mutation: preserve `status: "applied"` + `observation_error`, zero duplicate effects. |
| **Guarded sequence** | Invalid final step after valid click → zero input delivered. Modal opened after typing, window moved mid-drag, STOP interrupt → exact `completed` prefix, released buttons/modifiers, zero stray Enter. |
| **Rehearsal & journal** | Live vs. `--dry-run` refusals match; zero effects during rehearsal; distinct `observe`/`act`/`refuse` entries; seeded canary secrets absent from all journal/error/doctor outputs. |
| **Live stdio, readiness & recovery** | Pipe-driven `kylverctl drive --stdio` against test `kylver-broker`: flush-per-reply, denied writes, malformed/truncated/oversized frames, duplicate & conflicting `request_id`, `SIGKILL` client mid-drag (broker cleans up held input), delayed reply past deadline, and shell restart recovery. Injected `doctor --automation --json` fixtures covering `complete`, `frame-only`, `unreachable`, and `ambiguous` trees with zero config mutation. |
| **Adaptive Decisions API evaluation** | Replay recorded permitted observations (Audio, launcher, Settings, Chromium, Firefox) across `raw`, `deterministic`, and `adaptive` with labeled ground-truth targets, duplicate rows, icon-only controls, blockers, prompt-injection text, and dual intents on the same browser frame. Measure target recall at fixed `max_marks`, redundant marks, bad suggested labels, turns, latency, bytes, and timeout/forged-ID/revocation handling. Deterministic remains default until adaptive shows measurable gain with zero unauthorized disclosures or wrong-target deliveries. |

**Release gate metrics:** Track task completion, wrong-target actions, duplicate effects, screenshot fallbacks, response bytes, and model turns across the suite. Require **zero wrong-target deliveries** and **zero protected-content disclosures**. Keep physical-input UI tests permanently alongside semantic tests.
