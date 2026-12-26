# Bar settings: edit the selected widget with one set of actions

[Issue #616 and acceptance criteria](https://github.com/wmfeht/kylver-de/issues/616) · [All UI proposals](./README.md) · [Information density](https://github.com/wmfeht/kylver-de/blob/1cf15dd0c725bb6f28bd2e0cbf142493492ece7f/docs/ui-style-guide/README.md#information-density)

The default Right zone repeats Move, up, down, settings and remove for each of ten widgets. The isolated Settings app shows two reset scopes nearby. The study moves actions to a selected-widget editor.

## Design comparison

Selecting Media opens one editor beside the ordered list. Add widget stays above the list even for an empty zone. Reset applies only to the widget layout.

### Widget layout with one editor for the selected item

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Widget layout with one editor for the selected item — rounded corners, Inter](./images/616-bar-widgets-rounded.webp)](./images/616-bar-widgets-rounded.webp) | [![Widget layout with one editor for the selected item — square corners, FiraCode Nerd Font](./images/616-bar-widgets-square.webp)](./images/616-bar-widgets-square.webp) |

### Status bar with More Bar Items at 640 px

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Status bar with More Bar Items at 640 px — rounded corners, Inter](./images/631-bar-overflow-rounded.webp)](./images/631-bar-overflow-rounded.webp) | [![Status bar with More Bar Items at 640 px — square corners, FiraCode Nerd Font](./images/631-bar-overflow-square.webp)](./images/631-bar-overflow-square.webp) |

## Walkthrough and verification

Use the middle list for grips, names and order. Put the extension ID and actions in one editor to the right, or directly under the selected item on compact screens. Move Media out of Right and back, then remove it. Announce the new position and keep a path to add it back. The preview should reflect real overflow ([#631](./631-status-bar.md)); keep Reset All Bar Settings on the parent page.

Settings walkthrough with disposable data. Verify at 1440×900 and below the 880 px compact breakpoint.

<details>
<summary>Review captures (1)</summary>

**Current widget list**

![Current widget list](./images/review/616-widget-list.webp)

</details>

[Source at review time](https://github.com/wmfeht/kylver-de/blob/fa68d5b9678caffd6a813f913c136cb96f9593c2/crates/kylver-settings/src/pages/bar/zones/widget.rs) · [Kylver verification guide](../../architecture/computer-use.md)
