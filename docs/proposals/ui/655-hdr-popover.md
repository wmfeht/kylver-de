# HDR popover: dismiss the Save for App submenu before closing the parent

[Issue #655 and acceptance criteria](https://github.com/wmfeht/kylver-de/issues/655) · [All UI proposals](./README.md) · [Menus and dialogs](https://github.com/wmfeht/kylver-de/blob/1cf15dd0c725bb6f28bd2e0cbf142493492ece7f/docs/ui-style-guide/README.md#menus-and-dialogs)

In the Mod+H state handler, Escape closes the popover even when the Save for App submenu is open. The walkthrough reviewed source, not live HDR hardware.

## Design comparison

The submenu separates app and window targets by monitor scope. Esc returns to Save without applying a profile; another Esc closes HDR Controls.

### HDR Save submenu with an Escape hint for returning to Save

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![HDR Save submenu with an Escape hint for returning to Save — rounded corners, Inter](./images/655-hdr-popover-rounded.webp)](./images/655-hdr-popover-rounded.webp) | [![HDR Save submenu with an Escape hint for returning to Save — square corners, FiraCode Nerd Font](./images/655-hdr-popover-square.webp)](./images/655-hdr-popover-square.webp) |

## Walkthrough and verification

Use the synthetic Save menu state to check two Escape presses: the first returns to Save, the second dismisses the parent. Compare keyboard and pointer entry. The review capture illustrates the open state; verify dismissal separately with a fake dispatcher.

Offline synthetic render using Kylver’s own views. No live lock, credentials, authorization, display change or sharing request.

<details>
<summary>Review captures (1)</summary>

**Synthetic HDR popover with the Save menu open**

![Synthetic HDR popover with the Save menu open](./images/review/655-hdr-popover.webp)

</details>

[Source at review time](https://github.com/wmfeht/kylver-de/blob/fa68d5b9678caffd6a813f913c136cb96f9593c2/crates/kylver-shell-ui/src/hdr_popover/state.rs) · [Kylver verification guide](../../architecture/computer-use.md)
