# Network panel: keep connection speed and packet loss visible

[Issue #633 and acceptance criteria](https://github.com/wmfeht/kylver-de/issues/633) · [All UI proposals](./README.md) · [Information density](https://github.com/wmfeht/kylver-de/blob/1cf15dd0c725bb6f28bd2e0cbf142493492ece7f/docs/ui-style-guide/README.md#information-density)

The rich panel shows throughput, transfer totals, IP, gateway, VPNs, bands and networks together. This makes it difficult to find a connection quickly.

## Design comparison

Live download speed, upload speed and packet loss stay directly below the connected network, even while entering a password for another network. Select Studio-5G to see transfer totals, IP address and gateway.

### Active connection with download speed, upload speed and packet loss

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Active connection with download speed, upload speed and packet loss — rounded corners, Inter](./images/633-network-panel-rounded.webp)](./images/633-network-panel-rounded.webp) | [![Active connection with download speed, upload speed and packet loss — square corners, FiraCode Nerd Font](./images/633-network-panel-square.webp)](./images/633-network-panel-square.webp) |

## Walkthrough and verification

Keep all three readings visible as values change. Show an em dash for unavailable data so missing packet loss measurements cannot be mistaken for 0%. At 320 px, expand a secured network and cancel without entering a real passphrase. Check the related action names in [#626](./626-network-settings.md).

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
