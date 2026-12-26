# Keybinds: reveal the first shortcut when jumping to a category

[Issue #621 and acceptance criteria](https://github.com/wmfeht/kylver-de/issues/621) · [All UI proposals](./README.md) · [Information density](https://github.com/wmfeht/kylver-de/blob/1cf15dd0c725bb6f28bd2e0cbf142493492ece7f/docs/ui-style-guide/README.md#information-density)

Choose a category such as Advanced Workflows from the jump controls. The heading can land at the bottom edge with its shortcuts below the viewport. The current jump scrolls the heading into view.

## Design comparison

The Workflows jump leaves the heading and its first action visible together. A focus ring marks Open in Editor.

### Advanced Workflows jump with the first action visible

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Advanced Workflows jump with the first action visible — rounded corners, Inter](./images/621-keybinds-rounded.webp)](./images/621-keybinds-rounded.webp) | [![Advanced Workflows jump with the first action visible — square corners, FiraCode Nerd Font](./images/621-keybinds-square.webp)](./images/621-keybinds-square.webp) |

## Walkthrough and verification

Try the jump before and after scrolling to another section. `scroll_into_view_in` currently targets the category header. Include the first visible shortcut in the scroll target, accounting for the pinned filter controls. The original capture shows the Advanced Workflows heading at the very bottom.

Settings walkthrough with disposable data. Verify at 1440×900 and below the 880 px compact breakpoint.

<details>
<summary>Review captures (1)</summary>

**Current jump destination**

![Current jump destination](./images/review/621-category-jump.webp)

</details>

[Source at review time](https://github.com/wmfeht/kylver-de/blob/fa68d5b9678caffd6a813f913c136cb96f9593c2/crates/kylver-settings/src/pages/keybinds.rs) · [Kylver verification guide](../../architecture/computer-use.md)
