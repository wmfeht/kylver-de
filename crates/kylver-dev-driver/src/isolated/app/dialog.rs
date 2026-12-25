// SPDX-License-Identifier: MIT

use kylver_protocol::ipc::WindowSummary;

use super::Code;

const MAX_DIALOGS: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::isolated) struct Dialog {
    pub(in crate::isolated) window: u64,
    pub(in crate::isolated) parent: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub(in crate::isolated) struct DialogChain {
    pub(super) root: u64,
    pub(in crate::isolated) leaf: u64,
    pub(super) edges: Vec<Dialog>,
}

impl DialogChain {
    pub(super) fn blocks(&self, window: u64) -> bool {
        self.edges.iter().any(|edge| edge.parent == window)
    }
}

pub(super) fn resolve(
    windows: &[WindowSummary],
    fixtures: &[u64],
    is_root: impl Fn(u64) -> bool,
) -> Result<Option<DialogChain>, Code> {
    let mut edges = Vec::new();
    for window in windows {
        let known = fixtures.contains(&window.id) || is_root(window.id);
        match (known, window.modal_parent) {
            (true, None) => {}
            (false, Some(parent)) if edges.len() < MAX_DIALOGS => edges.push(Dialog {
                window: window.id,
                parent,
            }),
            _ => return Err(Code::Ambiguous),
        }
    }
    if edges.is_empty() {
        return Ok(None);
    }
    let root = edges
        .iter()
        .map(|edge| edge.parent)
        .find(|&id| is_root(id) && windows.iter().any(|w| w.id == id))
        .ok_or(Code::Ambiguous)?;
    order(root, edges).map(Some)
}

fn order(root: u64, mut edges: Vec<Dialog>) -> Result<DialogChain, Code> {
    // Consume every edge from one root. A sibling or detached component leaves an unreachable edge.
    let mut leaf = root;
    for index in 0..edges.len() {
        let offset = edges[index..]
            .iter()
            .position(|edge| edge.parent == leaf)
            .ok_or(Code::Ambiguous)?;
        edges.swap(index, index + offset);
        leaf = edges[index].window;
        if edges[..index].iter().any(|edge| edge.window == leaf) {
            return Err(Code::Ambiguous);
        }
    }
    Ok(DialogChain { root, leaf, edges })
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

    fn group(windows: &[WindowSummary]) -> Result<Option<DialogChain>, Code> {
        resolve(windows, &[3], |id| matches!(id, 1 | 2))
    }

    #[test]
    fn isolated_group_allows_one_direct_modal_on_a_present_root() {
        let mut windows = vec![window(1, None), window(2, None), window(3, None)];
        assert_eq!(group(&windows), Ok(None));
        windows.insert(0, window(4, Some(2)));
        let chain = group(&windows).expect("valid group").expect("dialog chain");
        assert_eq!(chain.root, 2);
        assert_eq!(chain.leaf, 4);
        assert!(chain.blocks(2));
        assert!(!chain.blocks(1));
        for extra in [window(5, Some(2)), window(5, Some(1)), window(5, None)] {
            windows.push(extra);
            assert_eq!(group(&windows), Err(Code::Ambiguous));
            windows.pop();
        }
    }

    #[test]
    fn isolated_group_orders_nested_dialogs_and_blocks_every_ancestor() {
        let mut windows = vec![
            window(5, Some(4)),
            window(1, None),
            window(2, None),
            window(4, Some(1)),
        ];
        let chain = group(&windows).expect("valid group").expect("dialog chain");
        assert_eq!(chain.root, 1);
        assert_eq!(chain.leaf, 5);
        assert_eq!(
            chain.edges,
            [
                Dialog {
                    parent: 1,
                    window: 4
                },
                Dialog {
                    parent: 4,
                    window: 5
                },
            ]
        );
        assert!(chain.blocks(1));
        assert!(chain.blocks(4));
        assert!(!chain.blocks(5));
        assert!(!chain.blocks(2));
        for extra in [window(6, Some(4)), window(4, Some(5)), window(6, Some(7))] {
            windows.push(extra);
            assert_eq!(group(&windows), Err(Code::Ambiguous));
            windows.pop();
        }
    }

    #[test]
    fn isolated_group_refuses_unbounded_chains_and_detached_cycles() {
        let mut windows = vec![window(1, None), window(4, Some(5)), window(5, Some(4))];
        assert_eq!(group(&windows), Err(Code::Ambiguous));
        windows.truncate(1);
        windows.push(window(4, Some(1)));
        for id in 5..4 + MAX_DIALOGS as u64 {
            windows.push(window(id, Some(id - 1)));
        }
        assert!(group(&windows).is_ok());
        let extra = 4 + MAX_DIALOGS as u64;
        windows.push(window(extra, Some(extra - 1)));
        assert_eq!(group(&windows), Err(Code::Ambiguous));
    }

    #[test]
    fn isolated_group_rejects_disconnected_dialogs_and_replacement_windows() {
        for parent in [None, Some(2), Some(3), Some(4), Some(5)] {
            let windows = [window(1, None), window(3, None), window(4, parent)];
            assert_eq!(group(&windows), Err(Code::Ambiguous));
        }
        let changed = [window(1, None), window(2, Some(1))];
        assert_eq!(group(&changed), Err(Code::Ambiguous));
    }
}
