// SPDX-License-Identifier: MIT

//! Out-of-process XDG Desktop Portal backend (`kylver-portal`) for `kylver-de`.
//!
//! This **Layer 4** standalone binary owns the single well-known portal backend bus name
//! [`PORTAL_BUS_NAME`] (`org.freedesktop.impl.portal.desktop.kylver`) on session D-Bus and serves
//! portal backend interfaces at [`PORTAL_OBJECT_PATH`] (`/org/freedesktop/portal/desktop`).
//!
//! PipeWire (`pipewire` / `libspa`) is quarantined strictly to this binary by workspace `deny.toml`
//! rules so the `kylver` compositor, `kylver-shell`, `kylver-settings`, and `kylverctl` never link
//! PipeWire or risk DRM VSync stalls from ScreenCast consumers.

pub mod dmabuf_pool;
pub mod global_shortcuts;
pub mod picker_client;
pub mod pw_stream;
pub mod request;
pub mod restore_tokens;
pub mod screencast;
pub mod screenshot;
pub mod settings;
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
pub use request::{RequestRegistry, SessionRegistry};
pub use screencast::{LiveScreenCastMediaBackend, ScreenCastBackend};
pub use screenshot::ScreenshotBackend;
pub use settings::{
    PortalSettingChange, PortalSettingValue, PortalSettings, PortalSettingsBackend,
    PortalSettingsError, SettingsSyncHandle,
};

/// Well-known session D-Bus name owned by the Kylver XDG Desktop Portal backend.
pub const PORTAL_BUS_NAME: &str = "org.freedesktop.impl.portal.desktop.kylver";

/// D-Bus object path exposing all `org.freedesktop.impl.portal.*` backend interfaces.
pub const PORTAL_OBJECT_PATH: &str = "/org/freedesktop/portal/desktop";

/// Desktop environment identifier matched against `XDG_CURRENT_DESKTOP` in `kylver.portal`.
pub const PORTAL_DESKTOP_NAME: &str = "kylver";

/// XDG Desktop Portal backend interface for appearance and desktop settings (v1).
pub const PORTAL_SETTINGS_INTERFACE: &str = "org.freedesktop.impl.portal.Settings";

/// XDG Desktop Portal backend interface for PipeWire screen and window casting (v5).
pub const PORTAL_SCREENCAST_INTERFACE: &str = "org.freedesktop.impl.portal.ScreenCast";

/// XDG Desktop Portal backend interface for screenshots and color picking (v2).
pub const PORTAL_SCREENSHOT_INTERFACE: &str = "org.freedesktop.impl.portal.Screenshot";

/// XDG Desktop Portal backend interface for global desktop shortcuts (v1).
pub const PORTAL_GLOBAL_SHORTCUTS_INTERFACE: &str = "org.freedesktop.impl.portal.GlobalShortcuts";

/// Complete ordered list of `org.freedesktop.impl.portal.*` interfaces advertised by `kylver.portal`.
pub const PORTAL_INTERFACES: &[&str] = &[
    PORTAL_SETTINGS_INTERFACE,
    PORTAL_SCREENCAST_INTERFACE,
    PORTAL_SCREENSHOT_INTERFACE,
    PORTAL_GLOBAL_SHORTCUTS_INTERFACE,
];

/// Image encoding format used for ScreenCast source-picker thumbnails and `Screenshot` captures.
pub const PORTAL_CAPTURE_IMAGE_FORMAT: ImageFormat = ImageFormat::Png;

/// Bitflag set type accepted by [`DBusProxy::request_name`].
pub type RequestNameFlagSet = <RequestNameFlags as std::ops::BitOr>::Output;

/// Command-line arguments for the `kylver-portal` XDG Desktop Portal backend daemon.
#[derive(Debug, Clone, PartialEq, Eq, Parser)]
#[command(
    name = "kylver-portal",
    version,
    about = "Kylver out-of-process XDG Desktop Portal backend (Settings, PipeWire ScreenCast, Screenshot, GlobalShortcuts)"
)]
pub struct Cli {
    /// Replace an existing running instance owning `org.freedesktop.impl.portal.desktop.kylver`.
    #[arg(long, default_value_t = false)]
    pub replace: bool,

    /// Run in offline test mode without connecting to host PipeWire, Wayland, or session D-Bus.
    #[arg(long, default_value_t = false)]
    pub offline: bool,

    /// Enable verbose debug logging when `RUST_LOG` is not explicitly set.
    #[arg(long, short = 'v', default_value_t = false)]
    pub verbose: bool,
}

/// D-Bus `RequestName` ownership policy applied when claiming [`PORTAL_BUS_NAME`].
///
/// Always enables `AllowReplacement` (so developer `--replace` restarts work cleanly) and
/// `DoNotQueue` (failing fast instead of queuing behind an existing owner unless `--replace` is
/// passed).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NameRequestPolicy {
    /// Whether a subsequent `--replace` invocation is permitted to take over the bus name.
    pub allow_replacement: bool,
    /// Whether this instance should replace an existing owner of [`PORTAL_BUS_NAME`].
    pub replace_existing: bool,
    /// Whether to fail immediately rather than queuing when the name is already owned.
    pub do_not_queue: bool,
}

impl NameRequestPolicy {
    /// Builds the bus-name ownership policy for a given `--replace` CLI flag value.
    #[must_use]
    pub const fn for_cli(replace: bool) -> Self {
        Self {
            allow_replacement: true,
            replace_existing: replace,
            do_not_queue: true,
        }
    }

    /// Converts every policy field (`allow_replacement`, `replace_existing`, `do_not_queue`)
    /// into the corresponding D-Bus [`RequestNameFlags`] bitmask.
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

/// Returns the Wayland protocol global interface names required for screen and window capture.
#[must_use]
pub fn required_capture_protocols() -> [&'static str; 4] {
    [
        ExtImageCopyCaptureManagerV1::interface().name,
        ExtOutputImageCaptureSourceManagerV1::interface().name,
        ExtForeignToplevelImageCaptureSourceManagerV1::interface().name,
        ExtForeignToplevelListV1::interface().name,
    ]
}

/// Resolves the default `kylver` compositor Unix IPC socket path for portal control queries.
#[must_use]
pub fn compositor_ipc_socket_path() -> PathBuf {
    kylver_protocol::ipc::default_socket_path()
}

/// Initializes structured `tracing` output respecting `RUST_LOG` with a `--verbose` fallback.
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

/// Runs the `kylver-portal` backend lifecycle until `SIGTERM`, `SIGINT`, bus replacement, or
/// session D-Bus disconnect.
///
/// In `--offline` mode, skips host PipeWire, Wayland, and session D-Bus registration and returns
/// immediately so CI and headless test suites can exercise the binary deterministically.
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

    // Subscribe to NameLost before claiming the bus name so an immediate replacement cannot race.
    let mut name_lost_stream = dbus_proxy
        .receive_name_lost()
        .await
        .context("failed to subscribe to org.freedesktop.DBus.NameLost")?;

    // Register all four XDG Desktop Portal backend interfaces at /org/freedesktop/portal/desktop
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
    let session_watcher = backends
        .sessions
        .spawn_owner_disconnect_watcher(connection.clone());

    wait_for_shutdown(&mut sigterm, &mut sigint, &mut name_lost_stream).await;

    backends.requests.cancel_all();
    backends.sessions.close_all().await;
    session_watcher.shutdown().await;
    sync_handle.shutdown().await;
    backends.screencast.shutdown_media();
    Ok(())
}

// Keep all registrations alive through shutdown, dropping in reverse startup order.
struct RegisteredBackends {
    _shortcuts: GlobalShortcutsBackend,
    _screenshot: ScreenshotBackend,
    screencast: ScreenCastBackend,
    settings: PortalSettingsBackend,
    _media: Arc<LiveScreenCastMediaBackend>,
    sessions: SessionRegistry,
    requests: RequestRegistry,
}

async fn register_backends(connection: &Connection) -> Result<RegisteredBackends> {
    let request_registry = RequestRegistry::new();
    let session_registry = SessionRegistry::new();
    let live_media = Arc::new(LiveScreenCastMediaBackend::new());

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

    let global_shortcuts_backend =
        GlobalShortcutsBackend::live(request_registry.clone(), session_registry.clone());
    global_shortcuts_backend
        .register(connection)
        .await
        .with_context(|| {
            format!(
                "failed to register {PORTAL_GLOBAL_SHORTCUTS_INTERFACE} at {PORTAL_OBJECT_PATH}"
            )
        })?;

    Ok(RegisteredBackends {
        _shortcuts: global_shortcuts_backend,
        _screenshot: screenshot_backend,
        screencast: screencast_backend,
        settings: settings_backend,
        _media: live_media,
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
mod tests {
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};

    use clap::Parser;
    use image::ImageFormat;

    use super::{
        Cli, NameRequestPolicy, PORTAL_BUS_NAME, PORTAL_CAPTURE_IMAGE_FORMAT, PORTAL_DESKTOP_NAME,
        PORTAL_GLOBAL_SHORTCUTS_INTERFACE, PORTAL_INTERFACES, PORTAL_OBJECT_PATH,
        PORTAL_SCREENCAST_INTERFACE, PORTAL_SCREENSHOT_INTERFACE, PORTAL_SETTINGS_INTERFACE,
        compositor_ipc_socket_path, required_capture_protocols, run,
    };

    /// Minimal strict INI parser for validating XDG portal, D-Bus service, and systemd unit files.
    fn parse_ini_strict(
        content: &str,
    ) -> Result<BTreeMap<String, BTreeMap<String, String>>, String> {
        let mut sections: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
        let mut current_section: Option<String> = None;

        for (index, raw_line) in content.lines().enumerate() {
            let line_no = index + 1;
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with(['#', ';']) {
                continue;
            }
            if line.starts_with('[') {
                let section = parse_section_header(line, line_no)?;
                sections.entry(section.to_owned()).or_default();
                current_section = Some(section.to_owned());
                continue;
            }
            let Some(section) = current_section.as_deref() else {
                return Err(format!("line {line_no}: key-value pair before any section"));
            };
            let (key, value) = parse_key_value(line, line_no)?;
            let table = sections
                .get_mut(section)
                .ok_or_else(|| format!("line {line_no}: missing section `{section}`"))?;
            if table.insert(key.to_owned(), value.to_owned()).is_some() {
                return Err(format!(
                    "line {line_no}: duplicate key `{key}` in section `[{section}]`"
                ));
            }
        }

        if sections.is_empty() {
            return Err("INI file contained no sections".to_owned());
        }
        Ok(sections)
    }

    fn parse_section_header(line: &str, line_no: usize) -> Result<&str, String> {
        if !line.ends_with(']') || line.len() <= 2 {
            return Err(format!("line {line_no}: malformed section header `{line}`"));
        }
        let section = line[1..line.len() - 1].trim();
        if section.is_empty() {
            return Err(format!("line {line_no}: empty section header"));
        }
        Ok(section)
    }

    fn parse_key_value(line: &str, line_no: usize) -> Result<(&str, &str), String> {
        let Some((key, value)) = line.split_once('=') else {
            return Err(format!(
                "line {line_no}: expected `Key=Value`, got `{line}`"
            ));
        };
        let key = key.trim();
        let value = value.trim();
        if key.is_empty() {
            return Err(format!("line {line_no}: empty key"));
        }
        if value.is_empty() {
            return Err(format!("line {line_no}: empty value for key `{key}`"));
        }
        Ok((key, value))
    }

    fn workspace_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .expect("kylver-portal lives under <workspace>/crates/kylver-portal")
            .to_path_buf()
    }

    #[test]
    fn cli_parses_defaults_and_flags() {
        let defaults = Cli::try_parse_from(["kylver-portal"]).expect("parse default flags");
        assert!(!defaults.replace);
        assert!(!defaults.offline);
        assert!(!defaults.verbose);

        let all_long =
            Cli::try_parse_from(["kylver-portal", "--replace", "--offline", "--verbose"])
                .expect("parse all long flags");
        assert!(all_long.replace);
        assert!(all_long.offline);
        assert!(all_long.verbose);

        let short_verbose =
            Cli::try_parse_from(["kylver-portal", "-v"]).expect("parse -v short flag");
        assert!(!short_verbose.replace);
        assert!(!short_verbose.offline);
        assert!(short_verbose.verbose);
    }

    #[test]
    fn well_known_portal_constants_and_policies_match_xdg_spec() {
        assert_eq!(
            PORTAL_BUS_NAME,
            "org.freedesktop.impl.portal.desktop.kylver"
        );
        assert_eq!(PORTAL_OBJECT_PATH, "/org/freedesktop/portal/desktop");
        assert_eq!(PORTAL_DESKTOP_NAME, "kylver");
        assert_eq!(PORTAL_CAPTURE_IMAGE_FORMAT, ImageFormat::Png);
        assert_eq!(
            PORTAL_INTERFACES,
            &[
                PORTAL_SETTINGS_INTERFACE,
                PORTAL_SCREENCAST_INTERFACE,
                PORTAL_SCREENSHOT_INTERFACE,
                PORTAL_GLOBAL_SHORTCUTS_INTERFACE,
            ]
        );
        assert_eq!(
            required_capture_protocols(),
            [
                "ext_image_copy_capture_manager_v1",
                "ext_output_image_capture_source_manager_v1",
                "ext_foreign_toplevel_image_capture_source_manager_v1",
                "ext_foreign_toplevel_list_v1",
            ]
        );
        assert!(!compositor_ipc_socket_path().as_os_str().is_empty());

        let default_policy = NameRequestPolicy::for_cli(false);
        assert_eq!(
            default_policy,
            NameRequestPolicy {
                allow_replacement: true,
                replace_existing: false,
                do_not_queue: true,
            }
        );
        let default_flags = default_policy.flags();
        assert!(default_flags.contains(zbus::fdo::RequestNameFlags::AllowReplacement));
        assert!(!default_flags.contains(zbus::fdo::RequestNameFlags::ReplaceExisting));
        assert!(default_flags.contains(zbus::fdo::RequestNameFlags::DoNotQueue));

        let replace_policy = NameRequestPolicy::for_cli(true);
        assert_eq!(
            replace_policy,
            NameRequestPolicy {
                allow_replacement: true,
                replace_existing: true,
                do_not_queue: true,
            }
        );
        let replace_flags = replace_policy.flags();
        assert!(replace_flags.contains(zbus::fdo::RequestNameFlags::AllowReplacement));
        assert!(replace_flags.contains(zbus::fdo::RequestNameFlags::ReplaceExisting));
        assert!(replace_flags.contains(zbus::fdo::RequestNameFlags::DoNotQueue));

        let empty_flags = NameRequestPolicy {
            allow_replacement: false,
            replace_existing: false,
            do_not_queue: false,
        }
        .flags();
        assert!(empty_flags.is_empty());
    }

    #[tokio::test]
    async fn offline_mode_exits_cleanly_without_host_session_bus() {
        let cli = Cli {
            replace: false,
            offline: true,
            verbose: false,
        };
        run(&cli)
            .await
            .expect("offline mode must exit cleanly without D-Bus/Wayland/PipeWire");
    }

    #[test]
    fn portal_config_and_activation_ini_files_are_valid_and_consistent() {
        let root = workspace_root();

        assert_portal_interfaces(&root);
        assert_portal_routing(&root);
        assert_dbus_activation(&root);
        assert_systemd_unit(&root);
    }

    fn assert_portal_interfaces(root: &Path) {
        let portal_raw =
            std::fs::read_to_string(root.join("data/kylver.portal")).expect("read kylver.portal");
        let portal_ini = parse_ini_strict(&portal_raw).expect("parse data/kylver.portal");
        let portal = portal_ini.get("portal").expect("[portal] section");
        assert_eq!(
            portal.get("DBusName").map(String::as_str),
            Some(PORTAL_BUS_NAME)
        );
        assert_eq!(portal.get("UseIn").map(String::as_str), Some("kylver;"));
        let declared_interfaces: Vec<&str> = portal
            .get("Interfaces")
            .expect("Interfaces key")
            .split(';')
            .filter(|entry| !entry.is_empty())
            .collect();
        assert_eq!(declared_interfaces, PORTAL_INTERFACES);
    }

    fn assert_portal_routing(root: &Path) {
        let conf_raw = std::fs::read_to_string(root.join("data/kylver-portals.conf"))
            .expect("read kylver-portals.conf");
        let conf_ini = parse_ini_strict(&conf_raw).expect("parse data/kylver-portals.conf");
        let preferred = conf_ini.get("preferred").expect("[preferred] section");
        assert_eq!(preferred.get("default").map(String::as_str), Some("gtk"));
        for iface in PORTAL_INTERFACES {
            assert_eq!(
                preferred.get(*iface).map(String::as_str),
                Some(PORTAL_DESKTOP_NAME),
                "expected {iface} to route to {PORTAL_DESKTOP_NAME}"
            );
        }
        for delegated in [
            "org.freedesktop.impl.portal.FileChooser",
            "org.freedesktop.impl.portal.OpenURI",
            "org.freedesktop.impl.portal.Access",
            "org.freedesktop.impl.portal.Background",
            "org.freedesktop.impl.portal.Notification",
        ] {
            assert_eq!(
                preferred.get(delegated).map(String::as_str),
                Some("gtk"),
                "expected {delegated} to delegate to gtk"
            );
        }
    }

    fn assert_dbus_activation(root: &Path) {
        let dbus_raw = std::fs::read_to_string(
            root.join("data/org.freedesktop.impl.portal.desktop.kylver.service"),
        )
        .expect("read D-Bus service file");
        let dbus_ini = parse_ini_strict(&dbus_raw).expect("parse D-Bus portal activation service");
        let dbus_svc = dbus_ini
            .get("D-BUS Service")
            .expect("[D-BUS Service] section");
        assert_eq!(
            dbus_svc.get("Name").map(String::as_str),
            Some(PORTAL_BUS_NAME)
        );
        assert_eq!(
            dbus_svc.get("Exec").map(String::as_str),
            Some("/usr/bin/kylver-portal")
        );
        assert_eq!(
            dbus_svc.get("SystemdService").map(String::as_str),
            Some("xdg-desktop-portal-kylver.service")
        );
    }

    fn assert_systemd_unit(root: &Path) {
        let systemd_raw =
            std::fs::read_to_string(root.join("systemd/xdg-desktop-portal-kylver.service"))
                .expect("read systemd user unit");
        let mut envs = Vec::new();
        let mut non_env_lines = Vec::new();
        let mut in_service = false;
        for line in systemd_raw.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with('[') && trimmed.ends_with(']') {
                in_service = trimmed == "[Service]";
            }
            if in_service && let Some(val) = trimmed.strip_prefix("Environment=") {
                envs.push(val.to_owned());
            } else {
                non_env_lines.push(line);
            }
        }
        assert!(
            envs.iter().any(|v| v == "MALLOC_ARENA_MAX=2"),
            "xdg-desktop-portal-kylver.service must set MALLOC_ARENA_MAX=2"
        );
        assert!(
            envs.iter().any(|v| v == "MALLOC_MMAP_THRESHOLD_=131072"),
            "xdg-desktop-portal-kylver.service must set MALLOC_MMAP_THRESHOLD_=131072"
        );
        let systemd_ini = parse_ini_strict(&non_env_lines.join("\n"))
            .expect("parse xdg-desktop-portal-kylver.service");
        let unit = systemd_ini.get("Unit").expect("[Unit] section");
        assert_eq!(
            unit.get("PartOf").map(String::as_str),
            Some("graphical-session.target")
        );
        assert_eq!(
            unit.get("After").map(String::as_str),
            Some("graphical-session.target kylver.service pipewire.service")
        );
        assert_eq!(
            unit.get("ConditionEnvironment").map(String::as_str),
            Some("WAYLAND_DISPLAY")
        );
        let service = systemd_ini.get("Service").expect("[Service] section");
        assert_eq!(service.get("Type").map(String::as_str), Some("dbus"));
        assert_eq!(
            service.get("BusName").map(String::as_str),
            Some(PORTAL_BUS_NAME)
        );
        assert_eq!(
            service.get("ExecStart").map(String::as_str),
            Some("/usr/bin/kylver-portal")
        );
        assert_eq!(
            service.get("Restart").map(String::as_str),
            Some("on-failure")
        );
        assert_eq!(service.get("RestartSec").map(String::as_str), Some("1"));
        assert_eq!(
            service.get("Slice").map(String::as_str),
            Some("session.slice")
        );
    }
}
