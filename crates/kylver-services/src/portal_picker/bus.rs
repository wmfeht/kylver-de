// SPDX-License-Identifier: MIT

//! Session bus registration and shutdown for the picker.
use super::*;
use std::time::Duration;
use zbus::fdo::RequestNameFlags;
use zbus::names::WellKnownName;

async fn claim_name(conn: &Connection) -> Option<WellKnownName<'static>> {
    if let (Ok(dbus), Ok(well_known)) = (
        DBusProxy::new(conn).await,
        WellKnownName::try_from(PORTAL_PICKER_BUS_NAME),
    ) {
        let flags = RequestNameFlags::ReplaceExisting | RequestNameFlags::AllowReplacement;
        match dbus.request_name(well_known.clone(), flags).await {
            Ok(_) => {
                tracing::info!("exported {PORTAL_PICKER_BUS_NAME} at {PORTAL_PICKER_OBJECT_PATH}");
                Some(well_known)
            }
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "failed to claim {PORTAL_PICKER_BUS_NAME} on session D-Bus"
                );
                None
            }
        }
    } else {
        None
    }
}

async fn wait_for_stop(inner: &PortalPickerInner, running: &AtomicBool) {
    while running.load(Ordering::Acquire) && !inner.stopped.load(Ordering::Acquire) {
        let notified = inner.stop_notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if inner.stopped.load(Ordering::Acquire) {
            break;
        }
        tokio::select! {
            () = &mut notified => break,
            () = tokio::time::sleep(Duration::from_millis(250)) => {}
        }
    }
}

pub(super) async fn serve(inner: Arc<PortalPickerInner>, running: Arc<AtomicBool>) {
    if !running.load(Ordering::Acquire) || inner.stopped.load(Ordering::Acquire) {
        return;
    }
    let conn = match Connection::session().await {
        Ok(c) => c,
        Err(err) => {
            tracing::debug!(
                error = %err,
                "session D-Bus unavailable; org.kylver.Shell.PortalPicker offline"
            );
            return;
        }
    };
    if !running.load(Ordering::Acquire) || inner.stopped.load(Ordering::Acquire) {
        return;
    }

    let iface = PortalPickerDbusInterface {
        inner: Arc::clone(&inner),
    };
    if let Err(err) = conn
        .object_server()
        .at(PORTAL_PICKER_OBJECT_PATH, iface)
        .await
    {
        tracing::warn!(
            error = %err,
            "failed to export /org/kylver/Shell/PortalPicker on session D-Bus"
        );
        return;
    }

    let claimed_name = claim_name(&conn).await;
    wait_for_stop(&inner, &running).await;
    if let (Some(well_known), Ok(dbus)) = (claimed_name, DBusProxy::new(&conn).await) {
        let _ = dbus.release_name(well_known).await;
    }
    let _ = conn
        .object_server()
        .remove::<PortalPickerDbusInterface, _>(PORTAL_PICKER_OBJECT_PATH)
        .await;
}
