# Clipboard picker: check filtered selection and return to history

[Issue #644 and acceptance criteria](https://github.com/wmfeht/kylver-de/issues/644) · [All UI proposals](./README.md) · [Information density](https://github.com/wmfeht/kylver-de/blob/1cf15dd0c725bb6f28bd2e0cbf142493492ece7f/docs/ui-style-guide/README.md#information-density)

The offline walkthrough exercised filtering and restoring ten fixture entries. Preserve that behavior when reducing picker chrome. No live clipboard content is needed.

## Design comparison

The selected URL and its preview stay side by side. Esc clears the query. Clear history stays in the header, away from the selected item’s Copy and Remove actions.

### Filtered clipboard with matching selection, preview and copy action

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Filtered clipboard with matching selection, preview and copy action — rounded corners, Inter](./images/644-clipboard-rounded.webp)](./images/644-clipboard-rounded.webp) | [![Filtered clipboard with matching selection, preview and copy action — square corners, FiraCode Nerd Font](./images/644-clipboard-square.webp)](./images/644-clipboard-square.webp) |

## Walkthrough and verification

Search `http` in the clipboard fixture, move the selection, clear the query and return to the list. Confirm the preview and action refer to the same item. Use synthetic content and a mock clipboard for any activation.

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
