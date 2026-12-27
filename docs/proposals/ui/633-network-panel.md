# Network panel: keep connection speed and packet loss visible

[Issue #633 and acceptance criteria](https://github.com/wmfeht/kylver-de/issues/633) · [All UI proposals](./README.md) · [Information density](https://github.com/wmfeht/kylver-de/blob/1cf15dd0c725bb6f28bd2e0cbf142493492ece7f/docs/ui-style-guide/README.md#information-density)

The rich panel shows throughput, transfer totals, IP, gateway, VPNs, bands and networks together. This makes it difficult to find a connection quickly.

## Design comparison

Each active connection shows its own download speed, upload speed and packet loss. Open a connection for transfer totals, IP address and gateway. The Wi-Fi switch controls only the wireless radio.

### Wi-Fi with a second network’s password prompt

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Active connection with download speed, upload speed and packet loss — rounded corners, Inter](./images/633-network-panel-rounded.webp)](./images/633-network-panel-rounded.webp) | [![Active connection with download speed, upload speed and packet loss — square corners, FiraCode Nerd Font](./images/633-network-panel-square.webp)](./images/633-network-panel-square.webp) |

### Ethernet with Wi-Fi off

The 1 Gbps link speed sits beside the interface name. The row below shows actual download and upload rates and packet loss.

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Ethernet with Wi-Fi off — rounded corners, Inter](./images/633-network-ethernet-rounded.webp)](./images/633-network-ethernet-rounded.webp) | [![Ethernet with Wi-Fi off — square corners, FiraCode Nerd Font](./images/633-network-ethernet-square.webp)](./images/633-network-ethernet-square.webp) |

### Ethernet and Wi-Fi connected together

Ethernet carries the default route in this example. Studio-5G remains connected. Each link has its own readings, and the VPN row counts the two active tunnels separately.

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Ethernet and Wi-Fi connected together — rounded corners, Inter](./images/633-network-multiple-rounded.webp)](./images/633-network-multiple-rounded.webp) | [![Ethernet and Wi-Fi connected together — square corners, FiraCode Nerd Font](./images/633-network-multiple-square.webp)](./images/633-network-multiple-square.webp) |

## Walkthrough and verification

Switch the default route, unplug Ethernet and turn Wi-Fi off and back on. Keep each reading with its interface and remove the old default marker when the route changes. Show an em dash for unavailable data so missing packet loss measurements cannot be mistaken for 0%. At 320 px, expand a secured network and cancel without entering a real passphrase. Check the related action names in [#626](./626-network-settings.md).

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
