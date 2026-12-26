# Kylver desktop UI review

**Proposal for review · Baseline [fa68d5b9](https://github.com/wmfeht/kylver-de/tree/fa68d5b9678caffd6a813f913c136cb96f9593c2)**

Start with three changes that make the next action predictable: rank direct Settings matches first, keep validation beside its field, and keep keyboard selection visible. For dense surfaces, show the controls for the selected object once. Keep Kylver’s existing themes, five bar zones, keyboard shortcuts and accessibility names unless a change is called out below.

These are design studies. The captures show the current UI with disposable data; the ten Doop renders show suggested changes. Nothing in this proposal changes the running desktop.

| Decision | Recommendation | What reviewers should try |
| --- | --- | --- |
| Search | Keep the Settings sidebar (A). | Search `drag` from Appearance, press Enter, then return. |
| Widget layout | Show actions beside the selected widget. | Move Media to another zone without losing the selection. |
| Capture scope | Require explicit Screen selection. This changes a tested shortcut. | Start Video in Region mode and press Enter before dragging. |
| Compact panels | Keep identity, current state and the primary action visible. | Tell two headsets apart at 320 px, then disconnect the intended one. |

## Settings search: which result will Enter open?

In the isolated Settings app, `drag` from Appearance returned five results. Appearance, Bar, Launcher and Displays & Color came before **Tap-and-Drag**. Pressing Enter opened Appearance. `hdr` also returned Appearance first; Enter went back to its theme controls. The current page title, sidebar “Match” tags, result badges and filtered page controls compete for attention. The `hdr` case even repeats the per-application transparency description.

![Current: four page matches above Tap-and-Drag, with an editable scrollbar setting below](https://github.com/user-attachments/assets/766cdbb2-8670-42e2-a318-44b64ec5408e)

**A · Recommended.** Put the focused result first and separate related pages. The search view owns the main column until a result opens. Keep the 16 destinations in their usual groups, with a single line per destination. Put state on the result row. Enter opens the setting without changing its value. Back to search restores the query, selected result and scroll position.

![Proposed sidebar search with Tap-and-Drag selected above the four related pages](https://github.com/user-attachments/assets/9d9e9c28-14fd-4203-9503-77df144036d7)

<details>
<summary>B · Compact palette and additional evidence</summary>

**B** makes the same five matches available in a smaller keyboard palette. It trades direct sidebar navigation for space. Try this below the existing 880 px compact breakpoint. The light treatment tests hierarchy; both layouts must follow the configured theme.

![Compact search alternative with a single return path and no sidebar](https://github.com/user-attachments/assets/7c9f5447-ebee-4425-90f4-668227743970)

**Current HDR search and destination after Enter**

![Searching hdr from Appearance returns page matches and transparency controls](https://github.com/user-attachments/assets/320e3e20-6df3-49b7-a37e-5cf9066a5e1f)
![Pressing Enter opens Appearance at the theme section](https://github.com/user-attachments/assets/6e1d46fe-b84c-4ef0-8cc5-716dda175f82)

</details>

**Implementation checks.** In [search_results.rs](../../crates/kylver-settings/src/search_results.rs), order actionable label matches before matches in descriptions and generic page links. Use the same ordered collection for painting and `first_result_target`. In [view.rs](../../crates/kylver-settings/src/view.rs), avoid appending the current page or a second list of page links below results. Preserve “Requires …” reasons, focus on the prerequisite without enabling it, and show one empty state for zero hits. On a display without HDR, explain availability and offer Displays & Color; never infer support from a text match.

## Bar settings: edit one widget at a time

In the isolated app, **Right** has ten widgets. Each row repeats its extension ID, Move menu, up and down buttons, settings and remove. That puts 50 action controls next to ten names. Reset Widget Layout and Reset All Bar Settings also sit close together.

![Current Right zone with repeated widget actions and two different reset scopes](https://github.com/user-attachments/assets/ab8cf229-82a3-4ce7-b3dc-76c14400bab8)

Keep names, grips and order in the list. Put the ID and one set of actions beside the selected widget. The preview is illustrative; implementation should reflect actual placement and overflow. Keep drag reordering and keyboard movement. On narrow windows, open that same editor below the selected row. Keep the reset for all bar settings on the parent page.

![Proposed widget editor with Media selected, a zone list, and one set of actions](https://github.com/user-attachments/assets/42074032-834a-40b8-9c94-fc1bbfdc0eb0)

**Check:** in [the widget rows](../../crates/kylver-settings/src/pages/bar/zones/widget.rs), retain item-specific names such as “Move Media up”. When Media moves, keep focus on its stable ID, announce its new zone and position, and disable movement beyond either end. Removing a widget should focus its neighbor. Keep a direct path to add unplaced widgets, including in empty zones.

## Shell bar and compact panels

The harness has different bar compositions. At 800 px the default harness showed only “Th” of the clock. At 640 px under stress, workspaces and the clock collapsed. In the synthetic notch scene the clock at x=681–817 was inside the cutout at x=610–830. The full Luau bar kept its clock and exposed eight overflow items at 640 px. Verify the installed composition before classifying these as production defects.

![Harness crops: synthetic notch, 800 px, horizontal and vertical stress crops, then the full Luau bar](https://github.com/user-attachments/assets/21fbb08c-6fde-4c3d-8475-207b2ddacbb6)

Reserve cutouts first. Protect the launcher, active workspace, clock and active recording stop control; shorten media text and move secondary widgets to **More bar items**. Show recording once. Use the effective input method in overflow: the stress fixture showed **DE** there while the bar showed **あ** for Mozc. Make the entire 30 px bar height clickable for Clock and Media. Their 15 px targets missed the same horizontal point at y=2 that opened them at y=15.

![Proposed 640 px bar with one recording control and the active input method in overflow](https://github.com/user-attachments/assets/fb85e25d-e5a2-4411-9dbd-8cf034b48893)

### At 320 px

| Current harness | Proposed panel |
| --- | --- |
| ![Bluetooth truncates MX Master and Sony before the model names](https://github.com/user-attachments/assets/42417e36-52f8-4c85-935d-448efe28c5bf) | ![Bluetooth wraps the device name and moves Disconnect below it](https://github.com/user-attachments/assets/de9811c3-424b-4b34-8168-60e2895436aa) |
| ![System and microphone extend past the recording card](https://github.com/user-attachments/assets/e398306d-23c5-4e9d-88b5-0b800759f8b9) | ![Recording separates elapsed time, format, audio and Stop](https://github.com/user-attachments/assets/e2266573-08a2-49c1-8797-a1bb6578a308) |

Give connected device names up to two lines. Put battery and Disconnect on the next line. Keep the full name available to assistive technology and on focus. Let Paired and Available expand in place; preserve scan, pair and forget actions. In Capture, separate **current recording** from **next recording**. The audio source extended about 10 px beyond the card. A running recording already explains why another one cannot start; keep screenshots available and expose the full recording details on demand.

## Capture: make the destination explicit

[The current resolver](../../crates/kylver-shell-ui/src/capture_overlay.rs) intentionally accepts Enter for full screen in an untouched Region selection. It has a hint and a regression test, `initial_region_mode_preserves_full_screen_shortcut`. A too-small drag already blocks capture. Window mode can fall back to the focused window, then the whole screen if there is no target. The toolbar says only “Record” or “Capture”.

**Proposed behavior change:** require a valid region or visibly identified window for both photos and video. Disable the action and ignore Enter/Space while that target is missing. Use **3 → Enter** for explicit Screen capture. If retaining the one-key shortcut is essential, label the actual action “Record full screen” before accepting it. Verify the resolved target, hint, keyboard path and button together. Keep the toolbar clear of the selection.

![Proposed Region mode before dragging, with Record region disabled and the Screen shortcut visible](https://github.com/user-attachments/assets/7652afbb-193b-4e3d-8633-18ceed3911f0)

## Settings details: actions and feedback

### App Sync

A target without a settings schema shows **Customize Reducer** twice. [Both actions](../../crates/kylver-settings/src/pages/app_sync/detail.rs) open the same editor. Offer one advanced action and omit the empty schema explanation. Keep the last error, preview, sync and revert separate. Preserve conflict and overwrite confirmation. Only offer reset when there are resettable settings. The Lua error below comes from the fixture.

![Current btop drawer with two Customize Reducer buttons](https://github.com/user-attachments/assets/e6aa858a-6f5e-4ed1-97e4-7c90dbe97633)
![Proposed btop drawer with one advanced action and distinct preview, sync and revert controls](https://github.com/user-attachments/assets/09677835-2c89-49b7-a6e5-f5b6f4ad6d7e)

### Displays & Color

The [window profile form](../../crates/kylver-settings/src/pages/displays/hdr_windows.rs) allowed a blank submission. Validation rejected it, but the error appeared at the top of a long page. Keep the required app ID or glob visible, mark it invalid on blur or attempted submission, announce the reason, and focus it. Retain entered values and the selected output.

![Proposed HDR profile with inline validation and disabled Create Profile](https://github.com/user-attachments/assets/14ab780a-99b0-4f99-b1f1-aea7438e99c6)

<details>
<summary>Current form and error location</summary>

![The empty profile form near the bottom of the page](https://github.com/user-attachments/assets/37e3dfa9-2eba-41de-b161-441066458cc8)
![The error is above the display settings, far from the profile form](https://github.com/user-attachments/assets/20bfe7ee-f68d-4ed9-9545-7fc1f66e26ff)

</details>

### Launcher and keyboard movement

The 744 px launcher clips “Esc Close”; at 640 px the shortcut text loses more information. Keep one shortcut on each pin, shorten the footer, and surface reordering on focus or hover. Keep the user’s pin order and app icons; the study uses illustrative glyphs. Scale the grid to available space and retain list mode. Empty `@` and `/` searches should explain that no windows or recent files matched.

![Current launcher with a clipped shortcut footer and one tile alone on the second row](https://github.com/user-attachments/assets/cb5541c4-4097-453d-9ed9-f67c2de89530)
![Proposed launcher with two even rows of pins and a shorter keyboard footer](https://github.com/user-attachments/assets/06e94e23-fedb-4174-a14e-a4c07253f46a)

**Check in the interactive launcher:** in the harness, typing `apps`, Enter, End scrolled to Spotify but left Btop Monitor selected above the viewport. Seven Down presses selected Spotify correctly. Home, End and arrow navigation should keep the highlighted item, visible row and activation target together. Verify after filtering and after a window disappears.

## Walkthrough ledger

The tables distinguish observed problems from proposed checks. A check describes behavior to preserve or validate.

### Settings · 16 pages

| Page | Evidence and next check |
| --- | --- |
| Appearance | Theme filtering, font size, wallpaper modes, decorations and effects. Keep the link to Bar for inherited shadows. Avoid repeating transparency help inside the expanded section. |
| App Sync | Six target drawers, disabled and conflict states, preview and error. Consolidate the editor action; wrap preview actions at narrow widths. |
| Bar | Edge, floating, transparent, display selection and all five zones. [Shadow remains editable while inherited](https://github.com/user-attachments/assets/fe03f2ec-8e19-4c36-a89f-5caf570684d7); disable it like Glow, or explicitly label a saved override for later. |
| Launcher | Manual inset, pin reorder and empty pins. Preserve automatic inset and explain the prerequisite at the disabled field. |
| Notifications | Anchor, test delivery, DND, timeouts, persistence and muted apps. Preserve the distinction between queued and suppressed delivery; keep History limit with its parent. |
| Windows & Workspaces | Layout, workspace count and Extensions link. Preserve navigation to the selected layout’s settings. |
| Keybinds | Recording, conflicts, filters and category jumps. [Advanced Workflows lands at the lower edge](https://github.com/user-attachments/assets/9656dbfa-aadb-4028-b22d-d3446bf6efba). Scroll the category heading and first actionable row into view together. |
| Extensions | Four layout drawers, workspace assignment and widget drawers. Qualify repeated “Use” names with the layout, including for screen readers. |
| Displays & Color | Output selection, arrangement, resolution, Night Light, HDR stage/keep/revert, calibration, capture and profiles. Keep draft and applied values distinct; preserve timed recovery. Remove the second plus sign from Add Window Profile. |
| Input | Layout reorder, shortcut conflicts, cursor, mouse and touchpad. The selected input method must agree with bar and overflow. Preserve dependency explanations for tap gestures. |
| Audio | Output picker, mute, input meter, mixer and notification link. Keep mute distinct from saved volume and preserve it when changing views. |
| Network | Ethernet details, secured Wi-Fi, cancellation, forget, radio off and VPN. Three controls were named “Connect” with the passphrase form open. Include network or interface names in the accessible action. |
| Bluetooth | Power, scan, paired and nearby devices, removal confirmation. Identify the device again in the confirmation. |
| Power & Lock | Profiles, battery, lid, idle stages, lock appearance and permitted keys. Show the idle stages in execution order with units. |
| Startup Apps | Add and delete confirmation. Use one plus glyph on Add; keep command entry and the installed-app picker distinct. |
| System & Diagnostics | Health, reload, paths, environment and reset dialog. The 230 px preferred-editor field clips `xdg-open`; put the fallback in help text. Keep reset scope visible before confirmation. |

### Shell · 11 anchored panels and surrounding surfaces

| Surface | Observations and proposed checks |
| --- | --- |
| Audio, Media | Device names and active badges compete at narrow widths. Use one active marker. Check muted output and the empty player state; the forced minimal Media scene had no content. |
| Network, Bluetooth | Keep the active connection and radio controls above scan results. Move transfer totals into details. Preserve VPN state, passphrase flow and device-specific actions. |
| Capture, Monitor | Separate current and future recording options. Keep display identity and brightness visible; group resolution, refresh, scale, rotation and arrangement under display details. |
| Power | Lead with remaining time, charge and profile. Offer history and power rate on expansion. Separate session actions from charge limits. |
| Notifications | The compact title clips beside Clear and DND. Move Clear into the list header. Keep daemon ownership warnings actionable and grouped dismissal reversible where supported. |
| Clock, Keyboard Layout, Tray | Exercise full-height activation, effective input method, expansion and return from nested tray menus. Preserve navigation from overflow. |
| Bar widgets | Top, bottom, floating, left, right, notch and full Luau scenes; workspace/layout, performance, indicators, recording and Stay Awake. Test long media names, vertical bars and the last reachable overflow item. |
| Clipboard, emoji, theme, wallpaper | Clipboard filtering and restoration, emoji search and arrow movement, theme filtering, empty wallpaper source. Show the theme search affordance before typing. Offer folder configuration next to Close when no wallpaper folders exist. |
| Launcher, generic menus | Pins, apps, windows, files, calculation/error, commands, paging and scope misses. The generic menu opened as Input; inspect select, confirmation, power and keybinding variants with real payloads before changing them. |
| Toasts, OSD, recording HUD | Grouped dismiss, Mark Read, volume, brightness, timeout and recording border. Enlarge 22 px toast targets to at least 24 logical px. Say “Muted” beside retained volume. The 1 px perimeter measured about 1.75:1 on one fixture background; add a second contrasting stroke and test light and dark content. |
| Overview, stash, decorations | Isolated filtering, workspace moves and stash restoration; [existing overview image](../screenshots/overview.webp) for appearance. Give obscured previews readable app labels. Expand titlebar and tab-close hit areas independently of 18/14 px glyph targets. |
| Lock, authorization, portal, HDR popover | Source review: reuse Caps Lock and keyboard layout cues in credential prompts. Let the requesting app wrap separately from the sharing request. Escape should close the HDR Save submenu before the parent. |

## Verification and limits

Reviewed on Linux with the repository’s [development tools](../architecture/computer-use.md). The five section reviews used offline fixtures and a disposable compositor. A separate inventory checked nested surfaces against source. To reproduce from a built checkout:

```sh
target/debug/kylver-shell-harness --scene panel-bluetooth --fixture stress \
  --size 320x540 --settle --snap /tmp/bluetooth.png --tree /tmp/bluetooth.json
target/debug/kylver-shell-harness --scene bar-luau-full --fixture stress \
  --size 640x480 --settle --snap /tmp/bar.png
target/debug/kylver-dev-driver --check-views
mise run test-scenarios
```

- **Rendered:** all 25 named harness scenes and all 16 Settings destinations. Used screenshots, semantic trees, scripted clicks, keyboard input and scroll checks. Tested search and lower Appearance, Bar and Notifications sections in `--isolated --clients 0 --app-exec "$PWD/target/debug/kylver-settings"` with `--stdio`. Reproduce the search cases from Appearance with `drag` or `hdr`, then Enter. Some lower-page fixture screenshots used the scenario runner’s diagnostic capture path.
- **Behavior:** 29 checked-in variants across Audio, Bluetooth, launcher, Settings and desktop. The HDR draft/reset scenario reported zero hardware writes. Desktop geometry and focus were verified from state; visual judgments on Overview and decorations use repository images.
- **Source or limited evidence:** capture target resolution, HDR popover, lock presentation, portal, credential prompts and payload-specific menus. No separate dock, quick-settings window or switcher overlay was verified. Empty wallpaper sources, unavailable services, shortcut conflicts and fake device readings are fixture conditions. No live credentials, app launches from search, hardware calibration, real recording, persistent writes or automatic rollback were tested.
- **Before implementation:** rerun the baseline flows at 320 px panel width, 640/800 px bar widths and below/above the 880 px Settings breakpoint. Test long translations, larger text, keyboard-only navigation, all bar edges and both light and dark themes. Require a visible selected target, explicit focus after dismissal, unique action names and no clipped primary actions. Treat each proposed behavior as an acceptance test for a future change.

The images are fixed GitHub attachments. Editable source: **Kylver · Desktop UI review**, Doop canvas `ciZGExQpKv` on the originating instance. The studies use [Lucide](https://lucide.dev/license) icons; implementation should use Kylver’s icon and theme roles.