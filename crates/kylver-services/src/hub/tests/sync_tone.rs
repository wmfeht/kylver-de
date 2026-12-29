// SPDX-License-Identifier: MIT

use super::*;
use kylver_tokens::ThemeTone;

#[test]
fn appearance_theme_variant_change_updates_sync_tone_and_requests_resync() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = ServicePaths::in_dir(dir.path());
    let hub = ServiceHub::with_paths(paths.clone());
    let base = hub.apply_theme_preset("nord").expect("set nord");
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    *hub.inner.sync_trigger_tx.lock().expect("sync trigger") = Some(tx);

    // Changing an inactive preset's variant does not alter the active sync tone or re-sync.
    hub.update_config(|cfg| {
        cfg.theme_variants
            .insert("kylver-light".into(), ThemeTone::Lighter);
    })
    .expect("save inactive variant");
    assert_eq!(hub.sync().default_tone(), ThemeTone::Default);
    assert_eq!(hub.sync_runtime_inputs().tone, Some(ThemeTone::Default));
    assert!(rx.try_recv().is_err());

    // Changing the active preset's variant updates sync default tone, keeps tokens untinted,
    // and requests a background sync pass.
    hub.update_config(|cfg| {
        cfg.theme_variants
            .insert("nord".into(), ThemeTone::Contrast);
    })
    .expect("save active variant");
    assert_eq!(hub.sync().default_tone(), ThemeTone::Contrast);
    let inputs = hub.sync_runtime_inputs();
    assert_eq!(inputs.tone, Some(ThemeTone::Contrast));
    assert_eq!(inputs.tokens, base.tokens);
    assert_eq!(rx.try_recv(), Ok(false));

    // Previewing another theme with a different variant must not alter the committed sync tone.
    hub.preview_theme_preset(Some("kylver-light"))
        .expect("preview light");
    assert_eq!(hub.sync().default_tone(), ThemeTone::Contrast);
    assert_eq!(hub.sync_runtime_inputs().tone, Some(ThemeTone::Contrast));
    assert!(rx.try_recv().is_err());

    // Cold restart seeds sync default tone from shell.toml's active theme variant.
    let restarted = ServiceHub::with_paths(paths);
    assert_eq!(restarted.sync().default_tone(), ThemeTone::Contrast);
}
