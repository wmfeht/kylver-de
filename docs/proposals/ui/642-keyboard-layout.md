# Keyboard layout widget: report the active input method consistently in overflow

[Issue #642 and acceptance criteria](https://github.com/wmfeht/kylver-de/issues/642) · [All UI proposals](./README.md) · [Kylver surfaces](https://github.com/wmfeht/kylver-de/blob/1cf15dd0c725bb6f28bd2e0cbf142493492ece7f/docs/ui-style-guide/README.md#kylver-surfaces)

The stress fixture shows Mozc / あ on the bar while More Bar Items says Keyboard Layout DE. The XKB layout and effective input method serve different purposes.

## Design comparison

The bar, overflow menu and picker agree on Mozc あ. The picker identifies German (DE) as the underlying XKB layout in a separate group.

### Mozc shown consistently in the bar, overflow and input picker

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Mozc shown consistently in the bar, overflow and input picker — rounded corners, Inter](./images/642-keyboard-layout-rounded.webp)](./images/642-keyboard-layout-rounded.webp) | [![Mozc shown consistently in the bar, overflow and input picker — square corners, FiraCode Nerd Font](./images/642-keyboard-layout-square.webp)](./images/642-keyboard-layout-square.webp) |

### Status bar with More Bar Items at 640 px

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Status bar with More Bar Items at 640 px — rounded corners, Inter](./images/631-bar-overflow-rounded.webp)](./images/631-bar-overflow-rounded.webp) | [![Status bar with More Bar Items at 640 px — square corners, FiraCode Nerd Font](./images/631-bar-overflow-square.webp)](./images/631-bar-overflow-square.webp) |

## Walkthrough and verification

Open More Bar Items at 640 px, then open Keyboard Layout. Compare the overflow row with the Mozc indicator and the selected German XKB layout. The proposed overflow treatment makes the active input method primary. Keep the underlying keyboard layout available in the picker.

Start with the offline scene in a built checkout, then exercise the state described above:

```sh
target/debug/kylver-shell-harness --scene bar-luau-full --fixture stress --size 640x480 --settle --snap ./ui-642.png
```

Offline fixtures. Check the relevant narrow layout, keyboard focus and text scaling.

<details>
<summary>Review captures (2)</summary>

**Overflow reports Keyboard Layout DE**

![Overflow reports Keyboard Layout DE](./images/review/642-keyboard-layout.webp)

**The keyboard panel shows the active Mozc input method**

![The keyboard panel shows the active Mozc input method](./images/review/642-keyboard-layout-picker.webp)

</details>

[Source at review time](https://github.com/wmfeht/kylver-de/tree/fa68d5b9678caffd6a813f913c136cb96f9593c2/extensions/kylver.keyboard-layout) · [Kylver verification guide](../../architecture/computer-use.md)
