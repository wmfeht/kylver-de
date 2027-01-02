// SPDX-License-Identifier: MIT

mod broker_automation;
mod clipboard_history;
mod compositor_core;
mod config_theme_tz;
mod core_decorations;
mod core_overview;
mod desktop_luau_elm;
mod desktop_mesh_wire;
mod external_sync_hardware;
mod keybinds;
mod launcher_pins;
mod launcher_search_routes;
mod luau_extensions;
mod luau_other_layouts;
mod luau_scroll;
mod luau_workflows;
mod notification_store;
mod notifications_rules_markup;
mod pipewire_audio_routing;
mod polkit_pam_picker;
mod polkit_pam_session;
mod protocol_ipc;
mod services_stateful_misc;
mod shm_ring;
mod spring_reconciler;
mod tokens_loader;

use tear_host::{ErasedTest, serve_tests};

fn main() {
    let tests: Vec<Box<dyn ErasedTest>> = vec![
        Box::new(compositor_core::CompositorCoreTest),
        Box::new(luau_scroll::LuauScrollTest),
        Box::new(luau_extensions::LuauExtensionsTest),
        Box::new(notification_store::NotificationStoreTest),
        Box::new(notifications_rules_markup::NotificationsRulesMarkupTest),
        Box::new(launcher_pins::LauncherPinsTest),
        Box::new(launcher_search_routes::LauncherSearchRoutesTest),
        Box::new(config_theme_tz::ConfigThemeTzTest),
        Box::new(services_stateful_misc::ServicesStatefulMiscTest),
        Box::new(spring_reconciler::SpringReconcilerTest),
        Box::new(clipboard_history::ClipboardHistoryTest),
        Box::new(shm_ring::ShmRingTest),
        Box::new(keybinds::KeybindsTest),
        Box::new(tokens_loader::TokensLoaderTest),
        Box::new(core_decorations::CoreDecorationsTest),
        Box::new(core_overview::CoreOverviewTest),
        Box::new(desktop_luau_elm::DesktopLuauElmTest),
        Box::new(desktop_mesh_wire::DesktopMeshWireTest),
        Box::new(protocol_ipc::ProtocolIpcTest),
        Box::new(luau_other_layouts::LuauOtherLayoutsTest),
        Box::new(luau_workflows::LuauWorkflowsTest),
        Box::new(pipewire_audio_routing::PipeWireAudioRoutingTest),
        Box::new(polkit_pam_picker::PolkitPamPickerTest),
        Box::new(polkit_pam_session::PolkitPamSessionTest),
        Box::new(external_sync_hardware::ExternalSyncHardwareTest),
        Box::new(broker_automation::BrokerAutomationTest),
    ];
    if let Err(err) = serve_tests(tests) {
        eprintln!("kylver-tear-models host error: {err}");
        std::process::exit(1);
    }
}
