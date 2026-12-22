// SPDX-License-Identifier: MIT

//! Global discovery, removal, and output topology.

use std::collections::BTreeMap;

use wayland_client::protocol::{wl_compositor, wl_output, wl_registry, wl_seat};
use wayland_client::{Proxy, QueueHandle, WEnum};

use super::{
    ExtIdleNotifierV1, KylverShellManagerV1, OutputChangeEvent, OutputInfo, WaylandClientError,
    WaylandEvent, WaylandShellState, ZwpTextInputManagerV3,
};

pub(super) struct OutputRecord {
    pub(super) proxy: wl_output::WlOutput,
    global_name: u32,
    connector_name: Option<String>,
    physical_width: i32,
    physical_height: i32,
    refresh_mhz: u32,
    scale: i32,
    transform_swaps_axes: bool,
    announced: bool,
}

impl OutputRecord {
    fn new(proxy: wl_output::WlOutput, global_name: u32) -> Self {
        Self {
            proxy,
            global_name,
            connector_name: None,
            physical_width: 0,
            physical_height: 0,
            refresh_mhz: 0,
            scale: 1,
            transform_swaps_axes: false,
            announced: false,
        }
    }

    fn to_output_info(&self) -> OutputInfo {
        let scale = (self.scale.max(1)) as f32;
        let (pw, ph) = if self.transform_swaps_axes {
            (self.physical_height, self.physical_width)
        } else {
            (self.physical_width, self.physical_height)
        };
        let logical_w = if pw > 0 { (pw as f32) / scale } else { 0.0 };
        let logical_h = if ph > 0 { (ph as f32) / scale } else { 0.0 };
        let name = self
            .connector_name
            .clone()
            .unwrap_or_else(|| format!("wl-output-{}", self.global_name));
        OutputInfo::new(
            self.global_name,
            name,
            logical_w,
            logical_h,
            scale,
            self.refresh_mhz,
        )
    }
}

impl WaylandShellState {
    /// Returns `true` once both `wl_compositor` and `kylver_shell_manager_v1` have been bound.
    #[must_use]
    pub fn is_ready(&self) -> bool {
        self.compositor.is_some() && self.manager.is_some()
    }

    /// Returns the negotiated `kylver_shell_manager_v1` protocol version, or `0` if unbound.
    #[must_use]
    pub const fn manager_version(&self) -> u32 {
        self.manager_version
    }

    /// Verifies that required globals (`wl_compositor`, `kylver_shell_manager_v1`) are bound.
    ///
    /// # Errors
    /// Returns [`WaylandClientError::MissingGlobal`] if a required global is absent.
    pub fn require_globals(&self) -> Result<(), WaylandClientError> {
        if self.compositor.is_none() {
            return Err(WaylandClientError::MissingGlobal {
                global: "wl_compositor",
            });
        }
        if self.manager.is_none() {
            return Err(WaylandClientError::MissingGlobal {
                global: "kylver_shell_manager_v1",
            });
        }
        Ok(())
    }

    /// Returns snapshots of all announced [`OutputInfo`]s keyed by Wayland global name.
    #[must_use]
    pub fn outputs(&self) -> BTreeMap<u32, OutputInfo> {
        self.outputs
            .iter()
            .filter(|(_, rec)| rec.announced)
            .map(|(&gid, rec)| (gid, rec.to_output_info()))
            .collect()
    }

    fn remove_global(&mut self, name: u32) {
        if self.idle_notifier_global == Some(name) {
            self.idle_notifier_global = None;
            self.destroy_idle_notifier();
        }
        if self.text_input_manager_global == Some(name) {
            self.text_input_manager_global = None;
            self.destroy_text_input();
            if let Some(leave_event) = self.text_input_state.on_global_removed() {
                self.events.push_back(leave_event.into());
            }
        }
        self.remove_output(name);
    }

    fn remove_output(&mut self, name: u32) {
        if let Some(removed) = self.outputs.remove(&name) {
            let connector_name = removed
                .connector_name
                .unwrap_or_else(|| format!("wl-output-{name}"));
            if removed.proxy.version() >= 3 {
                removed.proxy.release();
            }
            self.events
                .push_back(WaylandEvent::OutputChanged(OutputChangeEvent::Removed {
                    global_name: name,
                    connector_name,
                }));
        }
    }

    pub(super) fn handle_registry(
        &mut self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } => match interface.as_str() {
                "wl_compositor" if self.compositor.is_none() => {
                    let comp = registry.bind::<wl_compositor::WlCompositor, _, _>(
                        name,
                        version.min(6),
                        qh,
                        (),
                    );
                    self.compositor = Some(comp);
                }
                "wl_seat" if self.seat.is_none() => {
                    let seat = registry.bind::<wl_seat::WlSeat, _, _>(name, version.min(9), qh, ());
                    self.seat = Some(seat);
                    self.ensure_text_input(qh);
                }
                "wl_output" => {
                    let output =
                        registry.bind::<wl_output::WlOutput, _, _>(name, version.min(4), qh, name);
                    self.outputs.insert(name, OutputRecord::new(output, name));
                }
                "kylver_shell_manager_v1" if self.manager.is_none() => {
                    let bound_version = version.min(KylverShellManagerV1::interface().version);
                    let manager =
                        registry.bind::<KylverShellManagerV1, _, _>(name, bound_version, qh, ());
                    self.manager_version = manager.version();
                    self.manager = Some(manager);
                }
                "ext_idle_notifier_v1" if self.idle_notifier.is_none() => {
                    let notifier =
                        registry.bind::<ExtIdleNotifierV1, _, _>(name, version.min(2), qh, ());
                    self.idle_notifier = Some(notifier);
                    self.idle_notifier_global = Some(name);
                }
                "zwp_text_input_manager_v3" if self.text_input_manager.is_none() => {
                    // Bind v1 so `zwp_text_input_v3.commit` applies cursor rectangles immediately
                    // without requiring a separate `wl_surface.commit` (shell panels commit via
                    // `kylver_shell_panel_v1.commit_frame`).
                    let manager =
                        registry.bind::<ZwpTextInputManagerV3, _, _>(name, version.min(1), qh, ());
                    self.text_input_manager = Some(manager);
                    self.text_input_manager_global = Some(name);
                    self.ensure_text_input(qh);
                }
                _ => {}
            },
            wl_registry::Event::GlobalRemove { name } => self.remove_global(name),
            _ => {}
        }
    }
}

impl OutputRecord {
    pub(super) fn update(&mut self, event: wl_output::Event) -> Option<OutputChangeEvent> {
        match event {
            wl_output::Event::Geometry {
                transform: WEnum::Value(transform),
                ..
            } => {
                self.transform_swaps_axes = matches!(
                    transform,
                    wl_output::Transform::_90
                        | wl_output::Transform::_270
                        | wl_output::Transform::Flipped90
                        | wl_output::Transform::Flipped270
                );
            }
            wl_output::Event::Mode {
                flags: WEnum::Value(flags),
                width,
                height,
                refresh,
            } => {
                if flags.contains(wl_output::Mode::Current) {
                    self.physical_width = width;
                    self.physical_height = height;
                    self.refresh_mhz = refresh.max(0) as u32;
                }
            }
            wl_output::Event::Scale { factor } => {
                self.scale = factor.max(1);
            }
            wl_output::Event::Name { name } => {
                if !name.is_empty() {
                    self.connector_name = Some(name);
                }
            }
            wl_output::Event::Done => {
                let info = self.to_output_info();
                let change = if self.announced {
                    OutputChangeEvent::Updated(info)
                } else {
                    self.announced = true;
                    OutputChangeEvent::Added(info)
                };
                return Some(change);
            }
            _ => {}
        }
        None
    }
}
