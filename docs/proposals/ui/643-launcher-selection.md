# Launcher: keep keyboard selection visible and explain scoped search misses

[Issue #643 and acceptance criteria](https://github.com/wmfeht/kylver-de/issues/643) · [All UI proposals](./README.md)

In the harness, type `apps`, press Enter, then End. The list scrolls to Spotify while Launch Btop Monitor still refers to an item above the viewport. Seven Down presses selected Spotify. Confirm with the interactive view. The footer itself is tracked in [#609](./609-launcher-footer.md).

## Design comparison

### All apps at 640 px with Spotify selected and its action in view

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![All apps at 640 px with Spotify selected and its action in view — rounded corners, Inter](./images/643-launcher-selection-rounded.webp)](./images/643-launcher-selection-rounded.webp) | [![All apps at 640 px with Spotify selected and its action in view — square corners, FiraCode Nerd Font](./images/643-launcher-selection-square.webp)](./images/643-launcher-selection-square.webp) |

### Keyboard-focused pinned launcher at 744 px

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Keyboard-focused pinned launcher at 744 px — rounded corners, Inter](./images/643-launcher-grid-rounded.webp)](./images/643-launcher-grid-rounded.webp) | [![Keyboard-focused pinned launcher at 744 px — square corners, FiraCode Nerd Font](./images/643-launcher-grid-square.webp)](./images/643-launcher-grid-square.webp) |

## Walkthrough and verification

Compare the four fixture states: initial selection, End, repeated Down and return to the start. Confirm in an interactive launcher before changing navigation. For `@` and `/` misses show the relevant source. Preserve the configured list or grid and real app icons; the mockup uses illustrative symbols. Footer text is covered by [#609](./609-launcher-footer.md).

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
