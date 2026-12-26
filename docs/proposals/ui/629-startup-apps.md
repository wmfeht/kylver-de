# Startup Apps: remove the double plus and distinguish ways to add an app

[Issue #629 and acceptance criteria](https://github.com/wmfeht/kylver-de/issues/629) · [All UI proposals](./README.md)

The add action shows both an icon and a literal plus. The installed-app picker and command entry should be easy to distinguish in the same form.

## Design comparison

### Installed app and manual command options with a single Add icon

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Installed app and manual command options with a single Add icon — rounded corners, Inter](./images/629-startup-apps-rounded.webp)](./images/629-startup-apps-rounded.webp) | [![Installed app and manual command options with a single Add icon — square corners, FiraCode Nerd Font](./images/629-startup-apps-square.webp)](./images/629-startup-apps-square.webp) |

## Walkthrough and verification

The crop shows a plus icon and the literal “+ Add Startup App”. Retain one visible glyph and use a plain action label. Verify both the installed app picker and manual command entry at narrow widths before checking cancel and delete.

Settings walkthrough with disposable data. Verify at 1440×900 and below the 880 px compact breakpoint.

<details>
<summary>Review captures (1)</summary>

**Duplicate plus glyph on Add Startup App**

![Duplicate plus glyph on Add Startup App](./images/review/629-startup-apps.webp)

</details>

[Source at review time](https://github.com/wmfeht/kylver-de/blob/fa68d5b9678caffd6a813f913c136cb96f9593c2/crates/kylver-settings/src/pages/startup.rs) · [Kylver verification guide](../../architecture/computer-use.md)
