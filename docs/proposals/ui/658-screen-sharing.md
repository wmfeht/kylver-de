# Screen sharing portal: separate long requester names from the requested action

[Issue #658 and acceptance criteria](https://github.com/wmfeht/kylver-de/issues/658) · [All UI proposals](./README.md)

The portal picker combines requester and permission description in one ellipsized heading. A long app ID can obscure the purpose of the dialog. This was identified in source review.

## Design comparison

### Sharing picker with the full requester ID separate from the action

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Sharing picker with the full requester ID separate from the action — rounded corners, Inter](./images/658-screen-sharing-rounded.webp)](./images/658-screen-sharing-rounded.webp) | [![Sharing picker with the full requester ID separate from the action — square corners, FiraCode Nerd Font](./images/658-screen-sharing-square.webp)](./images/658-screen-sharing-square.webp) |

## Walkthrough and verification

The simulated requester `org.example.VideoConference.ExtendedDesktopSharingPreview` pushes “wants to share your screen” out of the main heading. A smaller selection hint remains. Give the action a stable heading and let the full requester wrap separately. Recheck the grid and footer with both tabs, a long ID and increased text size. No screen was shared.

Offline synthetic render using Kylver’s own views. No live lock, credentials, authorization, display change or sharing request.

<details>
<summary>Review captures (1)</summary>

**Synthetic sharing request with a long application ID**

![Synthetic sharing request with a long application ID](./images/review/658-screen-sharing.webp)

</details>

[Source at review time](https://github.com/wmfeht/kylver-de/blob/fa68d5b9678caffd6a813f913c136cb96f9593c2/extensions/kylver.portal-picker/init.luau) · [Kylver verification guide](../../architecture/computer-use.md)
