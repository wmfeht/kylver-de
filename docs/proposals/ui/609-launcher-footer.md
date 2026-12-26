# Launcher: prune footer shortcut help text so it fits reliably without truncating

[Issue #609 and acceptance criteria](https://github.com/wmfeht/kylver-de/issues/609) · [All UI proposals](./README.md)

At narrow widths, the launcher footer runs out of room beside the system actions. Keep the hints short and independent of the selected app’s name: `↵ Open · Alt+←→ Move`.

## Design comparison

### Pinned launcher at 640 px with fixed Open and Move hints

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Pinned launcher at 640 px with fixed Open and Move hints — rounded corners, Inter](./images/609-launcher-footer-rounded.webp)](./images/609-launcher-footer-rounded.webp) | [![Pinned launcher at 640 px with fixed Open and Move hints — square corners, FiraCode Nerd Font](./images/609-launcher-footer-square.webp)](./images/609-launcher-footer-square.webp) |

### Keyboard-focused pinned launcher at 744 px

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Keyboard-focused pinned launcher at 744 px — rounded corners, Inter](./images/643-launcher-grid-rounded.webp)](./images/643-launcher-grid-rounded.webp) | [![Keyboard-focused pinned launcher at 744 px — square corners, FiraCode Nerd Font](./images/643-launcher-grid-square.webp)](./images/643-launcher-grid-square.webp) |

## Walkthrough and verification

At 744 px the harness clips “Esc Close”; at 640 px the shortcut line loses more text. Keep the shortcuts on the tiles. The 640 px study shows the shorter footer. The 744 px study retains the earlier grid for comparison; omit its Escape hint in the implementation. Verify the current pin order, system actions and longer app names. Launcher selection is tracked separately in [#643](./643-launcher-selection.md).

Start with the offline scene in a built checkout, then exercise the state described above:

```sh
target/debug/kylver-shell-harness --scene launcher --fixture rich --size 1440x900 --settle --snap ./ui-609.png
```

Offline fixtures. Check the relevant narrow layout, keyboard focus and text scaling.

<details>
<summary>Review captures (1)</summary>

**Current launcher**

![Current launcher](./images/review/609-launcher.webp)

</details>

[Source at review time](https://github.com/wmfeht/kylver-de/blob/fa68d5b9678caffd6a813f913c136cb96f9593c2/crates/kylver-shell-ui/src/start_menu/view/footer.rs) · [Kylver verification guide](../../architecture/computer-use.md)
