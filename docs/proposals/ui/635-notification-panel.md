# Notifications panel: keep the title, DND and Clear readable at 320 px

[Issue #635 and acceptance criteria](https://github.com/wmfeht/kylver-de/issues/635) · [All UI proposals](./README.md) · [Information density](https://github.com/wmfeht/kylver-de/blob/1cf15dd0c725bb6f28bd2e0cbf142493492ece7f/docs/ui-style-guide/README.md#information-density)

The compact header clips Notifications beside Clear and DND. In the fixture the daemon ownership warning competes with the filter and grouping controls.

## Design comparison

The widget shows only notifications from unmuted apps. Muting Element removes the entire group from All, Unread and Grouped, and its notifications no longer count toward the unread total.

Keep Mute on visible groups. After muting, move focus to the next visible group or the history controls. Hide the muted group without deleting its history. Only [Settings → Notifications → Muted apps](./619-notification-settings.md) lists muted apps and offers Unmute. Turning off Do Not Disturb does not unmute apps.

### Notification history after muting Element

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Notification history after muting Element — rounded corners, Inter](./images/635-notification-panel-rounded.webp)](./images/635-notification-panel-rounded.webp) | [![Notification history after muting Element — square corners, FiraCode Nerd Font](./images/635-notification-panel-square.webp)](./images/635-notification-panel-square.webp) |

## Walkthrough and verification

Mute the last visible group and show the empty state. Check the unread count and the bar indicator. Keep Clear with the notifications it affects, preserve unread and grouped filters and make any daemon ownership warning actionable. The warning in the image is an offline fixture state. Toast target sizes are covered by [#649](./649-notification-toasts.md).

Start with the offline scene in a built checkout, then exercise the state described above:

```sh
target/debug/kylver-shell-harness --scene panel-notifications --fixture stress --size 320x540 --settle --snap ./ui-635.png
```

Offline fixtures. Check the relevant narrow layout, keyboard focus and text scaling.

<details>
<summary>Review captures (1)</summary>

**Compact notification header, filter and grouped cards**

![Compact notification header, filter and grouped cards](./images/review/635-notification-panel.webp)

</details>

[Source at review time](https://github.com/wmfeht/kylver-de/tree/fa68d5b9678caffd6a813f913c136cb96f9593c2/extensions/kylver.notifications) · [Kylver verification guide](../../architecture/computer-use.md)
