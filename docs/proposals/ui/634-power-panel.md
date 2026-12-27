# Power panel: show battery status, charging controls and power profiles

[Original issue #634](https://github.com/wmfeht/kylver-de/issues/634) · [All UI proposals](./README.md) · [Information density](https://github.com/wmfeht/kylver-de/blob/1cf15dd0c725bb6f28bd2e0cbf142493492ece7f/docs/ui-style-guide/README.md#information-density)

The session buttons duplicate the [launcher’s system actions](./609-launcher-footer.md). Remove the entire Session section and use **Power** for both the widget and its [Settings page](./628-power-lock.md).

## Design comparison

The Power panel ends after the charging controls. Expand History & power readings for the graph and power rate. Lock, Suspend, Log Out, Reboot and Shut Down stay in the launcher.

### Power profile, charge limit and one-time top-up

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Power profile, charge limit and one-time top-up — rounded corners, Inter](./images/634-power-panel-rounded.webp)](./images/634-power-panel-rounded.webp) | [![Power profile, charge limit and one-time top-up — square corners, FiraCode Nerd Font](./images/634-power-panel-square.webp)](./images/634-power-panel-square.webp) |

## Walkthrough and verification

Expand and collapse history. Compare battery and AC power, then try a desktop with no battery. Confirm that the panel has no session buttons or hidden tab stops and that all five actions remain available in the launcher.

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
