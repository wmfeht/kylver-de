# Computer use implementation plan

The [automation architecture](../proposals/computer-use-and-desktop-automation.md) defines the public contract, grants and release gates. Build a usable offline path in parallel with the live protections. A successful offline test never authorizes delivery on a user's desktop.

## Work and dependencies

| Work | Deliverable | Evidence required before integration |
| --- | --- | --- |
| Protocol | A pure `kylver-protocol::automation` contract for bounded JSONL framing, hello, limits, capabilities, operations, outcomes, errors, observations, geometry and readiness | Round trips, malformed and truncated input, size boundaries, transform and scale tests, no Wayland dependency for CLI |
| Accessible controls | Named controls and keyboard and semantic slider actions in the kit and shell, production launcher List layout, explicit extension labels | Audit rendered scenes and check action delivery and preview/commit behavior |
| Protected UI | Shell panel protocol protection for security modals, with compositor exclusion through frame replacement | Capture and inspection fail closed on lock, modal transitions and pending frames, with tests for ordinary panels |
| Broker and installation | Private user socket, session lifetime and grant checks, request history, rehearsal, redacted journal, readiness, systemd and package integration | Untrusted requests cannot select a fixture, expand grants, expose private data or replay a mutation. Disconnect and revocation invalidate all session resources |
| CLI | Synchronous `kylverctl drive` shell verbs and stdio, `doctor --automation` and agent instructions | Pipe and fake socket tests for flushing, diagnostics, refusal, timeout, protocol mismatch and strict mode |
| Offline host | Dev-only production Rune panels, fixture services, intercepted effects, virtual time and strict scenario preflight | Replay the Audio scenario in all three layouts and prove a suppressed update fails. Exercise launcher selection through removal and jitter, and Settings HDR staging and reset without hardware writes |
| Images and references | Bound control references, revision checks, screenshot annotations, native crop zoom and session-private delivery | Reject stale references and unsafe crops, compare PNG bytes across delivery modes, test size limits, cleanup and redaction |
| Compositor evidence | Structural revisions, separate focus and input recipients, desired and visual geometry, and per-output frame evidence | Isolated Wayland clients exercise explicit layout and window actions, modal and topology changes, scaling and backend-specific outcome ceilings |
| Live control | Authenticated broker channel, protected human consent, scoped grants, visible activity, physical stop and interruption, shell semantic dispatch and verified AT-SPI binding | Prove expiry, lock, restart, confinement, takeover and zero protected disclosures before promoting operations |

## Delivery rules

Use one branch and worktree per independent change. Start dependent work after its interface lands. Each implementation gets a fresh read-only review. Assign findings to a fresh fixer and repeat independent review until clean. Merge clean branches into `feat/computer-use-automation`, then remove their worktrees and merged task branches. Run `mise run test` for headless tests and `mise run check` on the combined tree. Record unverified hardware and service gates explicitly.

Promote live capabilities in the order specified by the design. Start with no grants. Require protected consent and immediate revocation before scoped inspection, then prove desired-state mutations, then scoped capture. Keep foreground input and guarded sequences unavailable on live desktops until the confinement, nested and DRM interruption, target accuracy, disclosure and application binding tests all pass. Reject unsupported requests explicitly and never fall back to an ambient desktop. Optional MCP, adaptive ranking and external portal support remain separate opt-ins subject to the design's evaluation criteria.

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

Until the live evidence exists, the broker must keep the grant list empty. Do not enable live mutation, capture or synthetic input by changing a capability flag.
