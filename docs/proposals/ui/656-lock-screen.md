# Lock screen: verify Caps Lock and layout cues with constrained space

[Issue #656 and acceptance criteria](https://github.com/wmfeht/kylver-de/issues/656) · [All UI proposals](./README.md) · [Color and contrast](https://github.com/wmfeht/kylver-de/blob/1cf15dd0c725bb6f28bd2e0cbf142493492ece7f/docs/ui-style-guide/README.md#color-and-contrast)

The lock screen already has a keyboard layout badge and Caps Lock warning. Use it as the reference for other credential prompts. The isolated scenario covered blocking behavior, not visual verification of a live lock.

## Design comparison

The US layout and Caps Lock warning stay together above the password field. The error wraps below the field without displacing either cue.

### Lock screen with keyboard layout, Caps Lock and error feedback

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Lock screen with keyboard layout, Caps Lock and error feedback — rounded corners, Inter](./images/656-lock-screen-rounded.webp)](./images/656-lock-screen-rounded.webp) | [![Lock screen with keyboard layout, Caps Lock and error feedback — square corners, FiraCode Nerd Font](./images/656-lock-screen-square.webp)](./images/656-lock-screen-square.webp) |

## Walkthrough and verification

The offline view uses a sample identity and no password. Exercise the Caps Lock and layout cues together with an error message. Compare the primary and secondary outputs and use the observed states as references for [#657](./657-authorization.md).

Offline synthetic render using Kylver’s own views. No live lock, credentials, authorization, display change or sharing request.

<details>
<summary>Review captures (1)</summary>

**Offline lock view with Caps Lock and US layout**

![Offline lock view with Caps Lock and US layout](./images/review/656-lock-screen.webp)

</details>

[Source at review time](https://github.com/wmfeht/kylver-de/blob/fa68d5b9678caffd6a813f913c136cb96f9593c2/crates/kylver-shell-ui/src/lock_screen.rs) · [Kylver verification guide](../../architecture/computer-use.md)
