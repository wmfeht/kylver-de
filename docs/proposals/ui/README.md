# Desktop UI proposals

These 47 proposals apply the [Kylver UI style guide](https://github.com/wmfeht/kylver-de/blob/1cf15dd0c725bb6f28bd2e0cbf142493492ece7f/docs/ui-style-guide/README.md) to Settings, the bar and desktop surfaces. Each comparison shows the same state and dimensions with **rounded corners and Inter** on the left and **square corners and FiraCode Nerd Font** on the right. Select an image to inspect it at full size.

Use the linked issues to track implementation and acceptance criteria. For a design revision, update the page and replace the matching WebP files under [images](./images/) in the same commit. Keep filenames stable so the issue links keep working. Some pages share a study, such as the bar overflow menu. Check other references before changing a shared image. Keep the [review captures](./images/review/) separate from proposed designs.

The 50 comparisons are static studies. Each page describes the proposed change and how to verify it in Kylver. Expand **Review captures** to see the original UI or test fixture where available. The [Strata examples](./strata/README.md) and [reference captures](./strata/captures.md) hold typography constant to isolate corner shape.

## Settings

| Issue | Proposal |
| --- | --- |
| [#613](https://github.com/wmfeht/kylver-de/issues/613) | [Settings search: rank direct controls above page links and make Enter predictable](./613-settings-search.md) |
| [#614](https://github.com/wmfeht/kylver-de/issues/614) | [Appearance: remove repeated transparency help and clarify inherited effects](./614-appearance.md) |
| [#615](https://github.com/wmfeht/kylver-de/issues/615) | [App Sync: offer one Customize Reducer action per target](./615-app-sync.md) |
| [#616](https://github.com/wmfeht/kylver-de/issues/616) | [Bar settings: edit the selected widget with one set of actions](./616-bar-widgets.md) |
| [#617](https://github.com/wmfeht/kylver-de/issues/617) | [Bar settings: explain or disable the shadow override when inheritance is active](./617-bar-effects.md) |
| [#618](https://github.com/wmfeht/kylver-de/issues/618) | [Launcher settings: explain automatic inset and preserve pin order in compact views](./618-launcher-settings.md) |
| [#619](https://github.com/wmfeht/kylver-de/issues/619) | [Notifications settings: clarify test delivery, history limits and muted apps](./619-notification-settings.md) |
| [#620](https://github.com/wmfeht/kylver-de/issues/620) | [Windows & Workspaces: preserve context when opening layout settings](./620-workspaces.md) |
| [#621](https://github.com/wmfeht/kylver-de/issues/621) | [Keybinds: reveal the first shortcut when jumping to a category](./621-keybinds.md) |
| [#622](https://github.com/wmfeht/kylver-de/issues/622) | [Extensions: include the layout name in each Use action](./622-extensions.md) |
| [#623](https://github.com/wmfeht/kylver-de/issues/623) | [Displays & Color: keep HDR profile validation beside the required app ID](./623-hdr-profiles.md) |
| [#624](https://github.com/wmfeht/kylver-de/issues/624) | [Input settings: reconcile effective keyboard layout and touchpad prerequisites](./624-input.md) |
| [#625](https://github.com/wmfeht/kylver-de/issues/625) | [Audio settings: distinguish mute from saved level across device changes](./625-audio-settings.md) |
| [#626](https://github.com/wmfeht/kylver-de/issues/626) | [Network settings: qualify Connect and Disconnect actions by target](./626-network-settings.md) |
| [#627](https://github.com/wmfeht/kylver-de/issues/627) | [Bluetooth settings: make device identity unambiguous during pairing and removal](./627-bluetooth-settings.md) |
| [#628](https://github.com/wmfeht/kylver-de/issues/628) | [Power & Lock: show the idle sequence in execution order](./628-power-lock.md) |
| [#629](https://github.com/wmfeht/kylver-de/issues/629) | [Startup Apps: remove the double plus and distinguish ways to add an app](./629-startup-apps.md) |
| [#630](https://github.com/wmfeht/kylver-de/issues/630) | [System & Diagnostics: show the preferred editor fallback without clipping](./630-system-diagnostics.md) |

## Bar and panels

| Issue | Proposal |
| --- | --- |
| [#631](https://github.com/wmfeht/kylver-de/issues/631) | [Status bar: protect essential widgets and route overflow around display cutouts](./631-status-bar.md) |
| [#632](https://github.com/wmfeht/kylver-de/issues/632) | [Audio panel: keep the active device readable at compact widths](./632-audio-panel.md) |
| [#633](https://github.com/wmfeht/kylver-de/issues/633) | [Network panel: prioritize the active connection over transfer statistics](./633-network-panel.md) |
| [#634](https://github.com/wmfeht/kylver-de/issues/634) | [Power panel: separate charge controls, usage history and session actions](./634-power-panel.md) |
| [#635](https://github.com/wmfeht/kylver-de/issues/635) | [Notifications panel: keep the title, DND and Clear readable at 320 px](./635-notification-panel.md) |
| [#636](https://github.com/wmfeht/kylver-de/issues/636) | [System tray: verify focus and return through nested menus and overflow](./636-system-tray.md) |
| [#637](https://github.com/wmfeht/kylver-de/issues/637) | [Capture panel: fit recording metadata and Stop at 320 px](./637-capture-panel.md) |
| [#638](https://github.com/wmfeht/kylver-de/issues/638) | [Monitor panel: separate everyday adjustments from display configuration](./638-monitor-panel.md) |
| [#639](https://github.com/wmfeht/kylver-de/issues/639) | [Bluetooth panel: give long device names space above connection actions](./639-bluetooth-panel.md) |
| [#640](https://github.com/wmfeht/kylver-de/issues/640) | [Media widget: expand its hit area and handle missing players](./640-media-widget.md) |
| [#641](https://github.com/wmfeht/kylver-de/issues/641) | [Clock widget: make the full bar height clickable](./641-clock-widget.md) |
| [#642](https://github.com/wmfeht/kylver-de/issues/642) | [Keyboard layout widget: report the active input method consistently in overflow](./642-keyboard-layout.md) |

## Launcher, pickers and overlays

| Issue | Proposal |
| --- | --- |
| [#609](https://github.com/wmfeht/kylver-de/issues/609) | [Launcher: prune footer shortcut help text so it fits reliably without truncating](./609-launcher-footer.md) |
| [#643](https://github.com/wmfeht/kylver-de/issues/643) | [Launcher: keep keyboard selection visible and explain scoped search misses](./643-launcher-selection.md) |
| [#644](https://github.com/wmfeht/kylver-de/issues/644) | [Clipboard picker: check filtered selection and return to history](./644-clipboard.md) |
| [#645](https://github.com/wmfeht/kylver-de/issues/645) | [Emoji picker: verify search context and keyboard navigation in a compact grid](./645-emoji-picker.md) |
| [#646](https://github.com/wmfeht/kylver-de/issues/646) | [Theme picker: make search and carousel navigation discoverable](./646-theme-picker.md) |
| [#647](https://github.com/wmfeht/kylver-de/issues/647) | [Wallpaper picker: give users a next step when no folders are configured](./647-wallpaper-picker.md) |
| [#648](https://github.com/wmfeht/kylver-de/issues/648) | [Menu dialogs: verify each variant with representative arguments](./648-menu-dialogs.md) |
| [#649](https://github.com/wmfeht/kylver-de/issues/649) | [Notification toasts: enlarge Dismiss and Mark Read hit areas](./649-notification-toasts.md) |
| [#650](https://github.com/wmfeht/kylver-de/issues/650) | [Volume OSD: label mute independently of the retained percentage](./650-volume-osd.md) |
| [#651](https://github.com/wmfeht/kylver-de/issues/651) | [Recording HUD: maintain a visible boundary on varied backgrounds](./651-recording-hud.md) |
| [#652](https://github.com/wmfeht/kylver-de/issues/652) | [Capture overlay: make full-screen fallback an explicit decision](./652-capture-overlay.md) |

## Compositor and trusted surfaces

| Issue | Proposal |
| --- | --- |
| [#653](https://github.com/wmfeht/kylver-de/issues/653) | [Overview and stash: make obscured windows distinguishable](./653-overview.md) |
| [#654](https://github.com/wmfeht/kylver-de/issues/654) | [Window decorations: expand titlebar and tab-close hit areas](./654-window-decorations.md) |
| [#655](https://github.com/wmfeht/kylver-de/issues/655) | [HDR popover: dismiss the Save for App submenu before closing the parent](./655-hdr-popover.md) |
| [#656](https://github.com/wmfeht/kylver-de/issues/656) | [Lock screen: verify Caps Lock and layout cues with constrained space](./656-lock-screen.md) |
| [#657](https://github.com/wmfeht/kylver-de/issues/657) | [Authorization dialogs: show Caps Lock and keyboard layout during password entry](./657-authorization.md) |
| [#658](https://github.com/wmfeht/kylver-de/issues/658) | [Screen sharing portal: separate long requester names from the requested action](./658-screen-sharing.md) |
