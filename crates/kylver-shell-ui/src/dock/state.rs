// SPDX-License-Identifier: MIT

use std::{cell::RefCell, rc::Rc};

use kylver_kit::KylverLook;
use rune::{Key, PointerButton};

use super::{
    catalog::Catalog,
    model::{Action, Item, Target},
};

pub const HEIGHT: f32 = 64.;
pub const PAD: f32 = 8.;
pub const ROW: f32 = 32.;
const RULE: f32 = 16.;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Area {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Area {
    fn contains(self, x: f32, y: f32) -> bool {
        (self.x..self.x + self.w).contains(&x) && (self.y..self.y + self.h).contains(&y)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Layout {
    pub shelf: Area,
    pub slot: f32,
    pub range: (usize, usize),
    pub rule: Option<usize>,
}

impl Layout {
    pub fn item_x(&self, i: usize) -> f32 {
        let extra = if self.rule.is_some_and(|r| r <= i) {
            RULE
        } else {
            0.
        };
        self.shelf.x + PAD + (i - self.range.0) as f32 * self.slot + extra
    }

    fn hit(&self, x: f32, y: f32) -> Option<usize> {
        if !self.shelf.contains(x, y) {
            return None;
        }
        (self.range.0..self.range.1).find(|&i| {
            let left = self.item_x(i);
            (left..left + self.slot).contains(&x)
        })
    }

    pub fn popup(&self, anchor: usize, rows: usize) -> Area {
        self.above(anchor, 232., rows as f32 * ROW + 2. * PAD)
    }

    pub fn above(&self, anchor: usize, width: f32, h: f32) -> Area {
        let center = self.item_x(anchor) + self.slot / 2.;
        let available = self.shelf.w + 2. * self.shelf.x;
        let w = width.min((available - 2. * PAD).max(1.));
        Area {
            x: (center - w / 2.)
                .clamp(PAD, (available - w - PAD).max(PAD))
                .round(),
            y: self.shelf.y - PAD - h,
            w,
            h,
        }
    }
}

pub struct Menu {
    pub anchor: usize,
    pub selected: Option<usize>,
    pub first: usize,
}

pub struct Dock {
    pub(super) catalog: Rc<RefCell<Catalog>>,
    pub(super) look: Rc<KylverLook>,
    pub(super) items: Vec<Item>,
    pub(super) width: f32,
    pub(super) height: f32,
    pub(super) hover: Option<usize>,
    pub(super) menu: Option<Menu>,
    pub(super) error: Option<String>,
    pressed: Option<Target>,
    pointer_x: f32,
    pub(super) first: usize,
    pub(super) workspace: u32,
    pub(super) wheel: crate::WheelAccumulator,
}

impl Dock {
    pub(super) fn new(catalog: Rc<RefCell<Catalog>>, look: Rc<KylverLook>) -> Self {
        Self {
            catalog,
            look,
            items: Vec::new(),
            width: 1.,
            height: 1.,
            hover: None,
            menu: None,
            error: None,
            pressed: None,
            pointer_x: 0.,
            first: 0,
            workspace: 0,
            wheel: crate::WheelAccumulator::new(ROW),
        }
    }

    pub(super) fn refresh(&mut self, workspace: u32, items: Vec<Item>) -> bool {
        if self.items == items && self.workspace == workspace {
            return false;
        }
        self.reset();
        if self.workspace != workspace {
            self.first = 0;
        }
        self.items = items;
        self.workspace = workspace;
        self.first = self.layout().range.0;
        true
    }

    pub(super) fn reset(&mut self) {
        self.hover = None;
        self.pressed = None;
        self.wheel = crate::WheelAccumulator::new(ROW);
        self.menu = None;
        self.error = None;
    }

    pub(super) fn layout(&self) -> Layout {
        let budget = (self.width - 4. * PAD - RULE).max(1.);
        let count = self.items.len().min(((budget / 32.) as usize).max(1));
        let start = self.first.min(self.items.len() - count);
        let end = start + count;
        let rule = (start + 1..end)
            .find(|&i| matches!(self.items[i].target, Target::Window(_) | Target::Trash));
        let slot = (budget / count.max(1) as f32).floor().clamp(1., 52.);
        let w = 2. * PAD + slot * count as f32 + if rule.is_some() { RULE } else { 0. };
        let shelf = Area {
            x: ((self.width - w) / 2.).floor(),
            y: self.height - HEIGHT - PAD,
            w,
            h: HEIGHT,
        };
        Layout {
            shelf,
            slot,
            range: (start, end),
            rule,
        }
    }

    pub(super) fn visible_rows(&self, anchor: usize) -> usize {
        let max = ((self.height - HEIGHT - 5. * PAD) / ROW).max(1.) as usize;
        self.items[anchor].rows.len().min(max)
    }

    fn menu_hit(&self, x: f32, y: f32) -> Option<usize> {
        let menu = self.menu.as_ref()?;
        let count = self.visible_rows(menu.anchor);
        let area = self.layout().popup(menu.anchor, count);
        if !area.contains(x, y) || y < area.y + PAD {
            return None;
        }
        let index = ((y - area.y - PAD) / ROW) as usize;
        (index < count).then_some(index + menu.first)
    }

    pub(super) fn motion(&mut self, x: f32, y: f32) {
        self.pointer_x = x;
        let hit = self.menu_hit(x, y);
        if let Some(menu) = &mut self.menu {
            menu.selected = hit;
        } else {
            self.hover = self.layout().hit(x, y);
        }
    }

    fn open_menu(&mut self, anchor: usize) {
        if !self.items[anchor].rows.is_empty() {
            self.menu = Some(Menu {
                anchor,
                selected: None,
                first: 0,
            });
        }
    }

    pub(super) fn button(
        &mut self,
        (x, y): (f32, f32),
        button: PointerButton,
        pressed: bool,
    ) -> Option<Action> {
        self.error = None;
        self.motion(x, y);
        if self.menu.is_some() {
            return self.menu_button(button, pressed);
        }
        if !pressed {
            return self.release(button);
        }
        let i = self.hover?;
        match button {
            PointerButton::Secondary => self.open_menu(i),
            PointerButton::Middle => return self.items[i].alternate(),
            PointerButton::Primary => self.pressed = Some(self.items[i].target.clone()),
            _ => {}
        }
        None
    }

    fn menu_button(&mut self, button: PointerButton, pressed: bool) -> Option<Action> {
        if !pressed {
            return None;
        }
        let menu = self.menu.take()?;
        self.hover = None;
        if button != PointerButton::Primary {
            return None;
        }
        let row = self.items[menu.anchor].rows.get(menu.selected?)?;
        Some(row.action.clone())
    }

    pub(super) fn drop_after(&self) -> Option<bool> {
        let Target::App(id) = self.pressed.as_ref()? else {
            return None;
        };
        let index = self.hover?;
        let item = &self.items[index];
        let from_pin = self.items.iter().any(|i| i.pinned && &i.app == id);
        if !item.pinned || !from_pin {
            return None;
        }
        if &item.app == id {
            return None;
        }
        let layout = self.layout();
        Some(self.pointer_x >= layout.item_x(index) + layout.slot / 2.)
    }

    fn release(&mut self, button: PointerButton) -> Option<Action> {
        if button != PointerButton::Primary {
            return None;
        }
        let after = self.drop_after();
        let from = self.pressed.take()?;
        let index = self.hover?;
        let item = &self.items[index];
        if from == item.target {
            return Some(item.primary.clone());
        }
        let Target::App(id) = from else { return None };
        Some(Action::Move(id, item.app.clone(), after?))
    }

    pub(super) fn scroll(&mut self, direction: isize) {
        if self.menu.is_some() {
            self.select_row(direction);
        } else {
            self.first = self.first.saturating_add_signed(direction);
            self.first = self.layout().range.0;
            self.hover = None;
        }
    }

    fn select_row(&mut self, direction: isize) {
        let Some(anchor) = self.menu.as_ref().map(|m| m.anchor) else {
            return;
        };
        let count = self.visible_rows(anchor);
        let len = self.items[anchor].rows.len();
        let Some(menu) = self.menu.as_mut() else {
            return;
        };
        let next = match menu.selected {
            None if direction < 0 => len - 1,
            None => 0,
            Some(i) => i.saturating_add_signed(direction).min(len - 1),
        };
        menu.selected = Some(next);
        menu.first = menu.first.min(next).max((next + 1).saturating_sub(count));
    }

    pub(super) fn key(&mut self, key: &Key) -> Option<Action> {
        match key {
            Key::Escape => self.reset(),
            Key::Up => self.select_row(-1),
            Key::Down => self.select_row(1),
            Key::Enter => return self.menu_button(PointerButton::Primary, true),
            Key::Left => self.neighbor(-1),
            Key::Right => self.neighbor(1),
            _ => {}
        }
        None
    }

    fn neighbor(&mut self, direction: isize) {
        let Some(menu) = &self.menu else { return };
        let mut index = menu.anchor;
        while let Some(i) = index
            .checked_add_signed(direction)
            .filter(|&i| i < self.items.len())
        {
            index = i;
            if !self.items[i].rows.is_empty() {
                let (start, end) = self.layout().range;
                self.first = start.min(i).max((i + 1).saturating_sub(end - start));
                self.hover = Some(i);
                self.open_menu(i);
                break;
            }
        }
    }
}
