# Wallpaper picker: give users a next step when no folders are configured

[Issue #647 and acceptance criteria](https://github.com/wmfeht/kylver-de/issues/647) · [All UI proposals](./README.md) · [Feedback and motion](https://github.com/wmfeht/kylver-de/blob/1cf15dd0c725bb6f28bd2e0cbf142493492ece7f/docs/ui-style-guide/README.md#feedback-and-motion)

The offline modal says “No wallpaper folders configured” and offers Close. [#368](https://github.com/wmfeht/kylver-de/issues/368) added actions gated by host capabilities. Confirm the production path before assuming the same options are missing there.

## Design comparison

Without file actions, the picker gives a folder path and instructions. An empty folder with file access offers Open Folder and Choose Image.

### Wallpaper picker with and without file actions available

| Rounded corners · Inter | Square corners · FiraCode Nerd Font |
| :---: | :---: |
| [![Wallpaper picker with and without file actions available — rounded corners, Inter](./images/647-wallpaper-picker-rounded.webp)](./images/647-wallpaper-picker-rounded.webp) | [![Wallpaper picker with and without file actions available — square corners, FiraCode Nerd Font](./images/647-wallpaper-picker-square.webp)](./images/647-wallpaper-picker-square.webp) |

## Walkthrough and verification

The capture shows a no-folder fixture where only Close was available. Check `can_choose_image` and `can_open_folder` individually before changing behavior. When neither is available, explain how to configure a source. Retain host-provided actions in supported environments.

Start with the offline scene in a built checkout, then exercise the state described above:

```sh
target/debug/kylver-shell-harness --scene modal-wallpaper --fixture rich --size 1440x900 --settle --snap ./ui-647.png
```

Offline fixtures. Check the relevant narrow layout, keyboard focus and text scaling.

<details>
<summary>Review captures (1)</summary>

**Empty wallpaper source in the offline fixture**

![Empty wallpaper source in the offline fixture](./images/review/647-wallpaper-picker.webp)

</details>

[Source at review time](https://github.com/wmfeht/kylver-de/blob/fa68d5b9678caffd6a813f913c136cb96f9593c2/extensions/kylver.wallpaper-picker/carousel.luau) · [Kylver verification guide](../../architecture/computer-use.md)
