// SPDX-License-Identifier: MIT

#[cfg(target_os = "linux")]
#[expect(
    unsafe_code,
    reason = "prctl(PR_SET_PDEATHSIG) and getppid are direct async-signal-safe Linux libc syscalls"
)]
fn apply_parent_death_signal(parent_pid: i32) -> std::io::Result<()> {
    // SAFETY: `PR_SET_PDEATHSIG` takes an integer signal number with no pointers.
    let prctl_res = unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM, 0, 0, 0) };
    if prctl_res != 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `getppid` is an async-signal-safe syscall with no preconditions.
    let current_ppid = unsafe { libc::getppid() };
    // Guard against the parent exiting in the race window between fork and prctl.
    if parent_pid > 0 && current_ppid != parent_pid {
        return Err(std::io::Error::from_raw_os_error(libc::EPIPE));
    }
    Ok(())
}

// PR_SET_PDEATHSIG fires on parent-thread exit (avoid spawn_blocking/short-lived threads)
// and is cleared across setuid/setgid execve (e.g., polkit-agent-helper-1).
#[cfg(target_os = "linux")]
#[expect(
    unsafe_code,
    reason = "CommandExt::pre_exec is unsafe because it runs after fork; apply_parent_death_signal is async-signal-safe"
)]
pub(crate) fn configure_parent_death_signal(cmd: &mut std::process::Command) {
    use std::os::unix::process::CommandExt;

    let parent_pid = i32::try_from(std::process::id()).unwrap_or(0);
    // SAFETY: `apply_parent_death_signal` allocates nothing, takes no locks, and invokes only
    // async-signal-safe libc syscalls (`prctl` and `getppid`).
    unsafe {
        cmd.pre_exec(move || apply_parent_death_signal(parent_pid));
    }
}

#[cfg(target_os = "linux")]
#[expect(
    unsafe_code,
    reason = "close_range syscall marks inherited descriptors above stdio CLOEXEC after fork"
)]
fn apply_cloexec_above_stdio() -> std::io::Result<()> {
    // SAFETY: `SYS_close_range` with `CLOSE_RANGE_CLOEXEC` takes only integer arguments and
    // performs no allocations, locks, or pointer dereferences.
    let res = unsafe {
        libc::syscall(
            libc::SYS_close_range,
            3u32,
            u32::MAX,
            libc::CLOSE_RANGE_CLOEXEC,
        )
    };
    if res != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(target_os = "linux")]
#[expect(
    unsafe_code,
    reason = "CommandExt::pre_exec is unsafe because it runs after fork; apply_cloexec_above_stdio is async-signal-safe"
)]
pub(crate) fn configure_cloexec_above_stdio(cmd: &mut std::process::Command) {
    use std::os::unix::process::CommandExt;

    // SAFETY: `apply_cloexec_above_stdio` allocates nothing, takes no locks, and invokes only
    // the async-signal-safe `close_range` syscall.
    unsafe {
        cmd.pre_exec(apply_cloexec_above_stdio);
    }
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn configure_parent_death_signal(_cmd: &mut std::process::Command) {}

#[cfg(not(target_os = "linux"))]
pub(crate) fn configure_cloexec_above_stdio(_cmd: &mut std::process::Command) {}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::fs;
    use std::process::Command;
    use std::time::{Duration, Instant};

    use super::{apply_parent_death_signal, configure_parent_death_signal};

    #[test]
    fn helper_receives_sigterm_when_parent_process_exits() {
        if let Ok(marker_path) = std::env::var("KYLVER_PDEATHSIG_TEST_MARKER") {
            let mut helper = Command::new("sh");
            helper.args([
                "-c",
                "trap 'printf terminated > \"$1\"; exit 0' TERM; while :; do sleep 0.05; done",
                "--",
                &marker_path,
            ]);
            configure_parent_death_signal(&mut helper);
            let child = helper.spawn().expect("spawn helper");
            std::mem::forget(child);
            std::thread::sleep(Duration::from_millis(120));
            return;
        }

        let tmp = tempfile::tempdir().expect("tempdir");
        let marker = tmp.path().join("marker");
        let exe = std::env::current_exe().expect("current_exe");
        let status = Command::new(exe)
            .args([
                "--exact",
                "parent_death::tests::helper_receives_sigterm_when_parent_process_exits",
                "--nocapture",
            ])
            .env("KYLVER_PDEATHSIG_TEST_MARKER", &marker)
            .status()
            .expect("spawn test parent subprocess");
        assert!(status.success(), "test parent subprocess failed: {status}");

        let deadline = Instant::now() + Duration::from_secs(3);
        while !marker.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(
            fs::read_to_string(&marker).expect("marker written on SIGTERM"),
            "terminated"
        );
    }

    #[test]
    fn mismatched_parent_pid_returns_epipe() {
        if std::env::var_os("KYLVER_PDEATHSIG_MISMATCH_CHILD").is_some() {
            let own_pid = i32::try_from(std::process::id()).expect("pid fits in i32");
            let err = apply_parent_death_signal(own_pid).expect_err("expected EPIPE");
            assert_eq!(err.raw_os_error(), Some(libc::EPIPE));
            assert_eq!(err.kind(), std::io::ErrorKind::BrokenPipe);
            return;
        }

        let exe = std::env::current_exe().expect("current_exe");
        let status = Command::new(exe)
            .args([
                "--exact",
                "parent_death::tests::mismatched_parent_pid_returns_epipe",
                "--nocapture",
            ])
            .env("KYLVER_PDEATHSIG_MISMATCH_CHILD", "1")
            .status()
            .expect("spawn mismatch child");
        assert!(status.success(), "mismatch child failed: {status}");
    }

    #[test]
    #[expect(
        unsafe_code,
        reason = "clear FD_CLOEXEC with fcntl in test to verify configure_cloexec_above_stdio closes inherited fds on exec"
    )]
    fn cloexec_above_stdio_succeeds_in_child() {
        use std::os::fd::AsRawFd;

        let file = fs::File::open("/dev/null").expect("open /dev/null");
        let raw_fd = file.as_raw_fd();
        assert!(raw_fd >= 3, "expected fd >= 3, got {raw_fd}");
        // SAFETY: `raw_fd` is an open descriptor owned by `file`; `F_SETFD` with `0` clears
        // `FD_CLOEXEC` solely for this test.
        let rc = unsafe { libc::fcntl(raw_fd, libc::F_SETFD, 0) };
        assert_eq!(rc, 0, "fcntl(F_SETFD, 0) failed");

        let check_open = Command::new("/usr/bin/sh")
            .args([
                "-c",
                "test -e \"/proc/self/fd/$1\"",
                "--",
                &raw_fd.to_string(),
            ])
            .status()
            .expect("spawn control child");
        assert!(
            check_open.success(),
            "expected fd to be inherited without cloexec"
        );

        let mut cmd = Command::new("/usr/bin/sh");
        cmd.args([
            "-c",
            "test ! -e \"/proc/self/fd/$1\"",
            "--",
            &raw_fd.to_string(),
        ]);
        super::configure_cloexec_above_stdio(&mut cmd);
        let status = cmd.status().expect("spawn child with cloexec");
        assert!(
            status.success(),
            "expected fd {raw_fd} to be closed on exec"
        );
        drop(file);
    }
}
