# Windows & Workspaces: open the current layout in Extensions

[Original issue #620](https://github.com/wmfeht/kylver-de/issues/620) · [All UI proposals](./README.md) · [Settings](https://github.com/wmfeht/kylver-de/blob/1cf15dd0c725bb6f28bd2e0cbf142493492ece7f/docs/ui-style-guide/README.md#settings)

Show the current window layout as a read-only preview. Keep workspace count, monitor linking and window spacing here. The link to Extensions follows the layout shown in the preview, as discussed in [#408](https://github.com/wmfeht/kylver-de/issues/408).

## Design comparison

Open in Extensions goes directly to the expanded Master Stack panel. The preview has no workspace selector or layout assignment control.

### Current layout preview with a direct link to Extensions

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Current layout preview with a direct link to Extensions — rounded corners, Inter](./images/620-workspaces-rounded.webp)](./images/620-workspaces-rounded.webp) | [![Current layout preview with a direct link to Extensions — square corners, FiraCode Nerd Font](./images/620-workspaces-square.webp)](./images/620-workspaces-square.webp) |

## Walkthrough and verification

With Master Stack active, follow Open in Extensions to its [layout panel](./622-extensions.md). Return and check that focus lands on the same link. Repeat after switching layouts outside Settings. Opening the panel should leave the current arrangement and enabled layouts unchanged.

Settings walkthrough with disposable data. Verify at 1440×900 and below the 880 px compact breakpoint.

<details>
<summary>Review captures (1)</summary>

**Workspace count, layout and Extensions link**

![Workspace count, layout and Extensions link](./images/review/620-workspaces.webp)

</details>

[Source at review time](https://github.com/wmfeht/kylver-de/blob/fa68d5b9678caffd6a813f913c136cb96f9593c2/crates/kylver-settings/src/pages/windows.rs) · [Kylver verification guide](../../architecture/computer-use.md)
