// SPDX-License-Identifier: MIT

use std::{
    fs::File,
    io::Write,
    net::Shutdown,
    os::unix::{fs::MetadataExt, net::UnixStream},
    path::Path,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use rustix::fs::{CWD, Mode, OFlags, ResolveFlags, openat, openat2};

use super::{FPS, HEIGHT, WIDTH};

fn create_output(path: &Path) -> Result<File> {
    ensure!(
        path.is_absolute() && path.extension().is_some_and(|s| s == "mp4"),
        "expected an absolute .mp4 path"
    );
    let directory = File::from(openat2(
        CWD,
        path.parent().context("no parent directory")?,
        OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::PATH,
        Mode::empty(),
        ResolveFlags::NO_SYMLINKS,
    )?);
    let meta = directory.metadata()?;
    ensure!(
        meta.uid() == rustix::process::getuid().as_raw() && meta.mode() & 0o7777 == 0o700,
        "expected a private recording directory"
    );
    Ok(File::from(openat(
        directory,
        path.file_name().context("missing recording name")?,
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::RUSR | Mode::WUSR,
    )?))
}

pub(super) struct Encoder {
    process: Child,
    stream: UnixStream,
}

impl Encoder {
    pub(super) fn start(path: &Path) -> Result<Self> {
        let (stream, reader) = UnixStream::pair()?;
        let process = Command::new("/usr/bin/ffmpeg")
            .env_clear()
            .args([
                "-nostdin",
                "-loglevel",
                "error",
                "-f",
                "rawvideo",
                "-pix_fmt",
                "rgba",
            ])
            .args([
                "-s",
                &format!("{WIDTH}x{HEIGHT}"),
                "-framerate",
                &FPS.to_string(),
            ])
            .args(["-i", "pipe:0", "-an", "-c:v", "libx264", "-threads", "2"])
            .args([
                "-preset",
                "ultrafast",
                "-tune",
                "zerolatency",
                "-pix_fmt",
                "yuv420p",
            ])
            .args(["-maxrate", "4M", "-bufsize", "4M", "-g", "20"])
            .args([
                "-movflags",
                "frag_keyframe+empty_moov",
                "-f",
                "mp4",
                "pipe:1",
            ])
            .stdin(Stdio::from(std::os::fd::OwnedFd::from(reader)))
            .stdout(create_output(path)?)
            .spawn()?;
        Ok(Self { process, stream })
    }

    pub(super) fn write(&mut self, mut bytes: &[u8]) -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(1);
        while !bytes.is_empty() {
            let left = deadline
                .checked_duration_since(Instant::now())
                .context("video encoder stalled")?;
            self.stream.set_write_timeout(Some(left))?;
            let count = self.stream.write(bytes)?;
            ensure!(count > 0, "video encoder stopped reading");
            bytes = &bytes[count..];
        }
        Ok(())
    }

    pub(super) fn finish(mut self) -> Result<()> {
        self.stream.shutdown(Shutdown::Write)?;
        let deadline = Instant::now() + Duration::from_secs(1);
        while Instant::now() < deadline {
            if let Some(status) = self.process.try_wait()? {
                ensure!(status.success(), "video encoder failed");
                return Ok(());
            }
            thread::sleep(Duration::from_millis(10));
        }
        anyhow::bail!("video encoder did not exit")
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    #[test]
    fn only_creates_new_private_recordings() {
        let tmp = tempfile::tempdir().expect("temporary directory");
        let path = tmp.path().join("capture.mp4");
        std::fs::set_permissions(tmp.path(), std::fs::Permissions::from_mode(0o755))
            .expect("public");
        assert!(create_output(&path).is_err());
        std::fs::set_permissions(tmp.path(), std::fs::Permissions::from_mode(0o700))
            .expect("private");
        assert!(create_output(&path.with_extension("txt")).is_err());
        assert!(create_output(Path::new("relative.mp4")).is_err());
        let link = tmp.path().join("link");
        symlink(tmp.path(), &link).expect("symlink");
        assert!(create_output(&link.join("capture.mp4")).is_err());
        let file = create_output(&path).expect("new video");
        assert_eq!(file.metadata().expect("metadata").mode() & 0o777, 0o600);
        assert!(create_output(&path).is_err());
        let alias = tmp.path().join("alias.mp4");
        symlink(&path, &alias).expect("file alias");
        assert!(create_output(&alias).is_err());
    }
}
