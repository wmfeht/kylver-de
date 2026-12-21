// SPDX-License-Identifier: MIT

//! Create and tear down per-output surfaces and their backends.

use super::*;

pub(super) struct RuneTarget {
    pub(super) output: OutputInfo,
    scale: f32,
    is_primary: bool,
}

impl LockSurfaceBackend {
    pub(super) fn shm() -> Self {
        Self::Shm {
            buffers: Vec::new(),
            retired_buffers: Vec::new(),
        }
    }
}

impl LockSurfaceSlot {
    pub(super) fn is_rune(&self) -> bool {
        matches!(self.backend, LockSurfaceBackend::Rune { .. })
    }

    pub(super) fn destroy(self) {
        self.lock_surface.destroy();
        if let Some(fs) = self.fractional_scale {
            fs.destroy();
        }
        match self.backend {
            LockSurfaceBackend::Rune { rune_surface, .. } => {
                rune_surface.destroy();
            }
            LockSurfaceBackend::Shm {
                mut buffers,
                mut retired_buffers,
            } => {
                for buf in buffers.drain(..) {
                    buf.destroy();
                }
                for buf in retired_buffers.drain(..) {
                    buf.destroy();
                }
            }
        }
        self.surface.destroy();
    }
}

impl WaylandLockState {
    pub(super) fn rune_target(&self, output_id: u32, size: (u32, u32)) -> RuneTarget {
        let (out_name, int_scale) = self.outputs.get(&output_id).map_or_else(
            || (format!("output-{output_id}"), 1_i32),
            |o| (o.name.clone(), o.scale.max(1)),
        );
        let frac_scale = self
            .surfaces
            .get(&output_id)
            .and_then(|s| s.fractional_scale_120);
        let scale = effective_scale_120(frac_scale, int_scale) as f32 / 120.0;
        let is_primary = self.machine().primary_output_id() == Some(output_id);
        RuneTarget {
            output: OutputInfo {
                output_id,
                name: out_name,
                width: size.0,
                height: size.1,
            },
            scale,
            is_primary,
        }
    }

    pub(super) fn build_rune_runtime(
        &self,
        target: RuneTarget,
    ) -> Result<CpuPanelRuntime<LockSurfaceState>, PanelRuntimeError> {
        let RuneTarget {
            mut output,
            scale,
            is_primary,
        } = target;
        let output_id = output.output_id;
        output.width = output.width.max(1);
        output.height = output.height.max(1);
        let size = (output.width as f32, output.height as f32);
        let init_state =
            LockSurfaceState::for_output(output, is_primary, &self.config, self.avatar.clone());
        let mut runtime = CpuPanelRuntime::new(
            format!("lock-{output_id}"),
            init_state,
            self.view_fn,
            size,
            scale,
        )?;
        if let Some(setup) = &self.font_setup {
            setup(runtime.runtime_mut(), &self.config.tokens);
        }
        Ok(runtime)
    }

    pub(super) fn create_surface_for_output(&mut self, output_id: u32, qh: &QueueHandle<Self>) {
        if self.surfaces.contains_key(&output_id) {
            return;
        }
        let (Some(compositor), Some(lock), Some(out)) = (
            &self.compositor,
            &self.session_lock,
            self.outputs.get(&output_id),
        ) else {
            return;
        };

        let surface = compositor.create_surface(qh, ());
        let surface_id = surface.id();
        let lock_surface = lock.get_lock_surface(&surface, &out.wl_output, qh, output_id);
        // Request fractional scale after `get_lock_surface` so the compositor has already entered
        // this surface on `out.wl_output` and never reports another output's fallback scale.
        let fractional_scale = self
            .fractional_scale_manager
            .as_ref()
            .map(|mgr| mgr.get_fractional_scale(&surface, qh, output_id));

        let backend = if let Some(rune_manager) = &self.rune_manager {
            let target = self.rune_target(output_id, (out.width.max(1), out.height.max(1)));
            match self.build_rune_runtime(target) {
                Ok(runtime) => {
                    let rune_surface = rune_manager.attach_surface(&surface, qh, output_id);
                    LockSurfaceBackend::Rune {
                        rune_surface,
                        runtime: Box::new(runtime),
                        in_flight_since: None,
                        wallpaper_disabled: false,
                    }
                }
                Err(err) => {
                    tracing::warn!(
                        output_id,
                        error = %err,
                        "failed to allocate CpuPanelRuntime for lock surface; falling back to wl_shm"
                    );
                    LockSurfaceBackend::shm()
                }
            }
        } else {
            LockSurfaceBackend::shm()
        };

        self.surface_id_to_output.insert(surface_id, output_id);
        // Per `ext-session-lock-v1`: NEVER commit before receiving & acking the first `configure`.
        self.surfaces.insert(
            output_id,
            LockSurfaceSlot {
                surface,
                lock_surface,
                fractional_scale,
                fractional_scale_120: None,
                configured_size: None,
                backend,
            },
        );
    }

    pub(super) fn reap_retired_buffers(&mut self) {
        for slot in self.surfaces.values_mut() {
            slot.reap_retired();
        }
    }
}
