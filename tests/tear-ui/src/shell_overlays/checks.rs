// SPDX-License-Identifier: MIT

use std::collections::HashSet;

use kylver_shell_ui::{ClipboardModalState, EmojiPickerState, OsdPhase, OsdState};
use tear_host::Failure;

use super::OverlayApp;

fn check_selection_bounds(name: &str, len: usize, selected: usize) -> Result<(), Failure> {
    if len == 0 && selected != 0 {
        return Err(Failure::assert(
            format!("{name}-selected-empty-zero"),
            format!("{name} filtered empty but selected={selected}"),
        ));
    }
    if len > 0 && selected >= len {
        return Err(Failure::assert(
            format!("{name}-selected-in-bounds"),
            format!("{name} selected={selected} >= filtered.len()={len}"),
        ));
    }
    Ok(())
}

fn check_clipboard_window(c: &ClipboardModalState) -> Result<(), Failure> {
    let (start, end) = c.visible_window();
    if start > end || end > c.filtered.len() {
        return Err(Failure::assert(
            "clipboard-visible-window-valid",
            format!(
                "visible_window=({start},{end}) invalid for len={}",
                c.filtered.len()
            ),
        ));
    }
    check_window_contains_selected(c, start, end)
}

fn check_window_contains_selected(
    c: &ClipboardModalState,
    start: usize,
    end: usize,
) -> Result<(), Failure> {
    if !c.filtered.is_empty() && !(start..end).contains(&c.selected) {
        return Err(Failure::assert(
            "clipboard-visible-window-contains-selected",
            format!(
                "selected={} outside visible_window=({start},{end})",
                c.selected
            ),
        ));
    }
    Ok(())
}

fn check_clipboard_closed(c: &ClipboardModalState) -> Result<(), Failure> {
    if c.opened {
        return Ok(());
    }
    if c.clear_confirm || c.pending_paste_id.is_some() {
        return Err(Failure::assert(
            "clipboard-closed-clean",
            format!(
                "closed clipboard retained clear_confirm={} pending_paste_id={:?}",
                c.clear_confirm, c.pending_paste_id
            ),
        ));
    }
    Ok(())
}

fn check_clipboard_empty(c: &ClipboardModalState) -> Result<(), Failure> {
    if !c.entries.is_empty() {
        return Ok(());
    }
    if !c.filtered.is_empty() {
        return Err(Failure::assert(
            "clipboard-empty-filtered",
            "entries empty but filtered non-empty",
        ));
    }
    if c.clear_confirm {
        let mut f =
            Failure::known_bug("clipboard-history-cleared-keeps-clear-confirm").with_issue("#835");
        f.message = "entries empty after HistoryCleared but clear_confirm remains armed (crates/kylver-shell-ui/src/clipboard_modal/state.rs:419-428)".to_owned();
        return Err(f);
    }
    Ok(())
}

fn check_emoji_recents(e: &EmojiPickerState) -> Result<(), Failure> {
    let max_recents = e.config.max_recents.clamp(8, 64) as usize;
    if e.recents.len() > max_recents {
        return Err(Failure::assert(
            "emoji-recents-bounded",
            format!(
                "recents len {} > max_recents {max_recents}",
                e.recents.len()
            ),
        ));
    }
    let unique: HashSet<&str> = e.recents.iter().map(String::as_str).collect();
    if unique.len() != e.recents.len() {
        return Err(Failure::assert(
            "emoji-recents-unique",
            format!("duplicate glyphs in recents: {:?}", e.recents),
        ));
    }
    Ok(())
}

fn check_emoji_state(e: &EmojiPickerState) -> Result<(), Failure> {
    if e.page_rows == 0 {
        return Err(Failure::assert(
            "emoji-page-rows-positive",
            "page_rows became 0",
        ));
    }
    check_selection_bounds("emoji", e.filtered.len(), e.selected)?;
    check_emoji_recents(e)
}

fn osd_has_hidden_residue(o: &OsdState) -> bool {
    o.identify.is_some() || o.output.is_some() || o.next_deadline_ms().is_some()
}

fn check_osd_phase(o: &OsdState) -> Result<(), Failure> {
    if o.is_visible() != !matches!(o.phase, OsdPhase::Hidden) {
        return Err(Failure::assert(
            "osd-visible-matches-phase",
            format!(
                "is_visible={} disagrees with phase {:?}",
                o.is_visible(),
                o.phase
            ),
        ));
    }
    if matches!(o.phase, OsdPhase::Hidden) && osd_has_hidden_residue(o) {
        return Err(Failure::assert(
            "osd-hidden-clean",
            format!(
                "Hidden OSD retained identify={:?} output={:?} deadline={:?}",
                o.identify,
                o.output,
                o.next_deadline_ms()
            ),
        ));
    }
    Ok(())
}

fn check_osd_percent(o: &OsdState) -> Result<(), Failure> {
    if o.percent > 150 {
        let mut f = Failure::known_bug("osd-show-unclamped-percent").with_issue("#839");
        f.message = format!(
            "OSD percent {} > 150 after OsdAction::Show (crates/kylver-shell-ui/src/osd_hud/state.rs:519)",
            o.percent
        );
        return Err(f);
    }
    Ok(())
}

fn check_osd_json(o: &OsdState) -> Result<(), Failure> {
    let json = o.to_ipc_state_json();
    let visible_ok = json["visible"].as_bool() == Some(o.is_visible());
    let exiting_ok = json["exiting"].as_bool() == Some(o.is_exiting());
    if !visible_ok || !exiting_ok {
        return Err(Failure::assert(
            "osd-ipc-json-consistent",
            format!("OSD IPC JSON disagrees with state: {json}"),
        ));
    }
    Ok(())
}

impl OverlayApp {
    pub(super) fn validate(&self) -> Result<(), Failure> {
        if let Some((ref name, ref msg)) = self.invariant_err {
            return Err(Failure::assert(name.clone(), msg.clone()));
        }
        check_selection_bounds(
            "clipboard",
            self.clipboard.filtered.len(),
            self.clipboard.selected,
        )?;
        check_clipboard_window(&self.clipboard)?;
        check_clipboard_closed(&self.clipboard)?;
        check_clipboard_empty(&self.clipboard)?;
        check_emoji_state(&self.emoji)?;
        check_osd_phase(&self.osd)?;
        check_osd_percent(&self.osd)?;
        check_osd_json(&self.osd)
    }
}
