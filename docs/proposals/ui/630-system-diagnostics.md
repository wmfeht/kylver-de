# System & Diagnostics: show the preferred editor fallback without clipping

[Issue #630 and acceptance criteria](https://github.com/wmfeht/kylver-de/issues/630) · [All UI proposals](./README.md) · [Horizontal and vertical alignment](https://github.com/wmfeht/kylver-de/blob/1cf15dd0c725bb6f28bd2e0cbf142493492ece7f/docs/ui-style-guide/README.md#horizontal-and-vertical-alignment)

At 1440×900 the 230 px preferred-editor field truncates the placeholder containing `xdg-open`. Users need to know what leaving it empty does.

## Design comparison

With the command field empty, the detected editor stays visible above it. Help below the field explains the fallback order: `$VISUAL`, `$EDITOR`, then `xdg-open`.

### Persistent preferred-editor fallback beneath the command field

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Persistent preferred-editor fallback beneath the command field — rounded corners, Inter](./images/630-system-diagnostics-rounded.webp)](./images/630-system-diagnostics-rounded.webp) | [![Persistent preferred-editor fallback beneath the command field — square corners, FiraCode Nerd Font](./images/630-system-diagnostics-square.webp)](./images/630-system-diagnostics-square.webp) |

## Walkthrough and verification

Check the original clipped placeholder against the proposed help text. Verify a long custom command, an empty field and increased text size.

Settings walkthrough with disposable data. Verify at 1440×900 and below the 880 px compact breakpoint.

<details>
<summary>Review captures (1)</summary>

**Clipped preferred editor fallback**

![Clipped preferred editor fallback](./images/review/630-system-diagnostics.webp)

</details>

[Source at review time](https://github.com/wmfeht/kylver-de/blob/fa68d5b9678caffd6a813f913c136cb96f9593c2/crates/kylver-settings/src/pages/system.rs) · [Kylver verification guide](../../architecture/computer-use.md)
