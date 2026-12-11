use std::io::Write;
use std::net::TcpListener;
use std::process::{Command, Stdio};

#[test]
fn flock_agy_hook_stop_is_strictly_fail_open_when_daemon_unreachable() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    let closed_port = listener.local_addr().unwrap().port();
    drop(listener);

    let bin = env!("CARGO_BIN_EXE_flock");
    let mut child = Command::new(bin)
        .args([
            "--url",
            &format!("http://127.0.0.1:{closed_port}"),
            "agy",
            "hook",
            "--event",
            "Stop",
        ])
        .env("FLOCK_HOME", std::env::temp_dir().join("flock-nonexistent-hook-home"))
        .env_remove("FLOCK_AUTH_TOKEN")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn flock agy hook");

    {
        let mut stdin = child.stdin.take().expect("stdin piped");
        let _ = stdin.write_all(
            br#"{"hookEventName":"Stop","conversationId":"conv-failopen-1","fullyIdle":true}"#,
        );
    }

    let output = child.wait_with_output().expect("wait for flock agy hook");
    assert!(
        output.status.success(),
        "flock agy hook must exit 0 when flockd is unreachable (stderr: {})",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        stdout.trim(),
        "{}",
        "flock agy hook must print {{}} on stdout when flockd is unreachable"
    );
}

#[test]
fn flock_wait_inbox_rejects_non_antigravity_peer() {
    let bin = env!("CARGO_BIN_EXE_flock");
    let output = Command::new(bin)
        .args(["wait-inbox", "--peer", "dsh", "--session", "sess-1"])
        .output()
        .expect("run flock wait-inbox");
    assert!(
        !output.status.success(),
        "wait-inbox must reject non-antigravity peer"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("only supported for peer 'antigravity'"),
        "expected helpful error message, got stderr: {stderr}"
    );
}

#[test]
fn flock_wait_inbox_help_exposes_room_and_after_flags() {
    let bin = env!("CARGO_BIN_EXE_flock");
    let output = Command::new(bin)
        .args(["wait-inbox", "--help"])
        .output()
        .expect("run flock wait-inbox --help");
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("--room"), "expected --room in help: {stdout}");
    assert!(stdout.contains("--after"), "expected --after in help: {stdout}");
}
