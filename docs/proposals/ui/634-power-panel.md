# Power panel: separate charge controls, usage history and session actions

[Issue #634 and acceptance criteria](https://github.com/wmfeht/kylver-de/issues/634) · [All UI proposals](./README.md) · [Information density](https://github.com/wmfeht/kylver-de/blob/1cf15dd0c725bb6f28bd2e0cbf142493492ece7f/docs/ui-style-guide/README.md#information-density)

Battery time, charge limits, history, power rate, profile and session commands share one panel. The review recommends making the current state and profile easier to find.

## Design comparison

Charge, remaining time and profile stay visible above the charging controls. History and power readings expand on demand. Session actions have their own footer.

### Power profile, charging limits and separate session controls

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Power profile, charging limits and separate session controls — rounded corners, Inter](./images/634-power-panel-rounded.webp)](./images/634-power-panel-rounded.webp) | [![Power profile, charging limits and separate session controls — square corners, FiraCode Nerd Font](./images/634-power-panel-square.webp)](./images/634-power-panel-square.webp) |

## Walkthrough and verification

The current panel stacks readings and a chart above charging, profile and session controls. Try a disclosure for the graph and power rate. Compare the same panel with no battery. Verify session-action visibility without invoking any session command.

Start with the offline scene in a built checkout, then exercise the state described above:

```sh
target/debug/kylver-shell-harness --scene panel-power --fixture rich --size 1440x900 --settle --snap ./ui-634.png
```

Offline fixtures. Check the relevant narrow layout, keyboard focus and text scaling.

<details>
<summary>Review captures (1)</summary>

**Battery history, charging limits and session commands**

![Battery history, charging limits and session commands](./images/review/634-power-panel.webp)

</details>

[Source at review time](https://github.com/wmfeht/kylver-de/tree/fa68d5b9678caffd6a813f913c136cb96f9593c2/extensions/kylver.power) · [Kylver verification guide](../../architecture/computer-use.md)
