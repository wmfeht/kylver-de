# Launcher settings: explain automatic inset and preserve pin order in compact views

[Issue #618 and acceptance criteria](https://github.com/wmfeht/kylver-de/issues/618) · [All UI proposals](./README.md) · [Information density](https://github.com/wmfeht/kylver-de/blob/1cf15dd0c725bb6f28bd2e0cbf142493492ece7f/docs/ui-style-guide/README.md#information-density)

The walkthrough exercised automatic and manual inset, pin reordering and empty pins. This is a usability and regression check. Keep the entry point for restoring hidden items in [#610](https://github.com/wmfeht/kylver-de/issues/610) separate.

## Design comparison

The saved 36 px inset is editable when automatic sizing is off. Pinned apps keep their shortcut numbers and reorder controls during filtering.

### Manual bar inset and pinned shortcuts in their original order

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Manual bar inset and pinned shortcuts in their original order — rounded corners, Inter](./images/618-launcher-settings-rounded.webp)](./images/618-launcher-settings-rounded.webp) | [![Manual bar inset and pinned shortcuts in their original order — square corners, FiraCode Nerd Font](./images/618-launcher-settings-square.webp)](./images/618-launcher-settings-square.webp) |

## Walkthrough and verification

Use the manual inset screenshot as the editable state. Turn automatic sizing back on, search for the custom inset and follow the result to its parent control. In the same page, filter pins, move one, clear the filter and remove the final pin. Check shortcut numbers against the unfiltered positions.

Settings walkthrough with disposable data. Verify at 1440×900 and below the 880 px compact breakpoint.

<details>
<summary>Review captures (1)</summary>

**Manual top inset and pinned app order**

![Manual top inset and pinned app order](./images/review/618-launcher-settings.webp)

</details>

[Source at review time](https://github.com/wmfeht/kylver-de/blob/fa68d5b9678caffd6a813f913c136cb96f9593c2/crates/kylver-settings/src/pages/launcher.rs) · [Kylver verification guide](../../architecture/computer-use.md)
