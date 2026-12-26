# Window decorations: expand titlebar and tab-close hit areas

[Issue #654 and acceptance criteria](https://github.com/wmfeht/kylver-de/issues/654) · [All UI proposals](./README.md)

Source review found control targets as small as 18 logical px in the titlebar and 14 px for closing tabs. Confirm the effective hit rectangles before changing visual sizing.

## Design comparison

### Window tabs with separate close, pin and maximize controls

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Window tabs with separate close, pin and maximize controls — rounded corners, Inter](./images/654-window-decorations-rounded.webp)](./images/654-window-decorations-rounded.webp) | [![Window tabs with separate close, pin and maximize controls — square corners, FiraCode Nerd Font](./images/654-window-decorations-square.webp)](./images/654-window-decorations-square.webp) |

## Walkthrough and verification

The crop shows the existing decoration. Confirm actual hit rectangles through the SSD hit-test code rather than measuring glyphs in an image. Check close, tab selection, drag and resize near shared edges, including fractional scaling.

Repository screenshot; geometry and interaction checks require separate verification.

<details>
<summary>Review captures (1)</summary>

**Titlebar controls, cropped from the repository screenshot**

![Titlebar controls, cropped from the repository screenshot](./images/review/654-window-decorations.webp)

</details>

[Source at review time](https://github.com/wmfeht/kylver-de/blob/fa68d5b9678caffd6a813f913c136cb96f9593c2/crates/kylver-ssd/src/policy.rs) · [Kylver verification guide](../../architecture/computer-use.md)
