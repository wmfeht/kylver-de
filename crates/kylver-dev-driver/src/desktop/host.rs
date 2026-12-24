// SPDX-License-Identifier: MIT

use anyhow::{Context, Result, bail};
use image::RgbaImage;
use kylver_shell_core::{BarEdge, ComponentPanelDriver, PanelDriver};
use kylver_shell_harness::{
    HarnessConfig, HarnessMode, OfflinePanels, fixtures::FixtureProfile, render_runtime,
};
use rune::rune_a11y::{Action, ActionData};
use rune::{ElementInfo, Key, KeyEvent, Mods, Pick, PointerButton};
use serde_json::{Value, json};

use crate::desktop::control::ControlNode;
use crate::desktop::slider::Slider;
use crate::scenario::{KeyInput, LauncherPins, Variant, View};
use crate::views::ViewConfig;
use crate::views::launcher::{LauncherSnapshot, LauncherView};
use crate::views::modal::ModalView;
use crate::views::settings::{SettingsSnapshot, SettingsView};

pub(super) enum Host {
    Panels(Box<OfflinePanels>),
    Launcher(Box<LauncherView>),
    Settings(Box<SettingsView>),
    Modal(Box<ModalView>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum HitTarget {
    Bar,
    Popup,
    Launcher,
    Settings,
    Modal,
}

fn parse_key(input: &KeyInput) -> Result<KeyEvent> {
    let key = match (&input.key, &input.text) {
        (Some(name), None) => match name.as_str() {
            "Enter" => Key::Enter,
            "Down" => Key::Down,
            "Up" => Key::Up,
            "Left" => Key::Left,
            "Right" => Key::Right,
            "Escape" => Key::Escape,
            "Tab" => Key::Tab,
            "Backspace" => Key::Backspace,
            "Space" => Key::Text(" ".to_owned()),
            _ => bail!("unsupported key `{name}`"),
        },
        (None, Some(text)) => Key::Text(text.clone()),
        _ => bail!("expected exactly one of key or text"),
    };
    Ok(KeyEvent {
        key,
        mods: Mods::default(),
    })
}

fn scroll_parent_token(ancestor: &ElementInfo) -> String {
    match &ancestor.key {
        Some(key) => format!("k:{key}"),
        None => format!("p:{}", ancestor.path),
    }
}

fn find_scroll_parent(all: &[ElementInfo], el: &ElementInfo) -> Option<String> {
    let start = all
        .iter()
        .find(|candidate| candidate.path == el.path && candidate.key == el.key)?;
    let mut parent_idx = start.parent;
    let mut steps = 0;
    while let Some(idx) = parent_idx {
        if steps >= all.len() {
            return None;
        }
        steps += 1;
        let ancestor = all.get(idx)?;
        if ancestor.scroll_axes[0] || ancestor.scroll_axes[1] {
            return Some(scroll_parent_token(ancestor));
        }
        parent_idx = ancestor.parent;
    }
    None
}

macro_rules! with_runtime {
    ($self:expr, $rt:ident => $body:expr) => {
        match $self {
            Host::Panels(panels) => {
                let panel = if panels.popup.is_visible() {
                    &panels.popup
                } else {
                    &panels.bar
                };
                let $rt = panel.cpu_runtime();
                $body
            }
            Host::Launcher(view) => {
                let $rt = view.panel().cpu_runtime();
                $body
            }
            Host::Settings(view) => {
                let $rt = view.runtime();
                $body
            }
            Host::Modal(view) => {
                let $rt = view.panel().cpu_runtime();
                $body
            }
        }
    };
}

macro_rules! with_runtime_mut {
    ($self:expr, $rt:ident => $body:expr) => {
        match $self {
            Host::Panels(panels) => {
                let panel = if panels.popup.is_visible() {
                    &mut panels.popup
                } else {
                    &mut panels.bar
                };
                let $rt = panel.cpu_runtime_mut().runtime_mut();
                $body
            }
            Host::Launcher(view) => {
                let $rt = view.panel_mut().cpu_runtime_mut().runtime_mut();
                $body
            }
            Host::Settings(view) => {
                let $rt = view.runtime_mut().runtime_mut();
                $body
            }
            Host::Modal(view) => {
                let $rt = view.panel_mut().cpu_runtime_mut().runtime_mut();
                $body
            }
        }
    };
}

fn find_a11y_node<T>(
    tree: rune::rune_a11y::TreeUpdate,
    key: &str,
    frame: u64,
    build: impl FnOnce(rune::rune_a11y::NodeId, &rune::rune_a11y::Node, u64) -> Option<T>,
) -> Option<T> {
    let mut matches = tree
        .nodes
        .iter()
        .filter(|(_, node)| node.author_id() == Some(key));
    let (id, node) = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    build(*id, node, frame)
}

impl Host {
    pub(super) fn open(
        fixture: FixtureProfile,
        variant: &Variant,
        bar_edge: BarEdge,
    ) -> Result<Self> {
        let size = (variant.size[0] as f32, variant.size[1] as f32);
        let scale = variant.scale;
        let theme = variant.theme.as_deref();
        let cfg = ViewConfig {
            fixture,
            theme,
            size,
            scale,
        };
        match variant.view.as_ref().unwrap_or(&View::Bar) {
            View::Bar => {
                let panels = OfflinePanels::new(HarnessConfig {
                    mode: HarnessMode::Offline(fixture),
                    viewport_size: size,
                    scale,
                    embedded_fonts: true,
                    edge: Some(bar_edge),
                    theme_preset: variant.theme.clone(),
                    extensions_dir: Some(
                        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../extensions"),
                    ),
                    ..HarnessConfig::default()
                })?;
                Ok(Self::Panels(Box::new(panels)))
            }
            View::Launcher { pins } => {
                let pins = variant
                    .launcher_pins
                    .or(*pins)
                    .unwrap_or(LauncherPins::List);
                Ok(Self::Launcher(Box::new(LauncherView::open(pins, cfg)?)))
            }
            View::Settings { target } => Ok(Self::Settings(Box::new(SettingsView::open(
                target.as_deref(),
                theme,
                size,
                scale,
            )?))),
            View::Modal { id } => Ok(Self::Modal(Box::new(ModalView::open(id, cfg)?))),
        }
    }

    pub(super) fn panels(&self) -> Option<&OfflinePanels> {
        match self {
            Self::Panels(panels) => Some(panels),
            _ => None,
        }
    }

    #[cfg(test)]
    pub(super) fn panels_mut(&mut self) -> Option<&mut OfflinePanels> {
        match self {
            Self::Panels(panels) => Some(panels),
            _ => None,
        }
    }

    pub(super) fn step(&mut self, now_ms: u64, delta_ms: u64) -> Result<()> {
        match self {
            Self::Panels(panels) => panels.step(now_ms, delta_ms),
            Self::Launcher(view) => view.step(delta_ms),
            Self::Settings(view) => view.step(delta_ms),
            Self::Modal(view) => view.step(now_ms, delta_ms),
        }
    }

    pub(super) fn surface(&self) -> String {
        match self {
            Self::Panels(panels) => panels.popup_owner().map_or_else(
                || "bar".into(),
                |owner| owner.trim_start_matches("kylver.").to_owned(),
            ),
            Self::Launcher(_) => "launcher".into(),
            Self::Settings(_) => "settings".into(),
            Self::Modal(view) => view.surface(),
        }
    }

    pub(super) fn hit_target(&self) -> HitTarget {
        match self {
            Self::Panels(panels) if panels.popup.is_visible() => HitTarget::Popup,
            Self::Panels(_) => HitTarget::Bar,
            Self::Launcher(_) => HitTarget::Launcher,
            Self::Settings(_) => HitTarget::Settings,
            Self::Modal(_) => HitTarget::Modal,
        }
    }

    pub(super) fn bar_edge(&self, edge: BarEdge) -> Option<BarEdge> {
        match self {
            Self::Panels(panels) if !panels.popup.is_visible() => Some(edge),
            _ => None,
        }
    }

    pub(super) fn focus_key(&self) -> Option<&str> {
        with_runtime!(self, rt => rt.runtime().presented_focus_key())
    }

    pub(super) fn window_focused(&self) -> bool {
        with_runtime!(self, rt => rt.runtime().window_focused())
    }

    pub(super) fn keyboard_exclusive(&self) -> bool {
        match self {
            Self::Panels(_) | Self::Settings(_) => false,
            Self::Launcher(view) => view.keyboard_exclusive(),
            Self::Modal(view) => view.keyboard_exclusive(),
        }
    }

    pub(super) fn raw_elements(&self) -> Vec<ElementInfo> {
        with_runtime!(self, rt => rt.runtime().elements())
    }

    pub(super) fn scroll_parent_id(&self, el: &ElementInfo) -> Option<String> {
        let all = self.raw_elements();
        find_scroll_parent(&all, el)
    }

    fn surface_geometry(&self) -> ((f32, f32), f32) {
        match self {
            Self::Panels(panels) => {
                let panel = if panels.popup.is_visible() {
                    &panels.popup
                } else {
                    &panels.bar
                };
                let ctx = &panel.cpu_runtime().runtime().state.ctx;
                (ctx.logical_size, ctx.scale)
            }
            Self::Launcher(view) => (view.viewport_size(), view.scale()),
            Self::Settings(view) => (view.viewport_size(), view.scale()),
            Self::Modal(view) => {
                let ctx = &view.panel().cpu_runtime().runtime().state.ctx;
                (ctx.logical_size, ctx.scale)
            }
        }
    }

    pub(super) fn viewport_size(&self) -> (f32, f32) {
        self.surface_geometry().0
    }

    pub(super) fn frame_seq(&self) -> u32 {
        with_runtime!(self, rt => rt.frame_seq())
    }

    pub(super) fn image_geometry(&self) -> ([f64; 2], u32, u64) {
        let origin = match self {
            Self::Panels(panels) if !panels.popup.is_visible() => panels.bar_origin.map(f64::from),
            _ => [0., 0.],
        };
        let scale = (self.surface_geometry().1 * 120.).round() as u32;
        let seq = u64::from(self.frame_seq());
        (origin, scale, seq)
    }

    pub(super) fn pixels(&self) -> Result<RgbaImage> {
        let (size, scale) = self.surface_geometry();
        with_runtime!(self, rt => Ok(render_runtime(rt.runtime(), size, scale)?.0))
    }

    pub(super) fn hits(&self, element: &ElementInfo, [x, y]: [f32; 2]) -> bool {
        with_runtime!(self, rt => {
            rt.runtime()
                .element_at_with(x, y, Pick::new().interactive(true))
                .is_some_and(|picked| {
                    picked.key() == element.key.as_deref() && picked.path() == element.path
                })
        })
    }

    pub(super) fn control_node(&self, key: &str) -> Option<ControlNode> {
        with_runtime!(self, rt => {
            find_a11y_node(
                rt.runtime().accessibility_tree(),
                key,
                rt.frame_seq().into(),
                |id, node, frame| Some(ControlNode::from_node(id, node, frame)),
            )
        })
    }

    pub(super) fn slider(&self, key: &str) -> Option<Slider> {
        with_runtime!(self, rt => {
            find_a11y_node(
                rt.runtime().accessibility_tree(),
                key,
                rt.frame_seq().into(),
                Slider::from_node,
            )
        })
    }

    pub(super) fn accessibility_action(
        &mut self,
        key: &str,
        action: Action,
        data: Option<ActionData>,
    ) -> bool {
        with_runtime_mut!(self, rt => rt.accessibility_action(key, action, data))
    }

    pub(super) fn reveal_key(&mut self, key: &str) -> Result<()> {
        match self {
            Self::Settings(view) => view.reveal(key),
            _ => {
                if !self.accessibility_action(key, Action::ScrollIntoView, None) {
                    bail!("control `{key}` is not scrollable into view");
                }
                Ok(())
            }
        }
    }

    pub(super) fn pointer_move(&mut self, target: HitTarget, x: f32, y: f32) {
        match (self, target) {
            (Self::Panels(panels), HitTarget::Popup) => panels.popup.on_pointer_move(x, y),
            (Self::Panels(panels), HitTarget::Bar) => panels.bar.on_pointer_move(x, y),
            (Self::Launcher(view), HitTarget::Launcher) => view.panel_mut().on_pointer_move(x, y),
            (Self::Settings(view), HitTarget::Settings) => view.runtime_mut().pointer_move(x, y),
            (Self::Modal(view), HitTarget::Modal) => view.panel_mut().on_pointer_move(x, y),
            _ => {}
        }
    }

    pub(super) fn pointer_button(
        &mut self,
        target: HitTarget,
        point @ [x, y]: [f32; 2],
        pressed: bool,
    ) {
        let button = PointerButton::Primary;
        match (self, target) {
            (Self::Panels(panels), HitTarget::Popup) => {
                panels.popup.on_pointer_button(x, y, button, pressed);
            }
            (Self::Panels(panels), HitTarget::Bar) => {
                panels.bar.on_pointer_button(x, y, button, pressed);
            }
            (Self::Launcher(view), HitTarget::Launcher) => {
                view.panel_mut().on_pointer_button(x, y, button, pressed);
            }
            (Self::Settings(view), HitTarget::Settings) => {
                view.pointer_button(point, button, pressed);
            }
            (Self::Modal(view), HitTarget::Modal) => {
                view.panel_mut().on_pointer_button(x, y, button, pressed);
            }
            _ => {}
        }
    }

    pub(super) fn cancel_and_leave(&mut self, target: HitTarget) {
        let cancel = |panel: &mut ComponentPanelDriver| {
            panel.cpu_runtime_mut().runtime_mut().cancel_pointer();
            panel.on_pointer_leave();
        };
        match (self, target) {
            (Self::Panels(panels), HitTarget::Popup) => cancel(&mut panels.popup),
            (Self::Panels(panels), HitTarget::Bar) => cancel(&mut panels.bar),
            (Self::Launcher(view), HitTarget::Launcher) => {
                view.panel_mut()
                    .cpu_runtime_mut()
                    .runtime_mut()
                    .cancel_pointer();
                view.panel_mut().on_pointer_leave();
            }
            (Self::Settings(view), HitTarget::Settings) => {
                view.runtime_mut().runtime_mut().cancel_pointer();
                view.runtime_mut().pointer_leave();
            }
            (Self::Modal(view), HitTarget::Modal) => cancel(view.panel_mut()),
            _ => {}
        }
    }

    pub(super) fn send_key(&mut self, input: &KeyInput) -> Result<()> {
        let event = parse_key(input)?;
        match self {
            Self::Launcher(view) => view.send_key(event),
            Self::Modal(view) => view.send_key(event),
            Self::Panels(_) => {
                bail!("key input is only supported on launcher, settings, and modal views")
            }
            Self::Settings(_) => bail!("key input is not yet wired for settings view"),
        }
    }

    pub(super) fn remove_preceding_result(&mut self) -> Result<()> {
        match self {
            Self::Launcher(view) => view.remove_preceding_result(),
            _ => bail!("remove_preceding_result requires launcher view"),
        }
    }

    pub(super) fn launcher_snapshot(&self) -> Result<LauncherSnapshot> {
        match self {
            Self::Launcher(view) => Ok(view.state_snapshot()),
            _ => bail!("launcher state requires launcher view"),
        }
    }

    pub(super) fn settings_snapshot(&self) -> Result<SettingsSnapshot> {
        match self {
            Self::Settings(view) => Ok(view.state_snapshot()),
            _ => bail!("settings state requires settings view"),
        }
    }

    pub(super) fn effects(&self) -> Vec<Value> {
        match self {
            Self::Panels(panels) => panels.effects(),
            Self::Launcher(view) => view.effects(),
            Self::Settings(_) => Vec::new(),
            Self::Modal(view) => view.effects(),
        }
    }

    pub(super) fn theme_preset(&self) -> String {
        match self {
            Self::Panels(panels) => panels.hub().snapshot_arc().theme.active_preset.clone(),
            Self::Launcher(view) => view.theme_preset(),
            Self::Settings(view) => view.theme_preset(),
            Self::Modal(view) => view.theme_preset(),
        }
    }

    pub(super) fn extra_observation(&self) -> Value {
        match self {
            Self::Panels(panels) => {
                json!({ "devices": panels.hub().pipewire().snapshot().sinks })
            }
            Self::Launcher(view) => json!({ "launcher": view.observation() }),
            Self::Settings(view) => json!({ "settings": view.observation() }),
            Self::Modal(view) => json!({ "modal": view.observation() }),
        }
    }

    pub(super) fn find_position(&self, key: &str) -> Result<(f32, f32)> {
        with_runtime!(self, rt => {
            rt.runtime().find(key).with_context(|| format!("missing `{key}`"))
        })
    }
}
