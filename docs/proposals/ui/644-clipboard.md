# Clipboard picker: check filtered selection and return to history

[Issue #644 and acceptance criteria](https://github.com/wmfeht/kylver-de/issues/644) · [All UI proposals](./README.md) · [Information density](https://github.com/wmfeht/kylver-de/blob/1cf15dd0c725bb6f28bd2e0cbf142493492ece7f/docs/ui-style-guide/README.md#information-density)

The offline walkthrough exercised filtering and restoring ten fixture entries. Preserve that behavior when reducing picker chrome. No live clipboard content is needed.

## Design comparison

Click anywhere on a result in the left column to close the picker and immediately paste that entry into the previously focused app. Arrow keys preview entries; Enter pastes the selection. Copy in the preview only updates the clipboard.

### One-click paste from the results list and a separate Copy action in the preview

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![One-click paste from the results list and a separate Copy action in the preview — rounded corners, Inter](./images/644-clipboard-rounded.webp)](./images/644-clipboard-rounded.webp) | [![One-click paste from the results list and a separate Copy action in the preview — square corners, FiraCode Nerd Font](./images/644-clipboard-square.webp)](./images/644-clipboard-square.webp) |

## Walkthrough and verification

Filter the list, highlight one entry, then click a different row. The receiving field should get the clicked entry exactly once, without a second click or a manual paste. If the original target has disappeared, cancel the paste. Check that Copy, Pin, Remove and clearing the query never paste. Use synthetic entries and a mock receiving field.

Start with the offline scene in a built checkout, then exercise the state described above:

```sh
target/debug/kylver-shell-harness --scene modal-clipboard --fixture rich --size 1440x900 --settle --snap ./ui-644.png
```

Offline fixtures. Check the relevant narrow layout, keyboard focus and text scaling.

<details>
<summary>Review captures (1)</summary>

**Filtered clipboard with a selected preview**

![Filtered clipboard with a selected preview](./images/review/644-clipboard.webp)

</details>

[Source at review time](https://github.com/wmfeht/kylver-de/tree/fa68d5b9678caffd6a813f913c136cb96f9593c2/extensions/kylver.clipboard) · [Kylver verification guide](../../architecture/computer-use.md)
