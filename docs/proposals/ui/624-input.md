# Input settings: reconcile effective keyboard layout and touchpad prerequisites

[Issue #624 and acceptance criteria](https://github.com/wmfeht/kylver-de/issues/624) · [All UI proposals](./README.md)

Keyboard reorder, conflict menus and touchpad settings were exercised in fixtures. Cross-check the configured layout against the effective input method displayed in the shell, especially with Mozc active.

## Design comparison

### Active input method, layout conflict and Tap-to-Drag prerequisite

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Active input method, layout conflict and Tap-to-Drag prerequisite — rounded corners, Inter](./images/624-input-rounded.webp)](./images/624-input-rounded.webp) | [![Active input method, layout conflict and Tap-to-Drag prerequisite — square corners, FiraCode Nerd Font](./images/624-input-square.webp)](./images/624-input-square.webp) |

### Settings search A with the direct control first

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Settings search A with the direct control first — rounded corners, Inter](./images/613-search-sidebar-rounded.webp)](./images/613-search-sidebar-rounded.webp) | [![Settings search A with the direct control first — square corners, FiraCode Nerd Font](./images/613-search-sidebar-square.webp)](./images/613-search-sidebar-square.webp) |

## Walkthrough and verification

In Input, disable Tap-to-Click and search for `drag` from another page. Opening the match should explain the dependency and take focus to the prerequisite without changing it. Compare keyboard settings with [#642](./642-keyboard-layout.md) when a non-default input method is active. The final study shows search with the setting enabled.

Settings walkthrough with disposable data. Verify at 1440×900 and below the 880 px compact breakpoint.

<details>
<summary>Review captures (2)</summary>

**Touchpad and pointer controls**

![Touchpad and pointer controls](./images/review/624-input.webp)

**Keyboard layouts and fixture shortcut conflict**

![Keyboard layouts and fixture shortcut conflict](./images/review/624-input-layout.webp)

</details>

[Source at review time](https://github.com/wmfeht/kylver-de/blob/fa68d5b9678caffd6a813f913c136cb96f9593c2/crates/kylver-settings/src/pages/input.rs) · [Kylver verification guide](../../architecture/computer-use.md)
