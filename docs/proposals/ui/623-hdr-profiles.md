# Displays & Color: keep HDR profile validation beside the required app ID

[Issue #623 and acceptance criteria](https://github.com/wmfeht/kylver-de/issues/623) · [All UI proposals](./README.md)

Under Per-window HDR profiles, open Add Window Profile and submit a blank form. The invalid profile is rejected, but the error appears above the display controls, outside the viewport. The add button also shows two plus signs.

## Design comparison

### HDR profile validation next to the required app ID

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![HDR profile validation next to the required app ID — rounded corners, Inter](./images/623-hdr-profiles-rounded.webp)](./images/623-hdr-profiles-rounded.webp) | [![HDR profile validation next to the required app ID — square corners, FiraCode Nerd Font](./images/623-hdr-profiles-square.webp)](./images/623-hdr-profiles-square.webp) |

## Walkthrough and verification

Compare the first two captures: the empty form remains low on the page while the error appears above the display controls. The mockup keeps ID, optional title, display label and output scope together. Repeat with a glob and a named output. Do not disturb display apply/keep/revert or its safety timer.

Settings walkthrough with disposable data. Verify at 1440×900 and below the 880 px compact breakpoint.

<details>
<summary>Review captures (2)</summary>

**Current form**

![Current form](./images/review/623-empty-profile.webp)

**Current error location**

![Current error location](./images/review/623-validation.webp)

</details>

[Source at review time](https://github.com/wmfeht/kylver-de/blob/fa68d5b9678caffd6a813f913c136cb96f9593c2/crates/kylver-settings/src/pages/displays/hdr_windows.rs) · [Kylver verification guide](../../architecture/computer-use.md)
