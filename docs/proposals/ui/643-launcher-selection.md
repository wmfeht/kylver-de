# Launcher: keep keyboard selection visible and explain scoped search misses

[Issue #643 and acceptance criteria](https://github.com/wmfeht/kylver-de/issues/643) · [All UI proposals](./README.md) · [Collections and search](https://github.com/wmfeht/kylver-de/blob/1cf15dd0c725bb6f28bd2e0cbf142493492ece7f/docs/ui-style-guide/README.md#collections-and-search)

In the harness, type `apps`, press Enter, then End. The list scrolls to Spotify while Launch Btop Monitor still refers to an item above the viewport. Seven Down presses selected Spotify. Confirm with the interactive view. The footer itself is tracked in [#609](./609-launcher-footer.md).

## Design comparison

The footer names the focused app beside a fixed Open shortcut: Spotify in All apps and Foot Terminal in the grid. Move appears only where reordering is available.

### All apps at 640 px with Spotify selected and Open in view

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![All apps at 640 px with Spotify selected and Open in view — rounded corners, Inter](./images/643-launcher-selection-rounded.webp)](./images/643-launcher-selection-rounded.webp) | [![All apps at 640 px with Spotify selected and Open in view — square corners, FiraCode Nerd Font](./images/643-launcher-selection-square.webp)](./images/643-launcher-selection-square.webp) |

### Pinned launcher at 744 px with keyboard focus on Foot Terminal

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Pinned launcher at 744 px with keyboard focus on Foot Terminal — rounded corners, Inter](./images/643-launcher-grid-rounded.webp)](./images/643-launcher-grid-rounded.webp) | [![Pinned launcher at 744 px with keyboard focus on Foot Terminal — square corners, FiraCode Nerd Font](./images/643-launcher-grid-square.webp)](./images/643-launcher-grid-square.webp) |

## Walkthrough and verification

Compare initial selection, End, repeated Down and Home in the interactive launcher. Check the selected item, footer and activation together. For `@` and `/` misses, identify the searched source. Keep the user's layout and app icons; these studies use illustrative symbols. See [footer sizing](./609-launcher-footer.md).

Start with the offline scene in a built checkout, then exercise the state described above:

```sh
target/debug/kylver-shell-harness --scene launcher --fixture rich --size 1440x900 --settle --snap ./ui-643.png
```

Offline fixtures. Check the relevant narrow layout, keyboard focus and text scaling.

<details>
<summary>Review captures (3)</summary>

**Keyboard selection and scroll position in the launcher harness**

![Keyboard selection and scroll position in the launcher harness](./images/review/643-launcher-selection.webp)

**Window-specific query with a generic no-match message**

![Window-specific query with a generic no-match message](./images/review/643-launcher-selection-miss.webp)

**Current launcher**

![Current launcher](./images/review/609-launcher.webp)

</details>

[Source at review time](https://github.com/wmfeht/kylver-de/tree/fa68d5b9678caffd6a813f913c136cb96f9593c2/crates/kylver-shell-ui/src/start_menu) · [Kylver verification guide](../../architecture/computer-use.md)
