# Architecture: Computer Use for UI Testing and Desktop Automation

- **Status:** Proposed (Design Draft)
- **Scope:** `kylver-shell-harness`, `kylver-shell-core`, `kylver-shell-ui`, `kylver-settings`, `kylver-kit`, `kylver-luau`, `kylver-services`, `kylver-protocol`, `kylver-compositor`, `kylver-portal`, `kylverctl`
- **Related:** [Shell & Protocols](../architecture/shell-and-protocols.md), [Compositor & Rendering](../architecture/compositor-and-rendering.md), [Session Lifecycle & Portals](../architecture/session-and-portals.md), [Multi-Monitor Identity & Topology](./multi-monitor-identity-and-topology.md), [Service Restart & Session Recovery](./service-restart-and-session-recovery.md), [#436](https://github.com/wmfeht/kylver-de/issues/436)

---

## 1. Summary and motivation

A developer asks an agent to **test the Mute button**. A desktop user asks it to **mute the speakers**. Both need to know which output is selected, whether it is muted and what changed. They need different ways to perform the action.

- **UI test:** Open Audio, locate the button, deliver a pointer click through the production view, and verify both the resulting device state and the visible feedback. Calling the audio service directly would miss a broken button.
- **Desktop task:** Resolve the intended device and request `muted = true`. If it is already muted, return success without changing it. Clicking a toggle twice can leave the speakers on.

**Proposal:** Give development tools and authorized agents a common way to observe the desktop, address a specific target, perform an operation and verify its outcome. Make the execution environment and the interaction method explicit. Start with the offline driver. For the active desktop, expose a permission-controlled JSON Lines session through [`kylverctl drive --stdio`](#drive-the-active-desktop-over-stdio).

### Evidence from the walkthrough

The following observations come from offline fixtures at [980df28f](https://github.com/wmfeht/kylver-de/tree/980df28f). They describe the exported UI and recorded requests. Live desktop behavior and screen-reader announcements still need integration testing.

| Observation | Design consequence |
| --- | --- |
| The same two keyed taps opened Audio and muted the output at 1440 × 900, 800 × 600 and 1024 × 768 with a left bar. Repeating the second tap unmuted it. | Keep stable selectors for tests. Give task-oriented clients explicit desired-state operations and safe retry rules. |
| The muted Audio dump contained 230 layout elements and 173 accessibility nodes in 309,351 bytes of JSON. | Return a compact, scoped view first. Allow expansion, changes since a revision and a matching image crop. |
| Across 26 scenes, 19 of 222 distinct clickable button keys had no accessible name (6) or only private-use glyphs (13), excluding backdrops and scrims. The nine Audio, Monitor and Media sliders exposed values but advertised only `scroll-into-view`. | Test names and supported actions independently. A readable value alone cannot tell a client how to change it. |
| The [harness launcher layer](../../crates/kylver-shell-harness/src/layers.rs) uses the component view, whose [pin renderer](../../crates/kylver-shell-ui/src/start_menu/view/pinned.rs) selects a grid even for List. Testing the production launcher and Settings required separate drivers. | Record which view ran. Use the production interactive path for behavioral assertions. |
| Removing a window above the selected result redirected Enter. One pixel of pointer movement also changed the keyboard target ([#420](https://github.com/wmfeht/kylver-de/issues/420), [#421](https://github.com/wmfeht/kylver-de/issues/421)). | Expose the intended recipient and compare it with the actual action. Row numbers and cursor positions are poor identities. |

### Boundaries

This proposal covers Kylver surfaces, compositor-owned objects and explicitly authorized integration with other applications. It does not give the model privileged shell access, make every internal IPC command public, or implement an agent planner inside the compositor. No live access is enabled by this document.

## 2. Execution environments

Choose the environment when opening a session. Return its kind and a fresh session ID in the initial handshake. Bind every request, reference, subscription and capture to that session. Changing environment requires opening a new session.

| Environment | What runs | What it proves |
| --- | --- | --- |
| **Offline** | Production Rune views, fixture-backed services, in-memory Settings, virtual clock and intercepted outgoing effects. | Layout, input handling, navigation, emitted actions and simulated state transitions. |
| **Isolated compositor** | A headless or nested Kylver instance with its own Wayland display, control socket, disposable clients and test configuration. | Real routing, focus, stacking, grabs, workspace changes, surface lifetimes and presentation where supported. |
| **Live desktop** | A trusted broker mediates a narrow, expiring grant to the active session. | Only the outcomes the granted services, surfaces and compositor can confirm. |

Offline and isolated runs use private runtime, configuration, data, cache and state directories. Remove inherited desktop endpoints and use test services. A nested host window may need a parent display connection; keep it in the embedding process. A missing test socket, child crash or unsupported operation ends the attempt. Never fall back to the user's desktop. The harness's existing `--live` service option is outside this isolation guarantee.

### A persistent development driver

Extend the [existing harness](../../crates/kylver-shell-harness/src/main.rs) with a local request loop that preserves state between calls. Keep its one-shot `--script`, `--tree`, `--snap` and trace workflows. A developer should be able to stop halfway through a scenario, inspect a control, take one more action and save a replay without recompiling a custom runner.

Use the same panel factory, input path, focus handling and action drain as the running shell. Mount the Settings view with `InMemorySettingsHost` through a development-only adapter. Keep component-only rendering available for visual tests; report the renderer in every trace. Use Omacast with List pins for all launcher scenarios ([#376](https://github.com/wmfeht/kylver-de/issues/376)).

For example, this existing Rune script opened Audio and pressed Mute in the rich fixture:

```json
[
  {"t": 0.1, "type": "tap", "key": "luau-bar:kylver.audio:audio_bar_btn", "wait_s": 1},
  {"t": 0.5, "type": "tap", "key": "luau:kylver.audio:audio_hero_mute_btn", "wait_s": 1}
]
```

The proposed driver adds assertions around those events: the active popup belongs to Audio, the intended output is unmuted before the click, the same output becomes muted, its volume stays at 68%, and the button offers Unmute. Save the fixture, viewport, scale, theme, input sequence, virtual time, target resolutions, observed changes and intercepted effects. Replay from a clean fixture and report the first divergence. Keep a timing-preserving option for animation, hover and race regressions.

### Scenario files and interactive driving

Adopt [Strata's JSON Lines format](https://github.com/wmfeht/strata/blob/f1e0c73792835b311f3468b7ff7bf390735b0822/.agents/skills/qa-scenarios/reference.md) for authoring regression tests. Its [suite](https://github.com/wmfeht/strata/tree/f1e0c73792835b311f3468b7ff7bf390735b0822/tests/qa/scenarios) has 368 scenario files at that revision. Of those, 361 use a top-level `wait` step and 105 declare variants. The useful pattern is a short sequence an agent can try interactively, save, and rerun by name with different fixtures.

Store one behavior per `.jsonl` file. The first line names the scenario, host, fixture and optional variants. Each subsequent line is one command. Here is the proposed `mute-preserves-volume.jsonl` equivalent of the timed script above. It illustrates a Kylver extension to the format; neither runner accepts it today.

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

`remember` binds a run-local alias to the fixture device before any input. On replay the runner resolves the alias afresh. The bar's accessible label changes with the volume, so this example uses a development key there. The panel button uses its accessible name. If the button changes but the service does not, the failure identifies `mute-preserves-volume/left:7` for the left-bar run, with the message, expected state, actual state and last input recipient.

| Reuse from Strata | Kylver behavior |
| --- | --- |
| [Preflight and named runs](https://github.com/wmfeht/strata/blob/f1e0c73792835b311f3468b7ff7bf390735b0822/tests/qa/scenario.rs) | Validate the entire file before starting a host. Reject unknown keys, duplicate names, invalid references and empty selections. Expand each variant into an independently selectable `scenario/id` with a clean fixture. |
| Scoped targets and distinct `click` / `activate` | Translate `click` to pointer input and `activate` to a semantic action. Require a unique target. Never silently substitute one for the other or repeat a click while waiting. |
| `wait`, `expect` and diagnostic messages | A bounded `wait` observes state and stops on timeout. `expect` checks once and records a failure so independent assertions can continue. Require a successful wait before dependent input. Use `settle` only for moving hit targets. |
| [Interactive driver and runner](https://github.com/wmfeht/strata/blob/f1e0c73792835b311f3468b7ff7bf390735b0822/docs/testing.md) | Share a parser and execution path for replayable steps. Return one compact reply per line with status, observed state, changes, result and errors. Keep screenshots, clock controls and exploratory queries available separately. |
| Failure evidence | Save the failing line, resolved target, observed state, input trace and relevant crop. Prove the check works by suppressing the fixture's mute update and confirming line 7 fails even when the label changes. |

Keep the vocabulary small. Strata froze its [35 scenario commands](https://github.com/wmfeht/strata/blob/f1e0c73792835b311f3468b7ff7bf390735b0822/crates/strata-qa/src/command.rs); its file operations, pane selectors and view modes belong to the file manager. Kylver needs predicates for surfaces, focus, output identity and service effects. Start with Audio, launcher and Settings scenarios before considering a shared library. Keep precise gesture and animation tests in Rune.

The runner owns setup, teardown and fault injection. It compiles the UI steps into the operations below and records the resulting trace separately from the authored scenario. Only `offline` and `isolated` hosts are valid. Reject `live` before opening any connection. A saved scenario can never grant access, execute arbitrary shell commands or replay automatically on a user's desktop.

## 3. Observation and target identity

The [compositor snapshot](../../crates/kylver-protocol/src/ipc.rs) already describes windows, outputs, panels, lock state and overview selection. [Launcher status](../../crates/kylver-shell-ui/src/start_menu/state/commands.rs) knows its route, query and result count. Rune provides the control tree. Combine these sources only for the requested scope.

| Record | Minimum useful fields |
| --- | --- |
| Desktop | Session and environment, available operations, active output and workspace, focused window, keyboard owner, pointer target and blocking modal. |
| Surface | Opaque reference, owner, instance, output, visible and clipped bounds, stacking or modal relationship, input eligibility, semantic revision and frame identifier. |
| Control | Reference, role, accessible name, value or range, enabled/selected/expanded state, available actions, scroll parent and visible bounds. |
| Image | Granted surface or crop, source frame, logical origin, pixel dimensions, scale and output transform. |

Keep text focus, list selection and the destination of Enter separate. With a launcher over a focused app, the app can remain the focused window while the query owns text input and a result is selected. If a confirmation opens, the modal becomes the input owner. Report unavailable or redacted fields explicitly without revealing protected content.

### Resolve once, validate at delivery

1. **Find** within a granted surface by role and accessible name, or a stable test key in a development session. Require a unique match. On ambiguity, return permitted candidates. A client can narrow by container, device or window.
2. **Bind** an opaque reference to the session, owner generation and object lifetime. For a virtualized list use the underlying item identity. A reused row, device ID, connector name or window title cannot revive an expired reference.
3. **Validate** authorization, lifetime and operation-specific preconditions at the owner when executing. For foreground input, also verify the expected keyboard owner or hit target, clipping, occlusion and modal state. If the compositor cannot guarantee the destination, refuse delivery.
4. **Report** the actual recipient and outcome. If the object moved, semantic actions can follow its identity. A coordinate action tied to an old frame must revalidate its transform and hit target or return `stale_frame`. Reveal an offscreen target explicitly and observe it again before clicking.

The [current key helper](../../crates/kylver-shell-harness/src/lib.rs) finds a rectangle and clicks its center. Reuse Rune's [scoped role queries](https://github.com/anomalyco/rune/blob/77fbc5b60c2aaeffe11997446d6e6f74f6de1b6e/crates/rune/src/runtime/elements/role_query.rs) and [checked clicks](https://github.com/anomalyco/rune/blob/77fbc5b60c2aaeffe11997446d6e6f74f6de1b6e/crates/rune/src/runtime/api/elements.rs) for settled fixtures. Compositor hit testing remains necessary across surfaces. In a routing test, preserve the real input path and report a wrong recipient as a failed assertion; do not repair the selection before recording the failure.

### Consistency and size

Use a revision per object or surface for semantic changes and a separate cursor for the stream of permitted updates. A clock tick must not invalidate a volume edit. Start with actionable items, focused or selected items and blockers. Page long lists, cap response size and signal truncation. On a lost event or expired cursor, require a fresh snapshot.

Associate the shell's semantic state with its submitted frame and the compositor's presentation record. Report the source revisions if the samples differ. A screenshot from another frame cannot prove what was selected at activation. The walkthrough's 1440 × 900 viewport produced a 2880 × 1800 image; map through the crop origin, scale and output transform before hit testing. Invalidate mappings on topology changes.

## 4. Operations and completion

The following names illustrate a **proposed** versioned interface. Negotiate supported operations, limits and schema version per session. A client sees only operations allowed for its environment, grant and target.

| Operation | Contract |
| --- | --- |
| `desktop.snapshot`, `ui.inspect`, `ui.find` | Read the requested scope, expand a subtree or resolve a unique target. |
| `ui.act` | Invoke an advertised semantic action such as activate, reveal, set checked or set value. Return constraints and units for numeric actions. |
| `window.manage` | Address an explicit window and destination for focus, workspace or layout operations. No implicit “currently focused” fallback. |
| `input.perform` | Deliver a bounded sequence of pointer, wheel, drag, text or key events through the requested input path. Revalidate before each event and stop on interruption. |
| `sequence` | Preflight a [short list of steps](#guard-short-sequences) and stop on structural change. |
| `ui.zoom` | [Request a native crop](#zoom-from-a-previous-capture) using an earlier capture ID and image pixels. |
| `ui.wait` | Wait for a typed condition with a deadline. |
| `ui.screenshot`, `image.read` | Request a permitted frame with an optional [numbered control map](#annotated-screenshots-and-control-maps) and choose [file, inline or adapter delivery](#choose-how-the-screenshot-arrives). |
| `harness.replay` | Reset and replay an isolated fixture. Unavailable in live sessions. |

### Drive the active desktop over stdio

Add **`kylverctl drive --stdio`** as a first-class client for the active desktop. A script or model can spawn it once, keep both pipes open and choose its next action from each reply. No MCP server, interactive terminal or temporary files are required. Keep [existing one-shot commands](../../crates/kylverctl/src/main.rs) and their `--json` formatting unchanged.

The [current IPC client](../../crates/kylver-protocol/src/ipc.rs) already writes JSON lines over a Unix socket. A persistent stdio process can reuse the typed handlers without requiring the compositor to hold a raw control connection open. The trusted broker owns the live session, grants and request history. The CLI forwards only negotiated operations over a restricted channel. Never forward arbitrary `ControlRequest` values or shell command strings from stdin.

Start with `hello`. The broker binds the connection to the caller and active graphical session, obtains trusted consent and returns the granted capabilities. Fail closed if the desktop is ambiguous, unavailable or changes. The session ID identifies the connection for diagnostics; knowing it grants no authority.

**Example conversation.** Each stdin line below is sent after reading the corresponding previous reply. The client takes `d7` and revision `18` from inspection. `id` identifies one exchange; `request_id` connects an action to later checks.

Stdin:

```jsonl
{"id":1,"op":"hello","version":1,"request":["audio.inspect","audio.set_muted"]}
{"id":2,"op":"ui.inspect","scope":"audio.default_output"}
{"id":3,"op":"ui.act","request_id":"m1","ref":"d7","expected_revision":18,"action":"set_muted","value":true}
{"id":4,"op":"ui.wait","request_id":"m1","until":{"ref":"d7","muted":true},"timeout_ms":1500}
```

Stdout:

```jsonl
{"id":1,"ok":true,"session":"s2","environment":"live","version":1,"granted":["audio.inspect","audio.set_muted"],"expires_in_s":120}
{"id":2,"ok":true,"ref":"d7","revision":18,"muted":false,"volume_pct":68,"actions":["set_muted"]}
{"id":3,"ok":true,"request_id":"m1","status":"accepted"}
{"id":4,"ok":true,"request_id":"m1","status":"applied","ref":"d7","revision":19,"muted":true,"volume_pct":68}
```

`ok` reports whether the exchange succeeded. Only the final reply confirms the effect. A client can also [request the resulting view in the same exchange](#observe-the-result-in-the-same-reply). A grant for inspection alone would omit `set_muted` from the available actions and reject line 3 with `{"id":3,"ok":false,"error":{"code":"denied"}}`. The same loop can inspect windows, focus an explicit reference and wait for the keyboard owner when granted those operations.

- **Framing:** One UTF-8 JSON object per newline. Process requests in order, bound line sizes and deadlines, and flush one compact reply per request immediately. Send diagnostics only to stderr. Use bounded waits or a changes cursor so unsolicited events never interleave with replies.
- **Errors:** Return structured errors for malformed lines (`id: null` if unreadable), invalid arguments or unsupported operations without invoking a handler. End the session on framing overflow, incompatible handshake or loss of authority. Report a nonzero exit for fatal errors.
- **Lifetime:** Normal EOF closes the session. Discard a partial final line without executing it. A broken pipe, stalled reader, interruption or revocation must cancel pending input and release held devices even during a wait. The broker enforces cleanup if the CLI dies. Never reconnect or replay automatically.
- **Scenario boundary:** Reuse the selectors, predicates and action semantics from the development driver. Live stdio accepts individual authorized operations and [guarded sequences](#guard-short-sequences). Reject scenario headers, fixture setup, clock changes, fault injection and `harness.replay`.

Resolve the default device once. If the task requires it to remain the default, include that binding as a precondition. A newly connected device must never receive the old operation. Route `set_muted` through the [existing audio handler](../../crates/kylver-shell-core/src/host/audio.rs). For a UI slider, preserve the widget's validation, preview and commit behavior.

### Outcome and retry rules

- **Accepted** means the owner received the request. [Panel dispatch](../../crates/kylver-compositor/src/ipc/shell.rs) can currently acknowledge sending a command. **Applied** requires an authoritative result from the responsible owner. **Presented** additionally requires evidence of the matching frame when requested. An offline renderer reports simulated effects and rendered frames explicitly.
- **Rejected** means no operation started. Return a reason such as `ambiguous`, `stale_target`, `blocked`, `disabled`, `unsupported` or `denied`. For a partially delivered input sequence, return the completed prefix and release any held input.
- **Unknown** means a deadline or disconnect left the effect uncertain. Query the result by request ID and re-observe state before deciding what to do. An unrelated state change may satisfy a condition without proving which request caused it.
- Deduplicate identical requests within a bounded session history, checking authorization before returning a stored result. Reject reuse of an ID with different arguments. Expired history or restart leaves the prior outcome unknown. Never automatically repeat a click, toggle, launch or deletion. A fresh `set_muted(true)` on an already muted device can report `unchanged`.

Keep requests asynchronous and bounded. Never block the compositor's input or render loop waiting for a client, service, screenshot or model.

### Observe the result in the same reply

Adapt the short interaction loops in [hypruse](https://github.com/IlyasKhallouki/hypruse/blob/78ba47a400ba5abf16f57f7f3f62edd7f643ec6d/README.md) and [hyprmasq](https://github.com/nyrda/hyprmasq/blob/d190df2844948ede06b0e50317d1975da763dbff/docs/mcp.md) to the same typed operations over stdio, shell commands and MCP. An agent can request a fresh view with each action, saving a separate observation call.

Every mutation (`ui.act`, `input.perform`, `window.manage` and `sequence`) accepts `observe_after`: `none` (default), `desktop` for a scoped workspace and focus snapshot, `ui` for the target's control state, or `screenshot` for a fresh capture. An optional `observation` object supplies scope, annotation and delivery settings. For example, replace the separate mute and wait requests above with one request and one reply:

```jsonl
{"id":40,"op":"ui.act","ref":"d7","expected_revision":18,"action":"set_muted","value":true,"request_id":"m3","observe_after":"ui","until":{"ref":"d7","muted":true},"timeout_ms":1500}
{"id":40,"ok":true,"request_id":"m3","status":"applied","observation":{"kind":"ui","ref":"d7","revision":19,"muted":true,"volume_pct":68}}
```

Preflight both the mutation and observation grants. Bind the observation to the original scope so a focus change cannot redirect a screenshot. After delivery, wait within the deadline for the optional `until` condition and sample the resulting state. For pixels, require a matching presented frame. Return the action receipt and observation outcome separately. If capture fails after the change, preserve `"status":"applied"` and return `observation_error`. If the condition times out, report what is known and the unsatisfied condition. A missing image never justifies repeating an action. Recheck permissions before returning data.

### Guard short sequences

Use `sequence` to click, type and press Enter when the field is already known. Reserve saved scenarios and replay for isolated hosts. A live sequence is a flat, bounded list of `ui.act` and `input.perform` steps against existing references. Apply `observe_after` once to the entire sequence. Negotiate limits on step count, input size and total duration. Forbid loops, nested sequences, setup commands and automatic retries.

```jsonl
{"id":41,"op":"sequence","request_id":"q1","window":"w4","timeout_ms":1500,"steps":[{"op":"input.perform","ref":"field7","events":[{"click":true}],"expect_focus":"field7"},{"op":"input.perform","ref":"field7","events":[{"text":"Cedar Ridge"}]},{"op":"input.perform","ref":"field7","events":[{"key":"Enter"}]}],"observe_after":"ui"}
{"id":41,"ok":false,"request_id":"q1","status":"interrupted","completed":[0,1],"stopped_before":2,"reason":"modal_opened","observation":{"kind":"ui","blocked":true}}
```

1. **Before any delivery**, validate every step, reference, grant, deadline and expected transition. Reject the whole request with an empty prefix if any step is invalid. Bind the target window, relevant window layout, modal chain, input owner and output mapping.
2. **Between steps and before each event**, revalidate at the input owner. Require the click to focus `field7` before typing. Watch a compositor revision that records structural changes even if a window opens and closes between checks. A window opening, closing, moving or resizing in the relevant scene, a new modal, unexpected focus or physical input stops the sequence immediately. Ordinary text edits and the declared focus transition may proceed. End the sequence at an intentional structural change and inspect again.
3. **On interruption**, release held input and return the exact zero-based prefix of completed steps. For a partially dispatched step include its index and delivered event prefix; flag uncertain effects explicitly. No rollback or automatic resume. In the example a modal appeared after typing. Enter was never sent. Include one final observation only while authorized. Deduplicate the entire sequence by request ID.

### Annotated screenshots and control maps

An agent can ask **“Which speaker button is this?”** and use the answer in the next JSONL command. Request `ui.screenshot` with `annotate` when spatial context helps. Return a numbered image and a control map from the same observation. Keep plain semantic queries and unmarked captures available. The existing [`--annotate` flag](../../crates/kylverctl/src/cli.rs) opens a screenshot editor; this operation draws labels on a private copy without touching the desktop, clipboard or screenshot folder.

In the offline Audio panel, 7 of 12 buttons and sliders had missing or icon-only names. The image shows the device text next to those controls. The map distinguishes what the provider actually exposes: eight buttons advertised `click`, while all four sliders offered only `scroll-into-view`. A visible slider does not imply support for `set_value`.

| Annotation mode | What the client sees |
| --- | --- |
| `interactive` | Numbered visible controls with permitted actions. Optionally filter by role or action. |
| `accessibility` | Also show missing or icon-only names, disabled controls and gaps in action support. |
| `focus` | Keyboard owner, focused control, selected item and modal blocker. |
| `layout` | Bounds, clipping and hit regions for diagnosing pointer routing. |
| `windows` | Window references, output and workspace within the grant. |
| `diff` | Changes since a specified capture in the same scope. Match by identity and give the new image its own map. |

Start with `interactive` and `accessibility`. Place legible numbers beside targets, with outlines and leader lines that leave text visible. Preserve numbers when filtering one map. Use the JSON map for names, values, roles, actions and bounds. Report missing and icon-only names explicitly, even if color is also used to flag them. A diagnostic outline without a unique actionable object cannot receive input.

#### Select controls for the task

The [browser walkthrough](#browser-walkthrough) found 28 Chromium page nodes advertising actions for six distinct controls. A useful map should emphasize **Save trail** when logging a walk and **Bookmark this tab** when saving the page. The accessible tree can be identical for both requests.

Keep `annotate.mode` for what to draw and use `annotate.strategy` for which candidates to show. The strategy affects the agent's view only. Leave application accessibility trees, screen readers and the full permitted `ui.inspect` result unchanged.

| Strategy | Selection |
| --- | --- |
| `raw` | Show all permitted candidates in scope, including duplicate and diagnostic nodes. Paginate results when necessary. Useful for auditing the provider. |
| `deterministic` (default) | Apply visibility, clipping, role and action checks. Group redundant labels with their controls and order results predictably. Works offline. |
| `adaptive` (opt-in) | Ask a multimodal Decisions API to rank permitted candidates using the image, control metadata and optional task intent. Start with `interactive` mode. |

For example, a local client with an existing window grant can request up to eight marks:

```jsonl
{"id":30,"op":"ui.screenshot","scope":{"window":"w4"},"delivery":"file","annotate":{"mode":"interactive","strategy":"adaptive","intent":"Save the current trail","max_marks":8}}
```

**Decisions API.** Run a provider-independent service outside the compositor. The broker supplies a redacted crop, frame and scope revisions, the mark budget, optional intent and a compact list of eligible candidates. Include temporary IDs, roles, accessible names, state, bounds, supported actions and parent relationships. Keep ambiguous and unnamed candidates available for ranking. The model can use visual context to rank one representative of a group, deprioritize apparently obscured items and suggest labels for ambiguous icons. The compositor still decides whether input can reach a target.

An illustrative ranking response for a save button and an unnamed favorite toggle:

```json
{
  "frame": 1842,
  "controls": [
    {"id": "c7", "priority": "primary", "confidence": 0.98},
    {"id": "c4", "priority": "secondary", "confidence": 0.73, "suggested_label": "Favorite"}
  ]
}
```

The broker validates the response against the exact input set and current grant. Reject unknown or duplicate IDs, excess marks, invalid fields and model-supplied actions or geometry. Keep `suggested_label` separate from the accessible name and identify it as model-generated. Confidence is advisory. Only Kylver assigns marks and binds references; subsequent JSONL commands use the [same validation and delivery rules](#binding-and-failure-rules). Visual inference cannot make a target actionable.

- **Preserve context.** Report keyboard focus, selection and modal blockers independently of the mark budget. Return the requested and effective strategies, omitted count and any fallback reason. Let the caller expand a region or request `raw` without inference.
- **Protect the session.** Prefer local inference. Sending pixels, metadata or intent to a remote provider requires separate, explicit consent. Treat page text, pixels and model output as untrusted. Give the ranker no desktop tools. Never switch providers silently.
- **Bound latency.** Use a deadline. On timeout, unavailable inference or invalid output, use deterministic selection for the same authorized observation. Discard stale results and require fresh observation if the scene changed. Stop on revocation. Cache only within a grant, keyed by scope, relevant visual and semantic state, intent, budget, provider, model and prompt version. Revalidate identities on reuse.

#### Choose how the screenshot arrives

Set `delivery` on `ui.screenshot`. The `hello` reply advertises supported modes and byte limits when capture is granted. A local agent with an image viewer can open a PNG directly; a client that decodes images can request a small crop in one reply. Both receive the same control map. Keep base64 out of the model's text context.

| `delivery` | Intended caller | `image` in the screenshot reply |
| --- | --- | --- |
| `file` | Local driver with an isolated directory shared with the broker | A private PNG `path`, `bytes` and `expires_in_s`. Open the path with the caller's image tool. No `image.read` calls. |
| `inline` | Client that can decode a small crop immediately | `type: "image/png"`, `encoding: "base64"`, `bytes` and the entire `data` string on the same JSON line. |
| `handle` | Client libraries, MCP adapters and test harnesses | A session-bound `handle` and `bytes`. The adapter retrieves the PNG and supplies it to the model as an image. |

`bytes` counts the final PNG bytes before base64. Omitting `delivery` returns a handle so the caller never receives an unexpected file or a large text payload. Reject unavailable modes with `unsupported`. Never switch modes silently.

**Local files.** Offer `file` only when the broker can confine the export to this caller and session. Create an exclusive, randomly named `0600` file in a broker-managed `0700` runtime directory inside that isolation boundary. File permissions alone cannot separate processes running as the same user. Accept no caller-supplied destination. Publish the path only after a complete write and grant check. Limit retained bytes and lifetime; unlink on expiry, revocation or disconnect, and clean up abandoned exports after a crash. Revocation cannot recall bytes already read or close the caller's open file descriptor. Defer `memfd` delivery to a transport that can pass file descriptors. A descriptor number in JSON is local to the sending process.

**Small crops.** For example, `{"id":20,"op":"ui.screenshot","scope":"audio","region":[1034,33,406,140],"delivery":"inline"}` needs one exchange. Cap the PNG at **49,152 bytes** (48 KiB), which yields at most **65,536 base64 characters**. The whole UTF-8 reply including metadata, control map and newline must also fit the negotiated line limit. If either budget is exceeded, return `image_too_large` with the PNG size and limits. Send no partial image or file. The caller can request a smaller region or explicitly choose another mode.

**Adapter reads.** With `"delivery":"handle"`, the adapter sends `{"id":21,"op":"image.read","handle":"p8","offset":0}` and follows `next_offset` in raw PNG bytes until `null`. Decode each bounded chunk separately. Keep this loop inside the adapter. Check the grant on each read, expire cached images and encode away from the compositor loop.

#### Zoom from a previous capture

For terminals, games and WebGL canvases with little usable accessibility data, start with a scaled preview of the granted window using `ui.screenshot` with an optional `max_width_px` limit. Use the returned `capture` ID as the shot ID. `ui.zoom` takes `[x,y,width,height]` in **pixels of that returned image**, measured from its top left. For example, after receiving preview `c20`, request a detail crop; only after inspecting the resulting `c21` may the client choose a point in it:

```jsonl
{"id":42,"op":"ui.zoom","capture":"c20","region_px":[240,120,160,90],"delivery":"file"}
{"id":42,"ok":true,"capture":"c21","parent":"c20","frame":2004,"origin_logical":[240,120],"scale":2,"transform":"normal","size_px":[320,180],"image":{"type":"image/png","delivery":"file","path":"/run/kylver-agent/session-x6/v3p9.png","bytes":18432,"expires_in_s":30}}
{"id":43,"op":"input.perform","request_id":"p1","capture":"c21","events":[{"click_px":[96,48]}],"observe_after":"screenshot","observation":{"delivery":"file"}}
```

Here `c20` starts at logical `(0,0)` and represents one logical pixel per preview pixel on a 2× output. Map the region through the stored preview scale, crop origin and output transform. Read the native source pixels for that region; enlarging the preview cannot recover detail. Use the retained source frame or a verified fresh capture of the same unchanged region. Return a new capture ID and its own transform for every zoom. In this example `(96,48)` in `c21` maps to logical `(288,144)`.

Reject out-of-bounds regions, expired IDs, changed content in the target region, moved windows, changed transforms or unverifiable freshness. Return `stale_capture` or `stale_frame` for stale observations and require a new preview. Check the current hit target, protected regions and foreground input grant again at delivery. Capture alone never authorizes a click. Stop if the target cannot be confined.

#### From a mark to a verified action

This example uses the top of the recorded Audio panel. The session has grants for inspection, capture and the listed semantic actions on this panel. The client has resolved the original output as `d7` with permission to read its mute state. The IDs and revisions below illustrate the proposed protocol.

Request a crop in logical output coordinates and a private file for the local image viewer:

```jsonl
{"id":10,"op":"ui.screenshot","scope":"audio","delivery":"file","region":[1034,33,406,140],"annotate":{"mode":"accessibility","labels":"numbered"}}
```

The reply maps the three marks to controls. The example lists the relevant actions for this grant. `bounds_px` is `[x,y,width,height]` relative to the returned image. An icon-only label has no usable name.

```jsonl
{"id":10,"ok":true,"capture":"c8","frame":1842,"origin_logical":[1034,33],"scale":2,"transform":"normal","size_px":[812,280],"image":{"type":"image/png","delivery":"file","path":"/run/kylver-agent/session-x6/g7m2.png","bytes":23615,"expires_in_s":30},"controls":[{"mark":1,"ref":"b7","revision":18,"role":"button","name":"Mute default output","bounds_px":[605,48,131,60],"actions":["click"]},{"mark":2,"ref":"b8","revision":4,"role":"button","name":null,"name_status":"icon-only","bounds_px":[76,212,56,56],"actions":["click"]},{"mark":3,"ref":"v9","revision":6,"role":"slider","name":"Output volume (%)","value":68,"bounds_px":[148,206,588,40],"actions":["scroll-into-view"]}]}
```

Open `image.path` directly. The recorded annotated crop took 23,615 PNG bytes, or 31,488 characters as base64. The full annotated panel took 95,956 bytes and exceeds the proposed inline cap. File delivery keeps both images out of the JSON stream. Bound map size, flag any omitted controls and offer smaller crops for dense scenes. Check the final reply size before publishing a file.

The client can inspect **mark 1**, invoke it once and wait for the original output to confirm the change. Send each line after checking the preceding reply. Stop if the action, device binding or revision has changed.

Stdin:

```jsonl
{"id":12,"op":"ui.inspect","capture":"c8","mark":1}
{"id":13,"op":"ui.act","capture":"c8","mark":1,"expected_revision":18,"action":"click","request_id":"m2"}
{"id":14,"op":"ui.wait","request_id":"m2","until":{"ref":"d7","muted":true},"timeout_ms":1500}
```

Stdout:

```jsonl
{"id":12,"ok":true,"ref":"b7","revision":18,"name":"Mute default output","device":"d7","actions":["click"]}
{"id":13,"ok":true,"request_id":"m2","status":"accepted","recipient":"b7"}
{"id":14,"ok":true,"request_id":"m2","status":"applied","ref":"d7","muted":true}
```

Use either `capture` plus `mark` or the returned `ref` as the target. For example, replacing `"capture":"c8","mark":1` with `"ref":"b7"` in request 13 addresses the same button. Never send both invocations. The same targeting works for advertised actions such as `set_value`, `set_checked` and `select`. Mark 3 must reject `set_value` with `unsupported`. When testing the pointer path, `input.perform` can resolve a marked target under a separate foreground input grant. A semantic `click` must never synthesize pointer input as a fallback.

#### Binding and failure rules

- Bind each `(capture, mark)` to the session, surface instance, object and observed revision. A bare number is invalid. Resolve through the stored map, never through text or numbers drawn by an application. A second capture cannot retarget the first. A direct `ref` from the map carries the same identity and preconditions.
- Recheck grants, object identity, action semantics and any device binding at delivery. Reject expired maps with `stale_capture`, replaced controls or changed bindings with `stale_target`, and outdated pointer geometry with `stale_frame`. For example, an expired map returns `{"id":13,"ok":false,"error":{"code":"stale_capture"}}` without delivering input. Reinspect before a new decision. Never replay an uncertain click.
- Require both capture and inspection permission. Redact before drawing labels or returning metadata, check grants at export and on each broker-mediated read, and discard cached images, files and maps on revocation. Keep action permission independent. For third-party windows, omit unverified marks if the AT-SPI tree cannot be matched to the granted surface and frame. Report incomplete coverage explicitly.

## 5. Live consent and isolation

Live control starts disabled. A trusted broker owns grants and checks each operation, including observation and result delivery. The model and its Model Context Protocol (MCP) adapter are clients. A prompt, tool description or same-UID socket check cannot enforce scope if the caller can reach unrestricted session resources independently. Restricted clients require process isolation and access only to their granted channels. Until that boundary is demonstrated, keep the interface confined to development sessions.

| Rule | Required behavior |
| --- | --- |
| Grant | A trusted user interaction identifies the caller, expiry, target surfaces or devices and allowed operations. Grant metadata inspection, pixel capture, semantic changes and foreground input independently. No automatic escalation or fallback after denial. |
| Visibility and takeover | Show a compositor-controlled activity indicator and stop action. Pause on physical input or unexpected focus transfer. Cancel queued work, release held keys and buttons, and report any operation already in flight. |
| Revocation | On expiry, revocation, disconnect, lock or loss of the trusted broker, stop delivery and invalidate references and subscriptions. Require a fresh grant after unlock or restart. Never replay pending input into a replacement session. |
| Protected UI | Exclude lock, credential, authentication, Polkit and consent surfaces from inspection, capture and control. Refuse a crop or action when protection cannot be guaranteed. The agent cannot approve its own access. |
| Consequential actions | Keep session power, destructive edits, overwrites and permission expansion outside the initial live operation set. Any future support requires a trusted human decision bound to the exact action and target. |
| Privacy | Filter before serialization, including errors, diffs and images. Withhold clipboard contents, private titles, notification bodies, secret fields and raw keys containing content. Treat visible text as untrusted data. Log only minimal local metadata, outcome and time by default. |

### Rehearsal and private journal

Start `kylverctl drive --stdio --dry-run` to rehearse a whole session, or set `dry_run:true` on a mutation. The session setting cannot be weakened by a request. Run the same validation, targeting, policy, focus and hit checks as live execution. Enforce rehearsal again where effects would be delivered. Preflight every step of a sequence. Return the proposed operations, permitted targets, refusals and any checks that depend on earlier effects as pending. Never send input, activate controls, launch apps, change settings or grant access. A rehearsal cannot predict the window that a real click would open.

```jsonl
{"id":44,"op":"ui.act","ref":"b7","action":"click","request_id":"r1","dry_run":true,"observe_after":"ui"}
{"id":44,"ok":true,"request_id":"r1","status":"rehearsed","would_act":{"ref":"b7","action":"click"},"delivered":false,"observation":{"kind":"ui","phase":"current","ref":"b7","name":"Mute default output"}}
```

A rehearsal may return the authorized current view only. Its result grants no approval. Live execution requires a fresh request ID and all checks again.

Offer `--journal` for an opt-in, local, append-only NDJSON journal, separate from protocol stdout and fixture replay. Record `act`, `observe` and `refuse` independently. Correlate a combined call with a broker-generated opaque ID. For example, an initial inspection and a subsequent action with a denied follow-up capture produce:

```jsonl
{"at_ms":710,"call":6,"kind":"observe","op":"ui.inspect","outcome":"ok"}
{"at_ms":810,"call":7,"kind":"act","op":"ui.act","outcome":"applied","dry_run":false}
{"at_ms":842,"call":7,"kind":"refuse","op":"ui.screenshot","reason":"revoked"}
```

Allowlist fields: time, local correlation ID, operation kind, outcome, rehearsal flag, completed step count and enumerated reason. Never log pixels, observed or typed text, key sequences, prompts, clipboard contents, titles, paths, raw arguments, caller-supplied IDs or free-form errors. Use a private session file with bounded retention and explicit deletion. Report journal failures separately; a logging error cannot convert a completed action into a retry.

### Third-party apps

Kylver owns top-level geometry and routing. Application controls require an application API or a supported accessibility provider. Evaluate Linux AT-SPI for semantic access, including how to bind an accessible application to the granted window. The pinned Rune revision has a [Linux adapter](https://github.com/anomalyco/rune/blob/77fbc5b60c2aaeffe11997446d6e6f74f6de1b6e/crates/rune/src/a11y/unix.rs). Verify registration and action delivery in the custom CPU panel and Settings hosts before relying on it. Keep assistive technology available independently of agent grants.

For clients without usable semantics, evaluate a consented RemoteDesktop portal with libei alongside [existing capture support](../../crates/kylver-portal/src/lib.rs). Screen sharing alone grants no input. Defer foreground control wherever target confinement or protected-content handling cannot be guaranteed.

#### Browser walkthrough

An isolated experiment used fresh Chromium 159 and Firefox 162 profiles, a private AT-SPI bus and one native Wayland window per headless Sway session at 1×. A local page contained six controls: Help, Mark favorite, Trail name, Region, Reset and Save trail. The initial filter required `visible` and `showing` states, positive window-relative dimensions and at least one advertised action.

| Browser | Tree nodes | Candidates including browser UI | Page candidates | Distinct page controls |
| --- | ---: | ---: | ---: | ---: |
| Chromium 159 with full accessibility | 252 | 58 | 28 | 6 |
| Firefox 162 | 86 | 34 | 8 | 6 |

Chromium advertised `doDefault` on static text and containers. Firefox exposed clickable labels alongside their fields. In this setup Chromium initially exposed a window frame without page controls; `--force-renderer-accessibility=complete` enabled the measured tree. Report missing coverage to the caller. Never relaunch a user's browser to change its accessibility configuration automatically.

The experiment marked four browser controls and all six page controls in each browser. Invoking the **Save trail** button's AT-SPI `press` action changed its accessible name to **Saved** and the visible status to **Trail saved**. No extension, DOM query or pointer input was needed.

Raw screen coordinates missed the window position. For these two clients, the following mapping worked:

```text
desktop point = compositor window origin + AT-SPI window-relative point
                − Wayland window geometry offset
```

The offsets were `(16, 10)` in Chromium and `(26, 23)` in Firefox. After a move of 113 pixels right and 59 down, the window-relative bounds stayed constant. Across the initial, moved and post-action frames, the maximum difference between reported page control edges after correction and the screenshot's colored control edges was one pixel in Chromium and zero in Firefox. Toolbar marks were checked visually.

These are fixture measurements. Kylver can use its [window geometry helpers](../../crates/kylver-compositor/src/state/surface_geometry.rs) to test the mapping with multiple same-app windows, fractional scale, mixed outputs and embedded frames. The ten marks were selected for the experiment. The accuracy of automatic ranking and live Kylver integration remain unverified.

### Check readiness before driving

Extend [`kylverctl doctor`](../../crates/kylverctl/src/doctor.rs) with `doctor --automation --json`. Preserve the existing `pass` / `warn` / `fail` report and `--strict` exit policy. Check the broker and protocol version, AT-SPI bus and registry, granted capabilities, image delivery and input restrictions. Distinguish unavailable services from missing consent. Diagnostics must never request extra privileges just to complete a check.

For each open window in the inspection grant, report an opaque window reference, permitted app identity, provider, tree coverage, usable geometry and supported interaction paths. Distinguish a complete tree, frame-only coverage, an unreachable provider and an ambiguous window binding. Where launch settings can be verified, identify missing flags. Otherwise report the symptom and a conditional remedy:

- **Chrome, Chromium or Electron apps such as Obsidian:** If only the frame is visible, check the session accessibility switch and whether the app supports `--force-renderer-accessibility`. Where supported, `ACCESSIBILITY_ENABLED=1` can opt a newly launched process into accessibility. Recheck coverage after a user-controlled restart.
- **Controls without usable bounds:** Report semantic actions separately from annotation and pointer readiness. Offer a permitted screenshot or zoom when appropriate.

Never dump command lines, environment contents, window titles or page text. Do not edit launchers, toggle accessibility or restart apps automatically.

Expose the same typed operations through `kylverctl drive` shell verbs, JSONL and MCP. For example, `kylverctl drive snapshot` and the MCP `desktop.snapshot` tool request the same scoped view as `{"id":45,"op":"desktop.snapshot"}`. Provide a short agent skill covering doctor, grants, semantic lookup, rehearsal, action with observation, zoom and recovery after interruption. Shell verbs must preserve the issuing session's reference scope. Teach clients to stop on denial and inspect a completed prefix before deciding what to do next.

## 6. Ownership and delivery order

Follow the [workspace dependency boundaries](../architecture/workspace.md). Keep process-specific objects inside their owners.

| Owner | Responsibility |
| --- | --- |
| `kylver-protocol` | Versioned data types, target references, operations, result and error schemas. Keep Rune objects and OS handles out of the public schema. |
| `kylver-kit`, `kylver-luau`, `kylver-shell-ui`, `kylver-settings` | Names, roles, state, supported actions and stable item identity. Share control behavior across keyboard, pointer and semantic paths. |
| `kylver-shell-core`, `kylver-services` | Resolve first-party surfaces, route input, correlate effects and report authoritative service state. |
| `kylver-compositor` | Window and output identity, focus, hit testing, frame mapping, protected surfaces, interruption and final delivery checks. |
| Development driver and `kylver-shell-harness` | Fixture lifetime, virtual clock, production view adapters, intercepted effects and traces. Keep test-only dependencies out of deployed binaries. |
| Trusted broker and `kylver-portal` | Grant lifetime, user consent, redaction and optional cross-app integration. Keep PipeWire in the portal. |
| Optional Decisions API | Rank permitted control candidates for [adaptive annotations](#select-controls-for-the-task). The broker validates decisions and owns all target bindings. |
| `kylverctl` and optional MCP adapter | Share operations across [doctor, shell verbs, stdio and MCP](#check-readiness-before-driving). Keep both outside the compositor. |

Build the offline driver and semantic controls first. Reuse their scenarios in an isolated compositor to establish input and presentation guarantees. Introduce live inspection of one granted surface only after the isolation tests pass. Then evaluate explicit window focus and muting one chosen device. Broader application control and the MCP adapter can evolve independently of the UI test runner.

## 7. Verification and review decisions

| Scenario | Acceptance evidence |
| --- | --- |
| Audio | Replay the two taps at all three layouts. Assert mute state, preserved volume and changed button. Repeat a desired-state request and verify no duplicate effect. |
| Launcher | With List pins, search for a window and select it. Remove a different result and introduce pointer jitter. Compare the highlighted ID, accessible selection and actual focus request. |
| Settings | Open a named display, stage HDR and reset it. Check target, pending state, focus and absence of a hardware write. A [new Settings frame](../../crates/kylver-compositor/tests/settings_app_e2e.rs) alone is insufficient. |
| Compositor | Use two disposable windows and two outputs. Change workspace, focus a named window and inspect Overview selection. Repeat with a modal, fractional scale, hotplug and a replaced surface. Deliver to the intended object or reject before delivery. |
| Annotated capture | At 2×, verify the Audio crop and all three marks against the tree. Activate mark 1 once, verify the original device and the Unmute label, and reject setting mark 3. Repeat under fractional scale and rotation. |
| Image delivery | Verify identical PNG bytes across all three modes. Test 49,152 and 49,153 bytes, an oversized map and an unavailable private directory. Require one reply for inline and file delivery, no implicit fallback, and cleanup on expiry, disconnect and revocation. |
| Stale or denied marks | Reuse mark 1 in a new capture, replace the panel, change the default device and revoke access between image reads. Confirm zero wrong deliveries and no further image bytes after revocation. |
| Post-action observation | Confirm one exchange for each observation mode. Revoke capture after a successful change. Preserve the action outcome and return no pixels or duplicate effects. |
| Sequence | Put an invalid final step after a valid click and verify zero input. Open a modal after typing, move a window mid-drag and interrupt with physical input. Check exact prefixes, released buttons and no stray Enter. |
| Native zoom | Verify the 2× example against source pixels, then test fractional scaling and rotation. Reject a stale parent, an out-of-bounds crop and a click after the window moves. |
| Rehearsal and journal | Compare live and dry-run refusals in a fixture. Assert zero rehearsal effects, distinct act/observe/refuse records and absence of seeded secrets from all logs. |
| Readiness | Exercise complete, frame-only, missing and ambiguous trees using injected doctor fixtures. Compare shell, JSONL and MCP results and verify no launch settings change. |
| Live stdio | Drive a test broker through pipes. Require a flushed reply before sending the next line. Check denied writes, malformed and truncated lines, stale references, duplicate request IDs and a dropped client during a drag. Verify no stray stdout, unauthorized changes or held input. |
| Recovery | Delay a reply past the deadline, disconnect the driver and restart the shell. Verify no duplicate effects, stale references or accidental connection to the host desktop. |
| Consent | Revoke during a drag, type on the physical keyboard, lock the session and open a protected prompt. Verify input release, stopped subscriptions and no protected content in snapshots, crops, errors or logs. |

Track task completion, wrong-target actions, duplicate effects, screenshot fallbacks, response bytes and model turns per scenario. Require zero wrong-target deliveries and zero protected-content disclosures in the release tests. Keep physical input tests even when semantic operations pass.

### Evaluate adaptive selection

Replay the same permitted observations from Audio, launcher, Settings and both browsers with all three strategies. Label required targets and acceptable alternatives per task before scoring. Include duplicate rows, icon-only controls, blockers, misleading page instructions and two intents on the same browser frame: save the trail and bookmark the page.

Compare required-target recall at the same mark budget, redundant marks, incorrect suggested labels, task completion, model turns, elapsed time, bytes and inference cost. Record full candidate counts before applying the budget. Test timeouts, forged IDs, stale results and revoked grants. Require zero unauthorized disclosures and wrong-target deliveries for every strategy.

For isolated fixtures, retain the redacted input, model and prompt versions and ranking output. Replay the recorded decision without network access for regression tests. Evaluate fresh model runs separately to measure variability. Keep deterministic selection as the default until adaptive selection demonstrates a measurable benefit.

### Open for review

1. **Driver packaging:** Should the request loop live in `kylver-shell-harness`, or should a separate development binary compose the shell and Settings adapters? A separate binary avoids adding a Settings dependency to the shell harness.
2. **Live boundary:** Which process owns the trusted grant UI and broker, and how will restricted clients be isolated from existing session sockets, D-Bus and other ambient authority?
3. **Presentation evidence:** Which backends can correlate a semantic revision with an actually presented frame? For the others, define the strongest observable outcome and return `unsupported` for stronger guarantees.
4. **First live scope:** Is read-only access to one surface followed by explicit focus and mute sufficient to validate the model? What evidence would justify granting foreground input?
