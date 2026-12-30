//! Process isolation for adapter children. Preserve the user's provider environment.

use std::process::Command;

pub const FLOCK_INTERNAL_SECRET_ENV_VARS: &[&str] = &[
    "FLOCK_ADMIN_TOKEN",
    "FLOCK_PEER_TOKEN",
    "FLOCK_MODULE_TOKEN",
    "FLOCK_FEDERATION_TOKEN",
    "FLOCK_BRIDGE_TOKEN",
    "FLOCK_RELAY_TOKEN",
    "FLOCK_WEBHOOK_TOKEN",
];

pub fn scrub_flock_internal_env(cmd: &mut Command) {
    for key in FLOCK_INTERNAL_SECRET_ENV_VARS {
        cmd.env_remove(key);
    }
}

/// Make the spawned PID the group ID so signals never target the hub's own group.
pub fn configure_isolated_process_group(cmd: &mut Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(not(unix))]
    let _ = cmd;
}

/// Signal the isolated group even if its original leader has already exited.
pub fn signal_process_group(pid: u32, force: bool) {
    #[cfg(unix)]
    run_group_signal(pid, if force { "-KILL" } else { "-TERM" });
    #[cfg(not(unix))]
    let _ = (pid, force);
}

/// Backstop for cancellation while an adapter awaits I/O or graceful shutdown.
/// Construct only for children spawned with `configure_isolated_process_group`.
pub struct ProcessGroupGuard(Option<u32>);

impl ProcessGroupGuard {
    pub fn new(pid: Option<u32>) -> Self {
        Self(pid)
    }

    pub fn is_alive(&self) -> bool {
        #[cfg(unix)]
        return self.0.is_some_and(|pid| run_group_signal(pid, "-0"));
        #[cfg(not(unix))]
        false
    }

    pub fn terminate(&self) {
        if let Some(pid) = self.0 {
            signal_process_group(pid, false);
        }
    }

    pub fn kill(&self) {
        if let Some(pid) = self.0 {
            signal_process_group(pid, true);
        }
    }

    pub fn disarm(mut self) {
        self.0 = None;
    }
}

impl Drop for ProcessGroupGuard {
    fn drop(&mut self) {
        self.kill();
    }
}

#[cfg(unix)]
fn run_group_signal(pid: u32, signal: &str) -> bool {
    // 0 and -1 have special meanings to kill, neither is a child process group.
    if !(2..=i32::MAX as u32).contains(&pid) {
        return false;
    }
    let mut cmd = Command::new("/bin/kill");
    scrub_flock_internal_env(&mut cmd);
    cmd.args([signal, "--", &format!("-{pid}")])
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    #[test]
    fn scrubbing_removes_only_internal_variables() {
        let mut cmd = std::process::Command::new("unused");
        cmd.env("FLOCK_WORKER_PEER", "worker")
            .env("TEST_COLOR", "blue");
        scrub_flock_internal_env(&mut cmd);

        let env: std::collections::BTreeMap<_, _> = cmd.get_envs().collect();
        assert_eq!(env.len(), 9);
        for key in [
            "FLOCK_ADMIN_TOKEN",
            "FLOCK_PEER_TOKEN",
            "FLOCK_MODULE_TOKEN",
            "FLOCK_FEDERATION_TOKEN",
            "FLOCK_BRIDGE_TOKEN",
            "FLOCK_RELAY_TOKEN",
            "FLOCK_WEBHOOK_TOKEN",
        ] {
            assert_eq!(env[OsStr::new(key)], None);
        }
        assert_eq!(
            env[OsStr::new("FLOCK_WORKER_PEER")],
            Some(OsStr::new("worker"))
        );
        assert_eq!(env[OsStr::new("TEST_COLOR")], Some(OsStr::new("blue")));
    }
}
