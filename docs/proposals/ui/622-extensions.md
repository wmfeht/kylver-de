# Extensions: enable or disable window layouts

[Original issue #622](https://github.com/wmfeht/kylver-de/issues/622) · [All UI proposals](./README.md) · [Settings](https://github.com/wmfeht/kylver-de/blob/1cf15dd0c725bb6f28bd2e0cbf142493492ece7f/docs/ui-style-guide/README.md#settings)

Remove the workspace picker, the per-workspace assignment list and the “Use” buttons from Settings. Give each loaded layout one switch that controls its availability across the desktop.

## Design comparison

Scroll is disabled and stays in the list so it can be enabled again. Expand a layout independently of its switch. Master Stack shows its file actions, with room above them for future layout-specific options.

### Master Stack expanded and Scroll disabled

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Master Stack expanded and Scroll disabled — rounded corners, Inter](./images/622-extensions-rounded.webp)](./images/622-extensions-rounded.webp) | [![Master Stack expanded and Scroll disabled — square corners, FiraCode Nerd Font](./images/622-extensions-square.webp)](./images/622-extensions-square.webp) |

## Walkthrough and verification

Turn off Scroll, reload layouts and reopen Settings. Scroll should stay off and disappear from layout switching. Keep its files and saved options. A workspace already using Scroll should keep its arrangement until the user switches away.

Use the keyboard to expand Master Stack without changing its switch. Give each switch a stable name such as “Enable Scroll” and expose its on/off state. When a layout supplies options, show them inside its expanded panel above Layout files. Omit empty sections.

Settings walkthrough with disposable data. Verify at 1440×900 and below the 880 px compact breakpoint.

<details>
<summary>Review captures (1)</summary>

**Layout choices with repeated Use actions**

![Layout choices with repeated Use actions](./images/review/622-extensions.webp)

</details>

[Source at review time](https://github.com/wmfeht/kylver-de/blob/fa68d5b9678caffd6a813f913c136cb96f9593c2/crates/kylver-settings/src/pages/extensions/layouts.rs) · [Kylver verification guide](../../architecture/computer-use.md)
