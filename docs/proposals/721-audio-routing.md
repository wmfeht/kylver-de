# Audio routing in Kylver Settings

[Issue #721](https://github.com/wmfeht/kylver-de/issues/721) · [Motion study, 24 s](./721-audio-routing/drag-to-wire.mp4) · [Gesture reference](./721-audio-routing/gesture-spec.webp) · [Implementation](#implementation) · [Acceptance tests](#acceptance-tests)

**Status:** Proposed implementation contract for Settings → Audio. The screens and motion study use simulated streams. The behavior below takes precedence over example labels, timings and device readings.

A caller wants to hear Discord on the desk speakers while Spotify stays on headphones. Select Discord, follow the highlighted cable to see where it plays, then drag its right socket to **Desk speakers** or choose **Use for Discord** on that card. Keep the call on its current output until the audio service confirms the move. Leave the microphone, other apps and system defaults alone.

[![Discord selected. Scarlett 2i2 feeds both OBS and Discord. Discord and Spotify play on HD 600, while Firefox plays on Desk speakers.](./721-audio-routing/graph.webp)](./721-audio-routing/graph.webp)

## What changes

- **Graph** replaces the flat application mixer when three readable columns fit. It combines routing with the everyday volume, gain, mute and meter controls. **List** offers the same operations for crowded sessions, small windows and keyboard users.
- **Devices** owns system defaults, hardware profiles, ports and test playback. A per-app move never invokes a default-device change. System bell and the Notifications chime link stay available independently of routing.
- **One gesture changes one existing stream.** Capture flows from a source into an app; playback flows from an app into a sink. Dragging starts on the app in either case. Users can change either side of a call independently.
- **Remember route** is opt-in. A normal move writes no Kylver preference. The shell can restore a remembered choice when the same stream role returns.
- Keep this a Settings feature. No arbitrary node patching, device-to-device links, new capture sessions, channel editing, virtual devices or changes to the shell mixer are required.

## Views and selection

### Graph

Use the order **Audio inputs → Applications → Audio outputs**. Align headings with their columns. Use stable node positions while volumes, peaks, activity and selection change. Draw curves behind the cards and sockets above them. At crossings, give the selected cable a background-colored gap so a crossing cannot be mistaken for a junction.

- **Devices:** show a recognizable name, port or profile that distinguishes duplicates, default marker, volume or gain, percentage and mute action. Show a live peak on the matching input and a count of distinct connected apps on an output. Keep **Connected** separate from **Default**.
- **Applications:** show icon, name, stream purpose and level. Expose sockets only for directions that exist. Combine one capture and one playback stream into a call only when their association is unambiguous. Preserve both stream IDs. Show separate rows for simultaneous streams of the same direction, such as a call and a screen share. Selecting a socket identifies which stream its level and mute control edit; label that direction explicitly. The list always exposes individual stream controls.
- **Selection:** selecting the app highlights its verified routes, thickens the cables and marks the endpoints with a check and text. Other routes remain visible. Below the graph, echo the app and actual device names, pending or error text, **Undo** and the scope of **Remember route**. Keep selection by identity across refreshes. When nothing is selected, invite selection; never move a stream just because it received focus.
- **Alternatives:** put **Use for {app}** on compatible destinations. Include the stream purpose in the accessible name. If more than one stream could match, require a stream choice before sending a move. For unavailable directions, explain why, e.g. “Playback only”. Selecting an input must never start recording.

The reference graph is 980 × 464 logical px inside a 1280 × 824 window. It has 24 px side insets, 256 px device columns, a 248 px app column and two 86 px cable lanes. The four app rows are 84 px high on 100 px centers. These are reference measurements. Derive socket centers and hit areas from actual laid-out bounds after wrapping, scrolling and scaling.

| Playback only | Capture only | Both directions |
| --- | --- | --- |
| [![Discord moved to Desk speakers, with Undo available.](./721-audio-routing/playback.webp)](./721-audio-routing/playback.webp) | [![Discord now records from Built-in mic; OBS remains on Scarlett.](./721-audio-routing/microphone.webp)](./721-audio-routing/microphone.webp) | [![Discord uses Built-in mic and Desk speakers.](./721-audio-routing/both.webp)](./721-audio-routing/both.webp) |

### List, Devices and empty states

| View | Required behavior |
| --- | --- |
| [Compact list · 854 × 748](./721-audio-routing/list.webp) | Filter by app or stream. Keep app, purpose, input, output and level aligned. Use selectors for existing directions and text for absent ones. Stack controls before truncating identities. Clearing the filter restores the selected stream if it still exists. |
| [Devices](./721-audio-routing/devices.webp) | Group inputs and outputs separately. Show current port and profile, **Set as default**, level, mute, users and **Test sound** for outputs. Changing a shared profile may recreate nodes; identify affected apps and refresh identities before permitting another move. |
| [No active apps](./721-audio-routing/idle.webp) | Keep device cards, defaults, meters, sound tests and system sounds. Explain that playing or recording will populate the middle column. Hide the selected-app controls. |
| Filter has no matches | Keep query and counts visible. Offer **Clear filter**. Do not show “No active apps” for a filtered result. |
| Service unavailable or stale | Retain the Audio heading, **Retry** and independent settings. Name PipeWire or WirePlumber as appropriate. Suppress unsafe moves and distinguish last-known values from live state. |
| [Square corners and FiraCode Nerd Font](./721-audio-routing/square.webp) | Follow the user's font, scale, density and roundness. Keep sockets circular, focus outlines continuous and target bounds unchanged at zero radius. |

Default to Graph if the three columns, labels and sockets fit. Prefer List when they do not or the active streams exceed the visible rows. Let the user explicitly choose a scrollable Graph when width permits. Avoid automatic switching during interaction; preserve view preference, filter, selection, scroll and focus on return. When zoom or resize forces reflow mid-drag, cancel the drag first. Never draw an edge to a different visible row when its endpoint scrolls away.

Preserve 0–150% volume, the nominal 100% mark and saved levels while muted. Meter gain and measured signal are separate. On the theme's darkest opaque well, light peak segments cumulatively from green through yellow to red, with a numeric dB reading. A valid peak remains visible while muted. Bind it to its reported source only; distinguish idle, unavailable and muted. Never open microphones to populate meters.

Settings search must resolve existing destinations, including **Test sound**, the default devices, application mixer and system sounds. Open the relevant view, reveal the entire matched control and focus it. Keep app filtering local to the mixer.

## Drag and drop

[Watch the four scenarios](./721-audio-routing/drag-to-wire.mp4): output at 0:00, input at 0:06, cancellation at 0:12 and disconnection at 0:18. Each example lasts six seconds for readability. The pointer, transport, narration panel and simulated service delay belong to the demonstration only.

| Moment | Input and visible response | Host effect |
| --- | --- | --- |
| [Grab](./721-audio-routing/grab.webp) | Primary press in a **24 × 24 px** box centered on the socket selects the stream, shows direction and captures the pointer. Keep volume, mute and adjacent sockets outside the hit area. | None. Release before **4 logical px** of travel is a click. |
| [Drag](./721-audio-routing/drag.webp) | At 4 px Euclidean displacement, draw a temporary cable from the socket to the pointer without easing. Dash the old route, outline valid alternative cards and show **Drop here**. | None. Existing audio continues. |
| [Snap](./721-audio-routing/snap.webp) | Accept the entire compatible device card plus **12 px** on each side. Snap the tip to its free socket, use a solid outline and show **Release to connect**. Leaving the zone restores free tracking. | None. Never commit on hover. |
| [Release](./721-audio-routing/pending.webp) | Hit-test the final position again, release capture and revalidate both identities. Show **Connecting…**; retain the previous route and counts until confirmed. | Submit one move for the selected direction. Block duplicate moves on that stream while pending. |
| [Confirm](./721-audio-routing/confirmed.webp) | On an observed matching route, update both endpoints, counts and summary together. Pulse the new socket once for **160 ms**. Offer **Undo**. | Record the previous confirmed destination and any preference change. |
| [Change input](./721-audio-routing/capture.webp) | Drag the left socket to an input. The gesture goes left; the audio still flows from microphone to app. | Move only the selected recording stream. Preserve mute, gain and permissions. |
| [Cancel](./721-audio-routing/cancel.webp) | Esc, lost capture, window deactivation, release over empty space, the wrong direction or the original device clears the preview. Restore focus to the socket or nearest surviving row. | No move, preference write or Undo entry. |
| [Device disappears](./721-audio-routing/disconnected.webp) | Clear the target, identify the missing device and show the route actually in use. If the app exits, remove its pending UI. | Drop stale intent. After dispatch, refresh the graph and ignore obsolete replies. Never retry against a replacement ID. |

[![A temporary cable snaps to Desk speakers. The current HD 600 route remains dashed until confirmation.](./721-audio-routing/snap.webp)](./721-audio-routing/snap.webp)

Resolve overlapping margins by preferring a direct card hit, then the nearest compatible card. An exact tie has no target. Ignore secondary pointers. A slider drag must never become a wiring gesture. Esc cancels a preview; once dispatched, a request needs an observed outcome before it can be undone.

**Keyboard and accessibility.** Tab to a named socket, then press Enter or Space to reach compatible device actions. Arrow keys move between choices, Enter activates, Esc returns to the socket. The click action, keyboard action, List selector and drop must dispatch the same intent. Announce the app, direction, old and new device, result and recovery action. Keep keyboard focus distinct from selection and hover. Use symbols, text and stroke patterns alongside color. Reduced motion skips the pulse and interpolation; confirmation and failure remain explicit.

## Routing and persistence

**Live identity.** A stream or device handle includes the service connection generation, PipeWire global ID and object serial. Tie each move to the stream direction, expected current destination, requested device and a unique request ID. Numeric IDs can be reused. Recheck the handles and expected route at the host boundary; reject a stale, missing, incompatible, locked or ambiguous subject. Unrelated meter or volume updates must not invalidate a drag.

**Observed route.** Derive playback from stream output → sink input and recording from source output → stream input. Collapse stereo or multichannel links for the same pair to one cable. Track removal as well as creation. Distinguish a confirmed direct route, no active link, unknown topology and multiple destinations. Never infer the actual connection from the system default or a requested target. Keep ambiguous, externally managed or unsupported paths read-only and explain why. Preserve their existing links.

**Confirmation and conflict.** Keep transient preview, pending request and confirmed graph separate. A successful write or an `accepted` reply alone cannot establish the new route. Reconcile a fresh observation even when it arrives before the command reply. Bound the wait; on timeout, refusal or a competing move, refresh, report the observed endpoint or “Route unknown”, and offer an explicit retry if still valid. A later event may update reality but cannot complete a superseded request. Do not repeatedly force a route against session policy.

**Undo.** Offer the last confirmed manual change for the selected stream. Validate that the same stream is still on the expected new device and the previous device is available. Undo uses the same move and confirmation path, restoring the previous Kylver preference only after success. Invalidate stale history on an intervening external move, stream removal or service restart.

**Remember route.** Default off. The switch covers the selected app's displayed stream roles and directions; show the affected endpoints before saving. Scope stored choices independently by stable application ID, direction and stable role or stream discriminator. Resolve hardware by a persistent device identity and port. Never persist a PID, transient graph ID, display label or window title as the key.

- Enabling saves only confirmed, uniquely identifiable routes. Explain disabled or partial availability. Subsequent successful moves update only their own key. Turning it off removes Kylver's matching preferences without moving current audio.
- Restore once per matching new stream when both identities are unambiguous, even if Settings is closed. Respect explicit app targets, capture permission and policy. Skip and explain unavailable matches; never substitute a similarly named microphone. Provide a way to forget saved routes for absent devices in Devices.
- Keep live success and preference-write failure distinct. If saving fails, show the actual route and **Retry saving**. WirePlumber may restore targets independently. Verify its behavior before promising “This session only”; where Kylver cannot guarantee that wording, say “Kylver won't save this route” and explain external policy.

## Implementation

Baseline: `d2ae7d2d`. Follow the [workspace boundaries](../architecture/workspace.md) and [Settings service bridge](../architecture/shell-and-protocols.md). Keep the UI reducer pure and I/O at the Settings and shell host boundaries.

### Prove observation and one move first

[PipeWireSnapshot](../../crates/kylver-services/src/pipewire/snapshot.rs) currently carries devices, defaults, streams and one microphone peak. It has no per-stream endpoint relation. The [monitor](../../crates/kylver-services/src/pipewire/monitor.rs) tracks nodes, clients, metadata and devices; [dump parsing](../../crates/kylver-services/src/pipewire/dump.rs) needs link observations in both initial and incremental paths.

Extend the snapshot with capabilities, object identities and observed routes. Use backward-compatible defaults: missing data means unknown or unsupported. Reconcile link-only events, out-of-order endpoints, removals and reconnects. Keep the full refresh and monitor projections identical.

Prove playback and recording moves in an isolated PipeWire **and WirePlumber** session before enabling interactive routing. The candidate is a bounded `pw-metadata` operation on the stream's subject in the `default` metadata store, setting `target.object` to the destination's `object.serial` under WirePlumber policy. Validate stream immovability, target restoration and actual links. A profile or port selection, `wpctl set-default` or a volume command cannot implement a stream move. If safe targeted movement is unsupported, expose the limitation and keep other controls working.

Keep process execution inside [kylver-services](../../crates/kylver-services/src/pipewire.rs) using the existing bounded command runner and typed arguments. Respect [the PipeWire binding restriction](../../deny.toml). Do not add a second graph watcher in Settings, invoke a shell command from the UI, or change global WirePlumber policy.

### Move request and observation

For example, Discord playback currently uses HD 600. The UI sends the playback stream handle, expected HD 600 handle, requested Desk speakers handle and request ID. The host validates direction, ownership of the live handles and the expected connection before dispatch. A duplicate request ID cannot cause a second write. If the destination is already active, reconcile without a write or a new Undo entry.

| Observation | UI result |
| --- | --- |
| Command accepted, HD 600 link still present | Keep **Connecting…**. Do not increment Desk speakers or save the choice. |
| HD 600 unlinked, Desk speakers not linked yet | Keep the move pending. Show the old route as historical and avoid claiming it is still audible. |
| Only Desk speakers linked for the same playback stream | Confirm once. The recording handle and both defaults stay unchanged. |
| Stream replaced, policy chose another output or refresh failed | End the pending operation with a reason. Follow current observations, never a late reply from the previous stream. |

### Connect the existing layers

| Boundary | Deliverable |
| --- | --- |
| [Shell audio host](../../crates/kylver-shell-core/src/host/audio.rs) and [deferred dispatch](../../crates/kylver-shell-core/src/host/commands.rs) | Extend `audio-status`. Add a proposed `audio-move-stream` action carrying the validated move identity. Return correlated accepted, unchanged or failed outcomes; publish the observed graph separately. Run bounded work off the event loop. Keep existing [default, volume and mute edits](../../crates/kylver-shell-core/src/host/audio/change.rs) independent. |
| Shell preference owner | Load and atomically update per-user route preferences. Handle new-stream restoration and forget operations through the same validation path. Avoid feedback loops from observing the shell's own changes. |
| [Settings host contract](../../crates/kylver-settings/src/host/trait_def.rs), [live](../../crates/kylver-settings/src/host/live/audio.rs) and [in-memory](../../crates/kylver-settings/src/host/in_memory/audio.rs) adapters | Mirror capabilities, requests, observations, failures and delayed replies. Keep the current no-argument test sound for the default output. Add explicit device targeting before offering per-output tests. Never temporarily change the default to test a speaker. |
| [Settings state](../../crates/kylver-settings/src/state/devices.rs) and [Audio page](../../crates/kylver-settings/src/pages/audio.rs) | Maintain selection, view, filter, drag, pending moves, Undo and preference status separately from the snapshot. Derive both views from one model. Reuse [Audio controls](../../crates/kylver-settings/src/pages/audio/controls.rs). Coalesce pointer redraws; do no service I/O during motion. |
| Hardware capabilities | Profile and port strings in the current snapshot describe active values. Enumerating valid choices and changing them require separate host support. Show read-only values until available. Keep targeted tests and meters truthful when only default-device data exists. |

## Acceptance tests

Use [offline audio fixtures](../../crates/kylver-settings/src/host/in_memory/fixtures/audio.rs) for deterministic UI tests. Freeze the graph as shown above: **two sources, four apps, five directed stream routes and two sinks**. Discord owns separate recording and playback streams. The eight-stream List and muted Devices examples are separate fixtures.

| Exercise | Passing result |
| --- | --- |
| Move Discord playback via drag, device button, keyboard and List, starting fresh each time | Each sends one equivalent request. HD 600 goes from two apps to one, Desk speakers from one to two. Spotify, Firefox, OBS, Discord capture, defaults, gains and mute states remain unchanged. Undo restores the original graph. |
| Move Discord capture, then playback | OBS stays on Scarlett. Discord alone changes input; the second move preserves that choice. No capture link is created for Spotify. |
| Press, move 3 px, then 4 px; leave and re-enter the 12 px margin; cancel or drop on a slider | One preview starts at threshold. A press on a slider edits only level. Releasing a socket drag over a compatible card's controls routes once without activating that control. Invalid drops and cancellation write nothing. |
| Reject, delay, reorder or duplicate replies; reuse an ID; remove either end; restart the service | No false success, duplicate move, stale Undo, silent fallback or saved wrong target. Refresh restores the actual graph. An older backend still exposes existing controls. |
| Restart an app with Remember off, on and subsequently cleared | No Kylver restore while off. A unique saved match restores once with Settings closed. Missing, duplicate or blocked targets remain unresolved. Test independent WirePlumber restore policy and preference storage errors. |
| Resize, filter to zero, disconnect all apps, then interrupt the audio service | Graph and List preserve identity. All eight compact rows are reachable. Empty, filtered and offline states remain distinct. Retry and independent system sounds remain usable. |
| Run the [UI review checklist](../ui-style-guide/README.md#review-checklist) | Check 1440 × 940, 1200 × 760, 860 × 640 and 620 × 560; 1×, fractional and 2× scale; both reference fonts, enlarged text, long labels, duplicate names and 0/60/100/200% roundness. No clipped controls or drifting sockets. Text reaches 4.5:1 and essential edges, icons and focus 3:1 on the final composite. |

Extend [service tests](../../crates/kylver-services/src/pipewire/tests.rs), the [private server fixture](../../crates/kylver-services/src/pipewire/private_tests.rs), [shell tests](../../crates/kylver-shell-core/src/host/tests/devices.rs) and [headless Settings tests](../../crates/kylver-settings/tests/headless_settings_ui/audio_settings.rs). Include a monitor-only link change, muted saved levels, live peak attribution and search focus. Use `mise run test` for isolated tests and `mise run check` for the workspace gate. Verify real policy with disposable devices and streams in a private session; record observed links before and after each move.

### Design provenance

The linked images and silent recording are maintained design references from Doop, **Kylver · Desktop UI review → #721 · Audio routing** (canvas `ciZGExQpKv`, page `RiWKtKOkLN`). The editable entry frames are `RKnsV2A2hz` for Settings, `xs2es7BP8Y` for the drag prototype, `m9-Y3xWUrw` for the gesture sheet and `fh37oChrbM` for the walkthrough. In the prototype, **Try it** enables manual wiring. The application marks identify OBS Studio, Discord, Spotify and Firefox in illustrative fixtures. Use installed app artwork and Kylver theme tokens at runtime.
