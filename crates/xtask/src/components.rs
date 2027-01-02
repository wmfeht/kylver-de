// SPDX-License-Identifier: MIT

use std::collections::BTreeSet;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use clap::ValueEnum;

use crate::fs_ops::{
    atomic_install_binary, is_managed_file, path_exists_or_symlink, remove_file_if_present,
};
use crate::render::{UnitRenderParams, render_dbus_service, render_systemd_unit};
use crate::runner::{RECORDER_REQUIRE_LIBAV_ENV, resolve_recorder_require_libav};
use crate::{
    BUNDLED_ASSET_DIRS, EnvPaths, InstallLayout, TaskContext, describe_bundled_assets,
    install_bundled_assets, install_managed_with_warning, reload_units, remove_managed_with_log,
    remove_path_if_present, unit_state_if_disabled_or_masked, validate_bundled_assets,
    warn_if_shadowing_system_install,
};

pub const ASSET_RELOAD_COMMANDS: &[&[&str]] = &[
    &["shell", "reload"],
    &["decoration", "reload"],
    &["layout", "reload"],
    &["theme", "reload"],
    &["workflow", "reload"],
    &["sync", "reload"],
    &["rules", "reload"],
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum BuildProfile {
    Debug,
    Release,
    #[value(name = "release-fast")]
    ReleaseFast,
}

impl BuildProfile {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Debug => "debug",
            Self::Release => "release",
            Self::ReleaseFast => "release-fast",
        }
    }

    #[must_use]
    pub fn bin_subdir(self) -> &'static str {
        match self {
            Self::Debug => "debug",
            Self::Release => "release",
            Self::ReleaseFast => "release-fast",
        }
    }

    #[must_use]
    pub fn cargo_args(self) -> &'static [&'static str] {
        match self {
            Self::Debug => &[],
            Self::Release => &["--release"],
            Self::ReleaseFast => &["--profile", "release-fast"],
        }
    }

    #[must_use]
    pub fn cargo_command_label(self) -> &'static str {
        match self {
            Self::Debug => "cargo build",
            Self::Release => "cargo build --release",
            Self::ReleaseFast => "cargo build --profile release-fast",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, ValueEnum)]
pub enum Component {
    Shell,
    Settings,
    PluginPreview,
    Portal,
    Recorder,
    Broker,
    Ctl,
    Compositor,
    Assets,
}

impl Component {
    pub const ALL: &[Self] = &[
        Self::Compositor,
        Self::Shell,
        Self::Settings,
        Self::PluginPreview,
        Self::Portal,
        Self::Recorder,
        Self::Broker,
        Self::Ctl,
        Self::Assets,
    ];

    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Shell => "shell",
            Self::Settings => "settings",
            Self::PluginPreview => "plugin-preview",
            Self::Portal => "portal",
            Self::Recorder => "recorder",
            Self::Broker => "broker",
            Self::Ctl => "ctl",
            Self::Compositor => "compositor",
            Self::Assets => "assets",
        }
    }

    fn binaries(self) -> impl Iterator<Item = &'static str> {
        let dock = (self == Self::Shell).then_some("kylver-dock");
        self.spec().binary.into_iter().chain(dock)
    }

    #[must_use]
    pub fn spec(self) -> ComponentSpec {
        match self {
            Self::Shell => ComponentSpec {
                binary: Some("kylver-shell"),
                unit: Some(("systemd/kylver-shell.service", "kylver-shell.service", true)),
                dbus: Some((
                    "data/dbus/org.kylver.Notifications.service.in",
                    "org.kylver.Notifications.service",
                )),
                is_assets: false,
            },
            Self::Settings => ComponentSpec::binary_only("kylver-settings"),
            Self::PluginPreview => ComponentSpec::binary_only("kylver-plugin-preview"),
            Self::Portal => ComponentSpec {
                binary: Some("kylver-portal"),
                unit: Some((
                    "systemd/xdg-desktop-portal-kylver.service",
                    "xdg-desktop-portal-kylver.service",
                    true,
                )),
                dbus: Some((
                    "data/org.freedesktop.impl.portal.desktop.kylver.service",
                    "org.freedesktop.impl.portal.desktop.kylver.service",
                )),
                is_assets: false,
            },
            Self::Recorder => ComponentSpec::binary_only("kylver-recorder"),
            Self::Broker => ComponentSpec {
                binary: Some("kylver-broker"),
                unit: Some((
                    "systemd/kylver-broker.service",
                    "kylver-broker.service",
                    false,
                )),
                dbus: None,
                is_assets: false,
            },
            Self::Ctl => ComponentSpec::binary_only("kylverctl"),
            Self::Compositor => ComponentSpec {
                binary: Some("kylver"),
                unit: Some(("systemd/kylver.service", "kylver.service", true)),
                dbus: None,
                is_assets: false,
            },
            Self::Assets => ComponentSpec {
                binary: None,
                unit: None,
                dbus: None,
                is_assets: true,
            },
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ComponentSpec {
    pub binary: Option<&'static str>,
    pub unit: Option<(&'static str, &'static str, bool)>,
    pub dbus: Option<(&'static str, &'static str)>,
    pub is_assets: bool,
}

impl ComponentSpec {
    const fn binary_only(binary: &'static str) -> Self {
        Self {
            binary: Some(binary),
            unit: None,
            dbus: None,
            is_assets: false,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct ComponentInstallPlan<'a> {
    pub components: &'a [Component],
    pub profile: BuildProfile,
    pub skip_build: bool,
    pub repo_root: &'a Path,
    pub source_bin_dir: &'a Path,
    pub layout: &'a InstallLayout,
    pub env_paths: &'a EnvPaths,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct ComponentUninstallPaths<'a> {
    pub bin_dir: &'a Path,
    pub kylver_data_dir: &'a Path,
    pub systemd_user_dir: &'a Path,
    pub dbus_services_dir: &'a Path,
    pub env_paths: &'a EnvPaths,
}

#[derive(Debug, Clone, Copy)]
pub struct StatusPaths<'a> {
    pub bin_dir: &'a Path,
    pub kylver_data_dir: &'a Path,
    pub systemd_user_dir: &'a Path,
    pub system_prefix: &'a Path,
}

#[must_use]
pub fn normalize_components(raw: &[Component]) -> Vec<Component> {
    let unique: BTreeSet<Component> = raw.iter().copied().collect();
    Component::ALL
        .iter()
        .copied()
        .filter(|component| unique.contains(component))
        .collect()
}

#[must_use]
pub fn packages_for_components(components: &[Component]) -> Vec<&'static str> {
    components
        .iter()
        .filter_map(|component| component.spec().binary)
        .collect()
}

pub(crate) fn validate_components(plan: &ComponentInstallPlan<'_>) -> Result<()> {
    for component in plan.components {
        validate_component(*component, plan)?;
    }
    Ok(())
}

fn validate_component(component: Component, plan: &ComponentInstallPlan<'_>) -> Result<()> {
    let spec = component.spec();
    for bin in component.binaries() {
        ensure_built_binary(plan.source_bin_dir, bin, plan.profile)?;
    }
    if let Some((unit_src, _, _)) = spec.unit {
        ensure_source_file(&plan.repo_root.join(unit_src))?;
    }
    if let Some((dbus_src, _)) = spec.dbus {
        ensure_source_file(&plan.repo_root.join(dbus_src))?;
    }
    if spec.is_assets {
        validate_asset_dirs(plan.repo_root)?;
    }
    Ok(())
}

fn ensure_built_binary(source_bin_dir: &Path, bin: &str, profile: BuildProfile) -> Result<()> {
    let bin_path = source_bin_dir.join(bin);
    if !bin_path.is_file() {
        anyhow::bail!(
            "built binary `{bin}` not found at {} (run `{} -p {bin}` or pass --source-bin-dir)",
            bin_path.display(),
            profile.cargo_command_label(),
        );
    }
    Ok(())
}

fn ensure_source_file(path: &Path) -> Result<()> {
    if !path.is_file() {
        anyhow::bail!("required source asset not found at {}", path.display());
    }
    Ok(())
}

fn validate_asset_dirs(repo_root: &Path) -> Result<()> {
    validate_bundled_assets(repo_root)
}

pub(crate) fn install_selected_dry_run(
    plan: &ComponentInstallPlan<'_>,
    out: &mut dyn Write,
    stderr: &mut dyn Write,
) -> Result<()> {
    let packages = packages_for_components(plan.components);
    if !plan.skip_build && !packages.is_empty() {
        let explicit_libav = std::env::var(RECORDER_REQUIRE_LIBAV_ENV).ok();
        let env_prefix = match resolve_recorder_require_libav(&packages, explicit_libav.as_deref())?
        {
            Some(val) => format!("{RECORDER_REQUIRE_LIBAV_ENV}={val} "),
            None => String::new(),
        };
        writeln!(
            out,
            "[dry-run] Would run: {env_prefix}{} -p {} (in {})",
            plan.profile.cargo_command_label(),
            packages.join(" -p "),
            plan.repo_root.display()
        )?;
    }

    let mut needs_daemon_reload = false;
    for component in plan.components {
        needs_daemon_reload |= describe_component_install(*component, plan, out)?;
    }

    if plan.layout.is_local {
        warn_if_shadowing_system_install(plan.layout, plan.env_paths, stderr)?;
    }
    finish_dry_run(plan.components, needs_daemon_reload, plan.env_paths, out)
}

fn describe_component_install(
    component: Component,
    plan: &ComponentInstallPlan<'_>,
    out: &mut dyn Write,
) -> Result<bool> {
    let spec = component.spec();
    for bin in component.binaries() {
        writeln!(
            out,
            "[dry-run] Would install binary: {} -> {} (0755)",
            plan.source_bin_dir.join(bin).display(),
            plan.layout.install_bin_dir.join(bin).display()
        )?;
    }
    let touched_unit = describe_unit_install(spec.unit, plan, out)?;
    if let Some((dbus_src, dbus_name)) = spec.dbus {
        writeln!(
            out,
            "[dry-run] Would install managed D-Bus activation file: {} -> {} (0644)",
            plan.repo_root.join(dbus_src).display(),
            plan.layout.dbus_services_dir.join(dbus_name).display()
        )?;
    }
    if spec.is_assets {
        describe_asset_sync(plan, out)?;
    }
    Ok(touched_unit)
}

fn describe_unit_install(
    unit: Option<(&str, &str, bool)>,
    plan: &ComponentInstallPlan<'_>,
    out: &mut dyn Write,
) -> Result<bool> {
    let Some((unit_src, unit_name, _)) = unit else {
        return Ok(false);
    };
    writeln!(
        out,
        "[dry-run] Would install managed systemd unit: {} -> {} (0644)",
        plan.repo_root.join(unit_src).display(),
        plan.layout.systemd_user_dir.join(unit_name).display()
    )?;
    Ok(true)
}

fn describe_asset_reloads(out: &mut dyn Write) -> Result<()> {
    for cmd in ASSET_RELOAD_COMMANDS {
        writeln!(out, "[dry-run] Would run: kylverctl {}", cmd.join(" "))?;
    }
    Ok(())
}

fn describe_asset_sync(plan: &ComponentInstallPlan<'_>, out: &mut dyn Write) -> Result<()> {
    describe_bundled_assets(plan.repo_root, plan.layout, out)?;
    describe_asset_reloads(out)
}

fn finish_dry_run(
    components: &[Component],
    needs_daemon_reload: bool,
    env_paths: &EnvPaths,
    out: &mut dyn Write,
) -> Result<()> {
    if needs_daemon_reload {
        writeln!(out, "[dry-run] Would run: systemctl --user daemon-reload")?;
    }
    for component in components {
        describe_post_change_action(*component, env_paths, out)?;
    }
    writeln!(out, "[dry-run] Dry run complete; no changes were made.")?;
    Ok(())
}

pub(crate) fn install_selected(
    plan: &ComponentInstallPlan<'_>,
    ctx: &mut TaskContext<'_>,
) -> Result<()> {
    let packages = packages_for_components(plan.components);
    if !plan.skip_build && !packages.is_empty() {
        writeln!(
            ctx.stdout,
            "Building {} ({})...",
            packages.join(", "),
            plan.profile.as_str()
        )?;
        ctx.builder.build(plan.repo_root, plan.profile, &packages)?;
    }

    validate_components(plan)?;

    let mut needs_daemon_reload = false;
    for component in plan.components {
        needs_daemon_reload |= install_component(*component, plan, ctx)?;
    }

    apply_post_change_batch(
        &PostChangeBatch {
            components: plan.components,
            bin_dir: &plan.layout.install_bin_dir,
            systemd_user_dir: &plan.layout.systemd_user_dir,
            needs_daemon_reload,
            is_uninstall: false,
        },
        ctx,
    )?;
    if plan.layout.is_local {
        warn_if_shadowing_system_install(plan.layout, ctx.env_paths, ctx.stderr)?;
    }
    writeln!(ctx.stdout, "Kylver component installation complete.")?;
    Ok(())
}

fn install_component(
    component: Component,
    plan: &ComponentInstallPlan<'_>,
    ctx: &mut TaskContext<'_>,
) -> Result<bool> {
    let spec = component.spec();
    for bin in component.binaries() {
        install_binary_file(plan.source_bin_dir, plan.layout, bin, ctx)?;
    }
    let touched_unit = install_unit_file(spec.unit, plan, ctx)?;
    if let Some((dbus_src, dbus_name)) = spec.dbus {
        install_dbus_file(dbus_src, dbus_name, plan, ctx)?;
    }
    if spec.is_assets {
        sync_component_assets(plan, ctx)?;
    }
    Ok(touched_unit)
}

fn install_binary_file(
    source_bin_dir: &Path,
    layout: &InstallLayout,
    bin: &str,
    ctx: &mut TaskContext<'_>,
) -> Result<()> {
    let src = source_bin_dir.join(bin);
    let dst = layout.install_bin_dir.join(bin);
    writeln!(
        ctx.stdout,
        "Installing binary {} -> {}",
        src.display(),
        dst.display()
    )?;
    atomic_install_binary(&src, &dst)?;
    Ok(())
}

fn install_unit_file(
    unit: Option<(&str, &str, bool)>,
    plan: &ComponentInstallPlan<'_>,
    ctx: &mut TaskContext<'_>,
) -> Result<bool> {
    let Some((unit_src, unit_name, ensure_malloc_tuning)) = unit else {
        return Ok(false);
    };
    let src_path = plan.repo_root.join(unit_src);
    let template = std::fs::read_to_string(&src_path)
        .with_context(|| format!("read systemd template {}", src_path.display()))?;
    let rendered = render_systemd_unit(
        &template,
        &UnitRenderParams {
            bin_dir: &plan.layout.runtime_bin_dir,
            data_dir: &plan.layout.runtime_kylver_data_dir,
            ensure_malloc_tuning,
            ensure_nvidia_vk_workaround: unit_name == "kylver.service",
        },
    );
    install_managed_with_warning(
        &plan.layout.systemd_user_dir.join(unit_name),
        &rendered,
        ctx,
    )?;
    Ok(true)
}

fn install_dbus_file(
    dbus_src: &str,
    dbus_name: &str,
    plan: &ComponentInstallPlan<'_>,
    ctx: &mut TaskContext<'_>,
) -> Result<()> {
    let src_path = plan.repo_root.join(dbus_src);
    let template = std::fs::read_to_string(&src_path)
        .with_context(|| format!("read D-Bus template {}", src_path.display()))?;
    let rendered = render_dbus_service(&template, &plan.layout.runtime_bin_dir);
    install_managed_with_warning(
        &plan.layout.dbus_services_dir.join(dbus_name),
        &rendered,
        ctx,
    )
}

fn sync_component_assets(plan: &ComponentInstallPlan<'_>, ctx: &mut TaskContext<'_>) -> Result<()> {
    install_bundled_assets(plan.repo_root, plan.layout, ctx)
}

pub(crate) fn uninstall_selected_dry_run(
    components: &[Component],
    paths: &ComponentUninstallPaths<'_>,
    out: &mut dyn Write,
) -> Result<()> {
    let mut needs_daemon_reload = false;
    for component in components {
        needs_daemon_reload |= describe_component_uninstall(*component, paths, out)?;
    }
    finish_dry_run(components, needs_daemon_reload, paths.env_paths, out)
}

fn describe_component_uninstall(
    component: Component,
    paths: &ComponentUninstallPaths<'_>,
    out: &mut dyn Write,
) -> Result<bool> {
    let spec = component.spec();
    for bin in component.binaries() {
        writeln!(
            out,
            "[dry-run] Would remove binary: {}",
            paths.bin_dir.join(bin).display()
        )?;
    }
    let touched_unit = describe_unit_removal(spec.unit, paths, out)?;
    if let Some((_, dbus_name)) = spec.dbus {
        writeln!(
            out,
            "[dry-run] Would remove managed D-Bus activation file: {}",
            paths.dbus_services_dir.join(dbus_name).display()
        )?;
    }
    if spec.is_assets {
        describe_asset_removal(paths.kylver_data_dir, out)?;
    }
    Ok(touched_unit)
}

fn describe_unit_removal(
    unit: Option<(&str, &str, bool)>,
    paths: &ComponentUninstallPaths<'_>,
    out: &mut dyn Write,
) -> Result<bool> {
    let Some((_, unit_name, _)) = unit else {
        return Ok(false);
    };
    writeln!(
        out,
        "[dry-run] Would remove managed systemd unit: {}",
        paths.systemd_user_dir.join(unit_name).display()
    )?;
    Ok(true)
}

fn describe_asset_removal(kylver_data_dir: &Path, out: &mut dyn Write) -> Result<()> {
    for (_, dest_subdir) in BUNDLED_ASSET_DIRS {
        writeln!(
            out,
            "[dry-run] Would remove asset directory: {}",
            kylver_data_dir.join(dest_subdir).display()
        )?;
    }
    writeln!(
        out,
        "[dry-run] Would remove reference input config: {}",
        kylver_data_dir.join("input.toml").display()
    )?;
    writeln!(
        out,
        "[dry-run] Would remove license directory: {}",
        kylver_data_dir.join("licenses").display()
    )?;
    describe_asset_reloads(out)
}

pub(crate) fn uninstall_selected(
    components: &[Component],
    paths: &ComponentUninstallPaths<'_>,
    ctx: &mut TaskContext<'_>,
) -> Result<()> {
    let mut needs_daemon_reload = false;
    for component in components {
        needs_daemon_reload |= uninstall_component(*component, paths, ctx)?;
    }
    apply_post_change_batch(
        &PostChangeBatch {
            components,
            bin_dir: paths.bin_dir,
            systemd_user_dir: paths.systemd_user_dir,
            needs_daemon_reload,
            is_uninstall: true,
        },
        ctx,
    )?;
    writeln!(ctx.stdout, "Kylver component uninstall complete.")?;
    Ok(())
}

fn uninstall_component(
    component: Component,
    paths: &ComponentUninstallPaths<'_>,
    ctx: &mut TaskContext<'_>,
) -> Result<bool> {
    let spec = component.spec();
    for bin in component.binaries() {
        remove_binary_if_present(&paths.bin_dir.join(bin), ctx)?;
    }
    let touched_unit = if let Some((_, unit_name, _)) = spec.unit {
        remove_managed_with_log(&paths.systemd_user_dir.join(unit_name), ctx)?;
        true
    } else {
        false
    };
    if let Some((_, dbus_name)) = spec.dbus {
        remove_managed_with_log(&paths.dbus_services_dir.join(dbus_name), ctx)?;
    }
    if spec.is_assets {
        remove_asset_dirs(paths.kylver_data_dir, ctx)?;
    }
    Ok(touched_unit)
}

fn remove_binary_if_present(path: &Path, ctx: &mut TaskContext<'_>) -> Result<()> {
    if remove_file_if_present(path)? {
        writeln!(ctx.stdout, "Removed binary {}", path.display())?;
    }
    Ok(())
}

fn remove_asset_dirs(kylver_data_dir: &Path, ctx: &mut TaskContext<'_>) -> Result<()> {
    for (_, dest_subdir) in BUNDLED_ASSET_DIRS {
        remove_path_if_present(&kylver_data_dir.join(dest_subdir), "asset directory", ctx)?;
    }
    remove_path_if_present(
        &kylver_data_dir.join("input.toml"),
        "reference input config",
        ctx,
    )?;
    remove_path_if_present(&kylver_data_dir.join("licenses"), "license directory", ctx)?;
    Ok(())
}

struct PostChangeBatch<'a> {
    components: &'a [Component],
    bin_dir: &'a Path,
    systemd_user_dir: &'a Path,
    needs_daemon_reload: bool,
    is_uninstall: bool,
}

fn apply_post_change_batch(batch: &PostChangeBatch<'_>, ctx: &mut TaskContext<'_>) -> Result<()> {
    if batch.needs_daemon_reload {
        reload_units(ctx)?;
    }
    for component in batch.components {
        apply_post_change_action(*component, batch, ctx)?;
    }
    Ok(())
}

fn describe_post_change_action(
    component: Component,
    env_paths: &EnvPaths,
    out: &mut dyn Write,
) -> Result<()> {
    match component {
        Component::Shell => {
            if let (false, Some(reason)) = env_paths.shell_enabled() {
                writeln!(
                    out,
                    "[dry-run] Would skip restarting kylver-shell (disabled via {reason})."
                )?;
            } else {
                writeln!(
                    out,
                    "[dry-run] Would restart kylver-shell (systemctl --user restart kylver-shell.service if active, else kylverctl shell restart unless disabled)"
                )?;
            }
        }
        Component::Portal => writeln!(
            out,
            "[dry-run] Would run: systemctl --user restart xdg-desktop-portal-kylver.service"
        )?,
        Component::Broker => writeln!(
            out,
            "[dry-run] Note: broker changes take effect on next login (kylver pins peer authentication to its sibling kylver-broker path and inode at startup; live broker untouched)."
        )?,
        Component::Compositor => writeln!(
            out,
            "[dry-run] Note: compositor changes take effect on next login (live session untouched)."
        )?,
        Component::Recorder
        | Component::Settings
        | Component::PluginPreview
        | Component::Ctl
        | Component::Assets => {}
    }
    Ok(())
}

fn apply_post_change_action(
    component: Component,
    batch: &PostChangeBatch<'_>,
    ctx: &mut TaskContext<'_>,
) -> Result<()> {
    match component {
        Component::Shell => restart_shell(ctx),
        Component::Portal => restart_unit("xdg-desktop-portal-kylver.service", ctx),
        Component::Broker => report_broker_next_login(batch, ctx),
        Component::Assets => reload_assets(ctx),
        Component::Recorder | Component::Settings | Component::PluginPreview | Component::Ctl => {
            report_next_launch(component, batch.is_uninstall, ctx)
        }
        Component::Compositor => {
            writeln!(
                ctx.stdout,
                "Note: compositor change takes effect on next login; the live session was left running."
            )?;
            Ok(())
        }
    }
}

fn report_broker_next_login(batch: &PostChangeBatch<'_>, ctx: &mut TaskContext<'_>) -> Result<()> {
    if batch.is_uninstall {
        writeln!(
            ctx.stdout,
            "Note: broker revert takes effect on next login; the live broker was left running."
        )?;
        return Ok(());
    }
    // Never restart kylver-broker.service live: kylver pins TrustedExecutable::sibling to the
    // compositor's sibling path and inode at startup, and atomic binary replacement creates a new inode.
    writeln!(
        ctx.stdout,
        "Note: broker change takes effect on next login (kylver pins peer authentication to its sibling kylver-broker path and inode at startup); the live broker was left running."
    )?;
    let local_kylver = batch.bin_dir.join("kylver");
    let sys_prefixes = ctx.env_paths.system_prefixes();
    let active_exec = active_kylver_service_exec_target(batch.systemd_user_dir, &sys_prefixes);
    let matches_local_compositor = batch.components.contains(&Component::Compositor)
        || active_exec.as_deref() == Some(local_kylver.as_path());
    if let Some(sys_prefix) = sys_prefixes
        .iter()
        .find(|prefix| path_exists_or_symlink(&prefix.join("bin/kylver")))
        && !matches_local_compositor
    {
        let sys_kylver = sys_prefix.join("bin/kylver");
        let sys_broker = sys_prefix.join("bin/kylver-broker");
        let active_note = active_exec.as_ref().map_or_else(
            || "no local kylver.service override found".to_owned(),
            |exec| format!("active kylver.service ExecStart targets {}", exec.display()),
        );
        writeln!(
            ctx.stderr,
            "warning: {} pins broker authentication to {} ({active_note}); to run a local kylver-broker override, also install the compositor override (`--only compositor,broker`) and log in again.",
            sys_kylver.display(),
            sys_broker.display(),
        )?;
    }
    Ok(())
}

fn active_kylver_service_exec_target(
    systemd_user_dir: &Path,
    system_prefixes: &[&Path],
) -> Option<PathBuf> {
    let mut candidates = vec![systemd_user_dir.join("kylver.service")];
    for prefix in system_prefixes {
        candidates.push(prefix.join("lib/systemd/user/kylver.service"));
    }
    for unit_path in candidates {
        let Ok(content) = std::fs::read_to_string(&unit_path) else {
            continue;
        };
        if let Some(exec) = parse_exec_start_binary(&content) {
            return Some(exec);
        }
    }
    None
}

fn parse_exec_start_binary(unit_content: &str) -> Option<PathBuf> {
    let mut exec_line = None;
    for line in unit_content.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("ExecStart=") {
            let value = rest.trim();
            exec_line = if value.is_empty() { None } else { Some(value) };
        }
    }
    let raw = exec_line?.trim_start_matches(['-', '@', ':', '+', '!']);
    let token = if let Some(after_quote) = raw.strip_prefix('"') {
        let end = after_quote.find('"')?;
        &after_quote[..end]
    } else {
        raw.split_whitespace().next()?
    };
    (!token.is_empty()).then(|| PathBuf::from(token))
}

fn reload_assets(ctx: &mut TaskContext<'_>) -> Result<()> {
    for cmd in ASSET_RELOAD_COMMANDS {
        trigger_control(cmd, ctx)?;
    }
    Ok(())
}

fn report_next_launch(
    component: Component,
    is_uninstall: bool,
    ctx: &mut TaskContext<'_>,
) -> Result<()> {
    let message = if is_uninstall {
        "reverted to system install on next launch."
    } else {
        "override ready on next launch."
    };
    writeln!(ctx.stdout, "{} {message}", component.as_str())?;
    Ok(())
}

fn restart_shell(ctx: &mut TaskContext<'_>) -> Result<()> {
    if let (false, Some(reason)) = ctx.env_paths.shell_enabled() {
        writeln!(
            ctx.stdout,
            "Skipping kylver-shell restart (disabled via {reason})."
        )?;
        return Ok(());
    }
    let active = ctx
        .systemctl
        .run_user(&["is-active", "kylver-shell.service"])?;
    if active.success {
        return restart_unit("kylver-shell.service", ctx);
    }
    let enabled = ctx
        .systemctl
        .run_user(&["is-enabled", "kylver-shell.service"])?;
    if let Some(state) = unit_state_if_disabled_or_masked(&enabled) {
        writeln!(
            ctx.stdout,
            "Skipping kylver-shell restart (kylver-shell.service is {state})."
        )?;
        return Ok(());
    }
    writeln!(
        ctx.stdout,
        "kylver-shell.service is not active; requesting respawn via `kylverctl shell restart`."
    )?;
    trigger_control(&["shell", "restart"], ctx)
}

fn restart_unit(unit: &str, ctx: &mut TaskContext<'_>) -> Result<()> {
    let outcome = ctx.systemctl.run_user(&["restart", unit])?;
    if outcome.success {
        writeln!(ctx.stdout, "Restarted {unit}.")?;
    } else {
        writeln!(
            ctx.stderr,
            "warning: `systemctl --user restart {unit}` did not succeed: {}",
            outcome.stderr.trim()
        )?;
    }
    Ok(())
}

fn trigger_control(args: &[&str], ctx: &mut TaskContext<'_>) -> Result<()> {
    let outcome = ctx.control.run_kylverctl(args)?;
    if outcome.success {
        writeln!(ctx.stdout, "Ran `kylverctl {}`.", args.join(" "))?;
    } else {
        writeln!(
            ctx.stderr,
            "warning: `kylverctl {}` did not succeed: {}",
            args.join(" "),
            outcome.stderr.trim()
        )?;
    }
    Ok(())
}

pub fn render_status(paths: &StatusPaths<'_>, out: &mut dyn Write) -> Result<()> {
    writeln!(out, "{:<16} {:<46} System", "Component", "Local Override")?;
    for component in Component::ALL {
        render_component_status(*component, paths, out)?;
    }
    Ok(())
}

fn render_component_status(
    component: Component,
    paths: &StatusPaths<'_>,
    out: &mut dyn Write,
) -> Result<()> {
    let spec = component.spec();
    for bin in component.binaries() {
        let sys_bin_dir = paths.system_prefix.join("bin");
        writeln!(
            out,
            "{:<16} {:<46} {}",
            component.as_str(),
            format_path_presence(&paths.bin_dir.join(bin)),
            format_path_presence(&sys_bin_dir.join(bin))
        )?;
    }
    render_unit_status(spec.unit, paths.systemd_user_dir, out)?;
    if spec.is_assets {
        let sys_data_dir = paths.system_prefix.join("share/kylver");
        render_asset_status(paths.kylver_data_dir, &sys_data_dir, out)?;
    }
    Ok(())
}

fn render_unit_status(
    unit: Option<(&str, &str, bool)>,
    systemd_user_dir: &Path,
    out: &mut dyn Write,
) -> Result<()> {
    let Some((_, unit_name, _)) = unit else {
        return Ok(());
    };
    let unit_path = systemd_user_dir.join(unit_name);
    if !path_exists_or_symlink(&unit_path) {
        return Ok(());
    }
    let managed = if is_managed_file(&unit_path).unwrap_or(false) {
        "managed"
    } else {
        "unmanaged"
    };
    writeln!(out, "  {:<14} {} ({managed})", "unit", unit_path.display())?;
    Ok(())
}

fn render_asset_status(
    kylver_data_dir: &Path,
    sys_data_dir: &Path,
    out: &mut dyn Write,
) -> Result<()> {
    writeln!(out, "assets")?;
    for (_, subdir) in BUNDLED_ASSET_DIRS {
        writeln!(
            out,
            "  {:<18} {:<46} {}",
            subdir,
            format_path_presence(&kylver_data_dir.join(subdir)),
            format_path_presence(&sys_data_dir.join(subdir))
        )?;
    }
    Ok(())
}

fn format_path_presence(path: &Path) -> String {
    if path_exists_or_symlink(path) {
        path.display().to_string()
    } else {
        "-".to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::parse_exec_start_binary;
    use std::path::PathBuf;

    #[test]
    fn parse_exec_start_binary_handles_quoted_paths_with_spaces_and_fallbacks() {
        assert_eq!(
            parse_exec_start_binary("[Service]\nExecStart=/usr/bin/kylver --session\n"),
            Some(PathBuf::from("/usr/bin/kylver"))
        );
        assert_eq!(
            parse_exec_start_binary(
                "[Service]\nExecStart=\"/opt/my apps/kylver\" --external-shell\n"
            ),
            Some(PathBuf::from("/opt/my apps/kylver"))
        );
        assert_eq!(
            parse_exec_start_binary(
                "[Service]\nExecStart=-\"/home/test user/.local/bin/kylver\" --session\n"
            ),
            Some(PathBuf::from("/home/test user/.local/bin/kylver"))
        );
        assert_eq!(
            parse_exec_start_binary("[Service]\nExecStart=/usr/bin/kylver --msg \"a b\"\n"),
            Some(PathBuf::from("/usr/bin/kylver"))
        );
        assert_eq!(
            parse_exec_start_binary("[Service]\nExecStart=\"\" --session\n"),
            None
        );
        assert_eq!(
            parse_exec_start_binary("[Service]\nExecStart=\"/opt/my apps/kylver\n"),
            None
        );
        assert_eq!(
            parse_exec_start_binary(
                "[Service]\nExecStart=/usr/bin/old\nExecStart=\nExecStart=/usr/bin/new --flag\n"
            ),
            Some(PathBuf::from("/usr/bin/new"))
        );
        assert_eq!(
            parse_exec_start_binary("[Service]\nExecStart=/usr/bin/old\nExecStart=\n"),
            None
        );
    }
}
