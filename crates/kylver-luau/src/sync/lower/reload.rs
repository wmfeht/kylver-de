// SPDX-License-Identifier: MIT

use super::{Decoded, Item, add_plan_bytes, extract_strict_sequence, json::JsonDecoder};
use crate::{
    sync_manifest::{MAX_COMMAND_ARGS, SyncSignalKind},
    sync_plan::ReloadAction,
};
use mlua::Value;

impl Item {
    pub(super) fn reload_action(&self, total: &mut usize) -> Decoded<ReloadAction> {
        let loc = &self.loc;
        match self.string("kind")?.as_str() {
            "signal" => {
                let process = self.string("process")?;
                let signal_raw = self.string("signal")?;
                let Some(signal) = SyncSignalKind::parse_str(&signal_raw) else {
                    return Err(format!(
                        "{loc} has unsupported signal `{signal_raw}` (expected USR1, USR2, or HUP)"
                    )
                    .into());
                };
                add_plan_bytes(total, process.len(), loc)?;
                Ok(ReloadAction::Signal { process, signal })
            }
            "command" => {
                let program = self.string("program")?;
                let mut bytes = program.len();
                let args = self.strings("args", MAX_COMMAND_ARGS, &mut bytes)?;
                add_plan_bytes(total, bytes, loc)?;
                Ok(ReloadAction::Command { program, args })
            }
            "dbus" => self.dbus(total),
            other => Err(format!("{loc} has unknown reload kind `{other}`").into()),
        }
    }
    fn dbus(&self, total: &mut usize) -> Decoded<ReloadAction> {
        let loc = &self.loc;
        let destination = self.string("destination")?;
        let path = self.string("path")?;
        let interface = self.string("interface")?;
        let method = self.string("method")?;
        let mut args = Vec::new();
        let mut decoder = JsonDecoder::default();
        match self.tbl.get::<Value>("args")? {
            Value::Nil => {}
            Value::Table(table) => {
                let raw_args =
                    extract_strict_sequence(&table, &format!("{loc}.args"), MAX_COMMAND_ARGS)?;
                for (idx, item) in raw_args.into_iter().enumerate() {
                    args.push(decoder.value(item, &format!("{loc}.args[{}]", idx + 1), 0)?);
                }
            }
            other => {
                return Err(format!(
                    "{loc}.args must be a table array or nil, got {}",
                    other.type_name()
                )
                .into());
            }
        }
        add_plan_bytes(
            total,
            destination.len() + path.len() + interface.len() + method.len() + decoder.bytes,
            loc,
        )?;
        Ok(ReloadAction::Dbus {
            destination,
            path,
            interface,
            method,
            args,
        })
    }
}
