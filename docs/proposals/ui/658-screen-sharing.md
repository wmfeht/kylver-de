# Screen sharing portal: separate long requester names from the requested action

[Issue #658 and acceptance criteria](https://github.com/wmfeht/kylver-de/issues/658) · [All UI proposals](./README.md) · [Visual anti-patterns](https://github.com/wmfeht/kylver-de/blob/1cf15dd0c725bb6f28bd2e0cbf142493492ece7f/docs/ui-style-guide/README.md#visual-anti-patterns)

The portal picker combines requester and permission description in one ellipsized heading. A long app ID can obscure the purpose of the dialog. This was identified in source review.

## Design comparison

“Share your screen” stays above the full requester ID. A check marks the chosen monitor, and the footer repeats “Entire screen: Desktop” beside Cancel and Share.

### Sharing picker with the full requester ID separate from the action

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Sharing picker with the full requester ID separate from the action — rounded corners, Inter](./images/658-screen-sharing-rounded.webp)](./images/658-screen-sharing-rounded.webp) | [![Sharing picker with the full requester ID separate from the action — square corners, FiraCode Nerd Font](./images/658-screen-sharing-square.webp)](./images/658-screen-sharing-square.webp) |

## Walkthrough and verification

Use the simulated `org.example.VideoConference.ExtendedDesktopSharingPreview` requester. In the original, it pushes the action out of the heading. Recheck both tabs, larger text and a wrapped ID. No screen was shared.

Offline synthetic render using Kylver’s own views. No live lock, credentials, authorization, display change or sharing request.

<details>
<summary>Review captures (1)</summary>

**Synthetic sharing request with a long application ID**

![Synthetic sharing request with a long application ID](./images/review/658-screen-sharing.webp)

</details>

[Source at review time](https://github.com/wmfeht/kylver-de/blob/fa68d5b9678caffd6a813f913c136cb96f9593c2/extensions/kylver.portal-picker/init.luau) · [Kylver verification guide](../../architecture/computer-use.md)
