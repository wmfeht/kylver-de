// SPDX-License-Identifier: MIT

use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use rustix::fs::{Access, access};

fn is_executable_file(path: &Path) -> bool {
    path.metadata()
        .is_ok_and(|meta| meta.is_file() && (meta.permissions().mode() & 0o111 != 0))
        && access(path, Access::EXEC_OK).is_ok()
}

pub fn validate_executable(program: &str) -> Result<(), String> {
    if program.trim().is_empty() {
        return Err("empty program name".to_owned());
    }
    let candidate = Path::new(program);
    if candidate.components().count() > 1 || program.contains('/') {
        let meta = candidate
            .metadata()
            .map_err(|err| format!("failed to spawn `{program}`: {err}"))?;
        if !meta.is_file() || (meta.permissions().mode() & 0o111 == 0) {
            return Err(format!("`{program}` is not executable"));
        }
        if let Err(err) = access(candidate, Access::EXEC_OK) {
            return Err(format!("`{program}` is not executable: {err}"));
        }
        return Ok(());
    }
    let found = std::env::var_os("PATH").is_some_and(|path_var| {
        std::env::split_paths(&path_var).any(|dir| is_executable_file(&dir.join(program)))
    });
    if !found {
        return Err(format!("executable `{program}` was not found in PATH"));
    }
    Ok(())
}
