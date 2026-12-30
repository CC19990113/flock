use flock_adapter_pi::installer::pi_mcp_url;

#[test]
fn mcp_url_uses_the_configured_hub() {
    const ADDRESS: &str = "127.0.0.1:48123";
    if std::env::var("FLOCK_ADDR").as_deref() != Ok(ADDRESS) {
        // Isolate the override from concurrent tests.
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .env("FLOCK_ADDR", ADDRESS)
            .args(["--exact", "mcp_url_uses_the_configured_hub"])
            .status()
            .unwrap();
        assert!(result.success());
        return;
    }
    assert_eq!(pi_mcp_url(), format!("http://{ADDRESS}/mcp?peer=pi"));
}
