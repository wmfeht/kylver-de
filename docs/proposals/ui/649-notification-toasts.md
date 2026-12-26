# Notification toasts: enlarge Dismiss and Mark Read hit areas

[Issue #649 and acceptance criteria](https://github.com/wmfeht/kylver-de/issues/649) · [All UI proposals](./README.md) · [Horizontal and vertical alignment](https://github.com/wmfeht/kylver-de/blob/1cf15dd0c725bb6f28bd2e0cbf142493492ece7f/docs/ui-style-guide/README.md#horizontal-and-vertical-alignment)

In the fixture, Dismiss measured 22×22 logical pixels and Mark Read measured about 76×22. Small targets are harder to acquire in a changing stack.

## Design comparison

Each toast reserves a 32 × 32 px Dismiss target at the upper right. Mark Read sits below the message. Both use 16 px icons.

### Notification stack with separate dismissal and Mark Read targets

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Notification stack with separate dismissal and Mark Read targets — rounded corners, Inter](./images/649-notification-toasts-rounded.webp)](./images/649-notification-toasts-rounded.webp) | [![Notification stack with separate dismissal and Mark Read targets — square corners, FiraCode Nerd Font](./images/649-notification-toasts-square.webp)](./images/649-notification-toasts-square.webp) |

## Walkthrough and verification

In the original fixture, Dismiss measured 22 × 22 and Mark Read about 76 × 22 logical px. Test the padded edges. Hold the pointer over Dismiss as a new toast arrives and confirm the same notification stays under it.

Start with the offline scene in a built checkout, then exercise the state described above:

```sh
target/debug/kylver-shell-harness --scene toasts --fixture rich --size 1440x900 --settle --snap ./ui-649.png
```

Offline fixtures. Check the relevant narrow layout, keyboard focus and text scaling.

<details>
<summary>Review captures (1)</summary>

**Toast stack with dismissal and Mark Read actions**

![Toast stack with dismissal and Mark Read actions](./images/review/649-notification-toasts.webp)

</details>

[Source at review time](https://github.com/wmfeht/kylver-de/blob/fa68d5b9678caffd6a813f913c136cb96f9593c2/crates/kylver-shell-ui/src/notifications_overlay/card.rs) · [Kylver verification guide](../../architecture/computer-use.md)
