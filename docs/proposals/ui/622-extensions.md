# Extensions: include the layout name in each Use action

[Issue #622 and acceptance criteria](https://github.com/wmfeht/kylver-de/issues/622) · [All UI proposals](./README.md) · [Settings](https://github.com/wmfeht/kylver-de/blob/1cf15dd0c725bb6f28bd2e0cbf142493492ece7f/docs/ui-style-guide/README.md#settings)

The accessibility tree exposes several buttons simply named Use. Users navigating by button cannot tell which layout each selects.

## Design comparison

Each Use button names its layout. With both drawers open, the focus ring marks “Use Master Stack” while a check and “Active on Workspace 1” identify Dwindle as the current layout.

### Named layout actions and the active workspace assignment

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Named layout actions and the active workspace assignment — rounded corners, Inter](./images/622-extensions-rounded.webp)](./images/622-extensions-rounded.webp) | [![Named layout actions and the active workspace assignment — square corners, FiraCode Nerd Font](./images/622-extensions-square.webp)](./images/622-extensions-square.webp) |

## Walkthrough and verification

Inspect the semantic tree as well as the rendered layout. Compare the activation controls for two different layouts, including the one assigned to the current workspace. Prefer names such as “Use Master Stack” and keep the current state available without requiring visual inspection.

Settings walkthrough with disposable data. Verify at 1440×900 and below the 880 px compact breakpoint.

<details>
<summary>Review captures (1)</summary>

**Layout choices with repeated Use actions**

![Layout choices with repeated Use actions](./images/review/622-extensions.webp)

</details>

[Source at review time](https://github.com/wmfeht/kylver-de/blob/fa68d5b9678caffd6a813f913c136cb96f9593c2/crates/kylver-settings/src/pages/extensions/layouts.rs) · [Kylver verification guide](../../architecture/computer-use.md)
