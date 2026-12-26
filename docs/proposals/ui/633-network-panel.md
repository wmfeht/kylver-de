# Network panel: prioritize the active connection over transfer statistics

[Issue #633 and acceptance criteria](https://github.com/wmfeht/kylver-de/issues/633) · [All UI proposals](./README.md) · [Information density](https://github.com/wmfeht/kylver-de/blob/1cf15dd0c725bb6f28bd2e0cbf142493492ece7f/docs/ui-style-guide/README.md#information-density)

The rich panel shows throughput, transfer totals, IP, gateway, VPNs, bands and networks together. This makes it difficult to find a connection quickly.

## Design comparison

The Wi-Fi switch, connected network and VPN count stay above the list. The expanded password form names NeighborMesh; Cancel and Connect remain visible together.

### Connected network and a separate passphrase prompt

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Connected network and a separate passphrase prompt — rounded corners, Inter](./images/633-network-panel-rounded.webp)](./images/633-network-panel-rounded.webp) | [![Connected network and a separate passphrase prompt — square corners, FiraCode Nerd Font](./images/633-network-panel-square.webp)](./images/633-network-panel-square.webp) |

## Walkthrough and verification

Keep the connected network, radio control and VPN state at the top. Transfer totals, IP and gateway are good candidates for details. At 320 px, expand a secured network and cancel without entering a real passphrase. Check the related action names in [#626](./626-network-settings.md).

Start with the offline scene in a built checkout, then exercise the state described above:

```sh
target/debug/kylver-shell-harness --scene panel-network --fixture stress --size 320x540 --settle --snap ./ui-633.png
```

Offline fixtures. Check the relevant narrow layout, keyboard focus and text scaling.

<details>
<summary>Review captures (1)</summary>

**Network details competing with available space at 320 px**

![Network details competing with available space at 320 px](./images/review/633-network-panel.webp)

</details>

[Source at review time](https://github.com/wmfeht/kylver-de/tree/fa68d5b9678caffd6a813f913c136cb96f9593c2/extensions/kylver.network) · [Kylver verification guide](../../architecture/computer-use.md)
