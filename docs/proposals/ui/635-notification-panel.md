# Notifications panel: keep the title, DND and Clear readable at 320 px

[Issue #635 and acceptance criteria](https://github.com/wmfeht/kylver-de/issues/635) · [All UI proposals](./README.md) · [Information density](https://github.com/wmfeht/kylver-de/blob/1cf15dd0c725bb6f28bd2e0cbf142493492ece7f/docs/ui-style-guide/README.md#information-density)

The compact header clips Notifications beside Clear and DND. In the fixture the daemon ownership warning competes with the filter and grouping controls.

## Design comparison

Clear moves beside History so the full title and Do Not Disturb control fit at 320 px. Each group shows how many items Dismiss affects.

### Notification history with independent DND and Clear controls

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Notification history with independent DND and Clear controls — rounded corners, Inter](./images/635-notification-panel-rounded.webp)](./images/635-notification-panel-rounded.webp) | [![Notification history with independent DND and Clear controls — square corners, FiraCode Nerd Font](./images/635-notification-panel-square.webp)](./images/635-notification-panel-square.webp) |

## Walkthrough and verification

The compact title competes with Clear and DND. Keep Clear with the notifications it affects, preserve unread and grouped filters and make any daemon ownership warning actionable. The warning in the image is an offline fixture state. Toast target sizes are covered by [#649](./649-notification-toasts.md).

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
