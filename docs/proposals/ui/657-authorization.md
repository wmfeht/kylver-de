# Authorization dialogs: show Caps Lock and keyboard layout during password entry

[Issue #657 and acceptance criteria](https://github.com/wmfeht/kylver-de/issues/657) · [All UI proposals](./README.md) · [Menus and dialogs](https://github.com/wmfeht/kylver-de/blob/1cf15dd0c725bb6f28bd2e0cbf142493492ece7f/docs/ui-style-guide/README.md#menus-and-dialogs)

Source review of Polkit and encrypted-drive prompts found no equivalent to the lock screen’s layout and Caps Lock cues. Protected prompts were excluded from live inspection.

## Design comparison

The layout and Caps Lock warning share the Password row. A failed attempt leaves the error below the focused field and keeps the account selector and request details available.

### Authorization prompt with account, keyboard layout and Caps Lock

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Authorization prompt with account, keyboard layout and Caps Lock — rounded corners, Inter](./images/657-authorization-rounded.webp)](./images/657-authorization-rounded.webp) | [![Authorization prompt with account, keyboard layout and Caps Lock — square corners, FiraCode Nerd Font](./images/657-authorization-square.webp)](./images/657-authorization-square.webp) |

## Walkthrough and verification

Use a mock authorization request with multiple identities. Compare the layout and Caps Lock cues in the lock-screen reference ([#656](./656-lock-screen.md)) with the prompt. Verify identity switching, failure feedback and dismissal without authenticating or storing secrets.

Offline synthetic render using Kylver’s own views. No live lock, credentials, authorization, display change or sharing request.

<details>
<summary>Review captures (2)</summary>

**Synthetic authorization prompt with two fixture identities**

![Synthetic authorization prompt with two fixture identities](./images/review/657-authorization.webp)

**Offline lock view with Caps Lock and US layout**

![Offline lock view with Caps Lock and US layout](./images/review/656-lock-screen.webp)

</details>

[Source at review time](https://github.com/wmfeht/kylver-de/blob/fa68d5b9678caffd6a813f913c136cb96f9593c2/extensions/kylver.polkit/init.luau) · [Kylver verification guide](../../architecture/computer-use.md)
