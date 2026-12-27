# Power: show the idle sequence in execution order

[Issue #628 and acceptance criteria](https://github.com/wmfeht/kylver-de/issues/628) · [All UI proposals](./README.md) · [Information density](https://github.com/wmfeht/kylver-de/blob/1cf15dd0c725bb6f28bd2e0cbf142493492ece7f/docs/ui-style-guide/README.md#information-density)

Use **Power** for the Settings page, sidebar entry and [bar widget](./634-power-panel.md). Keep lock screen appearance and permitted keys grouped below the idle actions. Make the sequence of idle actions and their timings easy to compare.

## Design comparison

The delays count from the last input. Display power-off and locking share the five-minute mark. The disabled Auto-suspend row still shows the saved 15-minute delay.

### Idle actions ordered by time since the last input

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Idle actions ordered by time since the last input — rounded corners, Inter](./images/628-power-lock-rounded.webp)](./images/628-power-lock-rounded.webp) | [![Idle actions ordered by time since the last input — square corners, FiraCode Nerd Font](./images/628-power-lock-square.webp)](./images/628-power-lock-square.webp) |

## Walkthrough and verification

Compare display power-off, lock and suspend with an idle stage disabled. Ensure the reader can tell whether each delay is absolute or relative. Keep the idle sequence together and the lock appearance and permitted controls in their own groups.

Settings walkthrough with disposable data. Verify at 1440×900 and below the 880 px compact breakpoint.

<details>
<summary>Review captures (1)</summary>

**Idle sequence, lock appearance and allowed actions**

![Idle sequence, lock appearance and allowed actions](./images/review/628-power-lock.webp)

</details>

[Source at review time](https://github.com/wmfeht/kylver-de/blob/fa68d5b9678caffd6a813f913c136cb96f9593c2/crates/kylver-settings/src/pages/power_lock.rs) · [Kylver verification guide](../../architecture/computer-use.md)
