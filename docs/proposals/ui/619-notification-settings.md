# Notifications settings: clarify test delivery, history limits and muted apps

[Issue #619 and acceptance criteria](https://github.com/wmfeht/kylver-de/issues/619) · [All UI proposals](./README.md) · [Horizontal and vertical alignment](https://github.com/wmfeht/kylver-de/blob/1cf15dd0c725bb6f28bd2e0cbf142493492ece7f/docs/ui-style-guide/README.md#horizontal-and-vertical-alignment)

The fixture distinguishes a queued test from one suppressed by Do Not Disturb. Preserve this feedback as the page is simplified. This covers the settings UI; upgrade persistence is tracked in [#611](https://github.com/wmfeht/kylver-de/issues/611).

## Design comparison

The test result explains why the notification appeared only in history. Muted apps lists Element with an explicit Unmute Element button. This is the only place to restore notifications for a muted app.

Mute Element in the [Notifications panel](./635-notification-panel.md). Its group disappears from the widget, while Element stays in Muted apps here. Unmute Element without changing Do Not Disturb.

### Do Not Disturb feedback and Unmute Element in Settings

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Do Not Disturb feedback and Unmute Element in Settings — rounded corners, Inter](./images/619-notification-settings-rounded.webp)](./images/619-notification-settings-rounded.webp) | [![Do Not Disturb feedback and Unmute Element in Settings — square corners, FiraCode Nerd Font](./images/619-notification-settings-square.webp)](./images/619-notification-settings-square.webp) |

## Walkthrough and verification

Start with Send Test Notification and DND on, then repeat with it off. Keep the preview independent of delivery. Compare the history limit while persistence is off and on; unmute the final app and check the empty state. The last review capture shows the corresponding shell panel ([#635](./635-notification-panel.md)).

Settings walkthrough with disposable data. Verify at 1440×900 and below the 880 px compact breakpoint.

<details>
<summary>Review captures (3)</summary>

**Timeouts, persistence and muted apps**

![Timeouts, persistence and muted apps](./images/review/619-notification-settings.webp)

**DND suppression feedback**

![DND suppression feedback](./images/review/619-notification-settings-dnd.webp)

**Compact notification header, filter and grouped cards**

![Compact notification header, filter and grouped cards](./images/review/635-notification-panel.webp)

</details>

[Source at review time](https://github.com/wmfeht/kylver-de/blob/fa68d5b9678caffd6a813f913c136cb96f9593c2/crates/kylver-settings/src/pages/notifications.rs) · [Kylver verification guide](../../architecture/computer-use.md)
