// SPDX-License-Identifier: MIT

use std::fs;

use kylver_core::{ChromeProvider, WindowDecorationContext};

use super::DecoApp;
use super::sanitized::verify_spec_sanitized;

pub(super) fn switch_pack(app: &mut DecoApp, pack_id: &str) -> Result<(), (String, String)> {
    match app.registry.set_active(pack_id) {
        Ok(canonical) => {
            if app.registry.active_id() != canonical {
                return Err((
                    "pack-active-mismatch".to_owned(),
                    format!("expected {canonical}, got {}", app.registry.active_id()),
                ));
            }
            let spec = app.registry.resolve(&WindowDecorationContext::default());
            verify_spec_sanitized(&spec)
        }
        Err(_) => {
            let spec = app.registry.resolve(&WindowDecorationContext::default());
            verify_spec_sanitized(&spec)
        }
    }
}

pub(super) fn write_dynamic(
    app: &mut DecoApp,
    pack_id: &str,
    corrupt: bool,
    height: i32,
) -> Result<(), (String, String)> {
    let dir_name = pack_id.replace('.', "_");
    let pack_dir = app.user_root.join(dir_name);
    fs::create_dir_all(&pack_dir)
        .map_err(|e| ("mkdir-dynamic".to_owned(), format!("{e}")))?;
    let manifest = format!(
        "id = \"{pack_id}\"\nname = \"{pack_id}\"\nversion = \"0.1.0\"\nkind = \"decoration\"\nentry = \"decoration.luau\"\n"
    );
    fs::write(pack_dir.join("manifest.toml"), manifest)
        .map_err(|e| ("write-manifest".to_owned(), format!("{e}")))?;
    let script = if corrupt {
        "return { titlebar = { button_style = 'invalid' } }".to_owned()
    } else {
        format!("return {{ titlebar = {{ height = {height}, button_side = 'left' }} }}")
    };
    fs::write(pack_dir.join("decoration.luau"), script)
        .map_err(|e| ("write-script".to_owned(), format!("{e}")))?;
    Ok(())
}
