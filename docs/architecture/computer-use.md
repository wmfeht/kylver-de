# Computer use

The CLI, broker and both development drivers share the typed request decoder in `kylver-protocol::automation`. Inspect the `hello` reply for the environment, timing and grants. After negotiation, `kylverctl drive` checks commands against the environment and maximum outcome strength before sending them. In `--stdio` mode, a local `invalid_argument` reply for a command after `hello` leaves the session open. The host checks requests independently.

| Host | Current behavior | Evidence |
| --- | --- | --- |
| `kylver-broker` | Returns `granted: []` and `delivery_modes: []` immediately for both empty and non-empty `hello.request` lists. No built-in consent modal, approval service, STOP badge, or human-response timeout exists. Diagnostics (`doctor.automation`) work; unconfigured clients receive structured `denied` refusals for live inspection, capture, and actions. | `kylverctl doctor --automation --json` reports broker and accessibility service readiness without prompting or stealing focus. `kylver-broker` socket tests verify zero-grant negotiation, self-grant rejection, and immediate refusals. |
| Isolated Audio inspection | Exercises `PipeWireService::inspect_default_output()` against a private PipeWire server with two virtual outputs. | `mise run test-audio-inspection` runs unattended and leaves the host audio session untouched. |
| Isolated panel inspection | Headless compositor and `kylver-shell --no-watchers` communicate over v12 `observe_panel` with direct test leases (no consent prompt). | `mise run test-panel-inspection` checks bundled bar reads, secret redaction, counter changes, and revocation on shell exit. |
| `kylver-dev-driver` | Production Rune bar, Audio and Bluetooth panels with fixture services. Session actions stay in the worker. | CPU pixels and control data up to `rendered_offline`. |
| `kylver-dev-driver --isolated` | Private headless compositor with disposable clients and up to [three applications](#switch-between-private-applications). | Snapshots up to `committed`. Supported windows offer keyboard input, bounded private AT-SPI discovery, screenshots and [pointer gestures](#send-pointer-gestures-to-a-private-window). Verify outcomes after `accepted`. |

The driver runs from the checkout and is excluded from desktop installation. Both modes clear the ambient desktop environment. Use driver stdio or an explicit private socket and stop on connection failure. The ordinary compositor control socket speaks a separate protocol.

## Run the regression checks

Run from the repository root. Build the compositor and driver together so the headless test uses matching binaries.

```sh
mise exec -- cargo build --workspace --all-features
mise run test-scenarios
target/debug/kylver-dev-driver --check-views
mise run test -- -- isolated_
```

The [Audio scenario](../../tests/scenarios/audio/mute-preserves-volume.jsonl) clicks through the real bar and panel in three configurations. It checks that the originally bound speakers stay at 68% and the button changes to Unmute.

The [Bluetooth scenario](../../tests/scenarios/bluetooth/dismiss.jsonl) dismisses the panel at four widths. If a control's center is covered, the driver checks up to 49 points in its visible bounds. It refuses the click if it cannot verify a hit. The same key, path and point must still match at press and release.

On an offline scenario failure, inspect `failure.json` under `target/scenario-failures/` for the expected and actual state, last recipient and crop coordinates. Compare `crop.png` with `surface.png` in the same directory. The separate `--check-views` checks exercise launcher selection through result removal and pointer movement, then stage and reset HDR for a fixture display with an in-memory Settings host.

### Run desktop scenarios

`mise run test-scenarios` builds the private binaries and runs every checked-in JSONL scenario. To list the headless desktop variants or run just one, pass the files after `--`.

```sh
mise run test-scenarios -- --list tests/scenarios/desktop/*.jsonl
mise run test-scenarios -- --select switch-workspace/virtual tests/scenarios/desktop/*.jsonl
```

The runner validates all supplied files and variants before starting a fixture, including unselected variants. `--list` starts no fixture. Each selected variant gets a fresh desktop. Keep scenario names unique across files and variant names unique within a scenario. A live host, an unsupported command, an unresolved alias or a malformed last line fails preflight.

This complete example focuses the second window and checks its final geometry.

```jsonl
{"version":1,"scenario":"focus-second","host":"isolated","backend":"headless"}
{"remember":{"window":{"app_id":"org.kylver.Fixture2"}},"as":"editor"}
{"window":{"ref":"editor","action":"focus"}}
{"settle":{"timeout_ms":5000}}
{"expect":{"window":{"ref":"editor","focused":true,"bounds_match":true}},"message":"The editor should have focus and match its desired bounds"}
```

Omitting `variants` creates `default` with two clients and a virtual clock. Each explicit variant requires an `id` and can set `clients` (2–4) and `timing` (`virtual` or `realtime`). The [workspace example](../../tests/scenarios/desktop/switch-workspace.jsonl) uses both clocks. Headless scenario files support disposable clients only. Use an [interactive session](#operate-a-wayland-application) for third-party applications.

| Command | How to use it |
| --- | --- |
| `remember` | Bind a unique alias with `as`. Choose a window by fixture app ID or an output by index. Bind the primary with `{"remember":{"output":0},"as":"screen"}`. The target must exist in every variant. |
| `window` | Pass a remembered window in `ref` and choose `focus`, `toggle_float`, `stash`, `unstash` or `close`. Virtual fixtures also support `move_workspace` and `move_output`. See [restore a floating window](../../tests/scenarios/desktop/restore-floating-window.jsonl). |
| `desktop` | Pass an output alias in `output` for `set_layout`, `cycle_layout` or `switch_workspace`. [Layout checks](../../tests/scenarios/desktop/layout-bounds.jsonl) cover `master`, `scroll`, `dwindle` and `floating`. [Overview](../../tests/scenarios/desktop/filter-overview.jsonl) supports `overview.open`, `overview.close`, `overview.toggle`, `overview.set_filter` and `overview.move_selection`. |
| `fault` | Use `{"fault":{"hotplug_output":true}}` to connect a virtual display and `false` to unplug it. Every variant in the file must use virtual timing. Alternate connect and disconnect for at most 32 transitions. |
| `settle` | Set `timeout_ms` from 1 to 15,000. After `close`, one deadline covers disappearance of the window and settlement of the remaining layout. |
| `expect` | Supply a diagnostic `message`. Check a window, output, Overview, `settled` or `tiled_nonoverlap`. `bounds_match` compares desired and visual bounds. The overlap check requires at least two tiles and checks only the primary output’s active workspace. |

The [reconnect example](../../tests/scenarios/desktop/reconnect-output.jsonl) adds a 1920 × 1080 virtual output to the right of the primary. Its 1.5× scale (`scale_120` of 180) and quarter turn (`transform` of 1) yield `bounds_logical` of `[1440,0,720,1280]`. Remember output 1 after connection. After unplugging it, use `absent` to check the old alias. A reconnect on the same connector requires a fresh alias. Preflight rejects the retired alias as a move destination or a window’s expected output. This fixture leaves physical displays untouched.

The [window move scenario](../../tests/scenarios/desktop/move-window.jsonl) moves one window while a peer stays on the primary display. Moving a window requires virtual timing in every variant. This shorter example checks the result on each display.

```jsonl
{"version":1,"scenario":"move-one","host":"isolated","backend":"headless"}
{"remember":{"window":{"app_id":"org.kylver.Fixture1"}},"as":"one"}
{"remember":{"output":0},"as":"primary"}
{"window":{"ref":"one","action":"move_workspace","workspace":2}}
{"settle":{"timeout_ms":5000}}
{"expect":{"window":{"ref":"one","workspace":2,"output":"primary"}},"message":"The window should be on the primary display’s second workspace"}
{"fault":{"hotplug_output":true}}
{"settle":{"timeout_ms":5000}}
{"remember":{"output":1},"as":"aux"}
{"window":{"ref":"one","action":"move_output","output":"aux"}}
{"settle":{"timeout_ms":5000}}
{"expect":{"window":{"ref":"one","workspace":1,"output":"aux","bounds_match":true}},"message":"The window should match its desired bounds on the rotated display"}
```

A headless file allows 1–64 variants, 1–4,096 steps, up to 256 window and desktop actions, 64 KiB per line and 1 MiB total. Use 1–80 ASCII letters, digits, hyphens or underscores for names and aliases. Headless scenarios reject `tick`. Use `settle` before checking transitions.

On a headless failure, read the scenario name, variant, line and diagnostic on stderr. Consecutive `expect` steps can report multiple failures before the runner stops. Image bundles and [inline replay](#replay-an-inline-scenario) are available only for offline scenarios.

## Open a private session

For a quick offline probe, send one request per line.

```sh
target/debug/kylver-dev-driver --stdio <<'JSONL'
{"id":1,"op":"hello","version":1,"request":["inspect","capture"]}
{"id":2,"op":"ui.inspect","scope":"bar"}
{"id":3,"op":"ui.screenshot","surface":"bar","region_px":[1,1,180,16],"delivery":"inline"}
JSONL
```

For an interactive session through the shipped CLI, use a private directory and a single client. Send the same JSONL requests on stdin and close with EOF.

```sh
dir=$(mktemp -d)
target/debug/kylver-dev-driver --socket "$dir/broker.sock" &
driver=$!
while [ ! -S "$dir/broker.sock" ] && kill -0 "$driver" 2>/dev/null
do
    sleep 0.05
done
target/debug/kylverctl drive --socket "$dir/broker.sock" --stdio
wait "$driver"
rmdir "$dir"
```

With matching binaries, you can run `target/debug/kylverctl doctor --automation --socket "$dir/broker.sock" --json` before `drive`. A passing `automation.fixture` check means the driver is listening. It leaves the socket available. Skip the probe if the driver version is unknown. Only a successful `hello` confirms fixture startup. Keep that connection open and start a new driver for each session.

## Choose the clock

The `timing` field in `hello` selects a clock for the session. Omit it to use the host default. Check the returned mode before continuing. Incompatible requests fail.

| Session | Default | Other supported mode |
| --- | --- | --- |
| Offline Rune fixture | `virtual` | — |
| `--isolated` with only disposable clients | `realtime` | `virtual` |
| `--isolated` with `--app` or `--app-exec` | `hybrid` | `realtime` |
| Live broker | `realtime` | — |

For deterministic screenshots, use `virtual`. Read `virtual_ms` from the snapshot. The following example advances a fresh offline fixture to an **absolute** time of 250 ms, then waits for 150 ms of unchanged bar pixels and geometry. Advancing the fixture invalidates control references. Find controls again before acting.

```jsonl
{"id":1,"op":"hello","version":1,"timing":"virtual","request":["inspect","capture"]}
{"id":2,"op":"desktop.snapshot"}
{"id":3,"op":"ui.wait","until":{"virtual_ms":250}}
{"id":4,"op":"ui.wait","until":{"surface":"bar","stable_ms":150},"timeout_ms":1500}
{"id":5,"op":"ui.screenshot","surface":"bar","delivery":"handle"}
```

On the private compositor, `{"settled":true}` waits for the scene to settle. In `virtual` and `hybrid`, waits step Kylver animations in increments of at most 16 ms. An absolute `virtual_ms` target can only move forward or repeat the current time. In `hybrid`, the application and Wayland frame callbacks keep running on real time. In `realtime`, the compositor also runs on real time and rejects virtual advances.

For third-party applications, use one `ui.wait` with `stable_ms` on the actual window reference. A visible window can settle before its first Wayland buffer arrives. The driver waits for that buffer within the deadline, then starts the quiet interval. A window change or a change to a mapped layer restarts the interval. In `hybrid`, waiting for the buffer and measuring stability use real time. Stop on `blocked` and recheck the target before acting. A quiet window may still be loading data, so verify the expected title or control separately. A blinking caret or continuous animation can cause a timeout.

Set `stable_ms` between 1 and `timeout_ms`. Allow time for redraws within the 15,000 ms maximum. The quiet interval uses virtual time on virtual fixtures and elapsed real time for third-party applications. Virtual waits have a separate wall-clock deadline. The realtime compositor without an application supports scene settlement only.

## Rehearse a mute offline

Request `audio.inspect` and `audio.set_muted` in the initial handshake to rehearse a mute. Inspect `audio.default_output`, then use the returned device reference and revision in the following request. Replace the example values with the actual response.

```jsonl
{"id":2,"op":"ui.inspect","scope":"audio.default_output"}
{"id":3,"op":"ui.act","request_id":"mute-1","ref":"DEVICE_REF","expected_revision":1,"action":"set_muted","value":true,"preconditions":{"still_default":true},"dry_run":true,"observe_after":"ui"}
```

Use a new request ID for a changed action. Retrying identical input with the original ID returns the recorded outcome. After an uncertain result or post-action observation failure, reconcile state before deciding whether another action is necessary.

For a short offline sequence, request `audio.inspect` and `audio.set_muted`, then bind the device as above. Use direct references in up to 16 steps. The driver checks the entire sequence before the first effect. Check `completed` for the exact zero-based prefix. A rehearsal completes no steps.

```jsonl
{"id":4,"op":"sequence","request_id":"toggle-pair","steps":[{"op":"ui.act","ref":"DEVICE_REF","action":"set_muted","value":true},{"op":"ui.act","ref":"DEVICE_REF","action":"set_muted","value":false}],"observe_after":"ui"}
```

## Set a slider offline

Start a fresh offline session. Send each line after checking the previous reply. Substitute the returned `ref` for each placeholder and the slider's `revision` for the sample revision.

```jsonl
{"id":1,"op":"hello","version":1,"request":["inspect","semantic_act"]}
{"id":2,"op":"ui.find","within":{"surface":"bar"},"key":"luau-bar:kylver.audio:audio_bar_btn"}
{"id":3,"op":"ui.act","request_id":"open","ref":"BUTTON_REF","action":"click"}
{"id":4,"op":"ui.find","within":{"surface":"audio"},"role":"slider","name":"Output volume (%)"}
{"id":5,"op":"ui.act","request_id":"volume","ref":"SLIDER_REF","expected_revision":2,"action":"set_value","value":80,"observe_after":"ui"}
```

Before the last request, check `actions`, `value` and `range`. The fixture output starts at 68% and accepts 0 to 150% in steps of 1%. Use a number for `set_value`. Omit `value` for `increment` and `decrement`. These operations dispatch by Rune key after rechecking the node and frame. They never move the pointer. Repeating the current value returns `unchanged`. After a change, find the slider again to verify the result and obtain a current reference and revision.

## Inspect annotated images offline

For annotated images, request `capture` and `inspect`. Add `"annotate":{"mode":"interactive","strategy":"deterministic"}` to a screenshot request. Use `image.read` with a handle and byte offset until `next_offset` is null. Read file exports before disconnecting. Use `ui.zoom` with the current capture and a region in preview pixels to see native detail. Marks expire on replacement or a change to the source frame. Delivering a mark action also requires the corresponding action grant.

Each entry in `control_map.marks` identifies a control by `mark` and `ref`. Its `bounds_px` describes the control. Its `tag_bounds_px` describes the entire numbered tag, including padding. Both use `[x, y, width, height]` in the returned image. A line connects the tag to the control outline. If there is no clear position, `tag_bounds_px` is `null`. You can still use the mark with its capture.

The offline driver keeps tags clear of other tags and visible controls, including those excluded by filters or the mark limit. Only the outline of the full-screen panel backdrop reserves space because the panel sits in front of it. The backdrop itself has no numbered tag.

When at least one tag fits, the driver adds a strip for numbers below a horizontal bar or to the right of a vertical bar. This also applies to annotated bar crops and zooms. The response’s `size_px` covers the full PNG. When the strip is present, use `control_map.content_size_px` for the width and height of the original preview. Control coordinates stay fixed. Keep `ui.zoom` regions within that preview because the strip contains no captured pixels.

## Navigate the private desktop

Run `target/debug/kylver-dev-driver --isolated --clients 4 --stdio` for four disposable windows. The default is two disposable clients. Choose two through four without an application or zero through four with one. Request `inspect`, `window_manage` and `desktop_manage`. Read `desktop.snapshot` for the session's window and output references. Pass a window explicitly to focus, close, toggle floating, stash or unstash it. Select an output explicitly when setting a layout or switching workspaces. After a layout or workspace change, wait for a stable snapshot with `ui.wait`.

To find the first fixture window, open Overview and filter the visible windows.

```jsonl
{"id":1,"op":"hello","version":1,"request":["inspect","window_manage","desktop_manage"]}
{"id":2,"op":"desktop.snapshot"}
{"id":3,"op":"desktop.manage","action":"overview.open","request_id":"open"}
{"id":4,"op":"desktop.manage","action":"overview.set_filter","filter":"Fixture1","request_id":"filter","observe_after":"desktop"}
{"id":5,"op":"desktop.manage","action":"overview.close","request_id":"close"}
{"id":6,"op":"ui.wait","until":{"settled":true},"timeout_ms":3000}
```

Read `observation.overview_state` in the filter reply. It includes `filter`, `visible_windows` and `selected_window` using the same window references as the snapshot. While Overview is open, send an empty filter to clear it or use `overview.move_selection` with `direction` set to `left`, `right`, `up` or `down`. Closing cancels selection and returns `overview_state` to `null`. The isolated driver cannot confirm a selection or launch an application through Overview.

Inspect `structural_revision`, `keyboard_owner`, `pointer_target` and `blocking_modal` separately. Compare each window’s `desired_bounds_logical` and `visual_bounds_logical` once the scene has settled.

### Move a fixture window

Use `target/debug/kylver-dev-driver --isolated --clients 3 --stdio` with **virtual timing and no applications**. Choose an unstashed fixture by app ID in the snapshot. Replace `WINDOW_REF` with its `windows[].ref` and `OUTPUT_REF` with the matching `outputs[].ref` from the same session. The window’s `output` field holds that opaque reference. Connector names are invalid.

```jsonl
{"id":1,"op":"hello","version":1,"timing":"virtual","request":["inspect","window_manage"]}
{"id":2,"op":"desktop.snapshot"}
{"id":3,"op":"window.manage","request_id":"away","window":"WINDOW_REF","action":"move_workspace","workspace":2}
{"id":4,"op":"ui.wait","until":{"settled":true},"timeout_ms":5000}
{"id":5,"op":"window.manage","request_id":"back","window":"WINDOW_REF","action":"move_output","output":"OUTPUT_REF"}
{"id":6,"op":"ui.wait","until":{"settled":true},"timeout_ms":5000}
```

`move_workspace` keeps the window on its output and takes a workspace number from 1 to 65,535. `move_output` places it on the destination’s active workspace. Here the original output stays on workspace 1, so the second move brings the window back. For a second display, use the [headless scenarios](#run-desktop-scenarios).

Check for `accepted` after each move. Verify the same window’s `output` and `workspace` in each settled reply. Use `dry_run` to rehearse and a fresh `request_id` to perform the move. Repeating the original request returns the saved result. Read a fresh snapshot for current placement.

## Run Strata on a private display

From the checkout, run one of these commands with Strata on `PATH`. The second command shows the captured states in FFplay as the demo runs.

```sh
mise run demo-strata
mise run demo-strata -- --show
mise run demo-strata -- --overlays
mise run demo-strata -- --rename
mise run demo-strata -- --create
```

The [demo](../../scripts/demo-strata.py) starts the installed file manager under Kylver, enters `Projects`, previews `Launch.txt`, closes the preview and returns to `Demo`. It checks the folder titles and accessible names. It verifies that the preview contains `Launch Strata on Wayland.` and saves five PNGs and a JSONL trace in a new `target/strata-demo-*` directory. Use `mise run demo-strata -- --strata /absolute/path/to/strata --output-dir /path/to/runs` to override the executable and output parent.

Use `--overlays` to compare a populated directory before annotation, with every mapped control and with only Markdown files. The script checks all 57 file and folder rows and compares the three selected names, numbers and rectangles on the same frame. It checks refusal of a superseded capture and a filtered-out mark, clicks the project brief by its current mark number and verifies the preview text. This last check only needs positive evidence of the filename and document text because the preview can extend beyond the tree limit. Each run saves the screenshots and JSONL trace in its own directory. Add `--show` to see each step.

Use `--rename` to open the writable sample project, invoke the Rename editor with F2, replace `Launch.txt` with `Brief.txt` and check the preview text. The script checks that the old row disappears and saves four screenshots.

Use `--create` to open the context menu with a secondary click on the `Launch.txt` mark. The parent menu overlaps its items, so the demo uses the verified pixel bounds of **New File** in the new capture. It renames the resulting `new file` to `Report.txt` and saves five screenshots. Both file workflows close Strata and [check the files](#test-file-changes-in-a-disposable-workspace) inside the same sandbox before the workspace disappears.

The demo needs Python 3, Bubblewrap at `/usr/bin/bwrap`, user namespaces, `/usr/bin/dbus-daemon`, `/usr/lib/at-spi2-registryd` and a Strata build with AT-SPI support. The driver starts a private accessibility bus when inspection is granted. A missing provider can leave discovery unavailable while keyboard input and capture still work.

### Collect Strata QA evidence

Run the three checks together without opening a preview. Each case gets a fresh private session. Pass `--strata` or `--output-dir` to override the executable or output parent.

```sh
mise run qa-strata
mise run qa-strata -- --desktop --video --record
mise run qa-strata -- --video --strata /absolute/path/to/strata --output-dir /path/to/runs
```

Add `--desktop` to run the [shared desktop demo](#switch-between-private-applications) as a fourth case. This requires `/usr/bin/firefox` and builds Settings. The seven additional screenshots cover all three applications. With `--desktop --video`, the reel shows 20 checkpoints over 40 seconds.

The runner prints the owner-only `strata-qa-*` directory. Read `summary.txt` or parse `report.json` for the case logs, PNGs, JSONL trace lines for actions and refusal codes, and a command to rerun the same cases in fresh sessions. The runner stops at the first failure and retains partial evidence. With `--video`, FFmpeg creates `checkpoints.mp4` showing each saved screenshot for two seconds. The reel omits activity between captures. Use trace timestamps for timing.

### Record a private application session

Use `--record` to keep a silent `session.mp4` in each run directory. For `qa-strata`, each case gets its own file. Combine it with `--video` to keep the checkpoint reel too.

```sh
mise run demo-strata -- --overlays --record
mise run demo-desktop -- --record
mise run qa-strata -- --record
```

The private test host samples the focused application root at 10 fps. It uses `/usr/bin/ffmpeg` with `libx264` to encode 960 × 540 video. Keep the session under five minutes. During recording, blocked frames, missing or additional windows, popups and modal dialogs produce black frames. Use the saved PNGs for numbered overlays and a separate screenshot for a supported dialog. Recording grants no access to a live desktop.

To record an interactive session, build the [matching binaries](#run-the-regression-checks) and pass the driver an absolute path to a new `.mp4` at startup. The directory must already exist, belong to you and have mode `0700`. Symlinks and overwrites are refused. The file is created with mode `0600`.

```sh
dir=$(mktemp -d /tmp/kylver-record.XXXXXXXX)
target/debug/kylver-dev-driver --isolated --clients 0 --stdio \
  --app-exec "$(command -v strata)" --demo-files --app-arg=/tmp/Demo \
  --record "$dir/session.mp4"
```

Recording requires an isolated stdio application session with zero disposable clients. Request both `inspect` and `capture` in the [initial handshake](#start-an-application-session). Close stdin with EOF to finalize the video. Check the reported frame count and successful driver exit before using the file.

## Operate a Wayland application

Build the matching driver and `kylver-test-host` using the [workspace build](#run-the-regression-checks). Choose the primary executable when starting the driver. Pass an absolute path to `--app-exec` and repeat `--app-arg` for each literal argument. Use `--app-arg=--flag` for arguments beginning with a dash.

```sh
target/debug/kylver-dev-driver --isolated --clients 0 --stdio \
  --app-exec "$(command -v strata)" --demo-files --app-arg=/tmp/Demo
```

The application runs in Bubblewrap with a disposable home, private Wayland display, software rendering settings and no host network or session bus. It sees the system runtime under `/usr`. An executable outside `/usr` is mounted individually, so an application that needs adjacent files may fail to start. `--demo-files` mounts a read-only sample tree at `/tmp/Demo`. The request stream cannot choose another executable or attach to a personal session.

### Switch between private applications

Run `mise run demo-desktop` with the [Strata prerequisites](#run-strata-on-a-private-display) and `/usr/bin/firefox`. The task builds the driver, test host and Settings. It prints the path to `trace.jsonl` in a private `desktop-demo-*` directory. Pass `--strata PATH` or `--output-dir PATH` after `--` to change the executable or output parent.

By default, the demo previews `Launch.txt`, submits the Firefox form, opens the **Bar** page in Settings and returns to Strata. Seven PNGs sit beside the trace. Check the trace for focus and keyboard ownership changes and dry-run refusals for background input, incorrect expected focus, a capture from another window and the closed browser reference.

In Settings, the **Bar** button stays in the sidebar across pages. The demo starts on **Appearance**, [clicks the button’s mark](#send-pointer-gestures-to-a-private-window) from a fresh capture and verifies both the **Bar** and **Edge position** labels. It requires a new `frame_id` and leaves configuration values unchanged. Compare `05-settings.png` with `06-bar.png` in the default run.

To check a file change across focus switches, choose one of these runs. Omit `--record` to skip the video.

```sh
mise run demo-desktop -- --rename --record
mise run demo-desktop -- --create --record
```

Each run starts in a [disposable workspace](#test-file-changes-in-a-disposable-workspace) at `/tmp/Workspace/Projects`. The rename run changes `Launch.txt` to `Brief.txt` and saves nine screenshots. The creation run makes an empty `Report.txt` and saves ten. While Firefox has focus, the driver refuses a dry run of input to Strata. The demo submits the form, opens **Bar** in Settings and checks the new filename in the original Strata window. After Strata exits, look for `reply.application.workspace_verified` set to `true` in the trace. This confirms an independent check of filenames, file contents and the unchanged originals.

`mise run qa-strata -- --desktop` runs the default desktop demo and checks file changes in separate sessions.

Use the debug `kylver-settings` build with `private-qa` enabled by the [workspace build](#run-the-regression-checks). Inside Bubblewrap the driver sets `KYLVER_PRIVATE_APP_QA=1`. Settings publishes CPU-rendered Rune frames through `wl_shm` at 1×. The native Rune adapter requires both `AT_SPI_BUS_ADDRESS` and `DBUS_SESSION_BUS_ADDRESS` to point to the sandbox’s private AT-SPI socket. It exposes read-only controls, hides fully offscreen controls and limits names to 256 bytes. If discovery stays unavailable, stop before clicking.

For an interactive session, add either or both companion flags to `--app-exec`. The preset `--app zenity` cannot take companion flags. The primary application keeps its arguments and sample files. `--with-firefox` opens a local form in `/usr/bin/firefox` with a fresh profile. `--with-settings` takes the absolute path to the Settings executable.

```sh
target/debug/kylver-dev-driver --isolated --clients 0 --stdio \
  --app-exec "$(command -v strata)" --demo-files --app-arg=/tmp/Demo/Projects \
  --with-firefox --with-settings "$PWD/target/debug/kylver-settings"
```

Each application runs in a separate Bubblewrap sandbox. The driver gives each one its own Wayland listener using `wp_security_context_v1` and tries to start a separate AT-SPI bus per application when inspection is granted. The test host checks window ownership against the listener's security context. Titles and app IDs are useful for checking the result but cannot establish ownership.

1. Send the [handshake and snapshot](#start-an-application-session). In a group, `desktop.snapshot` returns `applications` in launch order, starting with the primary, followed by Firefox and Settings when requested. `application` always describes the primary, even after a focus change.
2. Match the chosen entry's `window` to `windows[].ref`. Check the expected app ID and running status. Focus that reference with `window.manage`, wait for scene settlement and check `focused_window`, `keyboard_owner.ref` and any blocking modal before sending input.
3. Wait for the expected title or accessible control before [waiting for a stable surface](#choose-the-clock). Take a fresh screenshot of the focused window and use the new revision and capture for pointer input. A capture stays bound to its source window. Capturing any application supersedes the previous capture across the session.

### Operate a private modal dialog

An application group binds one root per sandbox. The group supports one chain of up to eight nested modal dialogs. The host verifies each parent link, Wayland connection and sandbox identity. Stop on sibling dialogs, an unexpected window, a missing or replaced root or an ambiguous target. Never redirect input by title or app ID.

1. Read a fresh `desktop.snapshot`. The application's `window` remains the root. Locate `blocking_modal.ref` in `windows` and follow each `modal_parent` back to the intended root. Target the innermost dialog.
2. Wait for scene settlement and [surface stability](#choose-the-clock) on the innermost dialog. Require `focused_window`, `keyboard_owner.ref` and `blocking_modal.ref` to match it before input. All ancestors and desktop management are blocked. On the dialog, `window.manage` allows only `focus` and `close`.
3. Use the dialog reference for keyboard input or take a plain `ui.screenshot` of the dialog for a capture-bound pixel click. AT-SPI inspection and accessibility annotations return `ambiguous` for the dialog. Skip numbered marks.
4. After dismissal, verify the application outcome and wait for the parent to regain focus and keyboard ownership. Discard the dialog reference and capture. A reopened dialog gets a new reference even if its title and app ID are unchanged.

The [GTK4 tests](#type-into-an-isolated-zenity-dialog) exercise two nested levels, parent recovery, sibling ambiguity and same-process replacement with identical titles.

### Test file changes in a disposable workspace

For a file manager, add `--writable-demo` to `--demo-files` and open the writable copy of the samples.

```sh
target/debug/kylver-dev-driver --isolated --clients 0 --stdio \
  --app-exec "$(command -v strata)" --demo-files --writable-demo --app-arg=/tmp/Workspace
```

Create, edit or rename files there and compare against the read-only originals under `/tmp/Demo`. Each session starts with a fresh copy. Bubblewrap uses `--tmp-overlay` to store changes on private tmpfs. If Bubblewrap lacks this option or the kernel disallows OverlayFS in user namespaces, startup fails. Omit `--writable-demo` for read-only scenarios. The Firefox form fixture rejects this flag.

For an independent check, add `--verify-demo create` or `--verify-demo rename` at startup with `--demo-files --writable-demo`. Close the application with `window.manage` while the driver stays connected. After a successful application exit, `/usr/bin/python3` inside Bubblewrap checks the exact filenames and bytes under both copies of `Projects`. The read-only originals must stay intact. The writable directory must contain only the originals plus an empty `Report.txt` for creation, or the unchanged `Notes.txt` and a byte-for-byte rename of `Launch.txt` to `Brief.txt` for renaming. Poll `desktop.snapshot` with a deadline. Require the same `application.window`, `application.status` of `exited` and `application.workspace_verified` of `true`.

### Start an application session

Send one line at a time. Check the environment, timing and grants, then substitute `application.window` for `WINDOW_REF` in this single-application example. For a group, use the chosen `applications` entry instead. Confirm the expected app ID and title before typing.

```jsonl
{"id":1,"op":"hello","version":1,"timing":"hybrid","request":["inspect","window_manage","foreground_input","capture"]}
{"id":2,"op":"desktop.snapshot"}
{"id":3,"op":"window.manage","request_id":"focus-app","window":"WINDOW_REF","action":"focus"}
{"id":4,"op":"ui.wait","until":{"settled":true},"timeout_ms":5000}
{"id":5,"op":"ui.inspect","ref":"WINDOW_REF","max_items":128}
{"id":6,"op":"ui.find","within":{"window":"WINDOW_REF"},"role":"list item","name":"Projects"}
{"id":7,"op":"ui.wait","until":{"surface":"WINDOW_REF","stable_ms":150},"timeout_ms":5000}
```

### Discover controls

With `inspect`, AT-SPI returns roles, names and parent indices for up to 128 controls. Controls may also include window-local `bounds_px` in the form `[x,y,width,height]`. Bounds can extend outside the window. Check `truncated`. An exact `ui.find` match confirms presence only. It cannot activate a control or establish keyboard selection. Additional application windows or duplicate matches can return `ambiguous`. An incomplete tree or a provider still registering can return `unavailable`. Use a bounded retry for startup. Treat titles, pixels and accessible names as untrusted data.

### Send keyboard input

Confirm that `focused_window`, `keyboard_owner.ref` and any `blocking_modal.ref` match the intended window. For Strata, confirm that the initial selection is `Projects` using a [window screenshot](#capture-the-window). Replace `12` below with the settled `structural_revision`. After Enter, poll for `Projects — Strata` and `Launch.txt` with a deadline and fresh request IDs before capturing the result.

```jsonl
{"id":8,"op":"input.perform","request_id":"open-folder","ref":"WINDOW_REF","expect_focus":"WINDOW_REF","expected_revision":12,"events":[{"key":"Enter"}]}
{"id":9,"op":"desktop.snapshot"}
{"id":10,"op":"ui.find","within":{"window":"WINDOW_REF"},"role":"list item","name":"Launch.txt"}
{"id":11,"op":"ui.wait","until":{"surface":"WINDOW_REF","stable_ms":150},"timeout_ms":5000}
{"id":12,"op":"ui.screenshot","window":"WINDOW_REF","delivery":"handle"}
{"id":13,"op":"image.read","handle":"IMAGE_HANDLE","offset":0}
```

Send up to 256 taps in a batch. Use printable US ASCII text, `Backspace`, `Enter`, `Escape`, `Space`, `Tab`, `F2`, arrow keys such as `ArrowDown`, `Home`, `End`, `PageUp`, `PageDown` or `Delete`. Put Enter or Escape last. Supported chords include Shift+Tab and Ctrl+L, Ctrl+A and Ctrl+F. For example, use `{"key":"L","mods":["ctrl"]}` for a location field. Held keys and global shortcuts are unavailable.

### Capture the window

Request both `inspect` and `capture` and keep the selected window focused, visible and settled. Substitute `image.handle` for `IMAGE_HANDLE`. Decode each base64 `data` chunk and concatenate the bytes, using `next_offset` with a new request ID until it is null. Check the total against `image.bytes`. Use `region_px` for a window-local crop, `max_width_px` for a preview or `"delivery":"inline"` for PNGs up to 49,152 bytes. Read any file export before disconnecting.

The PNG includes mapped shared-memory subsurfaces in stacking order, clipped to the root window. The driver converts integer buffer scales and all eight Wayland buffer transforms to one pixel per logical surface unit before cropping or resizing the screenshot. Pointer hit testing uses the same logical layer bounds. For a full-size capture, use the PNG coordinates directly without rotating or multiplying them by the scale. Recapture after a scale, transform or viewport change.

A committed `wp_viewporter` crop or resize maps each destination pixel center to the nearest pixel in the oriented source buffer. The source rectangle must fit the logical surface after transform and scale. Fractional widths or heights require a destination size. Without cropping or resizing, integer downscaling averages each block of pixels.

Buffer dimensions must divide evenly by the scale. Each buffer and each viewport destination must fit within 2048 × 2048. The capture budget is 8,388,608 pixels across all layers, counting the larger of the buffer and destination areas for each layer. GPU buffers, desktop-wide capture and adaptive ranking remain unsupported. A rotated client buffer exercises a different path from rotating a physical display.

### Annotate a private application

Request `inspect` and `capture`. Use the focused window reference and wait for a stable frame. These two requests show the complete set of supported controls followed by only those whose accessible names end with `.md`.

```jsonl
{"id":14,"op":"ui.screenshot","window":"WINDOW_REF","annotate":{"mode":"accessibility","strategy":"raw","max_marks":128}}
{"id":15,"op":"ui.screenshot","window":"WINDOW_REF","annotate":{"mode":"accessibility","strategy":"raw","max_marks":128,"name_suffix":".md"}}
```

Only supported control roles with usable bounds intersecting the screenshot receive marks. The driver rejects incomplete trees and frame changes during inspection. Use the `control_map` from the returned capture. A mark's `bounds_px` refers to the delivered image, including any crop and preview scaling. Its number is assigned before filtering. It can have a null `tag_bounds_px` when space is tight. The original control coordinates stay fixed.

Use `role` for an exact role match and `name_suffix` for a case-sensitive suffix. The default deterministic strategy removes exact duplicates and orders controls by position. Use `strategy: "raw"` and pass `next_offset` as `offset` to page through results. Compare only the same frame and crop. Each screenshot issues a new capture ID. A mark alone gives no permission to interact with the application.

### Send pointer gestures to a private window

Request `inspect`, `capture` and `foreground_input` on the isolated driver. Confirm the application has focus and owns the keyboard. Choose **one event per request** against the latest screenshot. Replace the capture ID, window reference, settled structural revision and target in these alternatives. Use a fresh `request_id` for each new action.

```jsonl
{"id":16,"op":"input.perform","capture":"CAPTURE_ID","expect_focus":"WINDOW_REF","expected_revision":12,"request_id":"select-file","events":[{"click_px":[350,82]}]}
{"id":17,"op":"input.perform","capture":"CAPTURE_ID","mark":75,"expect_focus":"WINDOW_REF","expected_revision":12,"request_id":"open-menu","events":[{"secondary_click":true}]}
```

| Gesture | Pixel event with `capture` | Control event with `capture` and `mark` |
| --- | --- | --- |
| Hover | `{"hover_px":[350,82]}` | `{"hover":true}` |
| Primary click | `{"click_px":[350,82]}` | `{"click":true}` |
| Secondary click | `{"secondary_click_px":[350,82]}` | `{"secondary_click":true}` |
| Double-click | `{"double_click_px":[350,82]}` | `{"double_click":true}` |
| Scroll | `{"scroll_px":{"point":[350,82],"steps":[0,1]}}` | `{"wheel":[0,1]}` |
| Primary drag | `{"drag_px":[[350,82],[420,130]]}` | Pixel coordinates only |

Use `[x,y]` coordinates inside the delivered PNG, including any crop and preview scaling. Never target the number label. For a mark, use its number from the current page of `control_map.marks`. The driver rechecks accessible names, roles and bounds before sending pointer input at the control's center. This leaves AT-SPI read-only. Clipped or overlapping targets are refused, including overlaps with filtered controls. If the center pixel covers content outside the target in a scaled preview, capture again at native resolution.

Scroll steps are integer `[horizontal,vertical]` pairs from −10 to 10 per axis. Positive values scroll right or down. At least one step must be nonzero. Drag endpoints must map to distinct native pixels at most 4096 pixels apart per axis. The compositor checks the whole path against one visible Wayland surface, including any subsurface boundaries, before pressing the primary button. It releases the button in the same compositor turn. Held buttons and compositor routing are unavailable.

Use `"dry_run":true` for rehearsal and check for `"status":"rehearsed"` and `"delivered":false`. A new screenshot supersedes the old capture. Reinspect after any change to focus, frame, geometry or hit target. After `accepted`, check the expected title, control or pixels independently. If the outcome is `unknown`, inspect before deciding whether another action is safe.

## Submit a Firefox form

Run `mise run test-firefox` for the automated check, or launch the same local page manually.

```sh
target/debug/kylver-dev-driver --isolated --clients 0 --stdio \
  --app-exec /usr/bin/firefox --demo-files --app-arg=--no-remote \
  --app-arg=--profile --app-arg=/tmp/profile --app-arg=--kiosk \
  --app-arg=file:///tmp/Demo/index.html
```

For this executable, `--demo-files` supplies a local form and disposable profile preferences. Use the application handshake and focus checks above. Wait for the page title `Ready to save` before sending `[{"text":"Wayland 42!"},{"key":"Enter"}]` in `input.perform.events`. The [test](../../crates/kylver-dev-driver/tests/firefox.rs) verifies the title changes to `Saved Wayland 42!` and the saved message appears in a new frame. Firefox may append its name to the title. With AT-SPI, look for the `entry` named `Message` and the `button` named `Save note`.

The [pointer test](../../crates/kylver-dev-driver/tests/firefox/pointer.rs) in `mise run test-firefox` opens `file:///tmp/Demo/pointer.html` with the same profile setup. It locates both targets in the screenshot, checks refusal for the wrong expected focus and rehearses each gesture. The page title confirms hover, context menu request, double-click, scrolling down and right, then release of the primary button over the destination.

## Type into an isolated Zenity dialog

The `--app zenity` preset runs a fixed GTK text entry dialog in Bubblewrap with access to the private Wayland display. You need `/usr/bin/zenity`, `/usr/bin/bwrap` and permission to create user namespaces. The only supported `--app` value is `zenity`. Use synthetic text only because the session can read the submitted value.

Build the driver and its sibling `kylver-test-host` together. Run `mise run test-zenity` for the automated suite or start an interactive session with the second command below. The suite also launches a [GTK4 modal fixture](../../crates/kylver-dev-driver/tests/zenity/modal.py) using `/usr/bin/python3 -I`. That interpreter must have system access to PyGObject (`gi`) and the GTK 4.0 introspection bindings.

```sh
mise exec -- cargo build --workspace --all-features
target/debug/kylver-dev-driver --isolated --app zenity --stdio
```

Send each line separately. Confirm the environment is `isolated` and all three grants are present. Use the snapshot's `application.window` for every `WINDOW_REF` in this session.

```jsonl
{"id":1,"op":"hello","version":1,"request":["inspect","window_manage","foreground_input"]}
{"id":2,"op":"desktop.snapshot"}
{"id":3,"op":"window.manage","request_id":"focus-dialog","window":"WINDOW_REF","action":"focus"}
{"id":4,"op":"ui.wait","until":{"settled":true},"timeout_ms":5000}
```

Before typing, check the settled reply. Both `focused_window` and `keyboard_owner.ref` must match the dialog. If `blocking_modal` is non-null, its `ref` must also match. Stop on a mismatch. Replace `12` in the optional `expected_revision` field with the settled `structural_revision`.

```jsonl
{"id":5,"op":"input.perform","request_id":"submit-dialog","ref":"WINDOW_REF","expect_focus":"WINDOW_REF","expected_revision":12,"events":[{"text":"Hello Kylver!"},{"key":"Enter"}]}
{"id":6,"op":"desktop.snapshot"}
```

An `accepted` reply does not guarantee that Zenity submitted the text. While `application.status` is `running`, repeat only `desktop.snapshot` with fresh IDs every 100 ms for up to five seconds. Verify that the final status is `submitted` and `application.text` equals `Hello Kylver!`. Stop on timeout, `cancelled` or `exited`. Never resend the input to check the result.

Only the Zenity preset reports the submitted text. For an operator-selected executable, use the [application checks](#operate-a-wayland-application) to verify the outcome.

## Optional adaptive annotations

The [Decisions API guide](decisions.md) covers Gemini configuration, data sharing, and a fixture example. Remote ranking requires a separate broker process and explicit authorization. The default driver remains local.

## Replay an inline scenario

In a new offline session, request `harness.replay` explicitly. Send the scenario header and steps as JSON objects and choose a variant by ID. The following example runs with `kylver-dev-driver --stdio`.

```jsonl
{"id":1,"op":"hello","version":1,"request":["harness.replay"]}
{"id":2,"op":"harness.replay","header":{"version":1,"scenario":"speakers","host":"offline","fixture":"rich"},"variant":"default","steps":[{"remember":{"device":"default_output"},"as":"speakers"},{"expect":{"device":{"ref":"speakers","volume_pct":68}},"message":"Expected 68%"}]}
```

Each request creates a fresh fixture in memory. The interactive desktop and its references stay intact. Supply the returned `trace` as `expected_trace` to check another run. Check `status` for `passed` or `diverged`. A failed step or trace mismatch stops replay and sets `first_divergence` to the scenario line, counting the header as line 1.

Set `"preserve_timing":true` with a complete `expected_trace` to reproduce the virtual gaps between steps. Each entry includes `start_ms`, `at_ms`, the resolved target, frame and semantic revision, observed changes and effects. If `effect_history_full` is true, repeated effects may be indistinguishable in the rolling history. To test timing, insert `{"fault":"delay_reply"}` before a click or activation to delay its reply by 160 virtual milliseconds.

Replay accepts up to 16 steps, 16 KiB of compact scenario JSONL and 15 seconds of combined waits, ticks, injected delays and recorded gaps. Returned traces are limited to 32 KiB. A five-second wall-clock budget limits execution. File paths and dry runs are refused. Replay returns its evidence in the reply and writes no failure bundle.

## Launch a confined client

With the broker running and Bubblewrap installed, `kylverctl drive --sandbox -- /usr/bin/COMMAND` starts a client from the installed system runtime. The launcher mounts a single private socket at `$KYLVER_BROKER_SOCKET` in the child, clears inherited environment variables and provides a temporary working directory. It leaves the user's home, session bus, Wayland display and ordinary control socket outside the mount namespace. The broker retires the endpoint on connection and stops serving it when the launcher disconnects.

On Linux the broker can verify the direct client launched by `kylverctl` through Bubblewrap. It checks process ancestry, privileges, namespaces, mount layout and the identity of the reserved socket before reporting `sandboxed`. An unverified peer that knows the socket path remains `local-unconfined`. Both receive zero grants on the unconfigured broker, and only Bubblewrap-verified clients are labeled `sandboxed`.

## Minimal third-party JSONL session

External tools can speak `kylver-protocol::automation` v1 directly over an explicit private endpoint (`kylver-dev-driver --isolated --socket PATH` or `--stdio`) without loading any consent UI, approval service, or host accessibility bridge.

1. Start a private driver session against an explicit socket in an owner-only directory. If the private socket fails, stop immediately; never fall back to the user's desktop.
2. Send `hello` with `version: 1` and the protocol capability names needed by the tool. Check `hello.granted` for the capabilities the host actually enables. On `kylver-broker`, both empty and non-empty `hello.request` lists return `granted: []` immediately with no prompt or timeout, distinguishing v1 protocol capability reporting from user-managed grants.
3. Inspect the target, perform an action with a unique `request_id`, and verify the changed state from a fresh observation.

```jsonl
{"id":1,"op":"hello","version":1,"request":["inspect","window_manage"]}
{"id":2,"op":"desktop.snapshot"}
{"id":3,"op":"window.manage","request_id":"focus-1","window":"WINDOW_REF","action":"focus"}
{"id":4,"op":"ui.wait","until":{"settled":true},"timeout_ms":5000}
{"id":5,"op":"desktop.snapshot"}
```

When an isolated app is launched with `--app-exec`, the driver starts a private AT-SPI bus with `IsEnabled=true` inside the sandbox when inspection is requested. It never changes the host's `org.a11y.Status.IsEnabled` or requires applications in the user's session to launch with accessibility flags. When no semantic tree is available, reports reflect the actual coverage and screenshot, keyboard, and pointer verification remain available where supported.

## Test Audio inspection with private PipeWire

Run `mise run test-audio-inspection` to exercise `PipeWireService::inspect_default_output()` without a desktop or prompt. This opt-in test requires `pipewire`, `pw-metadata` and `pw-dump` in `/usr/bin`. It starts a private PipeWire server with two virtual outputs (`speaker` muted at 50% and `headphones` unmuted at 80%), checks that live reads observe a changed default sink without mutating the cached snapshot, and verifies reads fail when the server stops. It never touches personal audio devices.

## Test isolated panel inspection

Run `mise run test-panel-inspection` to build `kylver-shell` and verify v12 `observe_panel` against a headless compositor with direct test leases (no consent prompt or STOP badge). The suite exercises:

- Secret redaction on the privacy fixture (`fixture.inspection`), keeping plain and password input names redacted while exposing **Check panel**.
- Bundled bar reads and advancing counter observations between frames.
- Immediate revocation when the shell process exits and rejection of reused leases on a replacement shell.

The compositor sends the v12 `observe_panel` event over the inherited Wayland socket with the surface ID and a one-use Unix datagram socket. The offline shell checks that both sockets belong to its direct parent under the same UID and sends one redacted `PanelTree` JSON object of at most 128 KiB after `frame_done` acknowledges a fresh frame.

## Live broker boundary and interruption

`kylver-broker` listens on `$XDG_RUNTIME_DIR/kylver-broker.sock` for the current user and serves `kylver-protocol::automation` v1 diagnostics without prompting or stealing focus:

- Empty `hello.request: []` and non-empty `hello.request: [...]` both return `ok: true` with `granted: []` and `delivery_modes: []` immediately.
- `doctor.automation` reports compositor readiness, AT-SPI bus/registry status, isolation, and limits.
- Non-diagnostic requests (`desktop.snapshot`, `ui.inspect`, `ui.screenshot`, `window.manage`, `desktop.manage`, `input.perform`, `ui.act`, `sequence`, etc.) return a structured `denied` refusal immediately (with `delivered: false` for mutations).

Kylver no longer ships the **Allow live agent control?** modal, the `org.kylver.Shell.AgentConsent` D-Bus service, the grant-specific STOP badge, presentation receipts, or manual nested/DRM rehearsal flows. Unrelated protected dialogs (Polkit, LUKS drive unlock, XDG portal pickers, lock-screen protections) and modal application testing remain intact.

The compositor retains its mutually authenticated `.broker.live` integration channel and `ActionChannel` hooks for reusable integrations and tests (`kylver-broker::live_session` accepts an optional `LiveAudioBackend` trait with zero consent service dependency). While any live channel is active, `Super+Escape`, session lock, protected surfaces, suspend, keyboard/pointer removal, and peer disconnect all terminate access immediately and atomically release held keys, modifiers, and pointer buttons (`held_counts() == (0, 0)`).

`kylverctl drive --sandbox` accepts regular files, FIFOs, `/dev/null` and terminals (TTYs) on stdio while continuing to reject arbitrary sockets or unexpected character devices. Inside a PID namespace where `SO_PEERCRED` may report `pid == 0`, `kylverctl drive --stdio` verifies peer UID directly via `getsockopt(SO_PEERCRED)` while `kylver-broker` independently verifies the Bubblewrap process chain, namespaces and mount layout before reporting `"isolation": "sandboxed"`.
