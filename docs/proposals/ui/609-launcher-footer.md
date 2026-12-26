# Launcher: prune footer shortcut help text so it fits reliably without truncating

[Issue #609 and acceptance criteria](https://github.com/wmfeht/kylver-de/issues/609) · [All UI proposals](./README.md) · [Collections and search](https://github.com/wmfeht/kylver-de/blob/1cf15dd0c725bb6f28bd2e0cbf142493492ece7f/docs/ui-style-guide/README.md#collections-and-search)

At narrow widths, the launcher footer runs out of room beside the system actions. Keep the hints short and independent of the selected app’s name: `↵ Open · Alt+←→ Move`.

## Design comparison

The launcher opens five tiles wide at 744 px. Adding a sixth pin starts a second row without moving the first five. At 640 px the tiles narrow, and the Open and Move hints still fit beside the app name.

### Five pins in one row · 744 × 210 px

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Five pins in one row · 744 × 210 px — rounded corners, Inter](./images/609-launcher-single-row-rounded.webp)](./images/609-launcher-single-row-rounded.webp) | [![Five pins in one row · 744 × 210 px — square corners, FiraCode Nerd Font](./images/609-launcher-single-row-square.webp)](./images/609-launcher-single-row-square.webp) |

### Six pins in two rows · 744 × 304 px

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Six pins in two rows · 744 × 304 px — rounded corners, Inter](./images/643-launcher-grid-rounded.webp)](./images/643-launcher-grid-rounded.webp) | [![Six pins in two rows · 744 × 304 px — square corners, FiraCode Nerd Font](./images/643-launcher-grid-square.webp)](./images/643-launcher-grid-square.webp) |

### Six pins at a narrower width · 640 × 304 px

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Six pins at a narrower width · 640 × 304 px — rounded corners, Inter](./images/609-launcher-footer-rounded.webp)](./images/609-launcher-footer-rounded.webp) | [![Six pins at a narrower width · 640 × 304 px — square corners, FiraCode Nerd Font](./images/609-launcher-footer-square.webp)](./images/609-launcher-footer-square.webp) |

### Drag a pin to reorder

- **Pick up.** After the drag threshold, lift the whole tile above the grid with a shadow and a clear outline. Keep the point you grabbed under the pointer as it moves.
- **Make room.** As the pointer crosses a tile’s midpoint, slide the intervening tiles into their new positions, including across rows. Leave one tile-sized gap at the drop position. With reduced motion, shift the tiles instantly.
- **Drop or cancel.** Release to place the tile in the gap and save the order. Esc or a drop outside the launcher restores the original order. Keep focus on the moved tile.

Here, Kylver Settings moves from sixth to third. Before release, Neovim and Spotify have shifted right and Files has moved to the second row.

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Kylver Settings follows the pointer above the gap in third position — rounded corners, Inter](./images/609-launcher-drag-rounded.webp)](./images/609-launcher-drag-rounded.webp) | [![Kylver Settings follows the pointer above the gap in third position — square corners, FiraCode Nerd Font](./images/609-launcher-drag-square.webp)](./images/609-launcher-drag-square.webp) |

## Walkthrough and verification

Open with five pins, then add a sixth. Check that the window grows downward and the first row stays in place. Repeat at 640 px with a long app name and check that Open and Move stay clear of all six system actions. In All apps, verify the focused app against [#643](./643-launcher-selection.md).

Drag the sixth pin to third, reverse direction and cancel. Repeat and drop. Compare the resulting order with the Alt+Arrow keyboard controls.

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
