// SPDX-License-Identifier: MIT

use std::fs::File;
use std::io::{self, Error, ErrorKind};
use std::os::{fd::OwnedFd, unix::fs::FileExt};

use rustix::fs::{MemfdFlags, SealFlags, fcntl_add_seals, fcntl_get_seals, memfd_create};

const MAX_BYTES: usize = 4 * 1024 * 1024;

fn seals() -> SealFlags {
    SealFlags::WRITE | SealFlags::SHRINK | SealFlags::GROW | SealFlags::SEAL
}

pub fn seal_args(args: &str) -> io::Result<(File, u32)> {
    if args.is_empty() || args.len() > MAX_BYTES {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "invalid shell command size",
        ));
    }
    let size = u32::try_from(args.len()).map_err(Error::other)?;
    let file = File::from(memfd_create(
        c"kylver-shell-command",
        MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING,
    )?);
    file.write_all_at(args.as_bytes(), 0)?;
    fcntl_add_seals(&file, seals())?;
    Ok((file, size))
}

pub fn read_args(memfd: OwnedFd, byte_size: u32) -> io::Result<String> {
    let size = usize::try_from(byte_size).map_err(Error::other)?;
    if !(1..=MAX_BYTES).contains(&size) {
        return Err(Error::new(
            ErrorKind::InvalidData,
            "invalid shell command size",
        ));
    }
    let file = File::from(memfd);
    if !fcntl_get_seals(&file)?.contains(seals()) || file.metadata()?.len() != u64::from(byte_size)
    {
        return Err(Error::new(
            ErrorKind::InvalidData,
            "invalid shell command file",
        ));
    }
    let mut bytes = vec![0; size];
    file.read_exact_at(&mut bytes, 0)?;
    let args = String::from_utf8(bytes).map_err(Error::other)?;
    match serde_json::from_str(&args).map_err(Error::other)? {
        serde_json::Value::Array(_) | serde_json::Value::Object(_) => Ok(args),
        _ => Err(Error::new(
            ErrorKind::InvalidData,
            "expected shell command array or object",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_command_fd_requires_seals_and_exact_bounded_size() {
        let args = format!(r#"["{}"]"#, "x".repeat(MAX_BYTES - 4));
        let (file, size) = seal_args(&args).expect("seal maximum command");
        assert!(file.write_all_at(b"!", 0).is_err());
        assert!(file.set_len(0).is_err());
        for bad in [0, size - 1, size + 1, u32::MAX] {
            assert!(
                read_args(file.try_clone().expect("duplicate sealed file").into(), bad).is_err()
            );
        }
        assert_eq!(
            read_args(file.into(), size).expect("read command at size limit"),
            args
        );
        assert!(seal_args(&(args + " ")).is_err());
        let unsealed =
            memfd_create(c"unsealed", MemfdFlags::CLOEXEC).expect("create unsealed file");
        let file = File::from(unsealed);
        file.write_all_at(b"[]", 0).expect("write unsealed JSON");
        assert!(read_args(file.into(), 2).is_err());
    }

    #[test]
    fn shell_command_fd_rejects_malformed_args() {
        for args in [
            "[",
            "[]null",
            "true",
            r#""text""#,
            r#"["\uD800"]"#,
            "[1e999]",
        ] {
            let (file, size) = seal_args(args).expect("seal malformed arguments");
            assert!(read_args(file.into(), size).is_err());
        }
    }
}
