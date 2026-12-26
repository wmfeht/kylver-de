# Bluetooth settings: make device identity unambiguous during pairing and removal

[Issue #627 and acceptance criteria](https://github.com/wmfeht/kylver-de/issues/627) · [All UI proposals](./README.md) · [Settings](https://github.com/wmfeht/kylver-de/blob/1cf15dd0c725bb6f28bd2e0cbf142493492ece7f/docs/ui-style-guide/README.md#settings)

The walkthrough covered power, nearby and paired lists, scan and removal confirmation. Verify identity throughout these transitions with similar long device names.

## Design comparison

“Remove MX Master 3S?” keeps the device address visible and gives Cancel initial focus. The prompt explains that the mouse will need pairing again.

### Inline removal confirmation for the selected mouse

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Inline removal confirmation for the selected mouse — rounded corners, Inter](./images/627-bluetooth-settings-rounded.webp)](./images/627-bluetooth-settings-rounded.webp) | [![Inline removal confirmation for the selected mouse — square corners, FiraCode Nerd Font](./images/627-bluetooth-settings-square.webp)](./images/627-bluetooth-settings-square.webp) |

### Bluetooth panel with a wrapped device name at 320 px

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Bluetooth panel with a wrapped device name at 320 px — rounded corners, Inter](./images/639-bluetooth-panel-rounded.webp)](./images/639-bluetooth-panel-rounded.webp) | [![Bluetooth panel with a wrapped device name at 320 px — square corners, FiraCode Nerd Font](./images/639-bluetooth-panel-square.webp)](./images/639-bluetooth-panel-square.webp) |

## Walkthrough and verification

Select a paired device, start removal and cancel after the list changes. Preserve identity by device ID throughout. Compare the Settings confirmation with the compact panel ([#639](./639-bluetooth-panel.md)), which gives the complete device name its own line.

Settings walkthrough with disposable data. Verify at 1440×900 and below the 880 px compact breakpoint.

<details>
<summary>Review captures (1)</summary>

**Bluetooth devices with removal confirmation**

![Bluetooth devices with removal confirmation](./images/review/627-bluetooth-settings.webp)

</details>

[Source at review time](https://github.com/wmfeht/kylver-de/blob/fa68d5b9678caffd6a813f913c136cb96f9593c2/crates/kylver-settings/src/pages/bluetooth.rs) · [Kylver verification guide](../../architecture/computer-use.md)
