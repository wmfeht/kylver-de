// SPDX-License-Identifier: MIT

use std::io::Cursor;
use std::path::Path;

use anyhow::{Context, Result, bail};
use image::{ImageFormat, RgbaImage};
use kylver_kit::fonts::shell_fonts;
use kylver_shell_core::ComponentHost;
use kylver_shell_harness::render_runtime;
use rune::{Env, FontSmoothing, Key, KeyEvent, Mods, Runtime};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::cli::CliConfig;
use crate::host::PreviewApp;
use crate::view::{build_component_host, preview_view};

const MAX_SCRIPT_BYTES: u64 = 1024 * 1024;

#[derive(Debug, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum ScriptStep {
    Move {
        x: f32,
        y: f32,
    },
    Click {
        x: f32,
        y: f32,
    },
    ClickKey {
        key: String,
    },
    Key {
        key: String,
    },
    Wait {
        secs: f64,
    },
    Action {
        name: String,
        arg: Option<String>,
    },
    Step,
    Advance {
        ms: u64,
    },
    Activate {
        node: String,
        tag: Option<String>,
    },
    Service {
        source: String,
        #[serde(default = "default_true")]
        available: bool,
        #[serde(default)]
        value: Value,
    },
    Reload,
}

const fn default_true() -> bool {
    true
}

pub fn run_headless(cli: &CliConfig) -> Result<()> {
    let app = PreviewApp::from_cli(cli)?;
    let viewport = cli.viewport_size;
    let scale = cli.scale;
    let (host, telemetry) = build_component_host(app);

    let mut runtime = Runtime::new(host, preview_view, viewport, Env::new(true, scale));
    runtime.set_font_smoothing(FontSmoothing::Off);
    if !cli.embedded_fonts {
        let (sans, mono) = shell_fonts().app_families();
        runtime.set_font_families(sans, mono);
    }

    let passes = if cli.headless.settle { 6 } else { 3 };
    settle(&mut runtime, passes);

    if let Some(script_path) = cli.headless.script.as_deref() {
        apply_script(&mut runtime, script_path)?;
        settle(&mut runtime, passes);
    }

    if let Some(tree_path) = cli.headless.tree.as_deref() {
        let tree_json = build_tree_json(&runtime, &telemetry);
        write_file_parent(tree_path)?;
        std::fs::write(tree_path, serde_json::to_vec_pretty(&tree_json)?)
            .with_context(|| format!("failed to write --tree output {}", tree_path.display()))?;
    }

    if let Some(trace_path) = cli.trace_out.as_deref() {
        let mut trace_res: Option<Result<Value, String>> = None;
        let _ = runtime.update_if(|host, _| {
            trace_res = Some(host.component.on_command(
                "desktop_trace_json",
                &[],
                &host.dispatcher,
            ));
            false
        });
        let trace_json = trace_res
            .unwrap_or_else(|| Err("trace command did not run".to_owned()))
            .map_err(|err| anyhow::anyhow!("failed to export desktop trace: {err}"))?;
        write_file_parent(trace_path)?;
        std::fs::write(trace_path, serde_json::to_vec_pretty(&trace_json)?)
            .with_context(|| format!("failed to write --trace-out {}", trace_path.display()))?;
    }

    if let Some(snap_path) = cli.headless.snap.as_deref() {
        let (mut img, _report) = render_runtime(&runtime, viewport, scale)?;
        if let Some(crop_spec) = cli.headless.crop.as_deref() {
            img = crop_image(&runtime, img, crop_spec, scale)?;
        }
        let mut png = Vec::new();
        img.write_to(&mut Cursor::new(&mut png), ImageFormat::Png)
            .context("encode preview snapshot PNG")?;
        write_file_parent(snap_path)?;
        std::fs::write(snap_path, png)
            .with_context(|| format!("failed to write --snap output {}", snap_path.display()))?;
    }

    Ok(())
}

fn sync_layout_bounds(runtime: &mut Runtime<ComponentHost>) {
    let elements = runtime.elements();
    let find_rect = |key: &str| {
        elements
            .iter()
            .find(|el| el.key.as_deref() == Some(key) && !el.exiting)
            .map(|el| el.rect)
    };
    let mock = find_rect("preview-chrome-window");
    let toolbar_h = find_rect("preview-toolbar").map_or(0.0, |r| r[3]);
    let banner_h = find_rect("preview-diagnostics-banner").map_or(0.0, |r| r[3]);
    let args = if let Some(r) = mock {
        vec![
            r[0].to_string(),
            r[1].to_string(),
            r[2].to_string(),
            r[3].to_string(),
            toolbar_h.to_string(),
            banner_h.to_string(),
        ]
    } else {
        vec![
            "0".to_owned(),
            "0".to_owned(),
            "0".to_owned(),
            "0".to_owned(),
            toolbar_h.to_string(),
            banner_h.to_string(),
        ]
    };
    let _ = runtime.update_if(|host, _| {
        let _ = host
            .component
            .on_command("layout_bounds", &args, &host.dispatcher);
        false
    });
}

fn settle(runtime: &mut Runtime<ComponentHost>, passes: usize) {
    let mut t = 0.0_f64;
    for _ in 0..passes {
        t += 0.016;
        let _ = runtime.update_if(|host, _| {
            host.component
                .on_command("poll", &[t.to_string()], &host.dispatcher)
                .ok()
                .and_then(|v| v.get("changed").and_then(Value::as_bool))
                .unwrap_or(false)
        });
        let _ = runtime.frame(0.016);
    }
    sync_layout_bounds(runtime);
}

fn apply_script(runtime: &mut Runtime<ComponentHost>, path: &Path) -> Result<()> {
    let raw = kylver_services::io_host::read_regular_file_utf8(path, MAX_SCRIPT_BYTES)
        .map_err(|err| anyhow::anyhow!("failed to read --script file {}: {err}", path.display()))?;
    let steps: Vec<ScriptStep> = serde_json::from_str(&raw)
        .with_context(|| format!("invalid JSON script in {}", path.display()))?;

    for step in steps {
        match step {
            ScriptStep::Move { x, y } => {
                runtime.pointer_move(x, y);
                let _ = runtime.update_if(|host, _| {
                    host.component
                        .on_command(
                            "pointer_move",
                            &[x.to_string(), y.to_string()],
                            &host.dispatcher,
                        )
                        .ok()
                        .and_then(|v| v.get("changed").and_then(Value::as_bool))
                        .unwrap_or(false)
                });
                let _ = runtime.frame(0.016);
            }
            ScriptStep::Click { x, y } => {
                runtime.pointer_move(x, y);
                let _ = runtime.frame(0.016);
                runtime.pointer_down(x, y);
                let _ = runtime.frame(0.016);
                runtime.pointer_up(x, y);
                settle(runtime, 3);
            }
            ScriptStep::ClickKey { key } => {
                let rect = runtime
                    .elements()
                    .into_iter()
                    .find(|el| el.key.as_deref() == Some(key.as_str()) && !el.exiting)
                    .map(|el| el.rect)
                    .ok_or_else(|| anyhow::anyhow!("script click_key target `{key}` not found"))?;
                let cx = rect[0] + rect[2] * 0.5;
                let cy = rect[1] + rect[3] * 0.5;
                runtime.pointer_move(cx, cy);
                let _ = runtime.frame(0.016);
                runtime.pointer_down(cx, cy);
                let _ = runtime.frame(0.016);
                runtime.pointer_up(cx, cy);
                settle(runtime, 3);
            }
            ScriptStep::Key { key } => {
                let parsed = parse_script_key(&key)?;
                let ev = KeyEvent {
                    key: parsed,
                    mods: Mods::default(),
                };
                runtime.key(ev.clone());
                let _ = runtime.frame(0.016);
                let _ = runtime.key_up(ev);
                settle(runtime, 2);
            }
            ScriptStep::Wait { secs } => {
                if !secs.is_finite() || secs < 0.0 {
                    bail!("script wait `secs` must be a finite non-negative number, got {secs}");
                }
                let dt = secs.clamp(0.0, 10.0);
                let _ = runtime.frame(dt);
                settle(runtime, 2);
            }
            ScriptStep::Action { name, arg } => {
                let args = match arg {
                    Some(v) => vec![name.clone(), v],
                    None => vec![name.clone()],
                };
                let mut cmd_err: Option<String> = None;
                let _ = runtime.update_if(|host, _| {
                    match host.component.on_command("action", &args, &host.dispatcher) {
                        Ok(_) => true,
                        Err(err) => {
                            cmd_err = Some(err);
                            false
                        }
                    }
                });
                if let Some(err) = cmd_err {
                    bail!("script action `{name}` failed: {err}");
                }
                settle(runtime, 3);
            }
            ScriptStep::Step
            | ScriptStep::Advance { .. }
            | ScriptStep::Activate { .. }
            | ScriptStep::Service { .. } => apply_desktop_step(runtime, step)?,
            ScriptStep::Reload => {
                let mut cmd_err: Option<String> = None;
                let _ = runtime.update_if(|host, _| {
                    match host.component.on_command("reload", &[], &host.dispatcher) {
                        Ok(_) => true,
                        Err(err) => {
                            cmd_err = Some(err);
                            false
                        }
                    }
                });
                if let Some(err) = cmd_err {
                    bail!("script reload failed: {err}");
                }
                settle(runtime, 3);
            }
        }
    }
    Ok(())
}

fn apply_desktop_step(runtime: &mut Runtime<ComponentHost>, step: ScriptStep) -> Result<()> {
    match step {
        ScriptStep::Step => run_host_cmd(runtime, "action", &["desktop_step".to_owned()]),
        ScriptStep::Advance { ms } => run_host_cmd(
            runtime,
            "action",
            &["desktop_advance".to_owned(), ms.to_string()],
        ),
        ScriptStep::Activate { node, tag } => {
            let mut args = vec![node];
            if let Some(t) = tag {
                args.push(t);
            }
            run_host_cmd(runtime, "desktop_activate", &args)
        }
        ScriptStep::Service {
            source,
            available,
            value,
        } => {
            let encoded = serde_json::to_string(&value)?;
            run_host_cmd(
                runtime,
                "desktop_service",
                &[source, available.to_string(), encoded],
            )
        }
        _ => Ok(()),
    }
}

fn run_host_cmd(runtime: &mut Runtime<ComponentHost>, cmd: &str, args: &[String]) -> Result<()> {
    let mut cmd_err: Option<String> = None;
    let _ =
        runtime.update_if(
            |host, _| match host.component.on_command(cmd, args, &host.dispatcher) {
                Ok(_) => true,
                Err(err) => {
                    cmd_err = Some(err);
                    false
                }
            },
        );
    if let Some(err) = cmd_err {
        bail!("script {cmd} failed: {err}");
    }
    settle(runtime, 2);
    Ok(())
}

fn parse_script_key(raw: &str) -> Result<Key> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "escape" | "esc" => Ok(Key::Escape),
        "enter" | "return" => Ok(Key::Enter),
        "tab" => Ok(Key::Tab),
        "space" => Ok(Key::Text(" ".to_owned())),
        "up" => Ok(Key::Up),
        "down" => Ok(Key::Down),
        "left" => Ok(Key::Left),
        "right" => Ok(Key::Right),
        single if single.chars().count() == 1 => Ok(Key::Text(single.to_owned())),
        other => bail!("unsupported script key `{other}`"),
    }
}

fn build_tree_json(runtime: &Runtime<ComponentHost>, telemetry: &std::sync::Mutex<Value>) -> Value {
    let elements: Vec<Value> = runtime
        .elements()
        .into_iter()
        .map(|el| {
            json!({
                "key": el.key,
                "rect": el.rect,
                "exiting": el.exiting,
            })
        })
        .collect();
    let preview = telemetry
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    json!({
        "elements": elements,
        "kylver_preview": preview,
    })
}

fn crop_image(
    runtime: &Runtime<ComponentHost>,
    img: RgbaImage,
    crop_spec: &str,
    scale: f32,
) -> Result<RgbaImage> {
    let logical_rect = if let Some(el) = runtime
        .elements()
        .into_iter()
        .find(|el| el.key.as_deref() == Some(crop_spec) && !el.exiting)
    {
        el.rect
    } else {
        let parts: Vec<&str> = crop_spec.split(',').map(str::trim).collect();
        if parts.len() != 4 {
            bail!("--crop `{crop_spec}` did not match an element key or x,y,w,h rectangle");
        }
        [
            parts[0].parse::<f32>().context("invalid crop x")?,
            parts[1].parse::<f32>().context("invalid crop y")?,
            parts[2].parse::<f32>().context("invalid crop w")?,
            parts[3].parse::<f32>().context("invalid crop h")?,
        ]
    };

    let (img_w, img_h) = img.dimensions();
    let x = (logical_rect[0] * scale).round().max(0.0) as u32;
    let y = (logical_rect[1] * scale).round().max(0.0) as u32;
    let w = (logical_rect[2] * scale).round().max(1.0) as u32;
    let h = (logical_rect[3] * scale).round().max(1.0) as u32;
    let x = x.min(img_w.saturating_sub(1));
    let y = y.min(img_h.saturating_sub(1));
    let w = w.min(img_w - x).max(1);
    let h = h.min(img_h - y).max(1);
    Ok(image::imageops::crop_imm(&img, x, y, w, h).to_image())
}

fn write_file_parent(path: &Path) -> Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("failed to create directory {}", parent.display()))?;
    }
    Ok(())
}
