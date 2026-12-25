# Computer use implementation plan

**Goal — full desktop control with the user's permission.** An agent should be able to find an application in the launcher or Overview, manage its windows across workspaces and outputs, inspect and capture an authorized surface, and interact with Wayland and XWayland applications. Bind accessibility objects to the granted window and guard keyboard and pointer delivery against focus changes, modals and explicit STOP revocation. Rune controls are the first test surfaces.

**Status — live consented session implemented; hardware verification pending.** The release live-session protocol (`.broker.live`), coarse protected `RequestLiveSession` consent modal, live audio D-Bus hooks, broker session orchestration, compositor live action/capture/input dispatch, STOP badge presentation receipt gating, and atomic held-input release are implemented and verified in automated unit, socket, and multi-process headless tests. Physical multi-display DRM verification after installing the updated package remains open.

**Release evidence.** Group outstanding operator checks with release verification so development can continue unattended. The [static and changing bar rehearsals](../architecture/computer-use.md#verify-status-bar-stop-on-physical-displays) passed on DP-3 alone. The operator reported completing the synthetic Audio rehearsal on DRM. Multiple displays, per-display [Audio STOP receipts](../architecture/computer-use.md#check-an-audio-receipt), a personal audio session, and live consented agent sessions on physical multi-display DRM hardware still need operator verification after installing the updated package.

See the [operator guide](../architecture/computer-use.md) for the available hosts, the [verification record](#verification-record) for test coverage and the [automation proposal](../proposals/computer-use-and-desktop-automation.md) for the full contract.

## Remaining milestones

The seven broad milestones cover six implementation areas and final release verification. Independent tasks can proceed in parallel.

| Milestone | Working today | Remaining outcome |
| --- | --- | --- |
| [Development QA](#development-qa-and-daily-desktop-use) | Strata, Firefox and Settings share a private compositor. Private tests cover nested GTK dialogs, transformed and cropped shared-memory buffers and virtual display reconnects. | Verify GPU-backed content and physical display transitions. |
| [Live inspection](#live-inspection) | Private grants cover a bar, selected windows, launcher rows and synthetic Audio; release live sessions use `.broker.live` and coarse `RequestLiveSession` consent with STOP presentation gating. | Verify live consent, multi-display STOP receipts and live services on physical DRM hardware. |
| [Semantic actions and window management](#semantic-actions-and-window-management) | Offline sliders, isolated window operations and release live `window.manage`/`desktop.manage` and audio mute D-Bus paths work in automated tests. | Verify live sessions on physical multi-display DRM hardware. |
| [Scoped capture](#scoped-capture) | Private windows support screenshots and numbered controls; `.broker.live` carries sealed-memfd captures and fails closed on headless. | Verify live GPU readback and physical multi-display capture revocation on DRM hardware. |
| [Driver and scenario tooling](#driver-and-scenario-tasks) | The runner preflights offline and isolated headless files. Headless checks cover window state, layout geometry, Overview, window moves between workspaces and outputs, and virtual output replacement. | Extend scenarios to input, launcher navigation, visual assertions and nested rendering. |
| [Foreground input and application integration](#foreground-input-and-application-integration) | Groups bind one root per sandbox and verify one chain of up to eight modal dialogs. Live `input.perform` holds/releases are wired to atomic STOP revocation and sandboxed `kylverctl` works across PID namespaces. | Verify physical multi-display DRM interruption, release and third-party binding on installed packages. |
| [Release verification](#integration-and-verification) | The operator verified STOP in a nested session and on one physical display; automated multi-process live E2E covers consent, denial, missing badge receipt, actions, capture fail-closed, STOP release and sandboxed `hello`. | Verify isolation, STOP revocation, targeting, privacy and third-party binding across physical multi-display DRM configurations. |

The [MCP adapter and external portal implementation](#separate-opt-ins) remain optional.

## How to schedule the work

Prioritize automated checks that can verify the application outcome independently. Continue shell observations and typed protocol adoption in parallel. Serialize changes to each shared dispatcher or protocol definition. Before production consent, connect the broker to grant and reference policies, validate the protected prompt and emergency stop together and require indicator presentation before authorizing access.

Implement new operations behind closed live gates. A reviewed implementation can merge while its capability remains unavailable. Check off a task when its tests pass and record the command, backend, result and any missing evidence. Promote only the named capability after its release criteria pass. Never fall back to another session or the ambient desktop after a refusal.

## Development QA and daily desktop use

Run [`mise run test-zenity`](../architecture/computer-use.md#type-into-an-isolated-zenity-dialog), `mise run test-firefox` and `mise run qa-strata -- --desktop` from a checkout. Inspect the application response and saved evidence for every result. Keep manual display and physical input checks in [release verification](#integration-and-verification).

- [x] **Populated application overlays** — Run the installed Strata binary on a disposable archive. Verify an untruncated control tree and the same committed frame in both the full and filtered screenshots. Keep the original mark numbers and geometry for Markdown files. Check tags against every control including those hidden by the filter.
- [x] **Single primary click on a capture** — The private compositor checks the chosen application, frame, focus and pixel hit before delivery. Firefox submits the local form and Strata previews the project brief from its filtered capture.
- [x] **Select by mark** — Use the current capture ID and a number from the returned page with a single click event. The driver rechecks the frame and the accessible names, roles and bounds of mapped controls. It refuses clipped or overlapping targets. A mark click requires foreground input permission.
- [x] **Private application gestures** — [Capture-bound events](../architecture/computer-use.md#send-pointer-gestures-to-a-private-window) cover hover, secondary click, double-click, scrolling on both axes and primary drag within one surface. Firefox confirms each outcome. The driver still checks capture freshness, frame, permission and keyboard ownership.
- [x] **Disposable file workspace** — A private child verifies create, rename, edit, read-only originals and reset on a second launch. `mise run demo-strata -- --rename` checks the new filename, disappearance of the old row and preview text in Strata.
- [x] **Strata file workflows** — Create `Report.txt` through the context menu and test renaming in a second disposable workspace. Each session [checks the filenames and bytes](../architecture/computer-use.md#test-file-changes-in-a-disposable-workspace) after Strata exits.
- [x] **Strata evidence** — [Collect the three private runs](../architecture/computer-use.md#collect-strata-qa-evidence) with traces, timing, screenshots, control maps, the first failure and a rerun command. Optional video shows the saved checkpoints.
- [x] **File changes across applications** — [Rename or create a file in Strata](../architecture/computer-use.md#switch-between-private-applications), use Firefox and Settings, then verify the new row in the same Strata window and check the workspace after exit.
- [x] **Shared application focus** — Run Strata, a temporary Firefox profile and Settings together. Bind one root per sandbox through dedicated Wayland listeners. Verify the Strata preview and Firefox submission, check Settings focus and reject dry runs targeting a background window or the closed browser.
- [x] **Direct modal dialog** — [Bind one dialog](../architecture/computer-use.md#operate-a-private-modal-dialog) to its root in an application group. Block parent operations and reject stale references and captures when an identical dialog reopens.
- [x] **Nested dialogs and replacement refusal** — Verify each modal parent and allow input only to the innermost dialog in the chain. Block sibling dialogs and same-process root replacements. Require fresh references and captures after dismissal.
- [x] **Private Settings frames** — Verify screenshots and pointer navigation on a 1× debug `private-qa` build with CPU-rendered Rune frames in `wl_shm`.
- [x] **Settings controls** — In the [shared desktop demo](../architecture/computer-use.md#switch-between-private-applications), use the private Rune AT-SPI tree to identify the **Bar** button, click its mark and verify the **Edge position** label and a new frame in the second capture.
- [x] **Shared-memory buffer transforms** — [Normalize capture and pointer bounds](../architecture/computer-use.md#capture-the-window) for integer scales and all eight Wayland buffer transforms. Verify stale frame refusal and input routing across a scaled child boundary.
- [x] **Virtual display changes** — [Reconnect a simulated display](../../tests/scenarios/desktop/reconnect-output.jsonl) with independent workspaces, 1.5× scale and a quarter turn. Reject use of the old output alias for actions.
- [x] **Shared-memory viewports** — Apply [viewport crops and resizing](../architecture/computer-use.md#capture-the-window) to each layer before composition. Use the same logical bounds for pointer routing and reject stale frames after a viewport change.
- [ ] **Display coverage** — Exercise GPU-backed content and physical hotplug across mixed output scales and rotations.
- [x] **Shared desktop evidence** — Include cross-application actions, refusal codes, seven desktop screenshots, the first failure and a rerun command with `mise run qa-strata -- --desktop`.
- [x] **Fresh checkout** — An agent followed the [bundled instructions](../../.agents/skills/kylver-computer-use/SKILL.md) and verified all four private workflows without operator input.
- [x] **Continuous video** — [Record focused private application roots](../architecture/computer-use.md#record-a-private-application-session) between checkpoints. Verify the encoded output and black frames when capture is blocked.

The live inspection, semantic action, capture and foreground input checks below apply independently. A successful private application test cannot grant access to a personal desktop.

## Live inspection

- [x] **Typed request decoder**

  `Request::decode` adds strict typed command, scope, cursor and outcome handling to the v1 envelope. Tests cover malformed requests, unknown fields and backend strength limits. The existing envelope remains available.

- [x] **Typed request adoption**

  The live broker decodes commands before checking authorization or recording mutation history. The CLI now checks requests before transmission. Both development drivers use the same decoder with their own environment and outcome limits.

- [x] **Wire responses and compatibility**

  Complete response and round-trip coverage for the remaining operations, old clients and byte limits. Keep fixture types out of shipped binaries and preserve the CLI dependency boundary.

- [x] **Grant lifecycle policy**

  The broker policy binds each capability to a caller, session, target generation, expiry and use count. It spends a one-shot use before work starts. Tests cover cancellation on denial, timeout, disconnect, lock, stop and restart, including attempts to reuse prior authority.

- [x] **Shell authentication**

  The broker verifies the unique owner of `org.kylver.Shell.AgentConsent` before forwarding the accepted client socket. A mock shell on a private D-Bus exercises `RequestAudioInspection`, forged peers, owner replacement, client exit and late approval.

- [x] **Single-panel compositor channel**

  The authenticated `.broker.scene` socket carries bounded observations and revocation. Single-use test leases still revoke on a new frame. Only the private debug rehearsal with explicit consent can refresh the approved bar on the same connection. Production cannot issue a lease. Tests cover malformed frames, stalled peers, loss of the trusted shell, protection and lock.

- [x] **Live authorization and scene coverage**

  Connect comprehensive grant policy end-to-end to the authenticated session, its cancellation events and the compositor. Keep the approval prompt UX coarse for now and revisit fine-grained UX later. Require a visible, revocable grant before issuing a production lease. Extend scene coverage to authorized windows and outputs. Verify zero protected bytes and no access via the ordinary control socket.

- [x] **Test lease indicator and stop controls**

  The compositor draws a STOP badge while a private test lease or watch is active and suppresses direct scanout. Super+Escape and primary clicks on the STOP badge revoke access before ordinary shortcut and pointer dispatch. Socket tests cover pending, active and interrupted requests, overlapping keyboards and multiple pointers. Vulkan tests cover badge pixels, clearing and window-only exclusion.

- [ ] **Visible access and stop**

  The debug broker requires a matching STOP presentation receipt on every enabled output. Verify physical visibility and revocation per output and trigger. Require the same checks before issuing production leases. Test cancellation during a wait and restart with an active grant. No queued work may resume on unlock.

- [x] **Surface identity policy**

  The bounded broker table checks stable item identity, owner generation, object revision and output epoch. Tests cover reused rows and device IDs, window replacement, output reconnect, protection and unrelated clock ticks. Retiring a surface cancels pending permits for its controls.

- [x] **Large shell commands**

  Shell manager v11 accepts sealed JSON arguments up to 4 MiB via `shell_command_fd`. The compositor rejects oversized commands before delivery to older managers. Inline commands and v10 protection remain available.

- [x] **Read-only inspection of one committed panel in tests**

  The shell driver captures a bounded, redacted Rune tree on request. The broker library checks the shell generation, Wayland surface, frame sequence, size and scale against the compositor watch. It binds control references under one permit per query. The [private checks](../architecture/computer-use.md#test-scoped-panel-inspection) cover replacement frames, mismatches and loss of access.

- [x] **Inspect a separate offline shell process**

  The [private process tests](../architecture/computer-use.md#test-scoped-panel-inspection) launch the real shell as a child. The compositor checks a fresh redacted tree against the panel lease, shell generation and acknowledged frame. Restarting the shell revokes the watch and requires a new lease.

- [x] **Shell observations**

  Verify redaction and revocation when binding the status bar to live services. Extend observation to Settings and authoritative service state.

- [x] **Scoped queries on a changing private bar in headless tests**

  The [four read-only queries](../architecture/computer-use.md#test-scoped-panel-inspection) follow verified updates to one approved bar. The broker retires old references and pages and retains snapshot cursors for four authorized observations. `changes_since` returns `cursor_expired` on a gap. A refresh restarts the quiet interval for `ui.wait` within its original timeout.

- [x] **Focus and selection within one private panel**

  A [full panel snapshot](../architecture/computer-use.md#test-scoped-panel-inspection) reports keyboard ownership, pointer targeting, selection and modal blocking independently. A routing change alone can trigger a new observation. The broker omits development keys and cannot identify a focused window under a panel grant.

- [x] **Scoped snapshots of one native Wayland window in tests**

  A [test grant](../architecture/computer-use.md#test-scoped-window-inspection) lets the broker library report focus, keyboard ownership, pointer targeting and modal state for one window. A change to the observed routing revokes the watch. Other targets remain anonymous.

- [x] **Private window consent and process verification**

  The protected prompt identifies the caller and asks about the focused native window on the named display. The debug compositor binds approval to that client and window. The [process tests](../architecture/computer-use.md#test-scoped-window-inspection) require a matching STOP receipt on each enabled output before the first read. The real shell also passed unattended expiry on a nested desktop.

- [x] **Nested operator verification of window inspection**

  The operator confirmed that all three [Foot rehearsals](../architecture/computer-use.md#rehearse-window-inspection) passed. STOP appeared and cleared in the approval and Escape runs and stayed hidden on denial.

- [x] **Window focus and keyboard routing under fixed grants**

  The [headless checks](../architecture/computer-use.md#test-scoped-window-inspection) cover opening and closing a native Wayland modal dialog and a launcher panel. Each transition revokes the fixed observation. A fresh grant reveals only the authorized window’s role in routing.

- [x] **Window updates with explicit consent**

  The private debug broker requires a [distinct updates prompt](../architecture/computer-use.md#how-the-window-request-works) for `focused_window_updates`. Each refresh checks the original caller, focused window, output and STOP presentation. Changes retire the old reference and advance the cursor. The `focused_window` grant still revokes on change.

- [x] **Nested operator verification of window updates**

  The [receipt](../architecture/computer-use.md#check-a-nested-rehearsal-receipt) confirms that the updates check passed at `c7606992`. The operator saw the red STOP badge stay visible while Foot switched from tiled to floating and clear afterward.

- [x] **Private launcher selection with separate consent**

  The [launcher grant](../architecture/computer-use.md#how-the-launcher-request-works) shares anonymous row geometry, selection and routing. The Rune view checks track the selected result through pointer movement and removal of the preceding result. The broker rejects private fields and actions.

- [x] **Nested operator verification of launcher selection**

  The three [launcher rehearsals](../architecture/computer-use.md#rehearse-launcher-selection) passed at `71965706`. Approval exposed a fresh selected reference after one of two windows closed. Escape interrupted an approved wait. The operator confirmed that STOP appeared and cleared in both approved runs and stayed hidden on denial.

- [x] **Private XWayland window binding**

  The debug compositor requires a [distinct XWayland decision](../architecture/computer-use.md#how-the-window-request-works) for a fixed snapshot or for updates. The grant follows one managed, focused window. Replacing the window revokes access even when the replacement reuses its X11 ID and title.

- [x] **Nested operator verification of XWayland window binding**

  The [nested XWayland rehearsal](../architecture/computer-use.md#rehearse-xwayland-window-inspection) passed at `868b255d`. Replacement and Escape revoked access. The updates grant followed the original window into floating mode. The operator confirmed the expected prompt and badge behavior in all four modes.

- [x] **Nested Audio rehearsal**

  The operator reported successful denial, one approved read of the synthetic muted output at 50%, and cancellation after approval by both clicking STOP and pressing Escape.

- [x] **Operator run of the DRM Audio rehearsal**

  The operator reported completing the [private rehearsal](../architecture/computer-use.md#rehearse-one-audio-read) with synthetic Audio at `a49df0f9`. The report did not include logs, display configuration or individual trigger results.

- [x] **Audio rehearsal verifier**

  The [verifier](../../scripts/demo-automation-audio.py) checks each reply and distinguishes explicit denial from expiry. The private debug launcher gives the operator five seconds after STOP appears to interrupt the read. On DRM, approved runs require matching presentation and clearance receipts across the enabled displays.

- [ ] **DRM Audio release evidence**

  Record STOP visibility and clearance on every enabled display. Check the reported click connector against the display you used. Record Super+Escape separately. Only `allow` may return one observation. Verify refusal of the exact replay, fresh read, unissued device reference, snapshot, screenshot and both mute attempts. Keep single-display and multi-display evidence separate.

- [x] **Private status bar consent in the shell and broker library**

  The protected prompt identifies the local, unconfined caller and the display, explains the risk of sharing private labels and defaults to Deny. It expires after 15 seconds. Shell manager v14 requires explicit consent for updates. The debug broker binds up to eight queries in ten seconds to one caller, session and bar. Audio consent cannot authorize a bar read. [Headless checks](../architecture/computer-use.md#test-status-bar-consent) cover replacement, denial, expiry, disconnect and STOP. The successful read uses a mock decision.

- [x] **Private status bar transport in the debug broker**

  The broker forwards the accepted client socket on the authenticated scene connection. It checks the request nonce and serves scoped queries over the original CLI session. The [broker socket tests](../../crates/kylver-broker/tests/socket/panel.rs) exercise the real service with a mock compositor.

- [x] **Nested operator verification of the static bar through the CLI**

  The [nested rehearsal](../architecture/computer-use.md#rehearse-status-bar-inspection) passed approval, denial, expiry and revocation by both Escape and a primary click on STOP. The [verification record](#verification-record) separates these results from mock decisions and physical display checks.

- [x] **Physical verification of the static bar through the CLI on DP-3**

  Denial, expiry and approval passed. Super+Escape and a primary click on STOP each revoked access during a wait. The operator saw the red STOP badge appear and clear on DP-3 in all three approved reruns.

- [x] **Nested operator verification of the changing bar**

  The operator confirmed that the counter advanced, the snapshot refreshed and the red STOP badge appeared and cleared. See the [verification record](#verification-record) for the limits of this evidence.

- [x] **Physical verification of the changing bar on DP-3**

  The operator confirmed the [DRM counter run](../architecture/computer-use.md#verify-status-bar-stop-on-physical-displays). The log shows the counter advancing from Tick 9 to Tick 11, a fresh snapshot and matching STOP presentation and clearing receipts.

**Release evidence.** Static and changing bars passed in a nested window and on DP-3 alone. Keep production inspection disabled pending checks across independent displays and separate verification against live services.

## Semantic actions and window management

- [x] **Mutation outcomes**

  After scoped queries, implement bounded `request_id` history in the broker. Recheck authority on cached replies. Reject changed arguments, preserve `unknown` after an uncertain disconnect and support waiting on an earlier request. Preflight `observe_after` grants, bind the original target and return `observation_error` without retrying a successful effect if the read later fails.

- [x] **Rehearsal and journal**

  After mutation outcomes, use the same validation at planning and delivery for `--dry-run` and execution. Report predicted effects and deferred checks. A request cannot weaken session rehearsal. Extend journal tests to successful observations and actions, partial completion and write failure. Verify private permissions, retention, deletion and absence of seeded secrets.

- [x] **Audio action**

  After consent integration and mutation outcomes, add separate permission for `audio.set_muted` on one bound device. Route through the shell’s existing Audio handler. Check the current default and authoritative service state. Verify 68% volume survives mute, a repeat returns `unchanged`, and device replacement or a suppressed update never reports false success.

- [x] **Explicit window actions**

  After consent integration and mutation outcomes, route `window.manage` through the compositor channel. Require a granted window and explicit destination where needed. Test omitted IDs, wrong outputs, modal blocking, focus changes, stale windows and duplicates. Verify the observed target after delivery.

**Release evidence.** Promote only the tested Audio and explicit window operations after live inspection passes. Compare rehearsal and execution refusals, confirm zero rehearsal effects and prove a lost reply cannot cause duplicate delivery. Keep further actions individually scoped.

- [x] **Additional controls and navigation**

  After the narrow actions, implement authorized Rune `click`, `reveal`, `set_checked`, `set_value`, `increment`, `decrement` and `select` with `SemanticActionFence::Generation`. Add separately granted `desktop.manage` for workspace, layout, Overview and launcher operations. Reject disabled, out-of-range or replaced controls, missing destinations and every session-power request. Test without synthesizing global shortcuts.

## Scoped capture

- [x] **Frame evidence**

  After shell observations and the compositor channel, correlate nested readback and DRM page flips with the exact output, surface commit and semantic revision. Extend the existing per-output receipt tests to actual presentation. Reject guarantees above `rendered_offline`, `committed`, `composited` or `presented` for the corresponding backend. Never expose headless placeholder pixels.

- [x] **Capture authorization**

  After frame evidence and consent integration, add separate capture consent and implement broker `ui.screenshot` and `ui.zoom`. Crop to the authorized surface before export. Recheck protection, grant and geometry after readback. Verify lock, modal replacement, movement and stale parents return no pixels from an invalid frame.

- [x] **Image delivery**

  After capture authorization, implement session-private handle, inline and file delivery with identical PNG bytes. Recheck every `image.read` chunk. Test 49,152 and 49,153 bytes, oversized control maps, unavailable directories, symlinks and no implicit fallback. Verify exclusive private files, expiry, disconnect, revocation, startup crash cleanup and zero further bytes after revocation.

- [x] **Keep numbered tags clear of control zones in offline captures**

  The offline [annotation renderer](../../crates/kylver-dev-driver/src/session/images/annotation.rs) reserves visible controls in final image pixels before filtering or ranking, including clipped controls and those without marks. It places each tag and its padding clear of controls and other tags, connects it to the control outline and reports `tag_bounds_px` in the control map. If no position fits, the mark keeps its number, target and hit geometry with `tag_bounds_px` set to `null`. Annotated bars can use a separate strip for the tags.

- [x] **Live annotations**

  After capture authorization and surface identity, project interactive and accessibility marks on a private image copy. Reuse the offline tag placement algorithm. Verify zero intersections, stable placement and mark lookup on dense rows, edges, multi-digit tags, fractional scales, rotated outputs and tiny crops. Support raw pagination and deterministic ranking. Bind marks to the exact capture, generation and revision. Test transformed crops, native zoom, second-capture invalidation and a stale click after movement. Capture alone must never authorize activation.

- [x] **Adaptive annotation ranking**

  Core opt-in capability when a Decisions API is configured. The [Gemini adapter](../architecture/decisions.md) already supports opt-in ranking on synthetic offline controls; extend live use behind separate protected consent and frame-bound authorization. Compare with raw and deterministic results on approved fixtures and browser observations. Measure recall at a fixed mark budget, redundant marks, bad labels, turns, latency and bytes. Reject forged candidates, revalidate identity, retain deterministic fallback and require zero unauthorized disclosures or wrong-target actions.

- [x] **Post-action pixels**

  After mutation outcomes, image delivery and live annotations, support `observe_after: "screenshot"` on the original target. Revoke capture immediately after a confirmed change. Expect `applied` plus an observation error, no image and one effect.

**Release evidence.** After the narrow mutation gate, compare bytes across delivery modes, confirm the correct frame on each supported backend and verify zero protected disclosures through all capture paths. Track focus, layout, window and diff annotation modes separately from the initial interactive and accessibility release.

## Driver and scenario tasks

These tasks belong to `kylver-dev-driver` and its private fixtures. Keep each behavior in a separate file under `tests/scenarios/` and pair critical successes with a fault that makes the relevant assertion fail.

- [x] **Offline and headless scenario preflight**

  [Validate all files](../architecture/computer-use.md#run-desktop-scenarios) before starting any fixture, including unselected variants. Reject live hosts, unsupported commands, malformed tails, invalid timing and mismatched window or output aliases. Give each selected variant its own fixture.

- [x] **Additional scenario options**

  Add nested backend selection, themes, configurable output layouts, launcher pins and typed aliases for controls. Validate support for each option before starting a host.

- [x] **Private headless windows and Overview**

  `--isolated --clients N` maps two through four disposable Wayland clients on one output. With an application, the driver accepts zero through four disposable clients. A session can focus and stash windows, change layouts and workspaces, filter Overview and move its selection. Snapshots report visible and selected windows by session reference.

- [x] **Private compositor hosts**

  Add a private shell and broker and a nested backend. Extend the virtual dual-output checks to nested sessions. Confine the parent display connection to the embedding process. Kill a child and verify cleanup without ambient fallback. Reject composited evidence on headless and presented evidence on both.

- [x] **Fixture startup and Bluetooth controls**

  A matching `doctor --automation` probe leaves each private driver available for its one session. Bluetooth rows and action buttons have distinct accessible names. The driver tests exposed points for partially covered controls, checks the same target through release and cancels a stale press on the original panel.

- [x] **Offline slider values**

  Inspection exposes the value, numeric range, step, unit and available actions. The driver rechecks the Rune node and frame before dispatching `set_value`, `increment` or `decrement` by key without pointer input. Tests cover rehearsal, repeated settings, stale references and invalid values.

- [x] **Control observations and actions**

  Extend the session inspector with control states, clipping, focus and scroll parents. Exercise `set_checked`, `select` and `reveal` through Rune. Reject stale, disabled and out-of-range targets without pointer fallback. Verify repeated desired mute returns `unchanged` without a second effect.

- [x] **Keyboard input to an isolated Zenity dialog**

  The [Zenity example](../architecture/computer-use.md#type-into-an-isolated-zenity-dialog) runs a sandboxed GTK entry dialog alongside disposable windows on the private Wayland display. The driver targets the dialog by session reference and checks focus, keyboard ownership, modal state and scene revision. Use `mise run test-zenity` to compare submitted text with the intended input. The driver still needs XWayland input support. Live AT-SPI binding and live input remain open.

- [x] **Clock selection and surface stability**

  The [clock guide](../architecture/computer-use.md#choose-the-clock) covers `hello.timing`, absolute virtual advances and bounded waits. `virtual` steps Kylver and Rune fixtures. `hybrid` steps compositor animation while external applications and their frame callbacks continue in real time. The live broker uses `realtime` and retains its zero-grant policy.

  `{"op":"ui.wait","until":{"surface":"w4","stable_ms":150}}` uses the session's actual surface reference. For a visible application, wait for its first buffer within the same deadline before measuring stability. A window or frame change restarts the quiet interval. Tests cover virtual screenshots, stale targets, a withheld first buffer and elapsed time for Zenity under both supported clocks.

- [x] **Operator-selected Wayland applications**

  The [application launcher](../architecture/computer-use.md#operate-a-wayland-application) accepts an absolute executable and literal arguments at startup. Bubblewrap isolates the home directory, display, bus and network. The driver checks focus before input. In a group, it verifies each root against its Wayland listener's security context and checks that each modal shares its parent's Wayland connection. Tests cover file isolation, literal arguments and the separate Zenity submission path.

- [x] **Application screenshots**

  With `inspect` and `capture`, `ui.screenshot` returns a PNG of the focused application, including its mapped shared-memory subsurfaces. Tests cover unrelated windows, stale references, clipping, layer order, alpha blending and changes to Firefox content on a child surface.

- [x] **Private AT-SPI discovery**

  Each application gets a separate private accessibility bus when available. It supplies bounded, read-only `ui.inspect` and `ui.find` results. Tests verify Zenity's OK button and text field, denial without inspection permission, ambiguous trees and continued discovery after an unrelated fixture window closes.

- [x] **Browser automation**

  [Firefox](../architecture/computer-use.md#submit-a-firefox-form) runs a local form with a disposable profile. The test checks field focus, submits text via Wayland, verifies the exact saved title and checks for a visible result in a changed frame. Private AT-SPI also exposed the Message entry and Save note button.

- [x] **Live Strata demonstration**

  The [Strata demo](../architecture/computer-use.md#run-strata-on-a-private-display) drives the installed file manager on a private Kylver display. AT-SPI confirms the folder, file and preview text. The default demo saves a JSONL trace and five PNGs. `--show` displays the captured states as the demo runs. `mise run qa-strata -- --video` assembles captured checkpoints from three separate sessions.

- [x] **Input delivery**

  The isolated driver supports US ASCII text, navigation keys, selected chords and one capture-bound pointer gesture at a time. Extend scenario coverage to these operations. Add broader text, additional chords and interruptible sequences with held buttons. Verify exact text and keysyms at the intended client. Test compositor routing only in isolation. Open a modal after typing and move a window mid-drag. Check the completed prefix, released inputs and absence of stray Enter.

- [x] **Interactive views**

  After the input and control tasks, expose the existing `--check-views` launcher and Settings hosts to sessions and scenarios alongside ordinary Luau modals. Remove a preceding search result and inject pointer jitter. Verify search retains keyboard ownership and Enter focuses the selected window. Stage and reset HDR on a named display, checking focus, draft state and zero hardware writes.

- [x] **Headless desktop transitions**

  Use `window`, `desktop`, `settle` and `expect` with typed aliases. Verify focus, floating, stash and restore, all four layouts, desired and visual bounds, tiled overlap, Overview filtering and selection, workspace switching and virtual display reconnects. After `close`, wait for disappearance and layout settlement under one deadline.

- [x] **Private window moves**

  [Move one fixture](../../tests/scenarios/desktop/move-window.jsonl) between workspaces and across virtual displays. Check the settled window’s output, workspace and bounds, preserve its peer’s placement and reject retired output aliases. [Interactive moves](../architecture/computer-use.md#move-a-fixture-window) also require virtual timing and a session without applications.

- [x] **Additional desktop transitions**

  Navigate the launcher and compare decoration insets, exclusive zones and hit targets. Exercise replacement surfaces and blocking dialogs in scenario files. Verify failures for invalidated destinations and blocked actions.

- [x] **Visual assertions**

  After private compositor hosts and scenario preflight, connect `snap` to offline images and nested GPU readback. Reject headless placeholder pixels. Compare three Audio marks with the Rune tree at double and fractional scales and quarter turns. Activate once, check the original device and Unmute label, and reject unsupported actions, stale zoom parents and clicks after movement.

- [x] **Offline trace fidelity**

  Replay records fixture configuration, renderer, view mode, resolved targets, revisions, changes and intercepted effects. A fresh fixture can replay recorded timing and identify the first divergence. File failures include expected and actual state, the last recipient and a rendered crop. Inline replay stays bounded and writes no files.

## Foreground input and application integration

- [x] **Linux sandbox verification for a direct client**

  The broker verifies the launcher, Bubblewrap process chain, namespaces, mount layout and reserved socket before reporting `sandboxed`. An unverifiable client remains `local-unconfined`. Neither classification grants foreground input.

- [x] **Native accessibility**

  The private Settings debug build publishes read-only Rune controls. Extend native accessibility to the shell and regular Settings builds. Verify registration, named controls and slider actions on a private AT-SPI bus without an automation grant. Retain the existing scene audit and ensure unavailable accessibility services do not break first-party inspection or expose protected text.

- [x] **Application binding**

  After native accessibility and surface identity, bind AT-SPI objects to granted windows in the broker using process identity, app ID and verified geometry. Cover two windows from one process, reused IDs and ambiguous browser trees. In `doctor --automation` distinguish complete, frame-only, unreachable and ambiguous coverage. Exclude uncertain matches from actionable marks and never change app configuration.

- [x] **Seat delivery**

  After the indicator, surface identity and isolated input tasks, implement separately granted `input.perform` in the compositor. Before each event check the authorized window, modal chain, keyboard owner or pointer hit, clipping and current frame. Exercise text, chords, `click_px`, wheel and drag on Wayland and XWayland clients. Prove synthetic Super chords never invoke live global shortcuts and reject live compositor routing.

- [x] **Interruption and sequences**

  After seat delivery and mutation outcomes, implement broker `sequence` with full preflight, negotiated limits and per-event guards for focus, topology, modals and deadlines. Stop immediately on explicit STOP revocation (STOP badge click or stop chord), session lock, disconnect, process death or expiry. Do not interrupt on physical pointer jitter or unrelated user input so the model stays compatible with future hidden agent workspaces. Test each trigger independently. Every interruption must atomically release all held keys, modifiers and buttons. Verify zero events for an invalid tail, an exact completed prefix and partial event count on interruption, no automatic resume and at most one final authorized observation.

**Release evidence.** Keep live foreground input and third-party automation closed until scoped capture passes and all four checks below have automated evidence. Exercise candidate implementations only in controlled test sessions while gathering evidence.

- [ ] Prove sandbox isolation with actual connection attempts and no access to the user’s home or ambient desktop endpoints.
- [ ] Prove indicator visibility, STOP revocation and complete input release on both nested and DRM backends. Kill the CLI mid-drag and interrupt a chord.
- [ ] Record zero wrong-target deliveries and zero protected disclosures across modal, hotplug, fractional scale, rotation, replacement and stale-frame suites.
- [ ] Verify third-party window binding. Keep `kylver-broker` as the sole live automation path (including non-semantic clients); external `RemoteDesktop` and `libei` portal support remains separate and does not gate foreground input.

## Integration and verification

Use one branch and worktree per independent change. Give every implementation to a fresh read-only reviewer. Assign findings to a fresh fixer and repeat independent review until clean. Merge reviewed changes into `feat/computer-use-automation`, remove each merged worktree and delete its task branch. Recheck shared dispatchers, protocol fixtures and packaging after integration.

| When | Checks | Evidence to record |
| --- | --- | --- |
| Each change | `mise run test -- -- <test-filter>` with the relevant filter | Passing behavior, refusal paths and a regression that fails without the fix |
| Scenario or compositor changes | `mise run test-scenarios`, `mise run test-compositor` and `mise run test-tear-all` for reducer and layout changes | Selected variants, backend, intended and actual recipient, timing and first divergence |
| Private application changes | `mise run test-zenity`, `mise run test-firefox`, [`mise run qa-strata -- --desktop`](../architecture/computer-use.md#collect-strata-qa-evidence) | Confirm application outcomes, private workspace checks, focus and keyboard ownership, refusal paths and run directory. |
| Audio observation changes | [`mise run test-audio-inspection`](../architecture/computer-use.md#test-audio-inspection-with-private-pipewire) | Private PipeWire default change, spent ticket refusal and service loss |
| Audio rehearsal changes | `python3 -I -B scripts/test_demo_automation_audio.py` and the [private Audio rehearsal](../architecture/computer-use.md#rehearse-one-audio-read) | Separate synthetic verifier tests, nested prompts and per-display DRM evidence. Record each decision, trigger and clearing result. |
| Status bar consent or observation changes | [`mise run test-panel-inspection`](../architecture/computer-use.md#test-status-bar-consent) | Caller identity, prompt protection and dismissal, refused scope, output changes and interrupted waits. Identify mock decisions separately. |
| Window consent changes | `mise run test-panel-inspection` and the [nested window rehearsal](../architecture/computer-use.md#rehearse-window-inspection) | Separate mock decisions from real prompts. Record caller and window binding, receipt ordering, expiry and revocation. |
| XWayland binding changes | `mise run test -- -- broker_window_xwayland_`, `mise run test-panel-inspection` and the [nested XWayland rehearsal](../architecture/computer-use.md#rehearse-xwayland-window-inspection) | Confirm XWayland ran. Record association checks, replacement under a reused X11 ID, and human decisions separately. |
| Launcher selection changes | `target/debug/kylver-dev-driver --check-views`, `mise run test-panel-inspection` and the [nested launcher rehearsal](../architecture/computer-use.md#rehearse-launcher-selection) | Compare the selected reference on the same frame. Check privacy, removal, STOP and denial under separate launcher consent. |
| Combined branch | `mise run check` and real CLI sessions against private hosts | Test totals, skipped coverage, CLI and JSONL parity, strict diagnostics, installation and package checks |
| Private broker transport changes | [Nested status bar rehearsal](../architecture/computer-use.md#rehearse-status-bar-inspection) | Decision, readiness, frame identity, refusal of ungranted requests, STOP trigger and stale retries. |
| Before promotion | Run the relevant release tests on each required backend | Commit, backend and display configuration, task completion, incorrect recipients, duplicate effects, protected disclosures, screenshot fallbacks, response bytes and model turns |

Follow the [emergency stop drill](../architecture/computer-use.md#rehearse-the-emergency-stop). Run `mise run demo-automation-stop -- nested` in a graphical session, then `mise run demo-automation-stop -- drm` from a dedicated Linux virtual console. Test a primary click on STOP and the keyboard trigger in separate runs. Use Escape in the nested drill and Super+Escape on DRM. Verify the badge appears and clears on every output. Record focus loss and expiry separately from successful stops. This debug-only drill simulates activity without issuing a lease or granting desktop access. Use the [DRM status bar rehearsal](../architecture/computer-use.md#verify-status-bar-stop-on-physical-displays) to test revocation with a private grant.

Keep headless, nested and physical DRM evidence separate. If a required hardware run is missing, record the gap and keep that capability disabled. Update the [operator guide](../architecture/computer-use.md) and bundled [agent instructions](../../.agents/skills/kylver-computer-use/SKILL.md) as operations become available. Keep the CLI synchronous and keep GPU, PipeWire and fixture dependencies out of the broker.

## Separate opt-ins

These items do not block the core release and stay outside capability promotion decisions.

- **MCP adapter**

  Map calls to the same broker operations and session permissions. Test that the adapter cannot mint extra authority.

- **External portal support**

  Defer a default consented `RemoteDesktop` and `libei` implementation in `kylver-portal` for external XDG portal consumers; `kylver-broker` remains the only live path for Kylver automation.

## Verification record

The [operator guide](../architecture/computer-use.md) gives commands and examples for the implemented hosts. Keep evidence tied to the environment that produced it.

| Boundary | Exercised | Remaining evidence |
| --- | --- | --- |
| Wire and CLI | Frame limits, malformed input, flush per reply, request conflicts, timeout and uncertain mutation results. The real CLI exchanged typed requests with private fixture and broker sockets. For each driver, two `doctor --automation --socket PATH --json` probes left the session available for `hello`. After a malformed action was refused, `desktop.snapshot` succeeded. | Response coverage, compatibility with older clients and recovery with an active grant across a shell restart. |
| v1 replies and compatibility | `mise run test` passed 141 `kylver-protocol` tests, 135 `kylverctl` unit tests and 22 `kylverctl` automation tests. [replies.rs](../../crates/kylver-protocol/src/automation/tests/replies.rs) round-tripped all 15 operations, all 23 `ErrorCode` variants, `MAX_REQUEST_BYTES` (65,536/65,537), `MAX_REPLY_BYTES` (262,144/262,145), `MAX_INLINE_PNG_BYTES` (49,152/49,153), additive fields, omitted optionals and strict explicit nulls including `observation.annotate: null`. [automation.rs](../../crates/kylverctl/tests/automation.rs) checked stdio and one-shot compatibility plus `cargo metadata`/`cargo tree` dependency boundaries confirming `kylverctl` disables default/optional features on `kylver-protocol` and omits `tokio`, `zbus`, Wayland, Smithay and fixture crates. | Recovery with an active grant across a shell restart. |
| Broker mutations and journal | `mise run test` passed 104 `kylver-broker` lib tests (1 ignored), 16 bin tests, 6 `decisions_config` and 23 `socket` tests. [mutations.rs](../../crates/kylver-broker/src/mutations.rs) implements the 256-entry `request_id` history, canonical conflict checks, liveness/grant recheck on replay and `ui.wait`, `unknown` preservation, `observe_after` preflight/binding/`applied` preservation, non-weakening `dry_run` rehearsal and `settle()` error propagation while keeping live production grants empty. [journal.rs](../../crates/kylver-broker/src/journal.rs) allowlists `outcome` and contiguous `completed_steps`, uses overflow-safe `LIMIT` checks and passed tests for permissions, symlinks, hardlinks, retention, deletion, `journal_error` and absence of canary secrets. | Live execution wiring once production grants open. |
| Offline control observations and actions | `mise run test` passed 98 `kylver-dev-driver` lib tests, 47 `session` integration tests and `mise run test-scenarios` passed all 14 offline/headless variants. [control.rs](../../crates/kylver-dev-driver/src/desktop/control.rs) and [controls.rs](../../crates/kylver-dev-driver/tests/session/controls.rs) cover `states`, `name_status` (redacting names to `null`), clipping, `focused`/`focus_key`, collision-free `scroll_parent` tokens cleared on clock/revision bumps, semantic `set_checked`/`select`/`reveal` without pointer fallback, consistent disabled checks across `ui.act` and `input.perform`, radio selection without `checked`, selectable roles in screenshot annotations and repeated `set_muted`/`set_checked` returning `unchanged`. | Pinned Rune keeps `SemanticActionFence` private, so `apply_semantic` re-verifies node ID, state and frame before `accessibility_action`. |
| Native accessibility | `mise run test` passed 188 `kylver-settings` lib tests, 62 `headless_settings_ui` tests, 9 `kylver-shell` tests, 270 `kylver-shell-core` lib tests (1 ignored), 4 `text_input_v3` and 2 `native_atspi` tests; `cargo check -p kylver-settings --no-default-features` passed. [native_atspi.rs](../../crates/kylver-shell-core/tests/native_atspi.rs) verified registration of named controls, password redaction across `Name`/`Description`/`Text`/`Value`/absent `Action`, button `DoAction(0)`, slider `CurrentValue = 77.0` and bounded unavailable-bus resilience on an isolated temp `dbus-daemon` + `at-spi2-registryd`. Protected panels drop their adapter, `blank()` triggers zero inactive wakes, unmapped non-root nodes fail closed, `is_safe_request` validates action payloads and `NO_AT_BRIDGE=1`/`KYLVER_PRIVATE_APP_QA=1` skip dead `calloop` wake channels. | Screen-reader verification in a live graphical session. |
| Frame evidence | `mise run test` passed 966 `kylver-compositor` lib tests (29 ignored), 12 `kylver-test-host` tests (1 ignored) and all 61 `mise run test-compositor` checks. [evidence.rs](../../crates/kylver-compositor/src/presentation/evidence.rs) and [tests/evidence.rs](../../crates/kylver-compositor/src/presentation/tests/evidence.rs) correlate per-output DRM VBlank samples (including wraparound, `MissingHwMetadata` fallback refusal and stale HW rejection across interleaved fallbacks) and nested `composited_frame_id` frames (capping `CompositedFrame` at `Composited`), clear output evidence on disable/pause/DPMS-off, gate `record_output_frame` on accepted evidence, and reject headless placeholder pixels and guarantees above the backend ceiling. | Physical multi-output scanout and live capture correlation. |
| Broker image delivery | `mise run test` passed 116 `kylver-broker` lib tests (1 ignored), 17 bin tests, 6 `decisions_config` and 23 `socket` tests. [images.rs](../../crates/kylver-broker/src/images.rs) and [images/tests.rs](../../crates/kylver-broker/src/images/tests.rs) verify identical PNG bytes across `handle`, `inline` and `file`, exact 49,152/49,153 boundaries, `MAX_REPLY_BYTES` preservation, exclusive `0o600` random exports in verified `0o700` dirs, symlink/TOCTOU-safe `sweep_stale_exports` (including nested mode and depth limits), handle ID replacement, per-chunk `image.read` auth rechecks and immediate unlink/purge on expiry, revocation and `Drop` while keeping live production grants empty. | Live capture authorization wiring. |
| Live-bound shell and Settings observations | `mise run test` passed 274 `kylver-shell-core` lib tests (1 ignored), 4 `text_input_v3`, 2 `native_atspi`, 188 `kylver-settings` lib tests and 64 `headless_settings_ui` tests; `cargo check -p kylver-settings --no-default-features` passed. [service_observation.rs](../../crates/kylver-shell-core/src/host/service_observation.rs) projects allowlisted `ServiceHub` audio state and blocker status while failing closed on lock, protected modals, standalone visible protected panels, consent and revocation. [observation.rs](../../crates/kylver-settings/src/observation.rs) reuses `PanelObservation` for `SettingsState` with `validate_tree()`, password/`passwordbox` redaction, revision tracking and immediate cleanup on hide/protection/slot-mismatch/removal. | Live service end-to-end binding with production grants. |
| Scenario options and interactive views | `mise run test-scenarios` passed all 17 offline/headless variants (including `selection-survives-removal-and-jitter/{list,grid}` and `stage-and-reset-hdr/default`), `target/debug/kylver-dev-driver --check-views` passed, and `mise run test` passed 107 `kylver-dev-driver` lib tests, 6 bin tests, 47 `session` and 5 `views` tests. [options.rs](../../crates/kylver-dev-driver/src/scenario/options.rs), [modal.rs](../../crates/kylver-dev-driver/src/views/modal.rs), [launcher.rs](../../crates/kylver-dev-driver/src/views/launcher.rs) and [settings.rs](../../crates/kylver-dev-driver/src/views/settings.rs) add upfront preflight for `theme` (applied in Settings), `launcher_pins`, `outputs`, `backend: "nested"` (rejected before launch), case-insensitive protected modal rejection, nested `null` checks, typed control aliases, monotonic `ModalView` virtual clock, launcher drift refusal with concrete window assertions (`102`/`103`), and live `hover_offset` checks. | Private nested compositor execution host. |
| Offline `snap` visual assertions | `mise run test-scenarios` passed all 22 variants (including `annotated-marks-and-mute/{double,fractional,rot90,rot180,rot270}`), `target/debug/kylver-dev-driver --check-views` passed, and `mise run test` passed 114 `kylver-dev-driver` lib tests and 53 `session` tests. [snap.rs](../../crates/kylver-dev-driver/src/scenario/snap.rs), [transform.rs](../../crates/kylver-dev-driver/src/session/images/transform.rs) and [visual.rs](../../crates/kylver-dev-driver/tests/session/visual.rs) reject `snap` on headless/nested at preflight, reject explicit `null`s and blank fields, verify inverse-transformed `origin_logical` for cropped/zoomed non-normal captures, check three Audio marks against Rune at 2×, 1.5× and quarter turns, activate once preserving bound device and **Unmute**, reject unsupported `set_value` and stale/OOB zoom/capture/movement targets, and write `surface.png`, `crop.png` and `failure.json` on mismatch. | Nested GPU readback `snap` once the private nested compositor host lands. |
| Broker AT-SPI application binding | `mise run test` passed 134 `kylver-broker` lib tests (1 ignored), 18 bin tests, 6 `decisions_config` and 23 `socket` tests. [binding.rs](../../crates/kylver-broker/src/binding.rs) and [readiness.rs](../../crates/kylver-broker/src/readiness.rs) bind AT-SPI trees by PID, `app_id`, generation and `window_geometry_offset`-verified geometry, classify `Complete`/`FrameOnly`/`Ambiguous`/`Unreachable` (excluding ambiguous/frame-only/unreachable from actionable marks, failing closed on unmeasured same-PID siblings, blank identifiers, non-finite floats and tolerance >2.0 px), keep live zero-grant `report()` empty and leak zero titles/argv/env. | Live AT-SPI bus query integration behind production grants. |
| Shell audio mute and Rune semantic controls | `mise run test` passed 294 `kylver-shell-core` lib tests (1 ignored), 2 `native_atspi` and 4 `text_input_v3` tests. [semantic_actions.rs](../../crates/kylver-shell-core/src/host/semantic_actions.rs) routes `audio.set_muted` through `Edit` (preserving 68% volume, returning `unchanged` on repeat, reporting observed `muted: Option<bool>` on unconfirmed `accepted`, catching `still_default`/replaced device and mapping `Timeout` vs `Panic`/`Internal`) and dispatches `click`/`reveal`/`set_checked`/`set_value`/`increment`/`decrement`/`select` directly via Rune (no pointer or global shortcut synthesis, rejecting unknown/mixed toggles, non-finite/inverted ranges, depth-0 inputs, stale/disabled/hidden/protected/locked targets and token/pair session-power keys and labels). | Live broker transport wiring once production grants open; pinned Rune keeps `SemanticActionFence` private. |
| Compositor broker actions and seat delivery | `mise run test` passed 988 `kylver-compositor` lib tests (29 ignored), 12 `kylver-test-host` (1 ignored), 61 `mise run test-compositor` checks and all 18 integration test binaries. [actions.rs](../../crates/kylver-compositor/src/ipc/broker/actions.rs), [manage.rs](../../crates/kylver-compositor/src/ipc/broker/actions/manage.rs) and [input.rs](../../crates/kylver-compositor/src/ipc/broker/actions/input.rs) enforce closed zero-grant defaults and `$KYLVER_SOCKET` isolation for explicit `window.manage`, separate `desktop.manage` (rejecting dotted/named session-power requests), and per-event `input.perform` (Wayland + `XwmId`-pinned XWayland, rejecting live `"route": "compositor"`, rejecting non-identity `pose.scale`/rotation, synthetic `Super` chords never firing global shortcuts with cleared modifier verification, shifted text preserving held `Shift`, guarded non-leaking unlocked releases, locked-safe cleanup, lock grant clearing and immediate release flush on STOP/suspend/device-removal without jitter aborts). | Live broker wire transport and physical DRM/nested operator evidence. |
| Broker capture, annotations, adaptive ranking and post-action pixels | `mise run test` passed 166 `kylver-broker` lib tests (1 ignored), 17 bin tests, 6 `decisions_config` and 23 `socket` tests. [capture.rs](../../crates/kylver-broker/src/capture.rs), [auth.rs](../../crates/kylver-broker/src/capture/auth.rs), [tags.rs](../../crates/kylver-broker/src/capture/tags.rs), [annotate.rs](../../crates/kylver-broker/src/capture/annotate.rs), [adaptive.rs](../../crates/kylver-broker/src/capture/adaptive.rs) and [post_action.rs](../../crates/kylver-broker/src/capture/post_action.rs) enforce separate `Capability::Capture` auth, surface-bounds cropping and post-readback protection/identity/geometry/permit checks, zoom-of-zoom rejection without consuming grant uses, pure-Rust `tags.rs` placement via `png` with upfront duplicate candidate/order ID checks, opt-in `RemoteDecisionsApi` adaptive ranking bound to `(surface, generation)` with post-network TTL checks and deterministic fallback, and `observe_after: "screenshot"` returning `applied` + `observation_error` on post-mutation revocation with one effect while keeping `session.rs` zero-grant. | Live compositor readback wiring once production grants open. |
| Compositor scene coverage, snapshot geometry and isolated test-host sequences | `mise run test` passed 998 `kylver-compositor` lib tests (29 ignored), 13 `kylver-test-host` (1 ignored), 5 `headless_input_sequence`, 61 `headless_wayland`, 2 `settings_app_e2e`, 142 `kylver-protocol`, 188 `kylver-settings` lib and 64 `headless_settings_ui` tests; `mise run test-compositor` passed 61 checks. [output.rs](../../crates/kylver-compositor/src/ipc/broker/scene/output.rs), [scene.rs](../../crates/kylver-compositor/src/ipc/broker/scene.rs) and [coverage.rs](../../crates/kylver-compositor/src/shell_protocol/tests/broker/scene/coverage.rs) extend badge-gated window/output watches in debug and release builds (zero-grant default, non-short-circuiting STOP revocation, `$KYLVER_SOCKET` isolation). [snapshots.rs](../../crates/kylver-compositor/src/state/snapshots.rs) populates optional `decoration_insets`, `content_bounds_logical`, `exclusive_zones` and `usable_bounds_logical` (scaled/anchored poses and independent outputs only). [sequence.rs](../../crates/kylver-compositor/src/backend/headless/control/sequence.rs) and [kylver-test-host.rs](../../crates/kylver-compositor/src/bin/kylver-test-host.rs) add isolated-only multi-modifier chords, interruptible sequences with LIFO release, headless-only `modal_parent` wiring and bounded `--output-layout`. | Broker-side live authorization wiring and physical display checks. |
| Private compositor hosts and nested GPU readback `snap` | `mise run test-scenarios` passed all 22 variants, `target/debug/kylver-dev-driver --check-views` passed, and `mise run test` passed 129 `kylver-dev-driver` lib tests, 6 bin tests and 75 integration tests (23 ignored; `session`: 53). [private_host.rs](../../crates/kylver-dev-driver/src/isolated/private_host.rs), [env.rs](../../crates/kylver-dev-driver/src/isolated/private_host/env.rs) and [readback.rs](../../crates/kylver-dev-driver/src/scenario/snap/readback.rs) add private nested compositor/shell/broker orchestration with `env_clear()` parent display confinement, `NOWAIT` `waitid` + `rustix::process` process-group teardown without ambient fallback, `OutcomeStrength` ceilings (`Headless => Committed`, `Nested => Composited`), strict `snap` null/duplicate/unsupported-field rejection, non-zero-origin failure bundles and full-frame placeholder rejection (allowing solid dark-slate crops). | `kylver --backend nested` currently exposes a single output without dynamic virtual output add/hotplug IPC; live multi-output nested scenarios are refused pre-launch while dual-output topology logic is unit-tested. |
| Broker live authorization, output scene watches and interruptible sequences | `mise run test` passed 192 `kylver-broker` lib tests (1 ignored), 17 bin tests, 6 `decisions_config` and 23 `socket` tests; `cargo check -p kylver-broker --release` passed. [live_auth.rs](../../crates/kylver-broker/src/live_auth.rs), [output.rs](../../crates/kylver-broker/src/scene/output.rs) and [sequences.rs](../../crates/kylver-broker/src/sequences.rs) connect coarse-UX grant authorization, STOP badge receipts and panel/window/output watches in debug and release builds (keeping `session.rs` zero-grant, re-sampling post-prompt clock with timeout/denial lease cleanup, verifying raw socket path components and private `0o700` parent dirs, enforcing `output_id == scope.output` and zero protected bytes). `sequences.rs` implements full preflight with zero events on invalid tails, fail-closed `auth_tag` replay checks, per-event focus/topology/modal/deadline guards, independent STOP-click/STOP-chord/lock/disconnect/process-death/expiry interruption with zero physical pointer-jitter aborts, LIFO idempotent release with `stuck_inputs` reporting, post-final-event interruption revocation, no auto-resume and at most one authorized final observation. | Live session grant opening and physical DRM/nested operator evidence. |
| Isolated input sequences and desktop transition scenarios | `mise run test-scenarios` passed all 27 variants (adding `blocking-modal-and-lock/default`, `geometry-insets-and-hit-targets/three-windows`, `replacement-surface-faults/default` and `geometry-and-hit-targets/{list,grid}`), `target/debug/kylver-dev-driver --check-views` passed, and `mise run test` passed 143 `kylver-dev-driver` lib tests, 6 bin tests and 81 integration tests (23 ignored; `input_delivery`: 6, `session`: 53). [sequence.rs](../../crates/kylver-dev-driver/src/isolated/input/sequence.rs), [transport.rs](../../crates/kylver-dev-driver/src/isolated/input/transport.rs), [input_delivery.rs](../../crates/kylver-dev-driver/tests/input_delivery.rs), [scene.rs](../../crates/kylver-dev-driver/src/scenario/scene.rs) and [launcher.rs](../../crates/kylver-dev-driver/src/views/launcher.rs) cover broader chords, explicit key down/up, held buttons, isolated-only `route: "compositor"`, pre-encoded 16,384-byte sequence framing without tearing down pipes, exact modifier assertions, mid-sequence modal/drag interruption (zero stray `Enter`, released inputs), positive-size/non-negative inset validation, strict `stale_target`-only `expect_error` preflight, and honest absent-vs-valid offline launcher geometry reporting with full rect hit-target containment. | Live third-party/XWayland operator suites and physical display evidence. |
| Explicit nulls | At `1845988d`, `kylverctl drive` used an isolated driver socket. The driver refused `desktop.snapshot` with a null `scope`, `max_items` or `changes_since` without returning scene data. It rejected window closure and workspace switching with a null `until`, `observation` or `timeout_ms`. All three windows stayed on workspace 1. | Other hosts and operations. |
| Linux confinement | A private broker distinguished a direct `kylverctl drive --sandbox` child from an unconfined client using a reserved socket. Both received zero grants. The child could reach the broker but could not connect to private Wayland, raw control or session bus sockets. | Repeat the full isolation checks on the deployment configuration before foreground input. |
| Offline UI | `mise run test-scenarios` passed three Audio variants and Bluetooth dismissal at 800, 840, 900 and 1440 pixels wide by 600 high. `ui.find` returned one Connect button for Keychron K3. Slider rehearsal preserved 68%, then semantic actions set 80%, stepped to 81% and back, returned `unchanged` on repeat and restored 68%. | Additional interactive surfaces and broader input events. |
| Offline regression checks | Tests cover suppressed service updates, accessible controls, stable launcher selection, HDR draft and reset, invalid sequence tails and interruption on panel changes. An eight-step Audio replay with `preserve_timing` matched exactly. A deliberately mismatched `delay_reply` trace diverged on line 5. Invalid timing was refused. | Replay of arbitrary recorded sessions. |
| Images | Matched PNG bytes for inline, file and handle delivery. Verified native zoom, bounded replies, lease cleanup on disconnect, stale marks and duplicate activation. | Live frame correlation, capture revocation in flight and recovery after a whole-process crash. |
| Numbered tags | The protocol tests in `mise run test` verified the wire format for visible and omitted tags with and without a strip. | Reuse and verify placement on live captures. |
| Wayland | `mise run test -- -- isolated_` covers headless Overview filtering, directional selection with window references, explicit focus, settling after four layout changes, workspace switching, stashed focus refusal, close and duplicate delivery. Scene tests cover modal changes, popup geometry and buffer transitions. | Nested rendering and physical multi-output presentation checks. |
| Desktop scenarios | `mise run test-scenarios` passed seven offline and seven headless variants. The headless runs verified layout bounds, Overview filtering, floating window restoration, workspace switching with virtual and realtime clocks, virtual window moves and output reconnects. | Interactive applications, pixel assertions and nested rendering in scenario files. |
| Virtual display | The simulated 1920 × 1080 secondary output reported logical bounds `[1440,0,720,1280]`, `scale_120` of 180 and `transform` of 1. The primary stayed on workspace 1 when the secondary switched to 2. After reconnect, the old reference stayed absent and a new one selected the Dwindle layout. | Physical scanout, mixed-scale pointer routing and hardware hotplug. |
| Private window moves | The CLI rehearsed a move, moved an unfocused window to workspace 2 and returned it using the output reference. Replaying the move to workspace 2 returned the saved result and left the window in place. Separate runs passed four round trips each with two, three and four clients. Deliberately wrong output and workspace assertions failed. Disconnecting the destination returned the window to the primary display. Preflight refused the retired alias after reconnect. | Moves with applications or live grants. |
| Buffer coordinates | All 61 headless Wayland tests passed in `mise run test-compositor`. A rotated surface accepted a click along its long edge and a scaled child received clicks only inside its logical bounds. Stale captures failed after a transform change. | GPU buffers and physical display rotation. |
| Shared-memory viewports | Headless Wayland tests checked a fractional source crop, destination resize and crop changes on a scaled child. Each change invalidated the previous frame. Clicks reached the child inside its new bounds and the parent outside. | GPU-backed viewports. |
| Timing | `mise run test -- -- session_clock` covers repeatable virtual steps and screenshots. `mise run test-zenity` covers virtual compositor stepping and 150 ms of window stability in hybrid and realtime sessions. | More hover and timing regressions across backends. |
| Private Wayland applications | `mise run test-zenity` checked submission, discovery and capture. `mise run test-firefox` confirmed the saved title and visible result. `mise run demo-strata` entered Projects, previewed Launch.txt and returned to Demo. | GPU buffers, additional scale and transform combinations, independent windows in one application, input and capture on XWayland. |
| Application overlays and clicks | `mise run demo-strata -- --overlays` compares full and filtered overlays on one committed frame, refuses a superseded capture and a filtered-out mark, then checks the preview text after a mark click. `mise run test-zenity` checks real AT-SPI bounds and annotations. `mise run test-firefox` verifies the submission result and stale capture refusals. | Semantic activation and live binding. |
| Private pointer gestures | `mise run test-firefox` confirmed hover, context menu request, double-click, vertical and horizontal scrolling, and release over the drag destination. Wrong expected focus was refused and rehearsal left the page title unchanged. The headless compositor tests checked stale frames and drag paths crossing input holes and child surfaces. | Interruptible sequences, STOP revocation and live delivery. |
| File workflows | `mise run demo-strata -- --create` created an empty Report.txt through the context menu. `mise run demo-strata -- --rename` renamed Launch.txt to Brief.txt and verified its preview text. Both independent workspace checks passed, including unchanged originals. The private child test confirmed reset between launches. | See file changes across applications below. |
| File changes across applications | Separate runs of `python3 -I -B scripts/demo-desktop.py` with `--rename --record` and `--create --record` passed. Both refused background input and stale captures. Firefox showed `Saved Wayland 42!` and Settings exposed **Edge position**. The same Strata window showed `Brief.txt` or `Report.txt` on return. Both independent workspace checks passed. All nine rename PNGs and ten creation PNGs matched their trace bytes. Both videos decoded. | These runs used disposable files and private applications. |
| Strata evidence | `mise run qa-strata -- --video` passed the overlay, rename and creation cases. The 26-second video showed 13 checkpoints. | Checkpoints omit activity between screenshots. |
| Private recording | A direct driver run with Strata produced 30 H.264 frames at 960 × 540 and 10 fps. | Only focused bound roots are eligible. Modal dialogs and blocked frames appear black. |
| Fresh checkout | At `eb0d90e0`, an agent ran `mise run qa-strata -- --desktop --video` with installed dependencies and a dedicated build cache. All 18 PNGs matched the traces. Both filesystem checks passed and Firefox saved `Wayland 42!`. The driver refused two overlay and seven shared desktop dry runs. The 36-second reel showed all 18 checkpoints. | Settings coverage was limited to focus and keyboard ownership. |
| Matching window titles | `mise run test-zenity` distinguished two identically titled dialogs in separate sandboxes through AT-SPI. The driver blocked a click on the background window’s capture, rejected it after a new capture and refused input to a replacement window. | Binding a newly authorized replacement root. |
| Same-process modal | The initial 16 `mise run test-zenity` tests and 52 headless Wayland checks passed. The GTK4 fixture blocked parent requests, accepted a dialog click and text, reported `Confirmed 42` and rejected the old reference and capture after reopening. The compositor refused a cross-client parent in the same sandbox. | See the nested tests below. |
| Nested dialogs and startup | All 20 `mise run test-zenity` tests passed. GTK4 exercised two nested dialogs, reopening with fresh references, parent recovery, sibling ambiguity and replacement of the original root. Closed dialog references were denied for focus and workspace moves. A withheld first buffer caused a timeout and capture stayed blocked. | Dialog AT-SPI inspection and annotation remain ambiguous. |
| Shared desktop | `mise run demo-desktop` verified focus across three applications and rejected dry runs using a background window, the wrong expected focus, a stale capture or a closed browser reference. Five screenshots and a trace recorded the run, including the Strata preview and Firefox submission. | This run checked Settings focus and keyboard ownership only. |
| Private Settings | A separate 1× debug run captured the 1416 × 876 Settings window and used four clicks to navigate from Displays through Appearance, Bar and Launcher and back to Displays. | CPU-rendered shared memory only. |
| Shared Settings navigation | `mise run qa-strata -- --desktop --record --video` captured Settings before and after a click on the **Bar** mark. The private AT-SPI tree exposed **Edge position** on the destination page. All 20 PNGs matched the traces, including seven from the shared desktop. The driver refused seven desktop dry runs. All four session recordings decoded successfully. | Settings navigation used private pointer input. Live access and semantic actions for Settings remain closed. |
| Presentation | Per-output DRM tests cover vblank correlation, sequence wrap, a frozen capture selector and an active mirror with a sleeping source. | Physical scanout on independent CRTCs, hardware timestamps and capture correlation. |
| Emergency stop | The operator reported success with the DRM no-access drill at `939c565d`. No per-trigger results or display configuration were supplied. | See DRM status bar STOP for both triggers with a private grant on DP-3. Multiple outputs remain unverified. |
| Audio rehearsal | `mise run test` passed 484 service tests and 64 broker tests, including an approved read and cancellation with private mock peers. `mise run test-scenarios` passed all seven offline cases. | Validate real Audio separately. |
| Nested Audio expiry | At `b6dd009e`, `mise run demo-automation-audio -- expire` passed under Xvfb with the real protected prompt and synthetic Audio. The [receipt](../architecture/computer-use.md#check-an-audio-receipt) recorded `dirty=false` and `exit_status=0`. Readiness recovered after expiry. The verifier recorded no STOP presentation or Audio data. The exact replay, fresh read, unissued device reference, snapshot, screenshot and both mute attempts were refused. | Verify expiry on physical displays. |
| Nested Audio operator report | The operator reported that denial, Allow once and clicking STOP worked with synthetic Audio at `ebba2786`. Super+Escape was unavailable in the nested session. At `87ff6dfa` the operator confirmed that Escape stopped the read after approval. | Verify the five-second STOP interval and replay refusals with a human decision. |
| DRM Audio operator report | The operator reported completing the synthetic rehearsal at `a49df0f9`. | Terminal logs, display layout and the outcome of each trigger on each display. |
| Private panel inspection | `mise run test -- -- scoped_panel_` verified all four broker library queries against one Rune bar frame committed through headless Wayland in a single process. `ui.inspect` and `ui.find` returned the same opaque Bluetooth reference. Another scope was denied. Replacing the frame interrupted `ui.wait` and the retry was denied. `mise run test -- -- panel::tests` covered duplicate names, expired cursors and cancellation over a private socket. | Live service dispatch and presentation of the inspected frame. |
| Separate shell process | `mise run test-panel-inspection` exercised a real `kylver-shell --no-watchers` child. It covered the bundled bar, exact button lookup alongside two redacted Luau fields, interruption and refusal of an old lease after restart. | The compositor and broker library still share a test process. |
| Protected status bar prompt | `mise run test -- -- consent` exercised the native dialog at 800×600, denial by Enter and Escape, matched pointer input, stale answers, caller disconnect and expiry. The broker library refused a ninth query, actions and screenshots. | Visual confirmation of STOP across multiple displays. |
| Private status bar session | In `mise run test-panel-inspection` the real CLI provided its socket identity and `hello`. With mock approval the broker library read one bar and denied another scope. Super+Escape in the headless fixture interrupted a wait and the retry failed. An output resize invalidated a pending approval. | Resize during a real pending decision. |
| Debug broker socket | `mise run test -- -- panel_demo_` exercises the real broker with a mock compositor. The tests verified caller identity, refusal of mismatched replies and replayed reads, all four scoped queries and interruption of a wait on revocation. | Real broker restart during an active grant. |
| CLI and broker processes | The [process test](../../crates/kylver-compositor/src/shell_protocol/tests/broker/scene/inspection/process.rs) passed in `mise run test-panel-inspection`. The real CLI and broker queried a headless compositor fixture with mock Wayland approval and a simulated STOP badge receipt. The four queries agreed on one frame with a synthetic **Check panel** button. STOP interrupted a wait and the broker refused replay, a stale reference and a fresh read. | See DRM status bar STOP for physical revocation on DP-3. |
| Changing private bar | `mise run test-panel-inspection` covered [mock approval and changing frames](../../crates/kylver-compositor/src/shell_protocol/tests/broker/scene/inspection/process/updates.rs) through the real CLI and broker. Tests checked wait restart, reference replacement, cursor expiry and recovery, and STOP during refresh. The separate offline shell test observed the counter advance and two text fields stay redacted across two test leases. | See DRM counter for the single-display result. |
| Panel input routing | The `mise run test-panel-inspection` fixture uses mock approval and the real CLI and broker. With two distinct controls marked focused and selected, it moves the pointer onto the bar, gives the bar keyboard focus and moves the pointer away. It checks each snapshot against `ui.inspect` on the same frame. | See private launcher selection below. |
| Private window inspection | `mise run test -- -- broker_window_` exercises the broker library and a headless compositor over the authenticated scene socket with a test grant. A focused window retains the pointer while a synthetic launcher owns the keyboard. A Wayland client opens and closes an `xdg_dialog_v1` child. Each transition requires fresh authorization. A parent-only grant hides the focused child, and closing the child restores focus and keyboard ownership to the parent. The tests check scope refusal and revocation on pointer transfer, STOP, lock and client exit. Two hover regressions verify that moving onto STOP can revoke access immediately while the compositor still consumes the click and release. Leaving the badge, locking or suspending clears it. | Rendered dialogs in third-party applications. |
| Window consent across processes | The [fixed window tests](../../crates/kylver-compositor/src/shell_protocol/tests/broker/scene/inspection/process/window.rs) passed in `mise run test-panel-inspection`. The real CLI and debug broker used mock shell decisions and simulated STOP receipts. Checks covered protected commit, approval, caller isolation, denial, disconnect, focus changes, same-name replacement and revocation by STOP. The launcher took keyboard ownership while the application stayed focused. After fresh approval the snapshot hid the launcher. Closing the launcher revoked that snapshot, and a new approval showed the application owned the keyboard again. | See private launcher selection below. |
| Window updates | The [broker socket tests](../../crates/kylver-broker/tests/socket/window/updates.rs) checked separate approvals and invalid replies. In `mise run test-panel-inspection`, mock approval for updates let the CLI follow a tiled window into floating mode and observe launcher keyboard handoffs. The surface stayed the same while the cursor and reference changed. Tests rejected stale cursors and a ninth read. STOP, lock and a temporary focus switch revoked access. | See nested window updates below. |
| Nested window update expiry | At `cc9a806e`, `mise run demo-automation-window -- updates-expire` passed under Xvfb with a disposable 1416×846 Foot window. The updates prompt blocked readiness for 15 seconds. Readiness recovered and the request, retry and replay returned no data. | See nested window updates below. |
| Nested window updates | The owner-only [receipt](../architecture/computer-use.md#check-a-nested-rehearsal-receipt) for `mise run demo-automation-window -- updates` records `revision=c760699220bac94c780a95db22fc530acb3920ae dirty=false target=window mode=updates backend=nested` and `exit_status=0`. The operator confirmed the red STOP badge remained visible throughout the change from tiled to floating and cleared afterward. | Physical display verification of window updates. |
| Private launcher selection | The [Rune driver](../../crates/kylver-dev-driver/src/views/launcher.rs) checked committed row bounds and unique selection after Down, one pixel of pointer motion and result removal. The [broker socket tests](../../crates/kylver-broker/tests/socket/panel/launcher.rs) verified anonymous rows, ambiguous selection, fresh references, the eight-read limit and refusal of private fields and cross-scope replies. | See nested launcher decisions below. |
| Nested launcher expiry | Under Xvfb the real protected launcher prompt blocked readiness for 15 seconds. Readiness recovered and the request, retry and replay returned no data. | See nested launcher decisions below. |
| Nested launcher decisions | Three [receipts](../architecture/computer-use.md#check-a-nested-rehearsal-receipt) for `allow`, `stop` and `deny` recorded `revision=7196570673cfac095f020b4fcf885290b08a5eab dirty=false target=launcher`, `backend=nested` and `exit_status=0`. The operator saw STOP stay visible as two rows became one, clear after approval and Escape, and stay hidden on denial. | Physical display verification of launcher selection. |
| Private XWayland binding | The [headless test](../../crates/kylver-compositor/src/state/tests/window_binding.rs) mapped a real X11 client on a private XWayland server. The compositor rejected native consent for that target and invalidated the binding when the X window manager, XWayland client or either window association was missing. | See nested XWayland decisions below. |
| XWayland consent across processes | All 29 checks in `mise run test-panel-inspection` passed. Three used a private XWayland server, real X11 windows, the CLI and the broker with mock decisions and simulated STOP presentation. The focused window matched the reported bounds and routing. Reusing its X11 ID and title invalidated pending and approved requests. Fresh approval allowed updates after floating. Loss of association revoked access. Native mode and a v17 shell refused both requests. | See nested XWayland decisions below. |
| Nested XWayland expiry | At `782b0581`, a private Xvfb harness ran Zenity on the compositor’s XWayland display. Both the fixed and updates prompts blocked readiness for 15 seconds. Readiness returned after expiry and the request, retry and replay returned no data. | See nested XWayland decisions below. |
| Replacement during XWayland consent | In a separate run of that harness, the fixture closed Zenity while the updates prompt was open. A new window had the same title and application ID but a different compositor window ID. The pending request was denied before expiry, readiness returned and the same CLI could not retry. STOP never appeared. | See nested XWayland decisions below. |
| Nested XWayland decisions | Four [receipts](../architecture/computer-use.md#check-a-nested-rehearsal-receipt) for `allow`, `updates`, `stop` and `deny` recorded `revision=868b255d89236774c31000c74cfbb06c6e4fa913 dirty=false target=xwayland`, `backend=nested` and `exit_status=0`. The operator reported timing misses on two earlier approval attempts and one STOP attempt. The reruns passed. STOP cleared on same-title replacement and Escape, stayed visible during the change to floating and stayed hidden on denial. | XWayland input and capture remain separate. |
| Nested window expiry | The real offline shell, CLI and debug broker ran with a disposable Foot window under Xvfb. Readiness was blocked while the protected prompt was open and recovered after 15 seconds. The request, retry and replay returned no data. STOP never appeared. | See the nested operator checks below. |
| Nested window decisions | Following `b428f7f0`, the operator reported that `mise run demo-automation-window` passed in `allow`, `stop` and `deny`. The red STOP badge appeared and cleared in both approved runs, including the explicit Escape stop. It stayed hidden on denial. No transcript, exact build revision or window dimensions were available for these runs. | Physical display verification of window inspection. |
| Nested rehearsal receipts | At `f327dcd8`, both `mise run demo-automation-window -- expire` and `mise run demo-automation-panel -- expire nested` passed under Xvfb. The [owner-only receipts](../architecture/computer-use.md#check-a-nested-rehearsal-receipt) showed a clean tree and `exit_status=0` for each target. | Record visual observations separately. |
| Nested counter | After `2828b355` the operator reported that `mise run demo-automation-panel -- updates nested` passed. The ticks advanced, a fresh snapshot arrived and the red STOP badge appeared and cleared. The report included no transcript or exact tick values. | See DRM counter for the physical run. |
| Nested status bar expiry | At `edf9271b` and `b4660bef`, `env -u WAYLAND_DISPLAY -u WAYLAND_SOCKET xvfb-run -a -s '-screen 0 1440x900x24' mise run demo-automation-panel -- expire` passed. Readiness was blocked during the protected prompt and returned after expiry. The request, retry and replay returned no data. | See DRM status bar decisions for the physical result. |
| Nested status bar decisions | At `b4660bef` the real CLI, debug broker, compositor and offline shell ran under Wayland with a test bar measuring 1709×30 logical pixels on `kylver-0`. In `mise run demo-automation-panel -- deny`, Escape at the prompt denied the read and retry. In `allow`, the operator approved a read and all four queries agreed on one frame over 1.5 seconds. The broker refused another surface, a screenshot, an action and replay. | See Nested counter for changing content. Personal services remain unverified. |
| Nested status bar STOP | In separate approved runs of `mise run demo-automation-panel -- stop` with the same bar, Escape at `b4660bef` and a primary click on STOP at `1c4ef180` each interrupted a five-second wait. Both runs refused snapshot replay, a stale reference and a fresh read. | See DRM status bar STOP for both triggers on DP-3. |
| DRM status bar verifier | `python3 -I -B scripts/test_demo_automation_panel.py` checks synthetic presentation and clearing receipts, activation identity, layout and click target. | Confirm receipts and click targets across multiple displays. |
| DRM status bar decisions | Six runs at `306b8f3f` used DP-3 alone at 3840×2160, scale 1, no rotation. Denial and expiry passed. Two `allow` and two `stop` runs recorded presentation but exited with `Malformed DRM receipt line.` during the clearing check. | See the successful reruns below. |
| DRM status bar reruns | At `de697300` on the same DP-3 layout, `mise run demo-automation-panel -- allow drm` and two runs of `mise run demo-automation-panel -- stop drm` exited 0. All three verified matching presentation and clearing receipts and refused another surface, a screenshot, an action and replay. The operator saw the red STOP badge appear and clear each time. The approved frame stayed stable for 1.5 seconds in `allow`. | See DRM counter for changing content. Live services remain unverified. |
| DRM status bar STOP | In the two `stop` reruns at `de697300`, Super+Escape and a primary click on STOP each interrupted the wait. The verifier identified DP-3 as the click target. Both runs refused snapshot replay, a stale reference and a fresh read. | Verify both triggers and badge visibility with multiple independent displays. |
| DRM counter | The operator confirmed `mise run demo-automation-panel -- updates drm` on a clean `74402126` with DP-3 alone at 3840×2160, scale 1, no rotation. The bar measured 3840×30 logical pixels. Readiness was blocked during the protected prompt. Tick 9 advanced to Tick 11. The verifier confirmed timeout, stability, a fresh snapshot and replay refusal. STOP presentation and clearing matched epoch 2. The run exited 0. | Repeat with multiple independent displays. |
| STOP hover drill | Under Xvfb at 1440×900, hovering over the original badge redrew the bar once. Moving the badge below the bar eliminated that redraw and a click cleared the badge. This drill issued no grant. | Physical pointer routing between displays. |
| Separate private Xvfb probes | The session refused inspection when only the compositor or only the broker opted in. Disconnecting either the CLI or the broker withdrew the pending prompt. | Disconnect after approval during an active wait. |
| Live session | Release `.broker.live` wire protocol, coarse protected `RequestLiveSession` consent modal, live audio D-Bus hooks (`InspectDefaultAudio`, `SetDefaultAudioMuted`, `RevokeLiveSession`), broker live session orchestration, compositor live action/capture/input dispatch, STOP badge presentation receipt gating, atomic held-input release, and sandboxed TTY/`SO_PEERCRED` support are implemented and verified across unit, socket and multi-process headless E2E tests (covering empty request, denial, missing badge epoch revocation, approved lifecycle, session-power rejection, headless capture fail-closed, `Super+Escape` / STOP click revocation, and `kylverctl drive --sandbox` across PID namespaces). | Operator verification on physical multi-display DRM hardware after installing the updated package, including per-display STOP visibility/clearance, live GPU readback, real audio mute/inspect, and physical input interruption. |

Require fresh consent for every expansion of scope or capability, and keep missing hardware checks explicitly tracked as unverified until run on physical multi-display DRM hardware.
