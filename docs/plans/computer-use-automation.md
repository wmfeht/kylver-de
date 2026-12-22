# Computer use implementation plan

**Goal — full desktop control with the user's permission.** An agent should be able to find an application in the launcher or Overview, manage its windows across workspaces and outputs, inspect and capture an authorized surface, and interact with Wayland and XWayland applications. Bind accessibility objects to the granted window and guard keyboard and pointer delivery against focus changes, modals and physical takeover. Rune controls are the first test surfaces.

**Next live milestone — one Audio inspection.** The user approves a single read of the default output's mute state and volume. Access must stay visible and immediately revocable. A second read must require fresh consent. The broker still returns zero grants. Its live dispatcher does not invoke the protected prompt.

See the [operator guide](../architecture/computer-use.md) for the available hosts, the [verification record](#verification-record) for test coverage and the [automation proposal](../proposals/computer-use-and-desktop-automation.md) for the full contract.

## How to schedule the work

Develop the compositor indicator and stop controls alongside authoritative shell observations and adoption of the typed protocol. Connect the broker to the grant and reference policies before enabling scoped queries. Wire the consent prompt only once access can be shown and stopped. In parallel, exercise desktop navigation and input on private compositor hosts. Serialize changes to each shared dispatcher or protocol definition.

Implement new operations behind closed live gates. A reviewed implementation can merge while its capability remains unavailable. Check off a task when its tests pass and record the command, backend, result and any missing evidence. Promote only the named capability after its release criteria pass. Never fall back to another session or the ambient desktop after a refusal.

## Live inspection

- [x] **Typed request decoder**

  `Request::decode` adds strict typed command, scope, cursor and outcome handling to the v1 envelope. Tests cover malformed requests, unknown fields and backend strength limits. The existing envelope remains available.

- [ ] **Wire contract adoption**

  Use the typed decoder consistently across the CLI, broker and drivers. Complete response and round-trip coverage for the remaining operations, old clients and byte limits. Keep fixture types out of shipped binaries and preserve the CLI dependency boundary.

- [x] **Grant lifecycle policy**

  The broker policy binds each capability to a caller, session, target generation, expiry and use count. It spends a one-shot use before work starts. Tests cover cancellation on denial, timeout, disconnect, lock, stop and restart, including attempts to reuse prior authority.

- [x] **Shell authentication**

  The broker verifies the unique owner of `org.kylver.Shell.AgentConsent` before forwarding the accepted client socket. A mock shell on a private D-Bus exercises `RequestAudioInspection`, forged peers, owner replacement, client exit and late approval.

- [x] **Single-panel compositor channel**

  The authenticated `.broker.scene` socket carries a bounded one-shot panel observation and revocation. Only tests can issue its lease. Tests cover malformed frames, stalled peers, loss of the trusted shell, protection and lock.

- [ ] **Live authorization and scene coverage**

  Connect the policy to the authenticated session, its cancellation events and the compositor. Require a visible, revocable grant before issuing a production lease. Extend scene coverage to authorized windows and outputs. Verify zero protected bytes and no access via the ordinary control socket.

- [ ] **Visible access and stop**

  Use the panel channel and grant policy to show a compositor-owned indicator throughout access. Handle a physical stop chord and indicator click before client shortcuts. Block delivery if the indicator cannot be shown. Test cancellation during a wait and restart with an active grant. No queued work may resume on unlock.

- [x] **Surface identity policy**

  The bounded broker table checks stable item identity, owner generation, object revision and output epoch. Tests cover reused rows and device IDs, window replacement, output reconnect, protection and unrelated clock ticks. Retiring a surface cancels pending permits for its controls.

- [x] **Large shell commands**

  Shell manager v11 accepts sealed JSON arguments up to 4 MiB via `shell_command_fd`. The compositor rejects oversized commands before delivery to older managers. Inline commands and v10 protection remain available.

- [ ] **Shell observations**

  Connect `kylver-shell-core`, `kylver-shell-ui` and Settings to authoritative Rune trees and service state. Correlate semantic revisions, committed frame sequences and frame IDs. Test secure text redaction and mismatched frames.

- [ ] **Scoped queries**

  Bind the reference table to current shell and compositor observations. Implement `desktop.snapshot`, `ui.inspect`, `ui.find` and `ui.wait` in the broker. Bound depth, item counts, waits and `changes_since` retention. Return `ambiguous` on duplicate matches and `cursor_expired` on a gap. Separate focus, selection, keyboard owner, pointer target and modal blocker. Exclude development keys and ungranted content before serialization.

- [ ] **Consent integration**

  After the shell authentication, indicator and scoped query tasks, connect the protected prompt to the broker. Exercise the one-shot Audio read first. Add an explicit single-surface prompt with caller, isolation, scope, risk, duration and default Deny before allowing repeated inspection. Test consent replacement, expiry, disconnect and denial via Enter or Escape. Never reuse Audio consent for a surface grant.

**Release evidence.** Use the real CLI, broker, shell and compositor in a private session. Show an allowed read and a refused out-of-scope read. Revoke while waiting, then try stale references and cached replies. Verify no reads after revocation, no writes and no screenshots. Keep inspection disabled until these checks pass.

## Semantic actions and window management

- [ ] **Mutation outcomes**

  After scoped queries, implement bounded `request_id` history in the broker. Recheck authority on cached replies. Reject changed arguments, preserve `unknown` after an uncertain disconnect and support waiting on an earlier request. Preflight `observe_after` grants, bind the original target and return `observation_error` without retrying a successful effect if the read later fails.

- [ ] **Rehearsal and journal**

  After mutation outcomes, use the same validation at planning and delivery for `--dry-run` and execution. Report predicted effects and deferred checks. A request cannot weaken session rehearsal. Extend journal tests to successful observations and actions, partial completion and write failure. Verify private permissions, retention, deletion and absence of seeded secrets.

- [ ] **Audio action**

  After consent integration and mutation outcomes, add separate permission for `audio.set_muted` on one bound device. Route through the shell’s existing Audio handler. Check the current default and authoritative service state. Verify 68% volume survives mute, a repeat returns `unchanged`, and device replacement or a suppressed update never reports false success.

- [ ] **Explicit window actions**

  After consent integration and mutation outcomes, route `window.manage` through the compositor channel. Require a granted window and explicit destination where needed. Test omitted IDs, wrong outputs, modal blocking, focus changes, stale windows and duplicates. Verify the observed target after delivery.

**Release evidence.** Promote only the tested Audio and explicit window operations after live inspection passes. Compare rehearsal and execution refusals, confirm zero rehearsal effects and prove a lost reply cannot cause duplicate delivery. Keep further actions individually scoped.

- [ ] **Additional controls and navigation**

  After the narrow actions, implement authorized Rune `click`, `reveal`, `set_checked`, `set_value`, `increment`, `decrement` and `select` with `SemanticActionFence::Generation`. Add separately granted `desktop.manage` for workspace, layout, Overview and launcher operations. Reject disabled, out-of-range or replaced controls, missing destinations and every session-power request. Test without synthesizing global shortcuts.

## Scoped capture

- [ ] **Frame evidence**

  After shell observations and the compositor channel, correlate nested readback and DRM page flips with the exact output, surface commit and semantic revision. Extend the existing per-output receipt tests to actual presentation. Reject guarantees above `rendered_offline`, `committed`, `composited` or `presented` for the corresponding backend. Never expose headless placeholder pixels.

- [ ] **Capture authorization**

  After frame evidence and consent integration, add separate capture consent and implement broker `ui.screenshot` and `ui.zoom`. Crop to the authorized surface before export. Recheck protection, grant and geometry after readback. Verify lock, modal replacement, movement and stale parents return no pixels from an invalid frame.

- [ ] **Image delivery**

  After capture authorization, implement session-private handle, inline and file delivery with identical PNG bytes. Recheck every `image.read` chunk. Test 49,152 and 49,153 bytes, oversized control maps, unavailable directories, symlinks and no implicit fallback. Verify exclusive private files, expiry, disconnect, revocation, startup crash cleanup and zero further bytes after revocation.

- [x] **Keep numbered tags clear of control zones in offline captures**

  The offline [annotation renderer](../../crates/kylver-dev-driver/src/session/images/annotation.rs) reserves visible controls in final image pixels before filtering or ranking, including clipped controls and those without marks. It places each tag and its padding clear of controls and other tags, connects it to the control outline and reports `tag_bounds_px` in the control map. If no position fits, the mark keeps its number, target and hit geometry with `tag_bounds_px` set to `null`. Annotated bars can use a separate strip for the tags.

- [ ] **Live annotations**

  After capture authorization and surface identity, project interactive and accessibility marks on a private image copy. Reuse the offline tag placement algorithm. Verify zero intersections, stable placement and mark lookup on dense rows, edges, multi-digit tags, fractional scales, rotated outputs and tiny crops. Support raw pagination and deterministic ranking. Bind marks to the exact capture, generation and revision. Test transformed crops, native zoom, second-capture invalidation and a stale click after movement. Capture alone must never authorize activation.

- [ ] **Post-action pixels**

  After mutation outcomes, image delivery and live annotations, support `observe_after: "screenshot"` on the original target. Revoke capture immediately after a confirmed change. Expect `applied` plus an observation error, no image and one effect.

**Release evidence.** After the narrow mutation gate, compare bytes across delivery modes, confirm the correct frame on each supported backend and verify zero protected disclosures through all capture paths. Track focus, layout, window and diff annotation modes separately from the initial interactive and accessibility release.

## Driver and scenario tasks

These tasks belong to `kylver-dev-driver` and its private fixtures. Keep each behavior in a separate file under `tests/scenarios/` and pair critical successes with a fault that makes the relevant assertion fail.

- [ ] **Scenario preflight**

  Extend `scenario.rs` beyond offline Audio and Bluetooth with isolated backend selection, theme, outputs, launcher pins and typed aliases for controls, windows and outputs. Validate command support per host before opening any socket. Reject live hosts, isolated ticks, wrong alias types and malformed final steps with zero effects. Run each selected variant on a fresh fixture.

- [x] **Private headless windows and Overview**

  `--isolated --clients N` maps two through four disposable Wayland clients on one output. A session can focus and stash windows, change layouts and workspaces, filter Overview and move its selection. Snapshots report visible and selected windows by session reference.

- [ ] **Private compositor hosts**

  Add a private shell and broker, one or two outputs and a nested backend. Confine the parent display connection to the embedding process. Kill a child and verify cleanup without ambient fallback. Reject composited evidence on headless and presented evidence on both.

- [x] **Fixture startup and Bluetooth controls**

  A matching `doctor --automation` probe leaves each private driver available for its one session. Bluetooth rows and action buttons have distinct accessible names. The driver tests exposed points for partially covered controls, checks the same target through release and cancels a stale press on the original panel.

- [x] **Offline slider values**

  Inspection exposes the value, numeric range, step, unit and available actions. The driver rechecks the Rune node and frame before dispatching `set_value`, `increment` or `decrement` by key without pointer input. Tests cover rehearsal, repeated settings, stale references and invalid values.

- [ ] **Control observations and actions**

  Extend the session inspector with control states, clipping, focus and scroll parents. Exercise `set_checked`, `select` and `reveal` through Rune. Reject stale, disabled and out-of-range targets without pointer fallback. Verify repeated desired mute returns `unchanged` without a second effect.

- [x] **Keyboard input to an isolated Zenity dialog**

  The [Zenity example](../architecture/computer-use.md#type-into-an-isolated-zenity-dialog) runs a sandboxed GTK entry dialog alongside disposable windows on the private Wayland display. The driver targets the dialog by session reference and checks focus, keyboard ownership, modal state and scene revision. Use `mise run test-zenity` to compare submitted text with the intended input. This covers a single application on the headless backend. Browser and XWayland clients, AT-SPI binding and live input remain open.

- [ ] **Clock selection and surface stability**

  Report `timing` in the handshake and reject incompatible timing requests. Use `virtual` for deterministic Kylver and Rune fixture timers and animation steps, `hybrid` for a stepped compositor with real third-party processes and Wayland callbacks, and `realtime` for live automation. Never advance an external process clock. Keep permissions, deadlines and leases on monotonic real time.

  Accept `{"op":"ui.wait","until":{"surface":"w4","stable_ms":150}}` with the session's actual surface reference. Require a settled visible target and a continuous interval of unchanged content and geometry. Reset on changes, bound timeouts, and reject stale or inaccessible surfaces. Exercise delayed redraws, continuous updates, stale references, hover timing and deterministic repeated fixtures. Prefer condition checks to fixed sleeps in application demos.

- [ ] **Operator-selected Wayland applications**

  Accept an explicit executable and arguments at driver startup. Keep launch authority outside the request stream. Use a disposable home, private display and synthetic files. Bind input and observations to the mapped application window and retain Zenity submission checks. Reject missing, ambiguous and replaced targets. Keep the live broker gates below in place.

- [ ] **Application screenshots**

  Expose the selected window's current shared-memory pixels through a capture grant and `ui.screenshot`. Check the window reference, visibility, format and bounds before returning a size-limited PNG. Test unsupported buffers and cross-window denial. Avoid any dependency on a desktop recording or a remote model.

- [ ] **Private AT-SPI discovery**

  Give the sandbox a private accessibility bus and expose bounded, read-only discovery for the selected application. Exercise real GTK controls, unavailable providers, ambiguous trees and refusal without inspection permission. Keep the user's session bus outside the sandbox.

- [ ] **Browser automation**

  Start a real browser with a fresh profile on a local test page. Focus the browser, type into a form, submit it and observe the changed page. Capture visual evidence and exercise discovery where the toolkit exposes it. Keep personal profiles and network access outside the test.

- [ ] **Live Strata demonstration**

  Start the installed Strata file manager under the private Kylver compositor with a disposable directory tree. Use the public driver to identify and focus Strata, navigate into a directory and back, and capture each state. Save the request log, screenshots and a short video. Document replay commands and report separately which observations are available on Strata.

- [ ] **Input delivery**

  After private compositor hosts and scenario preflight, extend input beyond the Zenity dialog to other clients and scenarios. Add broader text support, modifier chords, pointer movement, button transitions, drags and scrolling. Verify exact text and keysyms at the intended client. Test compositor routing only in isolation. Open a modal after typing and move a window mid-drag. Check the completed prefix, released inputs and absence of stray Enter.

- [ ] **Interactive views**

  After the input and control tasks, expose the existing `--check-views` launcher and Settings hosts to sessions and scenarios alongside ordinary Luau modals. Remove a preceding search result and inject pointer jitter. Verify search retains keyboard ownership and Enter focuses the selected window. Stage and reset HDR on a named display, checking focus, draft state and zero hardware writes.

- [ ] **Desktop transitions**

  After private compositor hosts and scenario preflight, add `window`, `desktop` and `settle` commands for explicit workspace and output moves, layout cycling, Overview filtering and selection, and launcher navigation. Exercise all four layouts with bounded waits. Compare desired and visual bounds, decoration insets, exclusive zones, tiled overlap and hit targets. Hotplug an output, replace a surface and open a blocking dialog. Reject invalidated destinations and blocked actions.

- [ ] **Visual assertions**

  After private compositor hosts and scenario preflight, connect `snap` to offline images and nested GPU readback. Reject headless placeholder pixels. Compare three Audio marks with the Rune tree at double and fractional scales and quarter turns. Activate once, check the original device and Unmute label, and reject unsupported actions, stale zoom parents and clicks after movement.

- [x] **Offline trace fidelity**

  Replay records fixture configuration, renderer, view mode, resolved targets, revisions, changes and intercepted effects. A fresh fixture can replay recorded timing and identify the first divergence. File failures include expected and actual state, the last recipient and a rendered crop. Inline replay stays bounded and writes no files.

## Foreground input and application integration

- [x] **Linux sandbox verification for a direct client**

  The broker verifies the launcher, Bubblewrap process chain, namespaces, mount layout and reserved socket before reporting `sandboxed`. An unverifiable client remains `local-unconfined`. Neither classification grants foreground input.

- [ ] **Native accessibility**

  Enable Rune Linux accessibility in the shell and Settings. Verify registration, named controls and slider actions on a private AT-SPI bus without an automation grant. Retain the existing scene audit and ensure unavailable accessibility services do not break first-party inspection or expose protected text.

- [ ] **Application binding**

  After native accessibility and surface identity, bind AT-SPI objects to granted windows in the broker using process identity, app ID and verified geometry. Cover two windows from one process, reused IDs and ambiguous browser trees. In `doctor --automation` distinguish complete, frame-only, unreachable and ambiguous coverage. Exclude uncertain matches from actionable marks and never change app configuration.

- [ ] **Seat delivery**

  After the indicator, surface identity and isolated input tasks, implement separately granted `input.perform` in the compositor. Before each event check the authorized window, modal chain, keyboard owner or pointer hit, clipping and current frame. Exercise text, chords, `click_px`, wheel and drag on Wayland and XWayland clients. Prove synthetic Super chords never invoke live global shortcuts and reject live compositor routing.

- [ ] **Interruption and sequences**

  After seat delivery and mutation outcomes, implement broker `sequence` with full preflight, negotiated limits and per-event guards for focus, topology and deadlines. Interrupt immediately on any physical key or button press. Apply the jitter threshold only to pointer motion. Also stop on lock, the stop chord, disconnect, process death or expiry. Test each trigger independently, including motion on both sides of the threshold. Every interruption must atomically release all held keys, modifiers and buttons. Verify zero events for an invalid tail, an exact completed prefix and partial event count on interruption, no automatic resume and at most one final authorized observation.

**Release evidence.** Keep live foreground input and third-party automation closed until scoped capture passes and all four checks below have automated evidence. Exercise candidate implementations only in controlled test sessions while gathering evidence.

- [ ] Prove sandbox isolation with actual connection attempts and no access to the user’s home or ambient desktop endpoints.
- [ ] Prove indicator visibility, stop, physical takeover and complete input release on both nested and DRM backends. Kill the CLI mid-drag and interrupt a chord.
- [ ] Record zero wrong-target deliveries and zero protected disclosures across modal, hotplug, fractional scale, rotation, replacement and stale-frame suites.
- [ ] Verify third-party window binding and record approval of the `RemoteDesktop` and `libei` scope boundary for non-semantic clients. External portal implementation remains separate.

## Integration and verification

Use one branch and worktree per independent change. Give every implementation to a fresh read-only reviewer. Assign findings to a fresh fixer and repeat independent review until clean. Merge reviewed changes into `feat/computer-use-automation`, remove each merged worktree and delete its task branch. Recheck shared dispatchers, protocol fixtures and packaging after integration.

| When | Checks | Evidence to record |
| --- | --- | --- |
| Each change | `mise run test -- -- <test-filter>` with the relevant filter | Passing behavior, refusal paths and a regression that fails without the fix |
| Scenario or compositor changes | `mise run test-scenarios`, `mise run test-compositor` and `mise run test-tear-all` for reducer and layout changes | Selected variants, backend, intended and actual recipient, timing and first divergence |
| Combined branch | `mise run check` and real CLI sessions against private hosts | Test totals, skipped coverage, CLI and JSONL parity, strict diagnostics, installation and package checks |
| Before promotion | Run the relevant release tests on each required backend | Commit, backend and display configuration, task completion, incorrect recipients, duplicate effects, protected disclosures, screenshot fallbacks, response bytes and model turns |

Keep headless, nested and physical DRM evidence separate. If a required hardware run is missing, record the gap and keep that capability disabled. Update the [operator guide](../architecture/computer-use.md) and bundled [agent instructions](../../.agents/skills/kylver-computer-use/SKILL.md) as operations become available. Keep the CLI synchronous and keep GPU, PipeWire and fixture dependencies out of the broker.

## Separate opt-ins

These items do not block the core release. Keep them outside capability promotion decisions except for the portal scope review above.

- **MCP adapter**

  Map calls to the same broker operations and session permissions. Test that the adapter cannot mint extra authority.

- **Adaptive annotation ranking**

  The [Gemini adapter](../architecture/decisions.md) supports opt-in ranking on synthetic offline controls. Live use still requires separate protected consent and frame-bound authorization. Compare with raw and deterministic results on approved fixtures and browser observations. Measure recall at a fixed mark budget, redundant marks, bad labels, turns, latency and bytes. Require separate consent for remote inference. Reject forged candidates, revalidate identity, retain deterministic fallback and require zero unauthorized disclosures or wrong-target actions.

- **External portal support**

  After the foreground gates, evaluate consented `RemoteDesktop` and `libei` for external consumers within the approved boundary.

## Verification record

The [operator guide](../architecture/computer-use.md) gives commands and examples for the implemented hosts. Keep evidence tied to the environment that produced it.

| Boundary | Exercised | Remaining evidence |
| --- | --- | --- |
| Wire and CLI | Frame limits, malformed input, flush per reply, request conflicts, timeout and uncertain mutation results. The real CLI exchanged typed requests with private fixture and broker sockets. On both drivers two `doctor --automation --socket PATH --json` probes left the session available for `hello` and `desktop.snapshot`. | Remaining typed operations and recovery with an active grant across a shell restart. |
| Linux confinement | A private broker distinguished a direct `kylverctl drive --sandbox` child from an unconfined client using a reserved socket. Both received zero grants. The child could reach the broker but could not connect to private Wayland, raw control or session bus sockets. | Repeat the full isolation checks on the deployment configuration before foreground input. |
| Offline UI | `mise run test-scenarios` passed three Audio variants and Bluetooth dismissal at 800, 840, 900 and 1440 pixels wide by 600 high. `ui.find` returned one Connect button for Keychron K3. Slider rehearsal preserved 68%, then semantic actions set 80%, stepped to 81% and back, returned `unchanged` on repeat and restored 68%. | Additional interactive surfaces and broader input events. |
| Offline regression checks | Tests cover suppressed service updates, accessible controls, stable launcher selection, HDR draft and reset, invalid sequence tails and interruption on panel changes. An eight-step Audio replay with `preserve_timing` matched exactly. A deliberately mismatched `delay_reply` trace diverged on line 5. Invalid timing was refused. | Replay of arbitrary recorded sessions. |
| Images | Matched PNG bytes for inline, file and handle delivery. Verified native zoom, bounded replies, lease cleanup on disconnect, stale marks and duplicate activation. | Live frame correlation, capture revocation in flight and recovery after a whole-process crash. |
| Numbered tags | The protocol tests in `mise run test` verified the wire format for visible and omitted tags with and without a strip. | Reuse and verify placement on live captures. |
| Wayland | `mise run test -- -- isolated_` covers headless Overview filtering, directional selection with window references, explicit focus, settling after four layout changes, workspace switching, stashed focus refusal, close and duplicate delivery. Scene tests cover modal changes, popup geometry and buffer transitions. | Nested rendering, multiple outputs, hotplug and physical presentation checks. |
| Presentation | Per-output DRM tests cover vblank correlation, sequence wrap, a frozen capture selector and an active mirror with a sleeping source. | Physical scanout on independent CRTCs, hardware timestamps and capture correlation. |
| Live session | Broker startup, mutually authenticated readiness, private journal and zero-grant refusal. Protected panels suppress capture and inspection during sensitive transitions. Shell tests cover a native one-time Audio consent prompt, denial, expiry, pointer leave and prompt replacement. | End-to-end broker consent and scoped authorization, visible activity and emergency stop, revocation under real input, first-party dispatch and third-party binding. |

Keep grants empty until the live inspection gate passes. Require fresh consent for every expansion of scope or capability.
