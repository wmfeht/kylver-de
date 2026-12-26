// SPDX-License-Identifier: MIT

pub const MAX_PIN_SHORTCUT_SLOTS: usize = 10;
pub const PIN_SLOT_DIGITS: [char; MAX_PIN_SHORTCUT_SLOTS] =
    ['1', '2', '3', '4', '5', '6', '7', '8', '9', '0'];
pub const PIN_SLOT_LABELS: [&str; MAX_PIN_SHORTCUT_SLOTS] =
    ["1", "2", "3", "4", "5", "6", "7", "8", "9", "0"];

#[must_use]
pub const fn pin_slot_label(slot: u8) -> Option<&'static str> {
    if slot >= 1 && (slot as usize) <= MAX_PIN_SHORTCUT_SLOTS {
        Some(PIN_SLOT_LABELS[(slot - 1) as usize])
    } else {
        None
    }
}

#[must_use]
pub const fn pin_slot_digit(slot: u8) -> Option<char> {
    if slot >= 1 && (slot as usize) <= MAX_PIN_SHORTCUT_SLOTS {
        Some(PIN_SLOT_DIGITS[(slot - 1) as usize])
    } else {
        None
    }
}

#[must_use]
pub fn pin_slot_shortcut(slot: u8) -> Option<String> {
    pin_slot_label(slot).map(|label| format!("Ctrl+{label}"))
}

#[must_use]
pub const fn digit_to_pin_index(ch: char) -> Option<usize> {
    match ch {
        '1'..='9' => Some((ch as u8 - b'1') as usize),
        '0' => Some(9),
        _ => None,
    }
}

#[must_use]
pub fn assign_pin_shortcut_slots(availability: impl IntoIterator<Item = bool>) -> Vec<Option<u8>> {
    let mut next_slot = 1usize;
    availability
        .into_iter()
        .map(|available| {
            if !available {
                return None;
            }
            let slot = (next_slot <= MAX_PIN_SHORTCUT_SLOTS).then_some(next_slot as u8);
            next_slot += 1;
            slot
        })
        .collect()
}
