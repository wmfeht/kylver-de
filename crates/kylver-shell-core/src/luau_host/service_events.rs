// SPDX-License-Identifier: MIT

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::thread::JoinHandle;

use kylver_luau::{
    ExtensionHandle, ExtensionKind, ExtensionManager, ManifestSource, ServiceDomain,
};
use kylver_protocol::ipc::{CompositorSnapshot, KeyboardLayoutSnapshot};
use kylver_services::{
    BarLayoutConfig, ServiceHub, ServiceSlice, ShellConfig, ShellSnapshot, SliceRevisions,
    is_bar_widget_mounted,
};
use serde_json::json;

use super::extension_config::sync_enabled_and_collect_changes;
use super::runtime::panic_payload_message;
use super::{EXTENSION_EVENT_SLICES, LOG_TARGET, serialize_json, snapshot_domain_to_json};
use crate::surface::{ShellAction, ShellDispatcher};

pub struct ExtensionEventGuard {
    active: Arc<AtomicBool>,
    tx: Option<mpsc::Sender<Option<Arc<ShellSnapshot>>>>,
    thread: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for ExtensionEventGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExtensionEventGuard")
            .field("active", &self.active.load(Ordering::Relaxed))
            .finish()
    }
}

impl Drop for ExtensionEventGuard {
    fn drop(&mut self) {
        self.active.store(false, Ordering::Relaxed);
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(None);
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

struct PendingEvent {
    topic: &'static str,
    payload: serde_json::Value,
    target_ext_id: Option<&'static str>,
}

#[derive(Clone, Copy)]
enum Delivery {
    Workers,
    Inline,
}

pub struct OfflineExtensionEvents(EventState);

impl OfflineExtensionEvents {
    pub fn new(snap: &ShellSnapshot) -> Self {
        Self(EventState::new(snap, Delivery::Inline))
    }

    pub fn sync(
        &mut self,
        extensions: &Mutex<ExtensionManager>,
        snap: &ShellSnapshot,
        dispatcher: &ShellDispatcher,
    ) {
        self.0.forward(extensions, snap, dispatcher);
    }
}

struct EventState {
    delivery: Delivery,
    revision: u64,
    slices: SliceRevisions,
    wallpaper: Option<String>,
    keyboard: KeyboardLayoutSnapshot,
    compositor: CompositorSnapshot,
    config: ShellConfig,
}

impl EventState {
    fn new(snap: &ShellSnapshot, delivery: Delivery) -> Self {
        Self {
            delivery,
            revision: snap.revision,
            slices: snap.slices,
            wallpaper: snap.theme.tokens.wallpaper.clone(),
            keyboard: snap.compositor.raw().input.keyboard.clone(),
            compositor: snap.compositor.raw().clone(),
            config: snap.config.clone(),
        }
    }

    fn forward(
        &mut self,
        ext_arc: &Mutex<ExtensionManager>,
        snap: &ShellSnapshot,
        dispatcher: &ShellDispatcher,
    ) {
        if snap.revision < self.revision {
            return;
        }
        let changed = snap.slices.changed_slices(&self.slices);
        if changed.is_empty() {
            self.revision = self.revision.max(snap.revision);
            return;
        }
        self.revision = self.revision.max(snap.revision);
        self.slices = snap.slices;
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            let mut config_updates = Vec::new();
            let handles: Vec<ExtensionHandle> = {
                let mut mgr = ext_arc
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if changed.contains(&ServiceSlice::Config) {
                    let (toggled, updates) = self.sync_config_locked(&mut mgr, &snap.config);
                    if toggled {
                        dispatcher.dispatch(ShellAction::RequestRedraw);
                    }
                    config_updates = updates;
                }
                if changed.contains(&ServiceSlice::Theme) {
                    mgr.invalidate_all_bar_caches();
                    dispatcher.dispatch(ShellAction::RequestRedraw);
                }
                mgr.extension_handles()
            };
            // Deliver config updates and slice events strictly outside the global manager lock.
            dispatch_config_updates(config_updates, dispatcher, self.delivery);
            let mut events = Vec::new();
            for slice in changed {
                self.collect_slice_events(snap, slice, &mut events);
            }
            fan_out_events(
                &handles,
                &events,
                snap.config.bar.layout.as_ref(),
                dispatcher,
                self.delivery,
            );
        }));
        if let Err(err_payload) = outcome {
            tracing::error!(target: LOG_TARGET,
                panic = %panic_payload_message(err_payload.as_ref()),
                "isolated panic in Luau extension service event worker"
            );
        }
    }

    fn sync_config_locked(
        &mut self,
        mgr: &mut ExtensionManager,
        next: &ShellConfig,
    ) -> (bool, Vec<(ExtensionHandle, serde_json::Value)>) {
        if next.extensions == self.config.extensions
            && next.workspace_count == self.config.workspace_count
        {
            return (false, Vec::new());
        }
        let res = sync_enabled_and_collect_changes(mgr, &self.config, next);
        self.config = next.clone();
        res
    }

    fn collect_slice_events(
        &mut self,
        snap: &ShellSnapshot,
        slice: ServiceSlice,
        out: &mut Vec<PendingEvent>,
    ) {
        if slice == ServiceSlice::Compositor {
            self.collect_compositor(snap, out);
            return;
        }
        let domain = slice_to_domain(slice);
        let topic = service_event_topic(slice);
        let payload_res = if slice == ServiceSlice::Monitor {
            serialize_json(&snap.monitor)
        } else {
            snapshot_domain_to_json(snap, domain)
        };
        if let Ok(payload) = payload_res {
            out.push(PendingEvent {
                topic,
                payload,
                target_ext_id: None,
            });
        }
        if slice == ServiceSlice::Theme {
            self.collect_wallpaper(snap, out);
        }
    }

    fn collect_compositor(&mut self, snap: &ShellSnapshot, out: &mut Vec<PendingEvent>) {
        let next = snap.compositor.raw();
        let perf_only = compositor_perf_only_delta(&self.compositor, next);
        self.compositor = next.clone();
        if perf_only {
            if is_bar_widget_mounted("kylver.perf", true, snap.config.bar.layout.as_ref())
                && let Ok(payload) = snapshot_domain_to_json(snap, ServiceDomain::Compositor)
            {
                out.push(PendingEvent {
                    topic: service_event_topic(ServiceSlice::Compositor),
                    payload,
                    target_ext_id: Some("kylver.perf"),
                });
            }
            return;
        }
        if let Ok(payload) = snapshot_domain_to_json(snap, ServiceDomain::Compositor) {
            out.push(PendingEvent {
                topic: service_event_topic(ServiceSlice::Compositor),
                payload,
                target_ext_id: None,
            });
        }
        self.collect_keyboard(&next.input.keyboard, out);
    }

    fn collect_keyboard(&mut self, next: &KeyboardLayoutSnapshot, out: &mut Vec<PendingEvent>) {
        if !keyboard_layout_changed(&self.keyboard, next) {
            return;
        }
        self.keyboard = next.clone();
        if let Ok(payload) = serialize_json(next) {
            out.push(PendingEvent {
                topic: "compositor.keyboard_layout_changed",
                payload,
                target_ext_id: None,
            });
        }
    }

    fn collect_wallpaper(&mut self, snap: &ShellSnapshot, out: &mut Vec<PendingEvent>) {
        if snap.theme.tokens.wallpaper != self.wallpaper {
            self.wallpaper.clone_from(&snap.theme.tokens.wallpaper);
            let bg_payload = json!({
                "wallpaper": snap.theme.tokens.wallpaper,
                "fit": snap.theme.tokens.wallpaper_fit.as_str(),
                "theme": snap.theme.active_preset,
            });
            out.push(PendingEvent {
                topic: "background.changed",
                payload: bg_payload,
                target_ext_id: None,
            });
        }
    }
}

fn compositor_perf_only_delta(prev: &CompositorSnapshot, next: &CompositorSnapshot) -> bool {
    let fps_or_cpu_changed = prev.compositor_fps != next.compositor_fps
        || prev.compositor_cpu_tenths != next.compositor_cpu_tenths
        || outputs_fps_changed(&prev.outputs, &next.outputs);
    if !fps_or_cpu_changed {
        return false;
    }
    let mut normalized = prev.clone();
    normalized.compositor_fps = next.compositor_fps;
    normalized.compositor_cpu_tenths = next.compositor_cpu_tenths;
    if normalized.outputs.len() == next.outputs.len() {
        for (prev_out, next_out) in normalized.outputs.iter_mut().zip(&next.outputs) {
            prev_out.fps = next_out.fps;
        }
    }
    normalized == *next
}

fn outputs_fps_changed(
    prev: &[kylver_protocol::ipc::OutputSummary],
    next: &[kylver_protocol::ipc::OutputSummary],
) -> bool {
    prev.len() == next.len() && prev.iter().zip(next).any(|(a, b)| a.fps != b.fps)
}

fn is_unmounted_bar_only(handle: &ExtensionHandle, bar_layout: Option<&BarLayoutConfig>) -> bool {
    let manifest = handle.manifest();
    if manifest.kinds.len() != 1 || !handle.has_kind(ExtensionKind::Bar) {
        return false;
    }
    !is_bar_widget_mounted(
        handle.id(),
        handle.source() == ManifestSource::Bundled,
        bar_layout,
    )
}

fn fan_out_events(
    handles: &[ExtensionHandle],
    events: &[PendingEvent],
    bar_layout: Option<&BarLayoutConfig>,
    dispatcher: &ShellDispatcher,
    delivery: Delivery,
) {
    if events.is_empty() {
        return;
    }
    for handle in handles {
        let batch: Vec<(String, serde_json::Value)> = events
            .iter()
            .filter(|ev| {
                ev.target_ext_id.is_none_or(|id| id == handle.id())
                    && handle.subscribes_to(ev.topic)
            })
            .map(|ev| (ev.topic.to_owned(), ev.payload.clone()))
            .collect();
        if batch.is_empty() {
            continue;
        }
        let should_redraw = !is_unmounted_bar_only(handle, bar_layout);
        if matches!(delivery, Delivery::Inline) {
            let mut changed = false;
            for (topic, payload) in batch {
                changed |= handle.deliver_event(&topic, &payload);
            }
            if changed && should_redraw {
                dispatcher.dispatch(ShellAction::RequestRedraw);
            }
            continue;
        }
        let disp = dispatcher.clone();
        let _ = handle.spawn_events_if_idle(batch, move |changed| {
            if changed && should_redraw {
                disp.dispatch(ShellAction::RequestRedraw);
            }
        });
    }
}

fn dispatch_config_updates(
    updates: Vec<(ExtensionHandle, serde_json::Value)>,
    dispatcher: &ShellDispatcher,
    delivery: Delivery,
) {
    for (handle, value) in updates {
        if matches!(delivery, Delivery::Inline) {
            if handle.on_config_changed(value).is_ok() {
                dispatcher.dispatch(ShellAction::RequestRedraw);
            }
            continue;
        }
        let disp = dispatcher.clone();
        let _ = handle.spawn_config_if_idle(value, move |changed| {
            if changed {
                disp.dispatch(ShellAction::RequestRedraw);
            }
        });
    }
}

pub(crate) fn fan_out_event(
    handles: &[ExtensionHandle],
    topic: &str,
    payload: &serde_json::Value,
    dispatcher: &ShellDispatcher,
) {
    for handle in handles {
        if !handle.subscribes_to(topic) {
            continue;
        }
        let disp = dispatcher.clone();
        let _ = handle.spawn_event_if_idle(topic.to_owned(), payload.clone(), move |changed| {
            if changed {
                disp.dispatch(ShellAction::RequestRedraw);
            }
        });
    }
}

fn keyboard_layout_changed(prev: &KeyboardLayoutSnapshot, next: &KeyboardLayoutSnapshot) -> bool {
    prev.active_index != next.active_index
        || prev.active_name != next.active_name
        || prev.active_short_code != next.active_short_code
        || prev.layouts != next.layouts
}

#[must_use]
pub fn wire_service_events_to_extensions(
    hub: &ServiceHub,
    extensions: Arc<Mutex<ExtensionManager>>,
    dispatcher: ShellDispatcher,
) -> ExtensionEventGuard {
    let active = Arc::new(AtomicBool::new(true));
    let active_sub = Arc::clone(&active);
    let active_worker = Arc::clone(&active);

    let mut state = EventState::new(&hub.snapshot_arc(), Delivery::Workers);

    let weak_ext = Arc::downgrade(&extensions);
    let (tx, rx) = mpsc::channel::<Option<Arc<ShellSnapshot>>>();
    let sub_tx = tx.clone();

    let worker = thread::Builder::new()
        .name("kylver-ext-events".to_owned())
        .spawn(move || {
            while let Ok(Some(snap)) = rx.recv() {
                if !active_worker.load(Ordering::Relaxed) {
                    break;
                }
                let Some(ext_arc) = weak_ext.upgrade() else {
                    break;
                };

                state.forward(&ext_arc, &snap, &dispatcher);
            }
        })
        .ok();

    hub.subscribe_slices_arc(EXTENSION_EVENT_SLICES, move |snap| {
        if !active_sub.load(Ordering::Relaxed) {
            return;
        }
        let _ = sub_tx.send(Some(Arc::clone(snap)));
    });

    ExtensionEventGuard {
        active,
        tx: Some(tx),
        thread: worker,
    }
}

#[must_use]
pub const fn slice_to_domain(slice: ServiceSlice) -> ServiceDomain {
    match slice {
        ServiceSlice::Compositor => ServiceDomain::Compositor,
        ServiceSlice::Theme => ServiceDomain::Theme,
        ServiceSlice::Clock => ServiceDomain::Clock,
        ServiceSlice::Config => ServiceDomain::Config,
        ServiceSlice::Launcher => ServiceDomain::Launcher,
        ServiceSlice::Tray => ServiceDomain::Tray,
        ServiceSlice::Media => ServiceDomain::Media,
        ServiceSlice::Network => ServiceDomain::Network,
        ServiceSlice::Power => ServiceDomain::Power,
        ServiceSlice::PipeWire => ServiceDomain::PipeWire,
        ServiceSlice::Idle => ServiceDomain::Idle,
        ServiceSlice::Fcitx5 => ServiceDomain::Fcitx5,
        ServiceSlice::Bluetooth => ServiceDomain::Bluetooth,
        ServiceSlice::Clipboard => ServiceDomain::Clipboard,
        ServiceSlice::Notifications => ServiceDomain::Notifications,
        ServiceSlice::Capture => ServiceDomain::Capture,
        ServiceSlice::Monitors => ServiceDomain::Compositor,
        ServiceSlice::Monitor => ServiceDomain::Compositor,
        ServiceSlice::Polkit => ServiceDomain::Polkit,
        ServiceSlice::PortalPicker => ServiceDomain::Portal,
        ServiceSlice::Updates => ServiceDomain::Config,
    }
}

#[must_use]
pub const fn service_event_topic(slice: ServiceSlice) -> &'static str {
    match slice {
        ServiceSlice::Compositor => "compositor.changed",
        ServiceSlice::Theme => "theme.changed",
        ServiceSlice::Clock => "clock.tick",
        ServiceSlice::Config => "config.changed",
        ServiceSlice::Launcher => "launcher.changed",
        ServiceSlice::Tray => "tray.changed",
        ServiceSlice::Media => "media.changed",
        ServiceSlice::Network => "network.changed",
        ServiceSlice::Power => "power.changed",
        ServiceSlice::PipeWire => "pipewire.changed",
        ServiceSlice::Idle => "idle.changed",
        ServiceSlice::Fcitx5 => "fcitx5.changed",
        ServiceSlice::Bluetooth => "bluetooth.changed",
        ServiceSlice::Clipboard => "clipboard.changed",
        ServiceSlice::Notifications => "notifications.changed",
        ServiceSlice::Capture => "capture.changed",
        ServiceSlice::Monitors => "compositor.brightness",
        ServiceSlice::Monitor => "monitor.changed",
        ServiceSlice::Polkit => "polkit.changed",
        ServiceSlice::PortalPicker => "portal.changed",
        ServiceSlice::Updates => "updates.changed",
    }
}

#[must_use]
pub fn slices_changed(prev: &SliceRevisions, next: &SliceRevisions) -> bool {
    !next.changed_slices(prev).is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn compositor_perf_only_delta_detects_only_fps_or_cpu_changes() {
        let base = CompositorSnapshot::default();
        assert!(!compositor_perf_only_delta(&base, &base));

        let mut perf = base.clone();
        perf.compositor_fps = 144;
        perf.compositor_cpu_tenths = 23;
        assert!(compositor_perf_only_delta(&base, &perf));

        let mut mixed = perf.clone();
        mixed.outputs.push(kylver_protocol::ipc::OutputSummary {
            name: "DP-1".to_owned(),
            active_workspace: 2,
            ..kylver_protocol::ipc::OutputSummary::default()
        });
        assert!(!compositor_perf_only_delta(&base, &mixed));

        let mut with_outputs = base;
        with_outputs.outputs = vec![
            kylver_protocol::ipc::OutputSummary {
                name: "DP-1".to_owned(),
                fps: Some(144),
                ..kylver_protocol::ipc::OutputSummary::default()
            },
            kylver_protocol::ipc::OutputSummary {
                name: "HDMI-A-1".to_owned(),
                fps: Some(60),
                ..kylver_protocol::ipc::OutputSummary::default()
            },
        ];
        let mut secondary_fps_changed = with_outputs.clone();
        secondary_fps_changed.outputs[1].fps = Some(30);
        assert!(compositor_perf_only_delta(
            &with_outputs,
            &secondary_fps_changed
        ));

        let mut output_renamed = secondary_fps_changed.clone();
        output_renamed.outputs[1].name = "HDMI-A-2".to_owned();
        assert!(!compositor_perf_only_delta(&with_outputs, &output_renamed));
    }

    fn write_compositor_counter_ext(
        root: &std::path::Path,
        dir_name: &str,
        id: &str,
    ) -> std::path::PathBuf {
        let ext_dir = root.join(dir_name);
        std::fs::create_dir_all(&ext_dir).expect("mkdir");
        std::fs::write(
            ext_dir.join("manifest.toml"),
            format!(
                r#"
id = "{id}"
name = "{id}"
version = "0.1.0"
kinds = ["bar"]
capabilities = ["compositor"]
"#
            ),
        )
        .expect("manifest");
        std::fs::write(
            ext_dir.join("init.luau"),
            r#"
local M = {}
function M.init()
    local s = { events = 0 }
    pcall(shell.compositor.on_change, nil)
    return s
end
function M.on_event(s, topic, _payload)
    if topic == "compositor.changed" then
        s.events = s.events + 1
        return true
    end
    return false
end
function M.render_bar(s)
    return ui.text(tostring(s.events))
end
return M
"#,
        )
        .expect("init");
        ext_dir
    }

    #[test]
    fn perf_only_delta_wakes_only_mounted_perf_extension() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let perf_dir = write_compositor_counter_ext(tmp.path(), "perf", "kylver.perf");
        let other_dir = write_compositor_counter_ext(tmp.path(), "other", "kylver.workspaces");
        let mut mgr = ExtensionManager::new(Arc::new(kylver_luau::NoopHostBridge));
        mgr.load_extension_dir(&perf_dir, ManifestSource::Bundled)
            .expect("load perf");
        mgr.load_extension_dir(&other_dir, ManifestSource::Bundled)
            .expect("load other");
        let mgr = Arc::new(Mutex::new(mgr));

        let hub = ServiceHub::offline();
        let (tx, rx) = mpsc::channel();
        let disp = ShellDispatcher::from_mpsc(tx);
        let mut state = EventState::new(&hub.snapshot_arc(), Delivery::Workers);

        let mut cfg = hub.snapshot().config;
        let mut without_perf = BarLayoutConfig::default_bundled();
        without_perf.remove_from_zone(kylver_services::BarZone::Right, "kylver.perf");
        cfg.bar.layout = Some(without_perf);
        hub.set_config(cfg);
        state.forward(&mgr, &hub.snapshot_arc(), &disp);

        hub.update_compositor_snapshot(CompositorSnapshot {
            compositor_fps: 60,
            compositor_cpu_tenths: 10,
            ..CompositorSnapshot::default()
        });
        state.forward(&mgr, &hub.snapshot_arc(), &disp);
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert!(rx.try_recv().is_err());

        let mut cfg = hub.snapshot().config;
        cfg.bar.layout = None;
        hub.set_config(cfg);
        state.forward(&mgr, &hub.snapshot_arc(), &disp);

        hub.update_compositor_snapshot(CompositorSnapshot {
            compositor_fps: 120,
            compositor_cpu_tenths: 20,
            ..CompositorSnapshot::default()
        });
        state.forward(&mgr, &hub.snapshot_arc(), &disp);
        let _ = rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("mounted kylver.perf redraw");

        let mut guard = mgr.lock().expect("lock");
        let perf_node = guard.render_bar("kylver.perf", &kylver_luau::MonitorCtx::default());
        let other_node = guard.render_bar("kylver.workspaces", &kylver_luau::MonitorCtx::default());
        assert!(matches!(perf_node, Some(kylver_luau::ViewNode::Text { text, .. }) if text == "1"));
        assert!(
            matches!(other_node, Some(kylver_luau::ViewNode::Text { text, .. }) if text == "0")
        );
    }

    #[test]
    fn event_state_ignores_stale_revisions_and_does_not_regress_slices() {
        let hub = ServiceHub::offline();
        let mgr = Arc::new(Mutex::new(ExtensionManager::new(Arc::new(
            kylver_luau::NoopHostBridge,
        ))));
        let (tx, rx) = mpsc::channel();
        let disp = ShellDispatcher::from_mpsc(tx);

        let initial = hub.snapshot();
        let mut state = EventState::new(&initial, Delivery::Inline);

        let mut newer = initial.clone();
        newer.revision += 2;
        newer.slices.bump(ServiceSlice::Theme);
        state.forward(&mgr, &newer, &disp);
        assert_eq!(state.revision, newer.revision);
        assert_eq!(state.slices.theme, newer.slices.theme);
        assert_eq!(
            rx.try_recv().expect("theme redraw"),
            ShellAction::RequestRedraw
        );

        let mut older = initial.clone();
        older.revision = initial.revision;
        older.slices.bump(ServiceSlice::Config);
        state.forward(&mgr, &older, &disp);
        assert_eq!(state.revision, newer.revision);
        assert_eq!(state.slices.theme, newer.slices.theme);
        assert!(rx.try_recv().is_err());

        let mut same_rev_regressed = initial;
        same_rev_regressed.revision = newer.revision;
        state.forward(&mgr, &same_rev_regressed, &disp);
        assert_eq!(state.revision, newer.revision);
        assert_eq!(state.slices.theme, newer.slices.theme);
        assert!(rx.try_recv().is_err());
    }
}
