use std::process::{Command, Output};

// Exercise the actual main thread. RUST_MIN_STACK only affects spawned threads.
fn run(args: &[&str]) -> Output {
    let home = tempfile::tempdir().unwrap();
    let bin = env!("CARGO_BIN_EXE_flock");
    #[cfg(unix)]
    let mut cmd = {
        // Match the default MSVC stack reserve on Unix debug builds too.
        let mut shell = Command::new("sh");
        shell.args(["-c", "ulimit -s 1024 && exec \"$@\"", "sh", bin]);
        shell
    };
    #[cfg(not(unix))]
    let mut cmd = Command::new(bin);
    cmd.env("FLOCK_HOME", home.path())
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn help_and_version_fit_the_main_stack() {
    for (arg, expected) in [
        ("--help", "Usage: flock"),
        ("--version", env!("CARGO_PKG_VERSION")),
    ] {
        let output = run(&[arg]);
        assert!(output.status.success(), "{arg}: {output:?}");
        assert!(
            String::from_utf8_lossy(&output.stdout).contains(expected),
            "{arg}: {output:?}"
        );
    }
}

#[test]
fn command_dispatch_fits_the_main_stack() {
    // Reject this peer locally after async dispatch, without requiring a daemon.
    let output = run(&["wait-inbox", "--peer", "dsh", "--session", "sess-1"]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("only supported for peer"),
        "{output:?}"
    );
}
