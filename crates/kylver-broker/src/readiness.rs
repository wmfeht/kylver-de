// SPDX-License-Identifier: MIT

use std::path::Path;
use std::time::Duration;

use kylver_protocol::ipc::{
    broker::{TrustedExecutable, readiness_path},
    default_socket_path,
};
use tokio::time::timeout;

use kylver_broker::binding::{self, AtSpiSnapshot, GrantedWindow};
use kylver_protocol::automation::{
    DoctorAutomationReport, Isolation, MAX_INLINE_PNG_BYTES, VERSION,
};
use zbus::{
    Address, Connection, Proxy, address::Transport, connection::Builder, proxy::MethodFlags,
};

pub struct SessionReadiness {
    pub compositor_ready: bool,
    pub expires_in_s: u64,
    pub isolation: Isolation,
}

pub fn report(expires_in_s: u64, isolation: Isolation) -> DoctorAutomationReport {
    let (compositor_ready, (bus_reachable, registry_reachable)) = probe().unwrap_or_default();
    let snapshot = AtSpiSnapshot {
        bus_reachable,
        registry_reachable,
        windows: Vec::new(),
    };
    report_with_windows(
        SessionReadiness {
            compositor_ready,
            expires_in_s,
            isolation,
        },
        &[],
        &snapshot,
    )
}

pub struct LiveReadinessFlags {
    pub granted: Vec<String>,
    pub delivery_modes: Vec<kylver_protocol::automation::Delivery>,
    pub private_exports: bool,
    pub foreground_input: bool,
    pub physical_abort: bool,
}

pub fn report_with_windows(
    session: SessionReadiness,
    granted: &[GrantedWindow],
    snapshot: &AtSpiSnapshot,
) -> DoctorAutomationReport {
    report_live(
        session,
        LiveReadinessFlags {
            granted: Vec::new(),
            delivery_modes: Vec::new(),
            private_exports: false,
            foreground_input: false,
            physical_abort: false,
        },
        granted,
        snapshot,
    )
}

pub fn report_live(
    session: SessionReadiness,
    flags: LiveReadinessFlags,
    granted: &[GrantedWindow],
    snapshot: &AtSpiSnapshot,
) -> DoctorAutomationReport {
    let windows = binding::classify_windows(granted, snapshot)
        .into_iter()
        .map(|item| item.readiness)
        .collect();
    DoctorAutomationReport {
        compositor_ready: session.compositor_ready,
        version: VERSION,
        isolation: session.isolation,
        granted: flags.granted,
        expires_in_s: session.expires_in_s,
        atspi_bus: snapshot.bus_reachable,
        atspi_registry: snapshot.registry_reachable,
        delivery_modes: flags.delivery_modes,
        max_inline_png_bytes: MAX_INLINE_PNG_BYTES,
        private_exports: flags.private_exports,
        foreground_input: flags.foreground_input,
        physical_abort: flags.physical_abort,
        windows,
    }
}

fn probe() -> Option<(bool, (bool, bool))> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .ok()?;
    runtime.block_on(async {
        let path = readiness_path(&default_socket_path());
        let (compositor, atspi) = tokio::join!(
            compositor_ready(&path, TrustedExecutable::sibling("kylver", None)),
            timeout(Duration::from_millis(500), accessibility())
        );
        Some((compositor, atspi.ok().flatten().unwrap_or_default()))
    })
}

async fn compositor_ready(path: &Path, executable: Option<TrustedExecutable>) -> bool {
    let Some(executable) = executable else {
        return false;
    };
    matches!(
        timeout(
            Duration::from_millis(500),
            kylver_broker::scene::readiness(path, &executable)
        )
        .await,
        Ok(Some((_, true)))
    )
}

async fn connect(address: Address) -> Option<Connection> {
    if !matches!(address.transport(), Transport::Unix(_)) {
        return None;
    }
    Builder::address(address).ok()?.build().await.ok()
}

async fn accessibility() -> Option<(bool, bool)> {
    let session = connect(Address::session().ok()?).await?;
    let bus = Proxy::new(&session, "org.a11y.Bus", "/org/a11y/bus", "org.a11y.Bus")
        .await
        .ok()?;
    let address: String = bus
        .call_with_flags("GetAddress", MethodFlags::NoAutoStart.into(), &())
        .await
        .ok()??;
    let atspi = connect(address.parse().ok()?).await?;
    let registry = registry_running(&atspi).await.unwrap_or(false);
    Some((true, registry))
}

async fn registry_running(bus: &Connection) -> zbus::Result<bool> {
    zbus::fdo::DBusProxy::new(bus)
        .await?
        .name_has_owner("org.a11y.atspi.Registry".try_into()?)
        .await
        .map_err(Into::into)
}

#[cfg(test)]
mod tests {
    use super::*;
    use kylver_protocol::ipc::broker::READY;
    use tokio::{io::AsyncWriteExt, net::UnixListener};

    async fn sample(expected: &Path, marker: &[u8]) -> bool {
        let dir = tempfile::tempdir().expect("private directory");
        let socket = dir.path().join("readiness");
        let listener = UnixListener::bind(&socket).expect("bind");
        let trusted = TrustedExecutable::sibling("kylver", Some(expected)).expect("fixture binary");
        let send = async {
            let (mut stream, _) = listener.accept().await.expect("accept");
            let _ = stream.write_all(marker).await;
        };
        let (ready, ()) = tokio::join!(compositor_ready(&socket, Some(trusted)), send);
        ready
    }

    #[tokio::test]
    async fn broker_readiness_authenticates_compositor_and_exact_marker() {
        let exe = std::env::current_exe().expect("test binary");
        assert!(sample(&exe, READY).await);
        assert!(!sample(Path::new("/usr/bin/false"), READY).await);
        assert!(!sample(&exe, &[]).await);
        assert!(!sample(&exe, &[READY, b"other"].concat()).await);
        assert!(!sample(&exe, &READY[1..]).await);
    }

    fn coverage_fixture() -> (Vec<GrantedWindow>, AtSpiSnapshot) {
        use std::num::NonZeroU32;

        use kylver_broker::binding::{AtSpiControl, AtSpiWindow};

        let bounds = [0.0, 0.0, 800.0, 600.0];
        let win = |target: &str, pid: u32, app_id: &str| GrantedWindow {
            target: target.to_owned(),
            pid: NonZeroU32::new(pid).expect("pid"),
            generation: 1,
            expected_generation: 1,
            app_id: Some(app_id.to_owned()),
            bounds_logical: bounds,
            window_geometry_offset: [0.0, 0.0],
        };
        let tree =
            |pid: u32, app_id: &str, controls: Vec<AtSpiControl>, ambiguous: bool| AtSpiWindow {
                bus_name: format!(":1.{pid}"),
                object_path: format!("/win/{pid}"),
                pid: NonZeroU32::new(pid).expect("pid"),
                generation: 1,
                app_id: Some(app_id.to_owned()),
                bounds_window_relative: Some(bounds),
                controls,
                ambiguous_subtree: ambiguous,
            };
        let granted = vec![
            win("w-complete", 10, "org.example.App"),
            win("w-frame", 20, "Chromium"),
            win("w-ambiguous", 30, "org.mozilla.firefox"),
            win("w-absent", 40, "org.example.Missing"),
        ];
        let snapshot = AtSpiSnapshot::available(vec![
            tree(
                10,
                "org.example.App",
                vec![AtSpiControl {
                    object_path: "/win/10/btn".to_owned(),
                    role: "push button".to_owned(),
                    name: None,
                    actionable: true,
                    bounds_window_relative: Some([10.0, 10.0, 100.0, 32.0]),
                }],
                false,
            ),
            tree(
                20,
                "Chromium",
                vec![AtSpiControl {
                    object_path: "/win/20/frame".to_owned(),
                    role: "frame".to_owned(),
                    name: None,
                    actionable: false,
                    bounds_window_relative: Some(bounds),
                }],
                false,
            ),
            tree(30, "org.mozilla.firefox", Vec::new(), true),
        ]);
        (granted, snapshot)
    }

    #[test]
    fn report_with_windows_classifies_all_four_coverage_variants() {
        use kylver_broker::binding::{PATH_ANNOTATED_CAPTURE, PATH_POINTER, PATH_SEMANTIC};
        use kylver_protocol::automation::Coverage;

        let empty = report_with_windows(
            SessionReadiness {
                compositor_ready: true,
                expires_in_s: 60,
                isolation: Isolation::Sandboxed,
            },
            &[],
            &AtSpiSnapshot::unavailable(),
        );
        assert_eq!(
            (
                empty.windows.is_empty(),
                empty.granted.is_empty(),
                empty.delivery_modes.is_empty(),
                empty.compositor_ready,
                empty.atspi_bus,
                empty.atspi_registry,
            ),
            (true, true, true, true, false, false)
        );

        let (granted, snapshot) = coverage_fixture();
        let report = report_with_windows(
            SessionReadiness {
                compositor_ready: true,
                expires_in_s: 45,
                isolation: Isolation::Sandboxed,
            },
            &granted,
            &snapshot,
        );
        assert_eq!(
            (
                report.atspi_bus,
                report.atspi_registry,
                report.granted.is_empty(),
                report.delivery_modes.is_empty(),
                report.private_exports,
                report.foreground_input,
                report.physical_abort,
            ),
            (true, true, true, true, false, false, false)
        );
        let summary: Vec<_> = report
            .windows
            .iter()
            .map(|w| (w.coverage, w.bounds_usable, w.paths.clone()))
            .collect();
        assert_eq!(
            summary,
            vec![
                (
                    Coverage::Complete,
                    true,
                    vec![
                        PATH_SEMANTIC.to_owned(),
                        PATH_ANNOTATED_CAPTURE.to_owned(),
                        PATH_POINTER.to_owned(),
                    ],
                ),
                (Coverage::FrameOnly, true, vec![PATH_POINTER.to_owned()]),
                (Coverage::Ambiguous, false, Vec::new()),
                (Coverage::Unreachable, false, Vec::new()),
            ]
        );
    }
}
