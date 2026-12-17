// SPDX-License-Identifier: MIT

//! Startup `RLIMIT_NOFILE` elevation and child-process restoration.
//!
//! Wayland compositors hold file descriptors for every connected client socket, imported DMA-BUF,
//! `linux-drm-syncobj` timeline, XWayland server, and out-of-process shell/Rune `memfd` ring.
//! Under `systemd` the default soft limit is `1024`, which fd-heavy sessions can exhaust.
//!
//! At startup [`raise_nofile_rlimit`] raises the compositor's soft `RLIMIT_NOFILE` up to its hard
//! limit and records the original [`Rlimit`]. Every child process spawned by the compositor should
//! be constructed with [`command`] (or passed through [`configure_child_command`]) so a `pre_exec`
//! hook restores the original limit before `exec`—preventing legacy `select(2)`/`FD_SETSIZE`
//! applications or close-all-fds loops from inheriting an unusually large soft limit.

use std::{ffi::OsStr, os::unix::process::CommandExt, process::Command, sync::OnceLock};

use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};
use tracing::{debug, info, warn};

/// Original `RLIMIT_NOFILE` recorded when [`raise_nofile_rlimit`] raised the soft limit.
///
/// Read in the parent thread prior to `fork` so `pre_exec` closures capture a plain `Copy`
/// [`Rlimit`] value without touching global state or locks after `fork`.
static ORIGINAL_NOFILE_RLIMIT: OnceLock<Rlimit> = OnceLock::new();

/// Computes the raised `RLIMIT_NOFILE` target from `original`.
///
/// Returns `Some(raised)` with `current == maximum` when the soft limit is strictly below the hard
/// limit, or `None` when the soft limit already matches (or exceeds) the hard limit.
#[must_use]
pub const fn compute_raised_nofile_limit(original: Rlimit) -> Option<Rlimit> {
    match (original.current, original.maximum) {
        (Some(cur), Some(max)) if cur >= max => None,
        (None, _) => None,
        (Some(_), max) => Some(Rlimit {
            current: max,
            maximum: max,
        }),
    }
}

/// Raises the current process's soft `RLIMIT_NOFILE` to match its hard limit and remembers the
/// pre-raise limit for child processes spawned via [`command`] or [`configure_child_command`].
///
/// Calling this function more than once is idempotent: once the original limit has been recorded,
/// subsequent calls return the previously recorded [`Rlimit`] without overwriting it.
///
/// Returns `Some(original)` when the soft limit was raised (now or on an earlier call), or `None`
/// if the soft limit was already at the hard limit or the kernel rejected `setrlimit`.
pub fn raise_nofile_rlimit() -> Option<Rlimit> {
    raise_nofile_rlimit_with(&ORIGINAL_NOFILE_RLIMIT)
}

fn raise_nofile_rlimit_with(slot: &OnceLock<Rlimit>) -> Option<Rlimit> {
    if let Some(&already_recorded) = slot.get() {
        return Some(already_recorded);
    }

    let original = getrlimit(Resource::Nofile);
    let Some(target) = compute_raised_nofile_limit(original) else {
        debug!(
            soft = ?original.current,
            hard = ?original.maximum,
            "RLIMIT_NOFILE soft limit already at hard limit; leaving unchanged"
        );
        return None;
    };

    match setrlimit(Resource::Nofile, target) {
        Ok(()) => {
            let recorded = *slot.get_or_init(|| original);
            info!(
                old_soft = ?recorded.current,
                new_soft = ?target.current,
                hard = ?target.maximum,
                "raised RLIMIT_NOFILE soft limit to hard limit"
            );
            Some(recorded)
        }
        Err(err) => {
            warn!(
                error = %err,
                old_soft = ?original.current,
                target_soft = ?target.current,
                hard = ?original.maximum,
                "failed to raise RLIMIT_NOFILE soft limit to hard limit"
            );
            None
        }
    }
}

/// Returns the original `RLIMIT_NOFILE` recorded by [`raise_nofile_rlimit`], if the soft limit was
/// raised.
#[must_use]
pub fn original_nofile_rlimit() -> Option<Rlimit> {
    ORIGINAL_NOFILE_RLIMIT.get().copied()
}

/// Creates a [`Command`] for `program` pre-configured via [`configure_child_command`] to restore
/// the compositor's original `RLIMIT_NOFILE` in the child process.
#[must_use]
pub fn command(program: impl AsRef<OsStr>) -> Command {
    let mut cmd = Command::new(program);
    configure_child_command(&mut cmd);
    cmd
}

/// Configures `cmd` to restore the compositor's original `RLIMIT_NOFILE` in `pre_exec` if
/// [`raise_nofile_rlimit`] previously raised the soft limit.
pub fn configure_child_command(cmd: &mut Command) -> &mut Command {
    if let Some(original) = original_nofile_rlimit() {
        restore_nofile_rlimit_on_command(cmd, original);
    }
    cmd
}

/// Attaches a Unix `pre_exec` hook to `cmd` that restores `RLIMIT_NOFILE` to `limit` in the child
/// process immediately before `exec`.
///
/// Restoration is best-effort so a restrictive seccomp filter or externally lowered hard limit
/// never prevents launching applications.
#[expect(
    unsafe_code,
    reason = "std::os::unix::process::CommandExt::pre_exec is unsafe because the closure runs after fork in a potentially multi-threaded process and must be async-signal-safe"
)]
pub fn restore_nofile_rlimit_on_command(cmd: &mut Command, limit: Rlimit) -> &mut Command {
    // SAFETY: The `pre_exec` closure runs in the forked child before `exec` and captures only
    // `limit` (a plain `Copy` pair of `Option<u64>` values). It performs no heap allocation,
    // acquires no locks, accesses no global state, and invokes only `rustix::process::setrlimit`
    // (a direct `prlimit64`/`setrlimit` syscall with stack arguments), which is
    // async-signal-safe.
    unsafe {
        cmd.pre_exec(move || {
            let _ = setrlimit(Resource::Nofile, limit);
            Ok(())
        });
    }
    cmd
}

#[cfg(test)]
mod tests {
    use std::{
        process::Command,
        sync::{Mutex, OnceLock},
    };

    use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};

    use super::{
        command, compute_raised_nofile_limit, original_nofile_rlimit, raise_nofile_rlimit,
        raise_nofile_rlimit_with, restore_nofile_rlimit_on_command,
    };

    static TEST_RLIMIT_LOCK: Mutex<()> = Mutex::new(());

    fn parse_ulimit_output(raw: &str) -> Option<u64> {
        let trimmed = raw.trim();
        if trimmed.eq_ignore_ascii_case("unlimited") {
            None
        } else {
            Some(
                trimmed
                    .parse::<u64>()
                    .unwrap_or_else(|err| panic!("failed to parse ulimit {trimmed:?}: {err}")),
            )
        }
    }

    fn read_child_nofile_limits(mut cmd: Command) -> (Option<u64>, Option<u64>) {
        let output = cmd
            .args(["-c", "printf '%s %s' \"$(ulimit -Sn)\" \"$(ulimit -Hn)\""])
            .output()
            .expect("spawn /bin/sh to query ulimit");
        assert!(
            output.status.success(),
            "ulimit probe failed: status={:?}, stderr={}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
        let text = String::from_utf8_lossy(&output.stdout);
        let mut parts = text.split_whitespace();
        let soft = parse_ulimit_output(parts.next().expect("soft limit token"));
        let hard = parse_ulimit_output(parts.next().expect("hard limit token"));
        (soft, hard)
    }

    #[test]
    fn compute_raised_nofile_limit_raises_only_when_soft_below_hard() {
        assert_eq!(
            compute_raised_nofile_limit(Rlimit {
                current: Some(1024),
                maximum: Some(524_288),
            }),
            Some(Rlimit {
                current: Some(524_288),
                maximum: Some(524_288),
            })
        );
        assert_eq!(
            compute_raised_nofile_limit(Rlimit {
                current: Some(524_288),
                maximum: Some(524_288),
            }),
            None
        );
        assert_eq!(
            compute_raised_nofile_limit(Rlimit {
                current: Some(1024),
                maximum: None,
            }),
            Some(Rlimit {
                current: None,
                maximum: None,
            })
        );
        assert_eq!(
            compute_raised_nofile_limit(Rlimit {
                current: None,
                maximum: None,
            }),
            None
        );
    }

    #[test]
    fn restore_nofile_rlimit_on_command_applies_limit_to_child_without_mutating_parent() {
        let _guard = TEST_RLIMIT_LOCK.lock().expect("lock rlimit tests");
        let parent_before = getrlimit(Resource::Nofile);

        let target_soft = match parent_before.current {
            Some(cur) if cur > 256 => cur - 1,
            Some(cur) => cur.saturating_sub(1).max(64),
            None => 512,
        };
        let child_limit = Rlimit {
            current: Some(target_soft),
            maximum: parent_before.maximum,
        };

        let mut cmd = Command::new("/bin/sh");
        restore_nofile_rlimit_on_command(&mut cmd, child_limit);
        let (child_soft, child_hard) = read_child_nofile_limits(cmd);

        assert_eq!(child_soft, Some(target_soft));
        assert_eq!(child_hard, parent_before.maximum);
        assert_eq!(
            getrlimit(Resource::Nofile),
            parent_before,
            "restoring limit in child pre_exec must not alter parent process RLIMIT_NOFILE"
        );
    }

    fn lower_soft_limit_if_at_maximum() {
        // Ensure soft < hard before testing so the test exercises an actual elevation even in
        // containers where soft and hard start equal. Only lower the soft limit by 1 when needed
        // so parallel tests in the binary never risk EMFILE.
        let initial = getrlimit(Resource::Nofile);
        if initial.current != initial.maximum {
            return;
        }
        if let Some(hard) = initial.maximum
            && hard > 256
        {
            setrlimit(
                Resource::Nofile,
                Rlimit {
                    current: Some(hard - 1),
                    maximum: Some(hard),
                },
            )
            .expect("temporarily lower soft RLIMIT_NOFILE below hard limit");
        }
    }

    #[test]
    fn raise_nofile_rlimit_raises_soft_to_hard_and_restores_original_in_child() {
        let _guard = TEST_RLIMIT_LOCK.lock().expect("lock rlimit tests");
        lower_soft_limit_if_at_maximum();
        let before = getrlimit(Resource::Nofile);
        let Some(expected_raised) = compute_raised_nofile_limit(before) else {
            // Unreachable unless hard limit is unlimited or <= 256; verify no-op safety.
            let local_slot = OnceLock::new();
            assert_eq!(raise_nofile_rlimit_with(&local_slot), None);
            return;
        };

        let recorded = raise_nofile_rlimit().expect("raise soft RLIMIT_NOFILE to hard limit");
        assert_eq!(recorded, before);
        assert_eq!(original_nofile_rlimit(), Some(before));

        // Second call must be idempotent and keep the original pre-raise limit intact.
        assert_eq!(raise_nofile_rlimit(), Some(before));

        let parent_after = getrlimit(Resource::Nofile);
        assert_eq!(parent_after, expected_raised);

        // Plain Command::new inherits the elevated soft limit.
        let (inherited_soft, inherited_hard) = read_child_nofile_limits(Command::new("/bin/sh"));
        assert_eq!(inherited_soft, expected_raised.current);
        assert_eq!(inherited_hard, expected_raised.maximum);

        // rlimit::command restores the pre-raise soft limit in pre_exec.
        let (restored_soft, restored_hard) = read_child_nofile_limits(command("/bin/sh"));
        assert_eq!(restored_soft, before.current);
        assert_eq!(restored_hard, before.maximum);
    }
}
