//! Process isolation for adapter children. Preserve the user's provider environment.

use std::process::Command;

/// Build a background command without opening a console on Windows.
/// Interactive launches should continue to use `Command::new`.
pub fn background_command(program: impl AsRef<std::ffi::OsStr>) -> Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut cmd = Command::new(program);
        cmd.creation_flags(CREATE_NO_WINDOW);
        cmd
    }
    #[cfg(not(windows))]
    Command::new(program)
}

/// Check the final executable after trying to unwrap a Windows CLI shim.
/// cmd.exe cannot forward multiline arguments intact.
#[cfg(any(windows, test))]
pub fn validate_windows_batch_args(cmd: &Command) -> crate::Result<()> {
    let is_batch = std::path::Path::new(cmd.get_program())
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"));
    if is_batch && cmd.get_args().any(|arg| arg.to_string_lossy().contains(['\r', '\n'])) {
        return Err(crate::FlockError::InvalidRequest(
            "Cannot pass multiline arguments through a Windows batch file. Configure the native CLI executable.".into(),
        ));
    }
    Ok(())
}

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

    #[cfg(windows)]
    #[test]
    fn background_child_has_no_console() {
        const CHILD: &str = "FLOCK_TEST_NO_CONSOLE_CHILD";
        if std::env::var_os(CHILD).is_some() {
            #[link(name = "kernel32")]
            unsafe extern "system" {
                fn GetConsoleWindow() -> *mut std::ffi::c_void;
            }
            // SAFETY: GetConsoleWindow takes no arguments and returns a borrowed handle.
            assert!(unsafe { GetConsoleWindow() }.is_null());
            return;
        }
        let status = background_command(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "subprocess::tests::background_child_has_no_console",
            ])
            .env(CHILD, "1")
            .status()
            .unwrap();
        assert!(status.success());
    }

    #[test]
    fn windows_batch_arguments_preserve_native_multiline_prompts_only() {
        for ext in ["cmd", "BAT"] {
            let mut cmd = Command::new(format!("tool.{ext}"));
            cmd.arg("single line");
            assert!(validate_windows_batch_args(&cmd).is_ok());
            cmd.arg("first\r\nsecond");
            assert!(validate_windows_batch_args(&cmd).is_err());
        }
        let mut native = Command::new("node.exe");
        native.args(["script.js", "first\nsecond"]);
        assert!(validate_windows_batch_args(&native).is_ok());
    }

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
