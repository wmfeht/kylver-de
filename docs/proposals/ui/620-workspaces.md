# Windows & Workspaces: preserve context when opening layout settings

[Issue #620 and acceptance criteria](https://github.com/wmfeht/kylver-de/issues/620) · [All UI proposals](./README.md) · [Settings](https://github.com/wmfeht/kylver-de/blob/1cf15dd0c725bb6f28bd2e0cbf142493492ece7f/docs/ui-style-guide/README.md#settings)

The layout selector and Extensions drawer participate in one task. Verify the navigation path with multiple layouts and workspace counts. This is a review of the handoff described in [#408](https://github.com/wmfeht/kylver-de/issues/408).

## Design comparison

The preview follows the workspace and layout selectors. Open Extensions sits next to Master Stack and Workspace 1 so you can see which layout you’ll edit.

### Workspace layout and its matching extension controls

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Workspace layout and its matching extension controls — rounded corners, Inter](./images/620-workspaces-rounded.webp)](./images/620-workspaces-rounded.webp) | [![Workspace layout and its matching extension controls — square corners, FiraCode Nerd Font](./images/620-workspaces-square.webp)](./images/620-workspaces-square.webp) |

## Walkthrough and verification

Pick a layout and a workspace, follow the Extensions link, inspect its drawer and return. Check that the selection still describes the same workspace after the count changes. The matching layout activation controls are tracked in [#622](./622-extensions.md).

Settings walkthrough with disposable data. Verify at 1440×900 and below the 880 px compact breakpoint.

<details>
<summary>Review captures (1)</summary>

**Workspace count, layout and Extensions link**

![Workspace count, layout and Extensions link](./images/review/620-workspaces.webp)

</details>

[Source at review time](https://github.com/wmfeht/kylver-de/blob/fa68d5b9678caffd6a813f913c136cb96f9593c2/crates/kylver-settings/src/pages/windows.rs) · [Kylver verification guide](../../architecture/computer-use.md)
