//! OS process inspection used by the job manager.
//!
//! Re-adoption after a daemon restart needs more than "pid exists": PIDs are
//! recycled, so the manager also records the OS-reported start time and only
//! re-adopts when both match (spike #10, ADR-0003).

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sysinfo::{Pid, ProcessRefreshKind, RefreshKind, System};

/// Identity of an OS process: pid plus its start time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ProcessIdentity {
    pub(crate) pid: u32,
    pub(crate) start_time: SystemTime,
}

/// Inspects `pid` and returns its start time when the process exists.
///
/// Returns `None` when the process is gone or the platform cannot report a
/// start time; callers must treat that as "not adoptable" rather than falling
/// back to pid-only matching.
pub(crate) fn inspect(pid: u32) -> Option<ProcessIdentity> {
    let mut system = System::new_with_specifics(
        RefreshKind::nothing().with_processes(ProcessRefreshKind::nothing().without_tasks()),
    );
    system.refresh_processes(sysinfo::ProcessesToUpdate::All, true);
    let process = system.process(Pid::from_u32(pid))?;
    let start_secs = process.start_time();
    if start_secs == 0 {
        return None;
    }
    Some(ProcessIdentity {
        pid,
        start_time: UNIX_EPOCH + Duration::from_secs(start_secs),
    })
}

/// Cheap liveness probe. On Unix this is `kill(pid, 0)`; elsewhere it falls
/// back to a full inspect. It does not guard against PID reuse by itself.
pub(crate) fn pid_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        use nix::sys::signal::{Signal, kill};
        use nix::unistd::Pid;
        let Ok(pid) = i32::try_from(pid) else {
            return false;
        };
        match kill(Pid::from_raw(pid), None::<Signal>) {
            Ok(()) | Err(nix::errno::Errno::EPERM) => true,
            Err(_) => false,
        }
    }
    #[cfg(not(unix))]
    {
        inspect(pid).is_some()
    }
}

/// Returns true when `pid` exists and its start time matches `start_time`.
pub(crate) fn identity_matches(pid: u32, start_time: SystemTime) -> bool {
    inspect(pid).is_some_and(|identity| identity.start_time == start_time)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inspect_finds_self_with_start_time() {
        let identity = inspect(std::process::id()).expect("self must be inspectable");
        assert_eq!(identity.pid, std::process::id());
        assert!(identity.start_time <= SystemTime::now());
    }

    #[test]
    fn inspect_rejects_dead_pid() {
        assert!(inspect(u32::MAX).is_none());
    }
}
