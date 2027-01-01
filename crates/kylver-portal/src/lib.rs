// SPDX-License-Identifier: MIT

pub mod dmabuf_pool;
pub mod global_shortcuts;
pub mod inhibit;
pub mod input_capture;
pub mod picker_client;
pub mod portal_wayland;
pub mod pw_stream;
pub mod remote_desktop;
pub mod request;
pub mod restore_tokens;
pub mod screencast;
pub mod screenshot;
pub mod settings;
pub mod wallpaper;
pub mod wayland_capture;

use std::{path::PathBuf, sync::Arc};

use anyhow::{Context, Result, bail};
use clap::Parser;
use futures_util::StreamExt;
use image::ImageFormat;
use tokio::signal::unix::{SignalKind, signal};
use tracing::{debug, info, warn};
use tracing_subscriber::EnvFilter;
use wayland_client::Proxy;
use wayland_protocols::ext::{
    foreign_toplevel_list::v1::client::ext_foreign_toplevel_list_v1::ExtForeignToplevelListV1,
    image_capture_source::v1::client::{
        ext_foreign_toplevel_image_capture_source_manager_v1::ExtForeignToplevelImageCaptureSourceManagerV1,
        ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1,
    },
    image_copy_capture::v1::client::ext_image_copy_capture_manager_v1::ExtImageCopyCaptureManagerV1,
};
use zbus::{
    Connection,
    fdo::{DBusProxy, RequestNameFlags, RequestNameReply},
    names::WellKnownName,
};

pub use global_shortcuts::GlobalShortcutsBackend;
pub use inhibit::InhibitBackend;
pub use input_capture::InputCaptureBackend;
pub use portal_wayland::PortalWaylandClient;
pub use remote_desktop::RemoteDesktopBackend;
pub use request::{RequestRegistry, SessionRegistry};
pub use screencast::{LiveScreenCastMediaBackend, ScreenCastBackend};
pub use screenshot::ScreenshotBackend;
pub use settings::{
    PortalSettingChange, PortalSettingValue, PortalSettings, PortalSettingsBackend,
    PortalSettingsError, SettingsSyncHandle,
};
pub use wallpaper::WallpaperBackend;

pub const PORTAL_BUS_NAME: &str = "org.freedesktop.impl.portal.desktop.kylver";

pub const PORTAL_OBJECT_PATH: &str = "/org/freedesktop/portal/desktop";

pub const PORTAL_DESKTOP_NAME: &str = "kylver";

pub const PORTAL_SETTINGS_INTERFACE: &str = "org.freedesktop.impl.portal.Settings";

pub const PORTAL_SCREENCAST_INTERFACE: &str = "org.freedesktop.impl.portal.ScreenCast";

pub const PORTAL_SCREENSHOT_INTERFACE: &str = "org.freedesktop.impl.portal.Screenshot";

pub const PORTAL_GLOBAL_SHORTCUTS_INTERFACE: &str = "org.freedesktop.impl.portal.GlobalShortcuts";

pub const PORTAL_INHIBIT_INTERFACE: &str = "org.freedesktop.impl.portal.Inhibit";

pub const PORTAL_WALLPAPER_INTERFACE: &str = "org.freedesktop.impl.portal.Wallpaper";

pub const PORTAL_REMOTE_DESKTOP_INTERFACE: &str = "org.freedesktop.impl.portal.RemoteDesktop";

pub const PORTAL_INPUT_CAPTURE_INTERFACE: &str = "org.freedesktop.impl.portal.InputCapture";

pub const PORTAL_INTERFACES: &[&str] = &[
    PORTAL_SETTINGS_INTERFACE,
    PORTAL_SCREENCAST_INTERFACE,
    PORTAL_SCREENSHOT_INTERFACE,
    PORTAL_GLOBAL_SHORTCUTS_INTERFACE,
    PORTAL_INHIBIT_INTERFACE,
    PORTAL_WALLPAPER_INTERFACE,
    PORTAL_REMOTE_DESKTOP_INTERFACE,
    PORTAL_INPUT_CAPTURE_INTERFACE,
];

pub const PORTAL_CAPTURE_IMAGE_FORMAT: ImageFormat = ImageFormat::Png;

pub type RequestNameFlagSet = <RequestNameFlags as std::ops::BitOr>::Output;

#[derive(Debug, Clone, PartialEq, Eq, Parser)]
#[command(
    name = "kylver-portal",
    version,
    about = "Kylver out-of-process XDG Desktop Portal backend (Settings, PipeWire ScreenCast, Screenshot, GlobalShortcuts, Inhibit, Wallpaper, RemoteDesktop, InputCapture)"
)]
pub struct Cli {
    #[arg(long, default_value_t = false)]
    pub replace: bool,

    #[arg(long, default_value_t = false)]
    pub offline: bool,

    #[arg(long, short = 'v', default_value_t = false)]
    pub verbose: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NameRequestPolicy {
    pub allow_replacement: bool,
    pub replace_existing: bool,
    pub do_not_queue: bool,
}

impl NameRequestPolicy {
    #[must_use]
    pub const fn for_cli(replace: bool) -> Self {
        Self {
            allow_replacement: true,
            replace_existing: replace,
            do_not_queue: true,
        }
    }

    #[must_use]
    pub fn flags(self) -> RequestNameFlagSet {
        let mut flags = RequestNameFlagSet::empty();
        if self.allow_replacement {
            flags |= RequestNameFlags::AllowReplacement;
        }
        if self.replace_existing {
            flags |= RequestNameFlags::ReplaceExisting;
        }
        if self.do_not_queue {
            flags |= RequestNameFlags::DoNotQueue;
        }
        flags
    }
}

#[must_use]
pub fn required_capture_protocols() -> [&'static str; 4] {
    [
        ExtImageCopyCaptureManagerV1::interface().name,
        ExtOutputImageCaptureSourceManagerV1::interface().name,
        ExtForeignToplevelImageCaptureSourceManagerV1::interface().name,
        ExtForeignToplevelListV1::interface().name,
    ]
}

#[must_use]
pub fn compositor_ipc_socket_path() -> PathBuf {
    kylver_protocol::ipc::default_socket_path()
}

pub fn init_tracing(verbose: bool) {
    let default_directive = if verbose {
        "kylver_portal=debug"
    } else {
        "kylver_portal=info"
    };
    let filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(default_directive));

    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(true)
        .try_init();
}

pub async fn run(cli: &Cli) -> Result<()> {
    if cli.offline {
        info!(
            bus_name = PORTAL_BUS_NAME,
            object_path = PORTAL_OBJECT_PATH,
            replace = cli.replace,
            capture_format = ?PORTAL_CAPTURE_IMAGE_FORMAT,
            "starting kylver-portal in --offline mode; skipping host PipeWire, Wayland, and session D-Bus registration"
        );
        return Ok(());
    }

    let connection = Connection::session()
        .await
        .context("failed to connect to session D-Bus")?;
    let dbus_proxy = DBusProxy::new(&connection)
        .await
        .context("failed to create org.freedesktop.DBus proxy")?;

    // Subscribe to NameLost and NameOwnerChanged before claiming the bus name so early events cannot race.
    let mut name_lost_stream = dbus_proxy
        .receive_name_lost()
        .await
        .context("failed to subscribe to org.freedesktop.DBus.NameLost")?;
    let owner_changed_stream = dbus_proxy
        .receive_name_owner_changed()
        .await
        .context("failed to subscribe to org.freedesktop.DBus.NameOwnerChanged")?;

    // Register all eight XDG Desktop Portal backend interfaces at /org/freedesktop/portal/desktop
    // BEFORE claiming org.freedesktop.impl.portal.desktop.kylver so early callers never race a
    // missing object or interface.
    let backends = register_backends(&connection).await?;
    claim_bus_name(&dbus_proxy, cli).await?;

    // Duplicate launches must exit without touching PipeWire global state.
    pipewire::init();
    debug!(
        capture_protocols = ?required_capture_protocols(),
        compositor_socket = %compositor_ipc_socket_path().display(),
        "initialized libpipewire for kylver-portal"
    );

    let mut sigterm =
        signal(SignalKind::terminate()).context("failed to register SIGTERM signal handler")?;
    let mut sigint =
        signal(SignalKind::interrupt()).context("failed to register SIGINT signal handler")?;

    let sync_handle = backends.settings.spawn_sync_task(connection.clone());
    let shortcuts_watcher = backends.shortcuts.spawn_config_watcher(connection.clone());
    let inhibit_for_disconnect = backends.inhibit.clone();
    let sessions_for_disconnect = backends.sessions.clone();
    let disconnect_watcher =
        request::spawn_pre_subscribed_disconnect_listener(owner_changed_stream, move |owner| {
            let inhibit = inhibit_for_disconnect.clone();
            let sessions = sessions_for_disconnect.clone();
            async move {
                let removed = inhibit.release_inhibits_for_owner(&owner).await;
                if removed > 0 {
                    debug!(
                        bus_owner = %owner,
                        removed_inhibits = removed,
                        "released portal inhibit handles after caller disconnected from D-Bus"
                    );
                }
                let closed = sessions.close_sessions_for_owner(&owner).await;
                if closed > 0 {
                    debug!(
                        bus_owner = %owner,
                        closed_sessions = closed,
                        "closed portal sessions after client disconnected from session D-Bus"
                    );
                }
            }
        });

    wait_for_shutdown(&mut sigterm, &mut sigint, &mut name_lost_stream).await;

    backends.requests.cancel_all();
    backends.inhibit.close_all().await;
    backends.shortcuts.close_all();
    backends.sessions.close_all().await;
    disconnect_watcher.shutdown().await;
    shortcuts_watcher.shutdown().await;
    sync_handle.shutdown().await;
    backends.input_capture.clear_connection();
    backends.wallpaper.clear_connection();
    backends.shortcuts.clear_connection();
    backends.screencast.picker().clear_connection();
    backends.input_capture.unregister(&connection).await;
    backends.wallpaper.unregister(&connection).await;
    backends.inhibit.unregister(&connection).await;
    backends.shortcuts.unregister(&connection).await;
    backends.screencast.shutdown_media();
    backends.wayland.shutdown();
    Ok(())
}

// Keep all registrations alive through shutdown, dropping in reverse startup order.
struct RegisteredBackends {
    input_capture: InputCaptureBackend,
    _remote_desktop: RemoteDesktopBackend,
    wallpaper: WallpaperBackend,
    inhibit: InhibitBackend,
    shortcuts: GlobalShortcutsBackend,
    _screenshot: ScreenshotBackend,
    screencast: ScreenCastBackend,
    settings: PortalSettingsBackend,
    _media: Arc<LiveScreenCastMediaBackend>,
    wayland: Arc<PortalWaylandClient>,
    sessions: SessionRegistry,
    requests: RequestRegistry,
}

async fn register_backends(connection: &Connection) -> Result<RegisteredBackends> {
    let request_registry = RequestRegistry::new();
    let session_registry = SessionRegistry::new();
    let live_media = Arc::new(LiveScreenCastMediaBackend::new());
    let wayland = Arc::new(
        PortalWaylandClient::connect_lazy()
            .context("failed to start shared portal Wayland client")?,
    );

    let settings_backend = PortalSettingsBackend::from_default_theme_store();
    settings_backend
        .register(connection)
        .await
        .with_context(|| {
            format!("failed to register {PORTAL_SETTINGS_INTERFACE} at {PORTAL_OBJECT_PATH}")
        })?;

    let screencast_backend = ScreenCastBackend::live(
        connection.clone(),
        request_registry.clone(),
        session_registry.clone(),
        Arc::clone(&live_media),
    );
    screencast_backend
        .register(connection)
        .await
        .with_context(|| {
            format!("failed to register {PORTAL_SCREENCAST_INTERFACE} at {PORTAL_OBJECT_PATH}")
        })?;

    let screenshot_backend =
        ScreenshotBackend::live(request_registry.clone(), Arc::clone(&live_media));
    screenshot_backend
        .register(connection)
        .await
        .with_context(|| {
            format!("failed to register {PORTAL_SCREENSHOT_INTERFACE} at {PORTAL_OBJECT_PATH}")
        })?;

    let global_shortcuts_backend = GlobalShortcutsBackend::live(
        connection.clone(),
        request_registry.clone(),
        session_registry.clone(),
        Arc::clone(&wayland),
    );
    global_shortcuts_backend
        .register(connection)
        .await
        .with_context(|| {
            format!(
                "failed to register {PORTAL_GLOBAL_SHORTCUTS_INTERFACE} at {PORTAL_OBJECT_PATH}"
            )
        })?;

    let inhibit_backend = InhibitBackend::live(Arc::clone(&wayland), session_registry.clone());
    inhibit_backend
        .register(connection)
        .await
        .with_context(|| {
            format!("failed to register {PORTAL_INHIBIT_INTERFACE} at {PORTAL_OBJECT_PATH}")
        })?;

    let wallpaper_backend = WallpaperBackend::live(
        connection.clone(),
        request_registry.clone(),
        Arc::clone(&wayland),
    );
    wallpaper_backend
        .register(connection)
        .await
        .with_context(|| {
            format!("failed to register {PORTAL_WALLPAPER_INTERFACE} at {PORTAL_OBJECT_PATH}")
        })?;

    let remote_desktop_backend = RemoteDesktopBackend::from_screencast(
        &screencast_backend,
        request_registry.clone(),
        session_registry.clone(),
        Arc::clone(&wayland),
    );
    remote_desktop_backend
        .register(connection)
        .await
        .with_context(|| {
            format!("failed to register {PORTAL_REMOTE_DESKTOP_INTERFACE} at {PORTAL_OBJECT_PATH}")
        })?;

    let input_capture_backend = InputCaptureBackend::live(
        connection.clone(),
        request_registry.clone(),
        session_registry.clone(),
        screencast_backend.restore_store(),
        Arc::clone(&wayland),
    );
    input_capture_backend
        .register(connection)
        .await
        .with_context(|| {
            format!("failed to register {PORTAL_INPUT_CAPTURE_INTERFACE} at {PORTAL_OBJECT_PATH}")
        })?;

    Ok(RegisteredBackends {
        input_capture: input_capture_backend,
        _remote_desktop: remote_desktop_backend,
        wallpaper: wallpaper_backend,
        inhibit: inhibit_backend,
        shortcuts: global_shortcuts_backend,
        _screenshot: screenshot_backend,
        screencast: screencast_backend,
        settings: settings_backend,
        _media: live_media,
        wayland,
        sessions: session_registry,
        requests: request_registry,
    })
}

async fn claim_bus_name(dbus_proxy: &DBusProxy<'_>, cli: &Cli) -> Result<()> {
    let well_known = WellKnownName::try_from(PORTAL_BUS_NAME)
        .context("invalid portal well-known bus name constant")?;

    let policy = NameRequestPolicy::for_cli(cli.replace);
    let reply = dbus_proxy
        .request_name(well_known, policy.flags())
        .await
        .with_context(|| format!("failed to request D-Bus name {PORTAL_BUS_NAME}"))?;

    match reply {
        RequestNameReply::PrimaryOwner | RequestNameReply::AlreadyOwner => {
            info!(
                bus_name = PORTAL_BUS_NAME,
                object_path = PORTAL_OBJECT_PATH,
                replace = cli.replace,
                interfaces = ?PORTAL_INTERFACES,
                "claimed XDG Desktop Portal backend bus name"
            );
        }
        RequestNameReply::Exists | RequestNameReply::InQueue => {
            bail!(
                "D-Bus name {PORTAL_BUS_NAME} is already owned by another process (pass --replace to take over)"
            );
        }
    }

    Ok(())
}

async fn wait_for_shutdown(
    sigterm: &mut tokio::signal::unix::Signal,
    sigint: &mut tokio::signal::unix::Signal,
    name_lost_stream: &mut zbus::fdo::NameLostStream,
) {
    loop {
        tokio::select! {
            _ = sigterm.recv() => {
                info!("received SIGTERM; shutting down kylver-portal cleanly");
                break;
            }
            _ = sigint.recv() => {
                info!("received SIGINT; shutting down kylver-portal cleanly");
                break;
            }
            maybe_lost = name_lost_stream.next() => {
                match maybe_lost {
                    Some(signal_msg) => match signal_msg.args() {
                        Ok(args) if args.name().as_str() == PORTAL_BUS_NAME => {
                            warn!(
                                bus_name = PORTAL_BUS_NAME,
                                "lost ownership of portal bus name (replaced by another instance); exiting"
                            );
                            break;
                        }
                        Ok(args) => {
                            debug!(lost_name = %args.name(), "ignoring NameLost for unrelated bus name");
                        }
                        Err(err) => {
                            debug!(error = %err, "failed to parse NameLost signal arguments");
                        }
                    },
                    None => {
                        info!("session D-Bus connection closed; shutting down kylver-portal cleanly");
                        break;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
