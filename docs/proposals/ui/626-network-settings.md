# Network settings: qualify Connect and Disconnect actions by target

[Issue #626 and acceptance criteria](https://github.com/wmfeht/kylver-de/issues/626) · [All UI proposals](./README.md) · [Settings](https://github.com/wmfeht/kylver-de/blob/1cf15dd0c725bb6f28bd2e0cbf142493492ece7f/docs/ui-style-guide/README.md#settings)

With the secured Wi-Fi passphrase form open the offline control tree had three controls named Connect. Disconnect is similarly ambiguous across interfaces and VPNs.

## Design comparison

Each network action names its target. The passphrase form for Studio-Guest keeps Join Studio-Guest disabled while the field is empty.

### Wi-Fi and VPN actions labeled with their targets

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Wi-Fi and VPN actions labeled with their targets — rounded corners, Inter](./images/626-network-settings-rounded.webp)](./images/626-network-settings-rounded.webp) | [![Wi-Fi and VPN actions labeled with their targets — square corners, FiraCode Nerd Font](./images/626-network-settings-square.webp)](./images/626-network-settings-square.webp) |

## Walkthrough and verification

Inspect the control names before and after opening a secured Wi-Fi row. Distinguish connecting to an SSID from submitting its form and connecting to a VPN. Use an empty password field, cancel, and verify where focus lands. The panel counterpart is [#633](./633-network-panel.md).

Settings walkthrough with disposable data. Verify at 1440×900 and below the 880 px compact breakpoint.

<details>
<summary>Review captures (1)</summary>

**Wi-Fi connection form with multiple connection actions**

![Wi-Fi connection form with multiple connection actions](./images/review/626-network-settings.webp)

</details>

[Source at review time](https://github.com/wmfeht/kylver-de/blob/fa68d5b9678caffd6a813f913c136cb96f9593c2/crates/kylver-settings/src/pages/network.rs) · [Kylver verification guide](../../architecture/computer-use.md)
