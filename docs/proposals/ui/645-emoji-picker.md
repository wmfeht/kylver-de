# Emoji picker: verify search context and keyboard navigation in a compact grid

[Issue #645 and acceptance criteria](https://github.com/wmfeht/kylver-de/issues/645) · [All UI proposals](./README.md) · [Information density](https://github.com/wmfeht/kylver-de/blob/1cf15dd0c725bb6f28bd2e0cbf142493492ece7f/docs/ui-style-guide/README.md#information-density)

Searching `cat` returned 49 of 1,502 fixture entries. Review the grid’s keyboard path and preserve the active category work from [#261](https://github.com/wmfeht/kylver-de/issues/261).

## Design comparison

The 49 matches for “cat” fit in five rows. The category underline stays on All while the focus ring and preview identify the emoji Enter will copy.

### Emoji search with a focused result and keyboard navigation

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Emoji search with a focused result and keyboard navigation — rounded corners, Inter](./images/645-emoji-picker-rounded.webp)](./images/645-emoji-picker-rounded.webp) | [![Emoji search with a focused result and keyboard navigation — square corners, FiraCode Nerd Font](./images/645-emoji-picker-square.webp)](./images/645-emoji-picker-square.webp) |

## Walkthrough and verification

Type `cat`, move right, change rows and clear the filter. Verify the category, selection and committed value stay consistent. Check a zero-result query and Escape before closing this verification task.

Start with the offline scene in a built checkout, then exercise the state described above:

```sh
target/debug/kylver-shell-harness --scene modal-emojis --fixture rich --size 1440x900 --settle --snap ./ui-645.png
```

Offline fixtures. Check the relevant narrow layout, keyboard focus and text scaling.

<details>
<summary>Review captures (1)</summary>

**Emoji grid filtered to cat**

![Emoji grid filtered to cat](./images/review/645-emoji-picker.webp)

</details>

[Source at review time](https://github.com/wmfeht/kylver-de/tree/fa68d5b9678caffd6a813f913c136cb96f9593c2/extensions/kylver.emojis) · [Kylver verification guide](../../architecture/computer-use.md)
