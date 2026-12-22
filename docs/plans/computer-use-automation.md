# Computer use implementation plan

**Next outcome — inspect one authorized surface on a live desktop.** A user can approve a narrowly scoped read, see that access is active and stop it immediately. The first end-to-end test should read the default output’s mute and volume once, then prove that a second read requires fresh consent.

The [operator guide](../architecture/computer-use.md) describes what runs today. The [automation proposal](../proposals/computer-use-and-desktop-automation.md) defines the full contract. The broker currently returns zero grants. Its authenticated compositor probe returns a readiness marker. The shell has a protected one-time Audio prompt, but the broker does not invoke it. Offline actions, private Wayland tests and the verification record below establish the starting point.

## How to schedule the work

Each unchecked item is an independently reviewable change. Start **Wire contract**, **Grant lifecycle**, **Shell authentication** and **Sandbox verification** in separate worktrees. The first two agree on public scope and expiry types before integration. Keep the pure grant policy independent of the socket transport. Driver tasks that use existing interfaces can run alongside them. Serialize changes that touch the same dispatcher or protocol definition.

Implement new operations behind closed live gates. A reviewed implementation can merge while its capability remains unavailable. Check off a task when its tests pass and record the command, backend, result and any missing evidence. Promote only the named capability after its release criteria pass. Never fall back to another session or the ambient desktop after a refusal.

## Live inspection

- [ ] **Wire contract**

  Extend `kylver-protocol::automation` with the remaining typed requests, scope, observations, cursor and outcome fields from the proposal. Share scenario types where appropriate without pulling fixtures into shipped binaries. Test round trips across `kylverctl`, broker and driver, old clients, unknown fields, byte limits and backend strength refusals. Preserve the CLI’s dependency boundary.

- [ ] **Grant lifecycle**

  In `kylver-broker`, bind independent capabilities to the authenticated caller, session, target generation, expiry and permitted use count. Consume a one-shot read atomically. Prove that denial, timeout, disconnect, lock, stop and process restart invalidate authority and cancel pending work. Reconnecting or reusing an ID must never restore it.

- [ ] **Shell authentication**

  In the broker, authenticate the unique D-Bus owner of `org.kylver.Shell.AgentConsent` before sending an accepted client socket. Use the existing `RequestAudioInspection` method in a private bus test. Reject forged peers, owner replacement, client exit and late approval. Verify that no descriptor reaches an unverified recipient.

- [ ] **Compositor channel**

  After the wire contract, extend the authenticated broker connection with bounded requests and revocation notifications. Implement scoped scene reads in `kylver-compositor`. Keep raw control clients out. Test malformed frames, stalled peers, loss of the trusted shell, protected transitions and lock. Verify zero protected bytes leave the compositor.

- [ ] **Visible access and stop**

  After the compositor channel and grant lifecycle, show a compositor-owned indicator throughout access. Handle a physical stop chord and indicator click before client shortcuts. Block delivery if the indicator cannot be shown. Test cancellation during a wait and restart with an active grant. No queued work may resume on unlock.

- [ ] **Surface identity**

  After the wire contract and grant lifecycle, add a bounded broker reference table. Bind stable item identity, owner generation, object revision and output epoch. Revalidate on every use. Test reused rows, device IDs, window replacement and output reconnect. An unrelated clock tick must leave an Audio reference valid.

- [ ] **Shell observations**

  After the wire contract, connect `kylver-shell-core`, `kylver-shell-ui` and Settings to authoritative Rune trees and service state. Carry large shell requests through `shell_command_fd` with version negotiation. Correlate semantic revisions, committed frame sequences and frame IDs. Test old peers, secure text redaction and mismatched frames.

- [ ] **Scoped queries**

  After surface identity, shell observations and the compositor channel, implement `desktop.snapshot`, `ui.inspect`, `ui.find` and `ui.wait` in the broker. Bound depth, item counts, waits and `changes_since` retention. Return `ambiguous` on duplicate matches and `cursor_expired` on a gap. Separate focus, selection, keyboard owner, pointer target and modal blocker. Exclude development keys and ungranted content before serialization.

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

- [ ] **Keep numbered tags clear of control zones**

  Start in the offline driver’s [annotation renderer](../../crates/kylver-dev-driver/src/session/images/annotation.rs) and reuse the placement algorithm for live annotations. Before filtering or drawing marks, project every visible control zone into final image pixels, including clipped portions that remain visible and controls without tags. Try nearby positions in a deterministic order. Keep the full tag, including its background and padding, inside the image and clear of its own control, neighboring controls and other tags. Connect each tag to the correct outline with an unambiguous leader line.

  If no position fits, omit the visual tag and report the omission in the control map. Preserve mark numbers, target references and hit geometry. Test dense rows, edge controls, multi-digit marks, fractional scales, rotation and tiny crops. Assert zero intersections, stable placement across identical renders and correct target lookup even when no tag fits.

- [ ] **Live annotations**

  After capture authorization and surface identity, project interactive and accessibility marks on a private image copy. Support raw pagination and deterministic ranking. Bind marks to the exact capture, generation and revision. Test transformed crops, native zoom, second-capture invalidation and a stale click after movement. Capture alone must never authorize activation.

- [ ] **Post-action pixels**

  After mutation outcomes, image delivery and live annotations, support `observe_after: "screenshot"` on the original target. Revoke capture immediately after a confirmed change. Expect `applied` plus an observation error, no image and one effect.

**Release evidence.** After the narrow mutation gate, compare bytes across delivery modes, confirm the correct frame on each supported backend and verify zero protected disclosures through all capture paths. Track focus, layout, window and diff annotation modes separately from the initial interactive and accessibility release.

## Driver and scenario tasks

These tasks belong to `kylver-dev-driver` and its private fixtures. Keep each behavior in a separate file under `tests/scenarios/` and pair critical successes with a fault that makes the relevant assertion fail.

- [ ] **Scenario preflight**

  Extend `scenario.rs` beyond offline Audio with isolated backend selection, theme, outputs, launcher pins and typed aliases for controls, windows and outputs. Validate command support per host before opening any socket. Reject live hosts, isolated ticks, wrong alias types and malformed final steps with zero effects. Run each selected variant on a fresh fixture.

- [ ] **Private compositor hosts**

  Extend `isolated.rs` and the compositor test harness from two headless clients to two through four disposable clients, a private shell and broker, and one or two outputs on headless and nested backends. Confine the parent display connection to the embedding process. Kill a child and verify cleanup without ambient fallback. Reject composited evidence on headless and presented evidence on both.

- [ ] **Control observations and actions**

  Extend the existing session inspector and mutation handlers with control states, ranges, clipping, focus, scroll parents and advertised actions. Exercise `set_value`, `set_checked`, increment, decrement, select and reveal through Rune. Reject stale, disabled and out-of-range targets without pointer fallback. Verify repeated desired mute returns `unchanged` without a second effect.

- [ ] **Input delivery**

  After private compositor hosts and scenario preflight, extend the click path with text, modifier chords, pointer movement, button transitions, drags and scrolling. Verify exact text and keysyms at the intended client. Test compositor routing only in isolation. Open a modal after typing and move a window mid-drag. Check the completed prefix, released inputs and absence of stray Enter.

- [ ] **Interactive views**

  After the input and control tasks, expose the existing `--check-views` launcher and Settings hosts to sessions and scenarios alongside ordinary Luau modals. Remove a preceding search result and inject pointer jitter. Verify search retains keyboard ownership and Enter focuses the selected window. Stage and reset HDR on a named display, checking focus, draft state and zero hardware writes.

- [ ] **Desktop transitions**

  After private compositor hosts and scenario preflight, add `window`, `desktop` and `settle` commands for explicit workspace and output moves, layout cycling, Overview filtering and selection, and launcher navigation. Exercise all four layouts with bounded waits. Compare desired and visual bounds, decoration insets, exclusive zones, tiled overlap and hit targets. Hotplug an output, replace a surface and open a blocking dialog. Reject invalidated destinations and blocked actions.

- [ ] **Visual assertions**

  After private compositor hosts and scenario preflight, connect `snap` to offline images and nested GPU readback. Reject headless placeholder pixels. Compare three Audio marks with the Rune tree at double and fractional scales and quarter turns. Activate once, check the original device and Unmute label, and reject unsupported actions, stale zoom parents and clicks after movement.

- [ ] **Trace fidelity**

  Extend the existing `replay` module with fixture configuration, renderer and view mode, resolved targets, revisions, observed changes and intercepted effects. Replay with recorded timing on a fresh fixture. Inject delayed replies and verify the first divergent line. Include expected and actual state, last recipient and relevant rendered crop in file-run failure bundles. Keep inline replay bounded and free of file writes.

## Foreground input and application integration

- [ ] **Sandbox verification**

  Have the broker independently verify the connecting process’s confinement before reporting `sandboxed`. Classify unverifiable peers as `local-unconfined` and deny them `foreground_input` by default. Test both a verified `kylverctl drive --sandbox` child and an unconfined client that knows the reserved socket path. Verify the latter gains no additional rights. From inside the child, try opening the private test compositor, raw control and session bus sockets. Check inherited descriptors and mount visibility as well as environment variables.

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
| Wire and CLI | Frame limits, malformed input, flush per reply, request conflicts, timeout and uncertain mutation results. The CLI connected to private broker and fixture sockets. Bubblewrap tests confirmed that the child could reach the reserved socket while host paths remained absent. | Independent verification of the sandbox. Recovery with an active live grant across a shell restart. |
| Offline UI | Accessible control audit, Audio clicks at three layouts, suppressed service update, stable launcher selection, HDR draft and reset. Device rehearsal preserved 68% and fixture activation changed the mute state. Guarded sequences rejected invalid tails before the first click and stopped after an intervening panel change. Inline replay verified eight Audio steps on a fresh fixture and checked the trace on a second run. | Additional interactive surfaces, broader input events and replay of arbitrary recorded sessions. |
| Images | Matched PNG bytes for inline, file and handle delivery. Verified native zoom, bounded replies, lease cleanup on disconnect, stale marks and duplicate activation. | Live frame correlation, capture revocation in flight and recovery after a whole-process crash. |
| Wayland | Private headless compositor and two clients. Explicit focus, settling after four layout changes, workspace switching, stashed focus refusal, close and duplicate delivery. Scene tests cover modal changes, popup geometry and buffer transitions. | Nested rendering, multiple outputs, hotplug and physical presentation checks. |
| Presentation | Per-output DRM tests cover vblank correlation, sequence wrap, a frozen capture selector and an active mirror with a sleeping source. | Physical scanout on independent CRTCs, hardware timestamps and capture correlation. |
| Live session | Broker startup, mutually authenticated readiness, private journal and zero-grant refusal. Protected panels suppress capture and inspection during sensitive transitions. Shell tests cover a native one-time Audio consent prompt, denial, expiry, pointer leave and prompt replacement. | End-to-end broker consent and scoped authorization, visible activity and emergency stop, revocation under real input, first-party dispatch and third-party binding. |

Keep grants empty until the live inspection gate passes. Require fresh consent for every expansion of scope or capability.
