# Input settings: reconcile effective keyboard layout and touchpad prerequisites

[Issue #624 and acceptance criteria](https://github.com/wmfeht/kylver-de/issues/624) · [All UI proposals](./README.md) · [Settings](https://github.com/wmfeht/kylver-de/blob/1cf15dd0c725bb6f28bd2e0cbf142493492ece7f/docs/ui-style-guide/README.md#settings)

Keyboard reorder, conflict menus and touchpad settings were exercised in fixtures. Cross-check the configured layout against the effective input method displayed in the shell, especially with Mozc active.

## Design comparison

Mozc and the underlying German layout appear side by side. The shortcut conflict stays beside Mod + Space, and opening the “drag” match focuses Tap-to-Click without switching it on.

### Active input method, layout conflict and Tap-and-Drag prerequisite

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Active input method, layout conflict and Tap-and-Drag prerequisite — rounded corners, Inter](./images/624-input-rounded.webp)](./images/624-input-rounded.webp) | [![Active input method, layout conflict and Tap-and-Drag prerequisite — square corners, FiraCode Nerd Font](./images/624-input-square.webp)](./images/624-input-square.webp) |

### A · Search with the direct match and its prerequisite first

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![A · Search with the direct match and its prerequisite first — rounded corners, Inter](./images/613-search-sidebar-rounded.webp)](./images/613-search-sidebar-rounded.webp) | [![A · Search with the direct match and its prerequisite first — square corners, FiraCode Nerd Font](./images/613-search-sidebar-square.webp)](./images/613-search-sidebar-square.webp) |

## Walkthrough and verification

In Input, disable Tap-to-Click and search for `drag` from another page. Opening the match should explain the dependency and take focus to the prerequisite without changing it. Compare keyboard settings with [#642](./642-keyboard-layout.md) when a non-default input method is active. The search result should name Tap-to-Click while Tap-and-Drag is unavailable.

Settings walkthrough with disposable data. Verify at 1440×900 and below the 880 px compact breakpoint.

<details>
<summary>Review captures (2)</summary>

**Touchpad and pointer controls**

![Touchpad and pointer controls](./images/review/624-input.webp)

**Keyboard layouts and fixture shortcut conflict**

![Keyboard layouts and fixture shortcut conflict](./images/review/624-input-layout.webp)

</details>

[Source at review time](https://github.com/wmfeht/kylver-de/blob/fa68d5b9678caffd6a813f913c136cb96f9593c2/crates/kylver-settings/src/pages/input.rs) · [Kylver verification guide](../../architecture/computer-use.md)
