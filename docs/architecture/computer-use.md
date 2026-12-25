# Computer use

The CLI, broker and both development drivers share the typed request decoder in `kylver-protocol::automation`. Inspect the `hello` reply for the environment, timing and grants. After negotiation, `kylverctl drive` checks commands against the environment and maximum outcome strength before sending them. In `--stdio` mode, a local `invalid_argument` reply for a command after `hello` leaves the session open. The host checks requests independently.

| Host | Current behavior | Evidence |
| --- | --- | --- |
| `kylver-broker` | Starts with zero grants when `hello.request` is empty. Requesting capabilities opens a coarse protected consent prompt and, once approved and STOP is presented on every enabled output, serves an authenticated `.broker.live` session until expiry or revocation. | `kylverctl doctor --automation --json` reports broker and accessibility service readiness. Empty requests stay diagnostic-only; multi-process tests exercise consent, denial, missing badge receipt, live actions and STOP revocation. |
| [Private Audio rehearsal](#rehearse-one-audio-read) | A protected decision can authorize one read of a synthetic output’s volume and mute state. | Nested and DRM runs check approval, denial, expiry and STOP. DRM also checks presentation and clearance per display. |
| [Private window rehearsal](#rehearse-window-inspection) | The debug broker can share one fixed snapshot of a focused native Wayland window or request separate approval for updates to that window. | Separate CLI and broker tests use mock approval. The nested rehearsal uses a disposable Foot window. |
| [Private XWayland rehearsal](#rehearse-xwayland-window-inspection) | Separate protected prompts authorize a fixed snapshot or updates for one focused, managed XWayland window. | A nested desktop runs Zenity using X11. Replacing the window invalidates approval even if the title stays the same. |
| [Private launcher rehearsal](#rehearse-launcher-selection) | A separate debug grant shares visible result positions, selection and input routing without names, query text or actions. | A private nested desktop opens two disposable windows and removes one result after approval. |
| [Private bar rehearsal](#rehearse-status-bar-inspection) | An operator can approve read-only inspection of one offline test bar in a nested window or a [private DRM session](#verify-status-bar-stop-on-physical-displays). | Separate runs check a static bar, a changing counter and refusal after STOP. |
| `kylver-dev-driver` | Production Rune bar, Audio and Bluetooth panels with fixture services. Session actions stay in the worker. | CPU pixels and control data up to `rendered_offline`. |
| `kylver-dev-driver --isolated` | Private headless compositor with disposable clients and up to [three applications](#switch-between-private-applications). | Snapshots up to `committed`. Supported windows offer keyboard input, bounded AT-SPI discovery, screenshots and [pointer gestures](#send-pointer-gestures-to-a-private-window). Verify outcomes after `accepted`. |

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

On Linux the broker can verify the direct client launched by `kylverctl` through Bubblewrap. It checks process ancestry, privileges, namespaces, mount layout and the identity of the reserved socket before reporting `sandboxed`. An unverified peer that knows the socket path remains `local-unconfined`. Both receive zero grants unless the user approves a live session prompt, and only Bubblewrap-verified clients are labeled `sandboxed`.

## Rehearse the emergency stop

Run `mise run demo-automation-stop -- nested` from a graphical session. This builds a debug compositor and starts it in a window with private runtime files and a private session bus. The drill uses a simulated activity flag. It never issues a panel lease or grants desktop access. The compositor runs without the shell, so expect a blank background.

1. Look for the red STOP badge at the top center of the display.
2. Click the badge. It should disappear immediately and stay gone.
3. Restart the drill, keep the window focused and press **Escape** while the badge is visible. It should disappear immediately.
4. For physical verification, log in on a dedicated Linux virtual console and run `mise run demo-automation-stop -- drm`. Test the badge click and **Super+Escape** in separate runs. Verify every physical output and record the backend, output configuration and result for each trigger.

The [default Kylver shortcuts](../../workflows/keybinds/keybinds.luau) bind Super+Escape to session lock. The parent desktop can take that shortcut before the nested window receives it. The nested debug launchers set `KYLVER_TEST_NESTED_STOP_ESCAPE=1` for the compositor to enable plain Escape while STOP is active. The DRM drill keeps Super+Escape.

The badge expires after 30 seconds. The launcher requests compositor shutdown after 35 seconds and allows five seconds for cleanup. Wait for the terminal to return before starting another drill. An expiry or lost focus does not count as a successful stop. Verify actual grant revocation separately when live access becomes available.

## Test Audio inspection with private PipeWire

Run `mise run test-audio-inspection` to exercise the service without a desktop or a human prompt. This opt-in test requires `pipewire`, `pw-metadata` and `pw-dump` in `/usr/bin`. It uses mock consent and a private PipeWire server with two virtual outputs. It checks that a read consumes its ticket, a new ticket observes a changed default output and a read fails when the server stops. The test does not access personal audio devices or validate the protected prompt.

## Rehearse one Audio read

The [launcher](../../scripts/demo-automation-audio.sh) starts a debug compositor, shell, broker and CLI with a temporary home, runtime directory and private session bus. Both backends use a synthetic `pw-dump` with one muted output at 50%. Starting the debug broker alone does not provide that isolation. This debug-only rehearsal endpoint does not grant live access; personal audio inspection requires an approved live `.broker.live` session (see [Live release boundary](#live-release-boundary)).

Run each command separately from the repository root. The rehearsal needs executable storage under `/tmp` and `busctl`, `dbus-run-session`, `jq`, `python3` and `timeout` in `/usr/bin`.

**Only a person may answer the protected prompt.** Check that the prompt asks to read Audio settings once and gives you five seconds to stop the read after STOP appears. Respond within 15 seconds unless testing expiry.

- **Nested** runs in a graphical session. Keep the window focused and visible. Use **Escape** to stop after approval. The parent desktop can intercept Super+Escape.
- **DRM** takes control of the physical displays and input devices. Log in on a dedicated Linux virtual console with independent outputs and mirroring disabled. After a five-second countdown, the private session can run for up to 45 seconds plus four seconds for cleanup. Use **Super+Escape** only while STOP is visible. Outside the rehearsal it normally locks the session.

| Test | Nested window | Physical displays |
| --- | --- | --- |
| Deny | `mise run demo-automation-audio -- deny` | `mise run demo-automation-audio -- deny drm` |
| Allow once | `mise run demo-automation-audio -- allow` | `mise run demo-automation-audio -- allow drm` |
| Stop after approval | `mise run demo-automation-audio -- stop` | `mise run demo-automation-audio -- stop drm` |
| Expire | `mise run demo-automation-audio -- expire` | `mise run demo-automation-audio -- expire drm` |

1. **Deny** by pressing Escape at the prompt. The verifier requires an explicit decision. Expect no badge or Audio data.
2. **Allow** by clicking **Allow once**. Watch the red STOP badge appear and clear on every enabled display. The first read must return only `{"id":2,"ok":true,"muted":true,"volume_pct":50}`.
3. **Stop** by clicking **Allow once**, then pressing the backend’s stop key within **five seconds** of the red badge appearing. Repeat the command and click STOP with the primary button within the same time limit. On DRM, run a separate click test on each enabled display. Each run must confirm the intended trigger and return no Audio data.
4. **Expire** by leaving the prompt untouched for 15 seconds. Readiness should return after expiry. Expect no badge or Audio data.

The [verifier](../../scripts/demo-automation-audio.py) also requires refusal of the exact replay, a fresh read, an unissued device reference, a desktop snapshot and a screenshot. Both the mute request and its retry with the same `request_id` must be refused with `delivered` set to `false`. Another read requires a new session and fresh consent.

### Check an Audio receipt

Check the owner-only log in `target/automation-audio/<backend>-audio-<mode>.<suffix>.log`. Confirm the revision, working tree status, `target=audio`, mode, backend and final `exit_status=0`. The launcher removes the private session files on exit.

For DRM, check the recorded connector names, positions, resolution, scale and rotation. In approved runs, the verifier matches the presentation and clearance receipts to the same activation and display layout. Check that `STOP clicked on` names the intended connector for each click. Record where you saw STOP appear and clear alongside the log. A run on one display leaves multi-display behavior unverified.

Run `python3 -I -B scripts/test_demo_automation_audio.py` to check the verifier with [synthetic replies and display receipts](../../scripts/test_demo_automation_audio.py). These checks exercise the verification logic without physical displays.

## Test scoped panel inspection

These headless checks include single-use test leases bound to one frame. Updates require separate consent for the [status bar](#how-the-private-broker-request-works) or [launcher](#how-the-launcher-request-works). The packaged broker still denies desktop reads.

```sh
mise run test -- -- scoped_panel_
mise run test -- -- panel::tests
```

The first check commits the offline Rune bar through Wayland and calls the broker library in the same process. All four queries report the same frame and semantic revision. Inspection and exact-name lookup return the same opaque Bluetooth button reference. The broker library denies another scope. A new frame revokes the compositor watch during a second wait, and the inspection retry is denied. The second check uses a private scene socket to verify that even an empty result spends one grant use and a replacement grant cannot reopen the view.

`mise run test-panel-inspection` builds the matching shell, CLI and broker for the opt-in checks. It requires permission to execute temporary binaries under `/tmp`. Install `/usr/bin/Xwayland` for the X11 process checks. In the shell fixture, the headless compositor and broker library share the test process. They launch `kylver-shell --no-watchers` as a separate child. The tests exercise the bundled bar and a [privacy fixture](../../tests/fixtures/panel-inspection/fixture.inspection/init.luau). Exact lookup finds **Check panel** while both the plain and password fields stay redacted. Shell exit interrupts a wait and the replacement shell needs a new lease.

The compositor sends the v12 `observe_panel` event over the inherited Wayland socket with the surface ID and a one-use Unix datagram socket. The offline shell checks that both sockets belong to its direct parent under the same UID. It sends one redacted tree of at most 128 KiB after `frame_done` acknowledges a fresh frame. The compositor checks the lease, shell generation, surface, frame, geometry and scale before forwarding the tree over the authenticated `.broker.scene` connection. The handshake allows at most one second. A v11 manager or a failed check yields no tree. In debug builds, a busy offline bar or default launcher can defer one request until the prior frame is acknowledged. It must then draw and acknowledge a fresh frame within the original deadline. Other busy panels refuse the request. There is no fallback to the ordinary control socket or the current desktop.

| Query | Behavior within the approved surface |
| --- | --- |
| `desktop.snapshot` | Returns geometry, scale, input routing, selection and a cursor. With `changes_since`, the current cursor returns `unchanged: true` without repeating those fields. An older retained cursor returns the latest full snapshot with its cursor. |
| `ui.inspect` | Defaults to 64 actionable controls per page. Set `max_items` up to 128. Pass `next_cursor` as `cursor` with the same depth and `include_non_actionable` setting to continue on the same frame. |
| `ui.find` | Matches an exact role and accessible name, including line breaks. Duplicate matches return `ambiguous`. |
| `ui.wait` | Requires the same surface to stay stable for 1 to 15,000 ms within the timeout. Each authorized update restarts the quiet interval without extending the original timeout. Losing the watch or grant interrupts the wait. |

A full `desktop.snapshot` describes only the approved panel. Compare its references with `ui.inspect` on the **same frame**. A `null` field can mean the target is outside the grant.

| Field | How to read it |
| --- | --- |
| `focused_window` | Always `null` under a panel grant. |
| `keyboard_owner` | `null` unless the compositor routes the keyboard to the panel. When it does, `kind` is `panel` and `surface` identifies the panel. If exactly one control is focused and its name is unredacted, `ref` identifies that control. Otherwise it identifies the panel. |
| `pointer_target` | When the pointer targets the panel, both `ref` and `surface` identify that panel. Otherwise `null`. |
| `selected_item` | The reference of the single selected control, independent of keyboard and pointer routing. Missing, ambiguous or redacted selection gives `null`. |
| `blocking_modal` | If the approved panel itself blocks input as a modal, `ref` identifies that panel. Otherwise `null`. A status bar snapshot never names a separate dialog. |

For example, the pointer can enter the bar while another surface owns the keyboard. A control can retain its `focused` state and another can remain selected. In that case `pointer_target.ref` identifies the bar, `keyboard_owner` is `null` and `selected_item` identifies the selected control if it is unique and unredacted.

The private broker retains snapshot cursors for the **last four authorized observations**, including the current one. An observation counts even if the client never requested its snapshot. A gap, an expired cursor or a cursor the session never issued for a snapshot returns `cursor_expired`. Request `desktop.snapshot` again with the same `scope` and omit `changes_since`.

A refreshed bar keeps its `surface` and gets a new `frame_id`. Discard earlier control references and page cursors, even if the semantic revision stayed the same. Restart inspection from the first page or repeat the lookup. If a redraw overtakes a reply, the broker can return `stale_frame` without data. Retry the scoped read with a fresh ID only while the grant, read budget and original deadline allow.

The driver caps a tree at 512 nodes, depth 32 and 512 bytes per name. It redacts input and secure element names and hides their descendants. The pinned Rune version reserves the low 16 accessibility ID bits for subnodes. The driver uses the remaining bits to check the owning element and redacts unknown owners. Replies omit values and test keys and advertise no actions.

The driver tracks its own `semantic_revision` because Rune keeps its revision internal. Consecutive observations of the same surface retain the revision when the redacted tree, size and scale match. A change or skipped frame advances it. The broker assigns an opaque `frame_id` to the view. These headless tests verify a compositor commit. The [DRM rehearsal](#verify-status-bar-stop-on-physical-displays) checks physical presentation of the STOP badge separately.

## Test scoped window inspection

Run `mise run test -- -- broker_window_` from the checkout. The [headless fixture](../../crates/kylver-compositor/src/shell_protocol/tests/broker/window.rs) maps a native Wayland toplevel. The [debug broker library](../../crates/kylver-broker/src/window.rs) and compositor run in one process and communicate over the authenticated `.broker.scene` socket. The fixture supplies a test grant and a mock decision.

Only `desktop.snapshot` scoped to the granted `surface` is available. The full reply includes an opaque window reference, logical bounds, scale, structural revision and cursor. It omits titles, application IDs and native identifiers. Each routing field identifies only the granted window or returns `null`. For example, when a synthetic launcher owns the keyboard, the window can still appear in `focused_window` and `pointer_target` while `keyboard_owner` is `null`. A separate test sets modal state directly to isolate the `blocking_modal` field.

The [Wayland test client](../../crates/kylver-compositor/src/shell_protocol/tests/hdr.rs) also opens an `xdg_dialog_v1` child and destroys it. Opening the dialog revokes the parent's grant. A separate test grant for the parent while the child is active returns `null` for `focused_window`, `keyboard_owner` and `blocking_modal`. With its own grant, the dialog appears in all three fields. Closing it restores focus and keyboard ownership to the parent, which needs a fresh grant. This checks protocol behavior without rendering a dialog.

This watch holds one fixed observation. A change to the window's content sequence, geometry or observed routing revokes access. The tests also check refusal after STOP, session lock or application exit. The grant cannot authorize launcher selection, accessibility discovery, screenshots or input.

Run `mise run test-panel-inspection` for the [window process tests](../../crates/kylver-compositor/src/shell_protocol/tests/broker/scene/inspection/process/window.rs). The real CLI and broker run separately. A mock shell answers the request and the headless fixture simulates STOP presentation. The broker must withhold data until the protected prompt has closed and every enabled output has a matching STOP receipt. The tests cover denial, disconnect, a second caller, a replacement window with the same name and revocation by STOP.

The mock shell also opens a Wayland launcher panel that takes exclusive keyboard focus. Opening and closing the panel each revoke the fixed observation. With fresh approval while the launcher is visible, the application remains the `focused_window` but `keyboard_owner` and `selected_item` are `null`. A new approval after the launcher closes shows that the application owns the keyboard again. With [updates approved](#how-the-window-request-works), the same routing changes refresh the snapshot while the application stays focused. The launcher remains anonymous and each read counts toward the original limit.

With `/usr/bin/Xwayland` installed, run `mise run test -- -- broker_window_xwayland_` to check [server and surface associations](../../crates/kylver-compositor/src/state/tests/window_binding.rs). This test returns early if the executable is absent. The [X11 process tests](../../crates/kylver-compositor/src/shell_protocol/tests/broker/scene/inspection/process/window/xwayland.rs) in `mise run test-panel-inspection` start a private XWayland server, real X11 windows, the CLI and the broker. A mock shell supplies the protected decision and the fixture simulates STOP presentation. Check that reusing an X11 ID and title cannot carry approval to a replacement. Use the [nested XWayland rehearsal](#rehearse-xwayland-window-inspection) to verify the prompt and badge yourself.

## Rehearse window inspection

From a graphical session, run each command separately in the checkout. The [launcher](../../scripts/demo-automation-panel.sh) needs executable storage under `/tmp` and `foot`, `sleep`, `dbus-run-session`, `python3` and `timeout` in `/usr/bin`. It starts a private nested desktop with a temporary home, runtime directory and session bus. A disposable Foot window runs `sleep` on the private display. This rehearsal supports only the nested backend.

Keep the terminal visible beside the focused nested desktop. **Wait for “Readiness blocked” before responding.** Check that the protected prompt identifies the CLI and asks about the focused window on the expected display. Only a person should approve. After clicking **Allow for 10 seconds**, keep the mouse still and the nested desktop focused. Losing window focus revokes access. In fixed mode, changing the pointer target can also revoke the snapshot.

| Command | Operator action | Expected result |
| --- | --- | --- |
| `mise run demo-automation-window -- allow` | Approve and watch the red STOP badge appear and clear. | The [verifier](../../scripts/demo-automation-panel.py) checks focus, bounds and routing. A second cursor check still reports no change after 1.5 seconds. |
| `mise run demo-automation-window -- updates` | Confirm that the prompt asks to **share updates**. Approve and watch STOP while Foot changes size. | The same surface reports new bounds, a new window reference and a higher cursor. The previous cursor expires. |
| `mise run demo-automation-window -- updates-expire` | Leave the updates prompt untouched for 15 seconds. | Readiness recovers. The request and retry return no data and STOP stays hidden. |
| `mise run demo-automation-window -- stop` | Approve. When the terminal asks you to stop, press **Escape** within five seconds. | STOP clears and a fresh scoped snapshot is denied. |
| `mise run demo-automation-window -- deny` | Press **Escape** at the prompt. | The request and retry return no data. STOP never appears. |
| `mise run demo-automation-window -- expire` | Leave the prompt untouched for 15 seconds. | Readiness returns after expiry. The request and retry return no data. STOP never appears. |

In `updates`, the fixture switches only its disposable Foot window from tiled to floating using the private compositor control socket. The agent has read-only access. The verifier compares the refreshed bounds with the settled window. It waits for an unchanged read with the latest cursor and checks that reusing the initial cursor returns `cursor_expired` without any window data.

All modes check refusal of the original request on replay. Save the [nested receipt](#check-a-nested-rehearsal-receipt) and record the decision and badge behavior. A focus change or timeout cannot count as an explicit stop. Hovering over STOP can revoke the read by changing pointer routing. The compositor can briefly retain the badge to consume the press and release so they never reach the window. This does not extend read access.

### Check a nested rehearsal receipt

The nested window, XWayland, launcher and status bar rehearsals print the path to an owner-only file in `target/automation-panel/` named `nested-<target>-<mode>.<suffix>.log`. Check that the target is `window`, `xwayland`, `launcher` or `panel` as intended, the mode matches the command, the backend is `nested` and the last line reads `exit_status=0`. A missing exit status means the result is incomplete. The receipt also records the Git revision and whether the working tree was dirty. Either value can be `unknown` when Git metadata is unavailable.

The receipt saves no terminal output or window content. Save any needed diagnostics separately and record what you saw on screen. Only the [physical status bar rehearsal](#verify-status-bar-stop-on-physical-displays) writes the DRM transcript with display details and presentation evidence.

### How the window request works

Both window rehearsals start the debug compositor with an explicit `--broker-bin` and run `kylver-broker --demo-window-inspection`. The script sets `KYLVER_TEST_WINDOW_INSPECTION=1` for native Wayland or `KYLVER_TEST_WINDOW_INSPECTION=xwayland` for [XWayland](#rehearse-xwayland-window-inspection). Each setting accepts only its own window type. The focused window must be visible on the display with the single committed offline bar. The [shell protocol](../../protocols/kylver-shell-v1.xml) passes the accepted caller socket, a decision stream and the bar surface identifying the output. Window and bar consent are independent.

| Opening scope | Native Wayland request | XWayland request | On an observed change |
| --- | --- | --- | --- |
| `focused_window` | `request_window_consent` (v15) | `request_xwayland_window_consent` (v18) | Revoke the [fixed snapshot](#test-scoped-window-inspection). |
| `focused_window_updates` | `request_window_updates_consent` (v16) | `request_xwayland_window_updates_consent` (v18) | Recheck authorization and refresh the same window on the next read. |

Each version is the minimum shell manager version for that request. A shell older than v18 cannot display an XWayland request. The compositor refuses it without a fallback prompt.

The [debug broker](../../crates/kylver-broker/src/session/window.rs) accepts one bare opening snapshot after a direct CLI handshake requesting only `inspect` with journaling and dry run disabled. The verifier sends these requests automatically. This example asks for updates.

```jsonl
{"id":1,"op":"hello","version":1,"request":["inspect"]}
{"id":2,"op":"desktop.snapshot","scope":"focused_window_updates"}
```

The handshake grants nothing. Choose one scope per session. Fixed approval cannot be upgraded or reused for updates. The compositor pins the caller and focused window through the protected decision and waits for STOP presentation on every enabled output before releasing data. The client can make **up to eight reads within ten seconds of approval**, including the opening snapshot.

Keep the original connection open. For each further `desktop.snapshot`, use a fresh request ID and the returned opaque `surface` as `scope`. To check for changes, pass the last numeric cursor as `changes_since`. The broker requests updates on demand.

- If nothing changed, the broker returns a compact `unchanged` reply with the same cursor.
- With updates approved, changes to bounds, surface content or input routing can produce a full metadata reply. Keep the same surface, replace the window reference and save the higher cursor. The broker retires the previous reference even if `structural_revision` stayed the same.
- An older cursor returns `cursor_expired` and spends a read. If the grant remains valid, omit `changes_since` to request a full snapshot.

Each [refresh](../../crates/kylver-compositor/src/ipc/broker/scene/window.rs) requires the original client, focused window, output and current STOP presentation. Even a temporary switch to another window revokes updates. STOP, lock, replacement, disconnect and expiry also end access. Neither mode grants launcher selection, window management, input, titles or screenshots. Production grants remain disabled.

## Rehearse XWayland window inspection

Run each command separately from the checkout in a graphical session. This nested rehearsal needs executable storage under `/tmp` and `Xwayland`, `zenity`, `dbus-run-session`, `python3` and `timeout` in `/usr/bin`. The [script](../../scripts/demo-automation-panel.py) starts a disposable Zenity information dialog using GTK’s X11 backend on the nested compositor’s XWayland display. The fixture controls its own windows independently of the read-only agent.

**Wait for “Readiness blocked” before responding.** Check that the protected prompt names the CLI, the expected display and the **focused XWayland window**. Approve only the requested mode. After clicking **Allow for 10 seconds**, keep the nested desktop focused and the mouse still.

| Command | Operator action | Expected result |
| --- | --- | --- |
| `mise run demo-automation-xwayland -- allow` | Approve the fixed snapshot. Watch the dialog close and a new **XWayland test** dialog appear. | STOP appears for the original window and clears on revocation. A fresh read using the original scope is refused while the replacement is open. |
| `mise run demo-automation-xwayland -- updates` | Approve **updates**. Watch the tiled dialog switch to floating. | STOP stays visible during the change and clears afterward. The new bounds belong to the same surface. The old cursor expires. |
| `mise run demo-automation-xwayland -- stop` | Approve, then press **Escape** within five seconds when the terminal asks. | STOP clears and the broker refuses a fresh scoped read. |
| `mise run demo-automation-xwayland -- deny` | Press **Escape** at the prompt. | STOP stays hidden. The request and retry return no data. |
| `mise run demo-automation-xwayland -- expire` | Leave the fixed prompt untouched for 15 seconds. | Readiness returns without data or STOP. |
| `mise run demo-automation-xwayland -- updates-expire` | Leave the updates prompt untouched for 15 seconds. | Readiness returns without data or STOP. |

The [window request rules](#how-the-window-request-works) apply to both modes. The [compositor](../../crates/kylver-compositor/src/state/window_scene.rs) checks the active X window manager, the managed X11 window and its frame, the XWayland client, the associated Wayland surface and the focus history. It rejects override-redirect windows and missing or stale associations. Reusing an X11 window ID cannot transfer consent to a replacement. The broker exposes opaque references and scoped metadata only. This rehearsal grants no application input, accessibility discovery or screenshots.

Save the [nested receipt](#check-a-nested-rehearsal-receipt) for each mode and record the prompt and STOP behavior separately.

## Rehearse launcher selection

Use the [window rehearsal prerequisites](#rehearse-window-inspection). Run the commands separately from a graphical session. The script starts two disposable Foot windows on a private nested desktop, runs `kylverctl launcher show windows` there and waits for the launcher to be ready. **Wait for “Readiness blocked” before responding.** Keep the nested window focused and the mouse still after approval.

| Command | Operator action | Expected result |
| --- | --- | --- |
| `mise run demo-automation-launcher -- allow` | Confirm the prompt asks to share launcher selection updates. Click **Allow for 10 seconds**. | STOP stays visible while the fixture closes one of two windows. The remaining row has a fresh selected reference. STOP clears afterward. |
| `mise run demo-automation-launcher -- stop` | Approve, then press **Escape** within five seconds when the terminal asks. | STOP clears, the wait ends and a fresh snapshot is refused. |
| `mise run demo-automation-launcher -- deny` | Press **Escape** at the prompt. | The request and retry return no data. STOP stays hidden. |
| `mise run demo-automation-launcher -- expire` | Leave the prompt untouched for 15 seconds. | Readiness returns, both reads are denied and STOP stays hidden. |

The [verifier](../../scripts/demo-automation-panel.py) compares the selected row in each inspected list with `desktop.snapshot` on the same frame. The fixture closes the disposable window independently of the read-only agent. Save the [nested receipt](#check-a-nested-rehearsal-receipt) named `nested-launcher-<mode>.<suffix>.log` and record what you saw.

### How the launcher request works

The script sets `KYLVER_TEST_LAUNCHER_INSPECTION=1` and an explicit `--broker-bin` on the debug compositor and runs `kylver-broker --demo-launcher-inspection`. The [v17 shell manager](../../protocols/kylver-shell-v1.xml) uses `request_launcher_consent` for a separate protected decision. The default offline launcher must be visible on the same display as the single committed bar. A second visible launcher prevents approval. Neither a window grant nor a bar grant authorizes this read.

The verifier runs `kylverctl drive --socket "$XDG_RUNTIME_DIR/kylver-broker.sock" --stdio` inside the private session and sends these requests.

```jsonl
{"id":1,"op":"hello","version":1,"request":["inspect"]}
{"id":2,"op":"ui.inspect","scope":"launcher"}
```

The [broker](../../crates/kylver-broker/src/session/panel.rs) requires a direct client requesting only `inspect` with journaling and dry run disabled. The handshake grants nothing. Only the bare launcher inspection can open the prompt. After approval, STOP must be presented on every enabled display before the first read. Keep the same connection and use fresh request IDs for **up to eight reads within ten seconds**, including the opening inspection and retries. If the first reply is `stale_frame`, retry the bare inspection. After success, use the returned opaque `surface` in `scope` for `ui.inspect` and `desktop.snapshot`, or in `until.surface` for `ui.wait`.

Inspection returns anonymous `option` and `gridcell` controls with bounds and selection state. The snapshot identifies only the launcher for keyboard or pointer routing. The `selected_item` field identifies the uniquely selected row or is `null` if selection is absent or ambiguous. Names, query text and window identities stay private. The broker denies `ui.find`, screenshots and actions.

A result can disappear and advance the desktop revision while the same launcher remains visible. Discard previous control references on a new frame. Hiding or replacing the launcher, even briefly, ends the grant. Changes to the caller, shell, launcher geometry or output configuration, loss of STOP presentation, renewed protection, lock, STOP, disconnect and expiry also revoke access.

The [Rune view check](#run-the-regression-checks) verifies keyboard selection after a one-pixel pointer move and removal of the preceding result. `mise run test-panel-inspection` exercises the CLI and broker with mock shell decisions and simulated STOP presentation. The nested commands above exercise the real protected prompt.

## Test status bar consent

Run from the checkout with execution enabled under `/tmp`. Install `/usr/bin/Xwayland` for the full process suite. The tests use short private paths there so the shell can display the full caller executable path. These headless checks require no operator input. The packaged broker still issues no grants.

```sh
mise run test -- -- consent
mise run test-panel-inspection
```

The first command exercises the native dialog, the shell host and the debug broker library in separate tests. The dialog identifies the caller by executable and PID, describes the local, unconfined session and names the display. It warns that the bar may expose private labels. **Deny is the default.** Enter and Escape deny the request. Allow requires a matching pointer press and release on the current prompt. A replacement prompt cannot use an earlier decision. Audio consent never applies to a bar.

The decision expires after 15 seconds. The private prompt explicitly includes updates to one bar. Approval permits at most eight queries in ten seconds, subject to the session deadline. Each query that acquires a permit spends a use, even for an empty result. Only the four [read-only queries](#test-scoped-panel-inspection) are available. Actions and screenshots remain denied. If the caller disconnects, the grant expires or the operator uses STOP, the broker interrupts any wait and refuses further reads.

The headless shell fixture in `mise run test-panel-inspection` starts a real `kylverctl drive --stdio` client on a private socket. The fixture checks its peer PID and its `hello` request for `inspect`. The CLI stays connected to establish caller identity but sends only this initial request. The fixture calls the broker library directly for subsequent queries.

- **Protected prompt.** Shell manager v14 sends `request_panel_updates_consent` to the bar owner with its Wayland surface ID, the accepted client socket and a one-use decision stream. The older v13 prompt can never authorize updates. The offline shell checks that the inherited Wayland connection and decision stream belong to its direct parent under the same UID. It derives the caller from the client socket and the display from the mounted bar. Check that capture and readiness are blocked while the prompt is visible. On client exit or unattended expiry, expect the prompt to disappear without issuing a lease.
- **Approved read.** The read and resize checks use mock decisions. Check that the library reads the bar on `DP-1` and refuses a different surface. Resizing the output while approval is pending must prevent a lease. The fixture sends Super+Escape to the compositor during `ui.wait`. Both the wait and a subsequent read must fail.

A separate [process test](../../crates/kylver-compositor/src/shell_protocol/tests/broker/scene/inspection/process.rs) sends all four queries through the real CLI and broker to a headless compositor fixture. A mock Wayland client supplies approval and a synthetic **Check panel** button. The first read stays pending until the fixture supplies the STOP badge presentation receipt. All four queries agree on one frame. The broker refuses another scope, a screenshot and an action. Simulated STOP interrupts a longer wait and blocks snapshot replay, a stale reference and a fresh read.

The [changing bar tests](../../crates/kylver-compositor/src/shell_protocol/tests/broker/scene/inspection/process/updates.rs) use the same mock approval. They check that a wait restarts, the new control gets a different reference, snapshot history expires across unqueried updates and STOP interrupts a pending refresh before its deadline. A [separate shell test](../../crates/kylver-compositor/src/shell_protocol/tests/broker/process/queries.rs) checks the advancing counter and both redacted fields using two single-use leases.

## Rehearse status bar inspection

The [launcher](../../scripts/demo-automation-panel.sh) builds the debug binaries and starts a private compositor, offline shell, broker and CLI. The shell mounts one [test bar](../../tests/fixtures/panel-inspection/fixture.inspection/init.luau) on the primary display. Both backends use a temporary home, runtime directory and session bus. They require executable storage under `/tmp` and `dbus-run-session`, `python3` and `timeout` in `/usr/bin`. Run each command separately from the checkout. No installation is needed.

The debug panel rehearsal checks readiness for an eligible bar with a committed frame, no pending commit and a shell manager supporting v14 consent. The temporary configuration disables the unused performance widget so its one-second updates cannot redraw the test bar. Before requesting inspection, the verifier checks readiness and waits for the same visible bar in two consecutive shell listings.

The `updates` mode adds a synthetic **Tick** button that advances once a second. Expect the 1,300 ms stability wait to time out at 1,600 ms and a 150 ms wait to succeed. The verifier checks that `changes_since` returns a fresh snapshot of the same bar, the counter advances with a new reference and both text fields stay redacted. Look for two increasing tick numbers in the transcript. These checks use six reads. The verifier shares two spare reads across all requests, including the opening inspection. It retries only data-free `stale_frame` replies, using a fresh request ID each time. Watch for STOP throughout authorized updates. If both retries are used, STOP can clear after the eighth read, before the CLI disconnects. Otherwise it clears on disconnect. The operator confirmed the [nested and DRM counter runs](../plans/computer-use-automation.md#verification-record). The physical run used DP-3 alone.

### Use a nested window

From a graphical session, the launcher defaults to `nested`. Keep the terminal visible beside the nested window. **Wait for “Readiness blocked” before responding** so the [verification script](../../scripts/demo-automation-panel.py) can detect the protected prompt. Keep the nested window focused throughout each run.

| Command | Operator action | Expected result |
| --- | --- | --- |
| `mise run demo-automation-panel -- expire` | Leave the prompt untouched for 15 seconds. | Readiness returns. Both the initial read and a retry are denied without data. |
| `mise run demo-automation-panel -- deny` | Press **Escape** while the prompt is visible. | The prompt closes before expiry. Neither request returns data and STOP never appears. |
| `mise run demo-automation-panel -- allow` | Click **Allow for 10 seconds**. Watch for the red STOP badge. | Inspection, snapshot, lookup and a 1.5-second wait agree on one bar frame. |
| `mise run demo-automation-panel -- updates nested` | Click **Allow for 10 seconds** and watch the counter. | STOP stays visible through the tick changes. The verifier reports timeout, stability and a fresh snapshot. |
| `mise run demo-automation-panel -- stop` | Click **Allow for 10 seconds**. When the terminal asks you to stop, press **Escape** or click **STOP** within five seconds. | STOP interrupts the wait. Replaying the snapshot, using a stale control reference and requesting a fresh read all fail. |

Run `stop` once per trigger. Check that the badge clears. Loss of focus and expiry do not count as STOP. The `allow` and `stop` modes verify that inspection and lookup return the same reference for **Check panel** and refuse another surface, a screenshot and an action. The action must report `delivered: false`. All modes check that replaying the original request fails. Keep the [nested receipt](#check-a-nested-rehearsal-receipt) and record the display configuration, decision, trigger and badge behavior. The launcher removes its temporary session on exit. Nested presentation does not verify physical scanout.

### Verify status bar STOP on physical displays

Log in on a dedicated, active Linux virtual console with mirroring disabled. Run the commands directly there with both input and output attached to the console. Only the compositor needs the system bus for logind. After the build, the launcher shows instructions and starts a five-second countdown. **The compositor then takes over the displays and input devices. The terminal will be hidden.** Stay on that console until it returns. The session has a 45-second limit plus up to four seconds for cleanup.

Only a person should answer the prompt. Wait one second after it appears before responding. The prompt expires after 15 seconds. **Use Super+Escape only while STOP is visible.** Outside the rehearsal it normally locks the session.

| Command | Operator action | Expected result |
| --- | --- | --- |
| `mise run demo-automation-panel -- expire drm` | Leave the prompt untouched. | No STOP badge or data. Readiness returns after expiry. |
| `mise run demo-automation-panel -- deny drm` | Press **Escape** at the prompt. | The prompt closes before expiry. Both reads fail and no badge appears. |
| `mise run demo-automation-panel -- allow drm` | Click **Allow for 10 seconds** and let the check finish. | The approved frame stays stable for 1.5 seconds. STOP clears when the CLI disconnects. |
| `mise run demo-automation-panel -- updates drm` | Click **Allow for 10 seconds** and watch the counter. | The counter advances while STOP remains visible. The transcript confirms the updated snapshot and matching presentation and clearing receipts. |
| `mise run demo-automation-panel -- stop drm` | Click **Allow for 10 seconds**. About one second after STOP appears, press **Super+Escape** within the five-second wait. | The wait is interrupted. Replay, stale references and fresh reads fail. |
| `mise run demo-automation-panel -- stop drm` | Repeat with a primary click on **STOP** instead of the chord. Run once per enabled display. | The same refusals apply. Verify the reported click target matches the display you clicked. |

On each approved run, **watch every display for the red badge to appear and clear** before the console returns. During the test grant, the pointer can travel to another display's badge without changing output focus on hover. Plain Escape after approval, session loss and expiry do not count as DRM STOP.

After each run, check the printed transcript and save your observations per display alongside the owner-only log in `target/automation-panel/`. Look for the revision, working tree status, mode, display layout and `exit_status=0`. Approved runs require matching presentation and clearing receipts for the same activation and displays. The compositor records page flips at vertical blanking (VBlank) on every enabled output. The verifier checks the layout against `monitor list`. In a successful click run, look for `STOP clicked on` followed by the intended connector name and `DRM badge cleared` for the same epoch as the `DRM receipt`. A successful log still needs visual confirmation.

Run `python3 -I -B scripts/test_demo_automation_panel.py` to test the verifier with [synthetic receipts](../../scripts/test_demo_automation_panel.py). These tests cover missing, stale and mismatched receipts without using physical displays or input. Production grants stay disabled.

### How the private broker request works

The launcher sets `KYLVER_TEST_PANEL_INSPECTION=1` on the debug compositor and starts `kylver-broker --demo-panel-inspection`. Both opt-ins are required. The verifier runs `kylverctl drive --socket "$XDG_RUNTIME_DIR/kylver-broker.sock" --stdio` inside that private session. The verifier sends these opening requests automatically.

```jsonl
{"id":1,"op":"hello","version":1,"request":["inspect"]}
{"id":2,"op":"ui.inspect","scope":"status_bar"}
```

The [broker](../../crates/kylver-broker/src/session/panel.rs) requires a direct client requesting exactly `inspect` without journaling or dry run. The handshake returns `granted: []`. Only a bare inspection of `status_bar` can prompt, once per session. If the first read returns a data-free `stale_frame`, retry the bare `status_bar` inspection with a fresh ID. That retry uses the same grant without prompting again. Once the read succeeds, switch to the returned opaque `surface`. Use this value in `scope` for further inspections and snapshots, `within.surface` for lookup and `until.surface` for a wait. Use a fresh request ID each time and keep the same connection open. The first read counts toward the limit of eight queries in ten seconds. Refreshing the bar does not renew the grant.

The broker sends a `ConsentBar` request and one file descriptor for the accepted client socket over the authenticated `.broker.scene` connection. The compositor requires a single visible status bar and binds the prompt to its owner, shell generation, surface and output configuration. It must observe the protected prompt commit a frame. The decision and the Wayland hide event travel separately. After approval the compositor waits for the prompt to close and capture protection to clear, rechecks the target and requires a matching STOP presentation receipt on every enabled output. It then returns the first redacted observation over the same revocable connection.

A pending frame, a new frame or a change in the approved panel’s input routing invalidates the old view immediately, even if the controls look the same. The compositor requests a fresh tree and checks the acknowledged frame before forwarding it. During a burst of redraws it discards superseded trees and retries within the same one-second refresh deadline. Loss of the STOP receipt, a changed owner, shell generation, geometry, output configuration or structural revision, renewed protection, lock, expiry or disconnect revokes access. STOP interrupts even a read waiting for a replacement frame. The CLI receives no reusable lease. Without an approved live `.broker.live` session, the default broker denies live inspection (and this debug-only panel rehearsal endpoint stays disabled in release builds).

## Live release boundary

The broker checks compositor readiness over a separate Unix socket beside the control socket with the suffix `.broker`. Both peers verify the UID, executable path and file identity. The compositor only sends a fixed readiness marker when it has a compatible trusted shell and capture is unblocked. The doctor field `compositor_ready` records this check. It carries no grant or scene data.

The private debug rehearsals and test fixtures can authorize observations of one bar, [one launcher](#rehearse-launcher-selection), [one native Wayland window](#rehearse-window-inspection) or [one managed XWayland window](#rehearse-xwayland-window-inspection). Shell manager v11 also supports sealed JSON arguments up to 4 MiB via `shell_command_fd`. A v10 manager retains panel protection and accepts inline commands. Large commands fail immediately with that peer.

For live agent sessions, `kylver-broker` opens a mutually authenticated `.broker.live` Unix stream socket beside the compositor control socket (suffix `.broker.live`). Both peers verify UID, executable path and file identity. Empty `hello.request` lists stay zero-grant diagnostic sessions and never prompt. Non-empty capability requests are validated against `inspect`, `capture`, `window_manage`, `desktop_manage`, `foreground_input`, `semantic_act`, `audio.inspect` and `audio.set_muted` (for up to `3600` seconds; default `120` seconds). `kylverctl drive` allows a 25-second `hello` timeout so a human operator can answer the prompt.

`kylver-shell` exports `org.kylver.Shell.AgentConsent` at `/org/kylver/Shell/AgentConsent`. Alongside the debug-only `RequestAudioInspection(h) → b` rehearsal method, it provides four release live-session methods:

- `RequestLiveSession(h, s, as, t) → (b, s)`: authenticates the broker, identifies the client from the accepted Unix socket, labels isolation (`sandboxed` or `local-unconfined`), shows the coarse protected consent modal (default Deny, 15-second expiry, Enter/Escape deny, matched pointer press/release to allow), and returns `(true, ticket)` on approval.
- `InspectDefaultAudio(s) → (b, b, u, s, s)`: validates the live ticket and `audio.inspect` capability and returns `(ok, muted, volume_pct, device_id, error_code)` for the default sink.
- `SetDefaultAudioMuted(s, s, b, b) → (b, b, u, s)`: validates the live ticket, `audio.set_muted` capability, target `device_id` and `still_default`, returning `(ok, changed, volume_pct, error_code)`.
- `RevokeLiveSession(s)`: revokes the issued shell ticket on STOP, error, expiry or session close.

After D-Bus approval, the broker forwards `ActivateSession` and the accepted client socket descriptor over `.broker.live`. The compositor enables the red STOP badge on every enabled independent output and withholds `LiveEvent::Presented` until it records a matching presentation receipt (`broker_badge_epoch()` must be present; headless mode fails closed without faking presentation). On any activation failure or timeout, the broker immediately calls `RevokeLiveSession` and returns `granted: []`. Session-power actions are always rejected, and `ui.screenshot` on the headless backend fails closed with no placeholder pixels leaked. Live captures travel back over `.broker.live` as sealed memfds.

While a live session, panel lease, window lease or debug activity watch is active, the nested and DRM input paths intercept physical Super+Escape before dispatching shortcuts, and pressing the primary pointer button on the STOP badge revokes access immediately. The compositor consumes the matching release from that device even if the pointer moves away. Revocation atomically releases all held keys, modifiers and pointer buttons in `ActionChannel` (`held_counts() == (0, 0)`), clears the STOP badge, delivers `LiveEvent::Revoked`, and prompts the broker to call `RevokeLiveSession` and deny subsequent requests. Session pause, lock, protected surfaces, keyboard or pointer removal on DRM and nested focus loss also cancel access.

`kylverctl drive --sandbox` accepts regular files, FIFOs, `/dev/null` and terminals (TTYs) on stdio while continuing to reject arbitrary sockets or unexpected character devices. Inside a PID namespace where `SO_PEERCRED` may report `pid == 0`, `kylverctl drive --stdio` verifies peer UID directly via `getsockopt(SO_PEERCRED)` so nested sandboxed stdio sessions connect cleanly while `kylver-broker` independently verifies the Bubblewrap process chain, namespaces and mount layout before reporting `"isolation": "sandboxed"`.

Only the debug broker launched with `--demo-audio-inspection` offers the Audio rehearsal. A direct client requests just `audio.inspect` in `hello` and receives zero standing grants. Its first bare `ui.inspect` for `audio.default_output` can prompt once. The broker checks that the compositor launched the shell. The debug shell issues a single-use ticket through `BeginAudioInspection` after approval. Only the same broker connection can redeem it for the original connected client.

The broker sends `ShowActivity` over `.broker.scene` and requires a matching presentation receipt for the current activation on every enabled output. This watch carries no panel lease. The nested backend checks submission to a focused, visible window. DRM checks each current frame after a page flip. Enabled mirrors, outputs too small for the full badge, occlusion or loss of presentation block the read. Nested submission alone cannot verify physical scanout.

The [private Audio launcher](#rehearse-one-audio-read) sets `KYLVER_TEST_AUDIO_INSPECTION=1` for the debug compositor, shell, broker and CLI. The ticket and activity watch each have an eight-second limit. The broker waits five seconds after presentation for STOP before spending the single use and calling `ReadAudioInspection`. The CLI allows 25 seconds for a bare `ui.inspect` of `audio.default_output` so that a late decision can still complete. Without this opt-in, the ticket and activity limits remain three seconds with a one-second STOP wait and a 20-second CLI exchange timeout.

The shell checks a fresh reading of the exact global default sink. The broker rechecks the watch and peers before returning data. The debug-only `--demo-audio-inspection` endpoint stays disabled in release builds; live audio access goes through the coarse `.broker.live` consent flow above.

The [plan](../plans/computer-use-automation.md) tracks the implementation against the [proposal](../proposals/computer-use-and-desktop-automation.md). Protected panel handling and successful fixture runs alone cannot authorize live access. Live inspection requires trusted consent, a verified broker channel, a visible grant indicator and immediate revocation. Live foreground input also requires physical interruption and release tests on nested and DRM backends, confinement evidence and verified application binding.
