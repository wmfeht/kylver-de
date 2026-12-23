// SPDX-License-Identifier: MIT

use kylver_protocol::ipc::WindowSummary;

use super::Code;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::isolated) struct Dialog {
    pub(in crate::isolated) window: u64,
    pub(in crate::isolated) parent: u64,
}

pub(super) fn direct_dialog(
    windows: &[WindowSummary],
    fixtures: &[u64],
    is_root: impl Fn(u64) -> bool,
) -> Result<Option<Dialog>, Code> {
    let mut dialog = None;
    for window in windows {
        if fixtures.contains(&window.id) || is_root(window.id) {
            if window.modal_parent.is_some() {
                return Err(Code::Ambiguous);
            }
            continue;
        }
        let parent = window.modal_parent.ok_or(Code::Ambiguous)?;
        if dialog.is_some() || !is_root(parent) || !windows.iter().any(|w| w.id == parent) {
            return Err(Code::Ambiguous);
        }
        dialog = Some(Dialog {
            window: window.id,
            parent,
        });
    }
    Ok(dialog)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(id: u64, modal_parent: Option<u64>) -> WindowSummary {
        WindowSummary {
            id,
            modal_parent,
            ..WindowSummary::default()
        }
    }

    fn resolve(windows: &[WindowSummary]) -> Result<Option<Dialog>, Code> {
        direct_dialog(windows, &[3], |id| matches!(id, 1 | 2))
    }

    #[test]
    fn isolated_group_allows_one_direct_modal_on_a_present_root() {
        let mut windows = vec![window(1, None), window(2, None), window(3, None)];
        assert_eq!(resolve(&windows), Ok(None));
        windows.insert(0, window(4, Some(2)));
        assert_eq!(
            resolve(&windows),
            Ok(Some(Dialog {
                window: 4,
                parent: 2
            }))
        );
        for extra in [window(5, Some(2)), window(5, Some(4)), window(5, None)] {
            windows.push(extra);
            assert_eq!(resolve(&windows), Err(Code::Ambiguous));
            windows.pop();
        }
    }

    #[test]
    fn isolated_group_rejects_disconnected_dialogs_and_replacement_windows() {
        for parent in [None, Some(2), Some(3), Some(4), Some(5)] {
            let windows = [window(1, None), window(3, None), window(4, parent)];
            assert_eq!(resolve(&windows), Err(Code::Ambiguous));
        }
        let changed = [window(1, None), window(2, Some(1))];
        assert_eq!(resolve(&changed), Err(Code::Ambiguous));
    }
}
