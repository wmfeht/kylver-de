//! Sandboxed Luau VM (`mlua`), plugin manifest schema, compositor `WindowPose` layout runtime,
//! and live hot-reload filesystem watcher.

pub mod error;
pub mod layout;
pub mod manifest;
pub mod sandbox;
pub mod watcher;
pub mod workflow;

pub use error::LuauError;
pub use layout::{DEFAULT_MASTER_LAYOUT_ID, LayoutPluginRegistry, LuauLayoutPlugin};
pub use manifest::{Capability, DefaultValue, PluginKind, PluginManifest};
pub use sandbox::DEFAULT_LAYOUT_BUDGET;
pub use watcher::{PluginWatcher, ReloadEvent};
pub use workflow::{
    DEFAULT_KEYBINDS_WORKFLOW_ID, LuauWorkflowPlugin, WorkflowContext, WorkflowRegistry,
};

#[cfg(test)]
mod tests {
    use std::path::Path;

    use kylver_core::{
        DecorationStyle, KeyChord, LayoutEngine, LayoutInput, LayoutWindow, Size, WindowId,
    };
    use tempfile::TempDir;

    use super::*;

    fn sample_input(count: usize, master_ratio: f32) -> LayoutInput {
        let windows = (0..count)
            .map(|idx| LayoutWindow {
                id: WindowId((idx + 1) as u64),
                order: idx,
                focused: idx + 1 == count,
                weight: 1.0,
                committed_size: Size::default(),
            })
            .collect();
        LayoutInput {
            output_size: Size::new(1000, 600),
            top_inset: 0,
            outer_gap: 12,
            inner_gap: 10,
            master_ratio,
            focused: if count > 0 {
                Some(WindowId(count as u64))
            } else {
                None
            },
            windows,
        }
    }

    #[test]
    fn bundled_master_layout_plugin_computes_master_stack_poses() {
        let master_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts/master");
        let mut plugin = LuauLayoutPlugin::load_dir(&master_dir).expect("load bundled master");
        assert_eq!(plugin.manifest().id, DEFAULT_MASTER_LAYOUT_ID);

        // 1 window -> full usable area (976x576)
        let poses_1 = plugin
            .compute_poses(&sample_input(1, 0.55))
            .expect("compute 1 window");
        let p1 = poses_1.get(&WindowId(1)).expect("w1 pose");
        assert_eq!(p1.rect.x, 12.0);
        assert_eq!(p1.rect.y, 12.0);
        assert_eq!(p1.rect.width, 976.0);
        assert_eq!(p1.rect.height, 576.0);
        assert_eq!(p1.decorations, DecorationStyle::TilingBorder);

        // 3 windows -> master (531x576) + 2 equal stack windows (435x283 each)
        let poses_3 = plugin
            .compute_poses(&sample_input(3, 0.55))
            .expect("compute 3 windows");
        let m = poses_3.get(&WindowId(1)).expect("master");
        let s1 = poses_3.get(&WindowId(2)).expect("stack 1");
        let s2 = poses_3.get(&WindowId(3)).expect("stack 2");
        assert_eq!(m.rect.width, 531.0);
        assert_eq!(m.rect.height, 576.0);
        assert_eq!(s1.rect.x, 12.0 + 531.0 + 10.0);
        assert_eq!(s1.rect.width, 435.0);
        assert_eq!(s2.rect.width, 435.0);
        assert_eq!(s1.rect.height + 10.0 + s2.rect.height, 576.0);
    }

    #[test]
    fn sandbox_blocks_infinite_loops_via_budget() {
        let tmp = TempDir::new().expect("tempdir");
        let dir = tmp.path().join("hang");
        std::fs::create_dir_all(&dir).expect("mkdir");
        std::fs::write(
            dir.join("manifest.toml"),
            r#"
id = "test.hang"
name = "Hang"
kind = "layout"
entry = "layout.luau"
"#,
        )
        .expect("write manifest");
        std::fs::write(
            dir.join("layout.luau"),
            r#"
return {
    compute = function(ctx)
        while true do end
    end
}
"#,
        )
        .expect("write script");

        let mut plugin =
            LuauLayoutPlugin::load_dir_with_budget(&dir, std::time::Duration::from_millis(10))
                .expect("module loads cleanly");

        let err = plugin
            .compute_poses(&sample_input(1, 0.5))
            .expect_err("infinite loop must abort");
        assert!(matches!(err, LuauError::BudgetExceeded { .. }));
    }

    #[test]
    fn user_override_root_shadows_bundled_plugin_by_id() {
        let tmp = TempDir::new().expect("tempdir");
        let sys_root = tmp.path().join("sys");
        let user_root = tmp.path().join("user");
        std::fs::create_dir_all(sys_root.join("master")).expect("mkdir sys");
        std::fs::create_dir_all(user_root.join("master")).expect("mkdir user");

        let manifest = r#"
id = "kylver.master"
name = "Master"
kind = "layout"
entry = "layout.luau"
"#;
        std::fs::write(sys_root.join("master/manifest.toml"), manifest).expect("write");
        std::fs::write(user_root.join("master/manifest.toml"), manifest).expect("write");

        std::fs::write(
            sys_root.join("master/layout.luau"),
            r#"
return {
    compute = function(ctx)
        local out = {}
        for _, w in ipairs(ctx.windows) do
            out[w.id] = { rect = { x = 1, y = 1, width = 100, height = 100 } }
        end
        return out
    end
}
"#,
        )
        .expect("write sys");

        std::fs::write(
            user_root.join("master/layout.luau"),
            r#"
return {
    compute = function(ctx)
        local out = {}
        for _, w in ipairs(ctx.windows) do
            out[w.id] = { rect = { x = 42, y = 42, width = 500, height = 400 } }
        end
        return out
    end
}
"#,
        )
        .expect("write user");

        let mut reg = LayoutPluginRegistry::discover(vec![sys_root, user_root], None);
        assert!(reg.is_plugin_loaded());
        let poses = reg.compute(&sample_input(1, 0.5)).expect("compute");
        let p = poses.get(&WindowId(1)).expect("w1");
        assert_eq!(p.rect.x, 42.0);
        assert_eq!(p.rect.width, 500.0);
    }

    #[test]
    fn bundled_keybinds_workflow_handles_close_terminal_and_resize() {
        let keybinds_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../workflows/keybinds");
        let plugin = LuauWorkflowPlugin::load_dir(&keybinds_dir).expect("load bundled keybinds");
        assert_eq!(plugin.manifest().id, DEFAULT_KEYBINDS_WORKFLOW_ID);

        let ctx = WorkflowContext {
            terminal: "foot".to_owned(),
            focused_id: Some(WindowId(1)),
            window_count: 2,
            master_ratio: 0.55,
            focused_floating: false,
        };

        let close_actions = plugin
            .trigger(&KeyChord::parse("Mod+W").expect("parse"), &ctx)
            .expect("trigger Mod+W")
            .expect("Mod+W bound");
        assert_eq!(close_actions, vec![kylver_core::Action::CloseFocused]);

        let term_actions = plugin
            .trigger(&KeyChord::parse("Mod+Return").expect("parse"), &ctx)
            .expect("trigger Mod+Return")
            .expect("Mod+Return bound");
        assert_eq!(
            term_actions,
            vec![kylver_core::Action::Spawn {
                program: "foot".to_owned(),
                args: Vec::new(),
            }]
        );

        let resize_actions = plugin
            .trigger(&KeyChord::parse("Mod+Right").expect("parse"), &ctx)
            .expect("trigger Mod+Right")
            .expect("Mod+Right bound");
        assert_eq!(
            resize_actions,
            vec![kylver_core::Action::ResizeFocused { dx: 64.0, dy: 0.0 }]
        );
    }

    #[test]
    fn workflow_denies_undeclared_capabilities() {
        let tmp = TempDir::new().expect("tempdir");
        let dir = tmp.path().join("restricted");
        std::fs::create_dir_all(&dir).expect("mkdir");
        std::fs::write(
            dir.join("manifest.toml"),
            r#"
id = "test.restricted"
name = "Restricted"
kind = "workflow"
entry = "keybinds.luau"
capabilities = ["window.manage"]
"#,
        )
        .expect("write manifest");
        std::fs::write(
            dir.join("keybinds.luau"),
            r#"
local M = {}
function M.setup(kylver)
    kylver.bind("Mod+Return", function(ctx)
        return { kylver.action.spawn(ctx.terminal) }
    end)
end
return M
"#,
        )
        .expect("write script");

        let plugin = LuauWorkflowPlugin::load_dir(&dir).expect("load plugin");
        let ctx = WorkflowContext {
            terminal: "foot".to_owned(),
            focused_id: None,
            window_count: 0,
            master_ratio: 0.55,
            focused_floating: false,
        };

        let err = plugin
            .trigger(&KeyChord::parse("Mod+Return").expect("parse"), &ctx)
            .expect_err("spawn must be denied without process.spawn capability");
        assert!(matches!(
            err,
            LuauError::CapabilityDenied {
                capability: "process.spawn",
                ..
            }
        ));
    }
}
