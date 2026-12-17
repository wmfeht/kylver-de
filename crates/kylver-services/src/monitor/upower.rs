// SPDX-License-Identifier: MIT

use super::*;

/// Sets keyboard backlight brightness (`0..=100`) natively over system D-Bus via
/// `org.freedesktop.UPower.KbdBacklight`.
///
/// # Errors
/// Returns an error string if system D-Bus or UPower is unreachable, `GetMaxBrightness()` returns
/// a non-positive value, or `SetBrightness()` fails/times out.
pub async fn set_kbd_backlight_via_upower(percent: u32) -> Result<(), String> {
    let clamped = percent.min(100);
    tokio::time::timeout(UPOWER_KBD_BACKLIGHT_TIMEOUT, async {
        let conn = zbus::Connection::system()
            .await
            .map_err(|err| format!("failed to connect to system D-Bus: {err}"))?;
        let proxy = zbus::Proxy::new(
            &conn,
            UPOWER_KBD_BACKLIGHT_BUS_NAME,
            UPOWER_KBD_BACKLIGHT_OBJECT_PATH,
            UPOWER_KBD_BACKLIGHT_INTERFACE,
        )
        .await
        .map_err(|err| format!("failed to create UPower KbdBacklight proxy: {err}"))?;
        let max_raw: i32 = proxy
            .call("GetMaxBrightness", &())
            .await
            .map_err(|err| format!("UPower KbdBacklight.GetMaxBrightness failed: {err}"))?;
        if max_raw <= 0 {
            return Err(format!(
                "UPower KbdBacklight reported non-positive max brightness ({max_raw})"
            ));
        }
        let target_raw = kbd_percent_to_raw(clamped, u64::try_from(max_raw).unwrap_or(0));
        let target_i32 = i32::try_from(target_raw)
            .unwrap_or(max_raw)
            .clamp(0, max_raw);
        let _: () = proxy
            .call("SetBrightness", &(target_i32,))
            .await
            .map_err(|err| {
                format!("UPower KbdBacklight.SetBrightness({target_i32}) failed: {err}")
            })?;
        Ok(())
    })
    .await
    .map_err(|_| {
        format!(
            "UPower KbdBacklight.SetBrightness timed out after {}s",
            UPOWER_KBD_BACKLIGHT_TIMEOUT.as_secs()
        )
    })?
}

pub(super) fn set_kbd_backlight_via_upower_sync(percent: u32) -> Result<(), String> {
    // Run on a dedicated single-thread Tokio runtime inside a short-lived worker thread so this
    // fallback works safely whether called from synchronous code, `spawn_blocking`, or inside an
    // existing Tokio runtime without panicking on nested `block_on`.
    let handle = std::thread::Builder::new()
        .name("kylver-upower-kbd".to_owned())
        .spawn(move || -> Result<(), String> {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|err| format!("failed to initialize UPower D-Bus runtime: {err}"))?;
            rt.block_on(set_kbd_backlight_via_upower(percent))
        })
        .map_err(|err| format!("failed to spawn UPower keyboard backlight thread: {err}"))?;

    handle
        .join()
        .map_err(|_| "UPower keyboard backlight worker thread panicked".to_owned())?
}
