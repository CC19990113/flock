#[path = "room_joint/mcp.rs"]
mod mcp;
#[path = "room_joint/remote.rs"]
mod remote;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn t20_t21_paired_hubs_reconnect_and_replay_once() {
    let sandbox = tempfile::tempdir().unwrap();
    let record = remote::demo(sandbox.path()).await;
    let trace = serde_json::to_string_pretty(&record).unwrap();
    if let Some(path) = std::env::var_os("FLOCK_JOINT_FEDERATION_TRACE") {
        std::fs::write(path, &trace).unwrap();
    }
    println!("{trace}");
}
