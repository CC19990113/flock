use serde_json::{Value, json};

pub async fn tool(
    client: &reqwest::Client,
    base: &str,
    token: &str,
    peer: Option<&str>,
    name: &str,
    arguments: Value,
) -> Result<Value, String> {
    let url = format!(
        "{}/mcp{}",
        base,
        peer.map(|p| format!("?peer={p}")).unwrap_or_default()
    );
    let post = || {
        client
            .post(&url)
            .bearer_auth(token)
            .header("Accept", "application/json, text/event-stream")
    };
    let init = post().json(&json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
            "protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"joint-api","version":"1"}
        }})).send().await.unwrap().error_for_status().unwrap();
    let sid = init.headers()["mcp-session-id"].clone();
    init.bytes().await.unwrap();
    post()
        .header("Mcp-Session-Id", sid.clone())
        .json(&json!({
            "jsonrpc":"2.0","method":"notifications/initialized"
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let body = post().header("Mcp-Session-Id",sid).json(&json!({
            "jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":name,"arguments":arguments}
        })).send().await.unwrap().error_for_status().unwrap().text().await.unwrap();
    let reply: Value = serde_json::from_str(&body).unwrap_or_else(|_| {
        body.lines()
            .filter_map(|line| line.strip_prefix("data:"))
            .filter_map(|line| serde_json::from_str::<Value>(line.trim()).ok())
            .find(|value| value["id"] == 2)
            .unwrap_or_else(|| panic!("missing tool response: {body}"))
    });
    if reply.get("error").is_some() || reply["result"]["isError"] == true {
        return Err(reply.to_string());
    }
    Ok(serde_json::from_str(reply["result"]["content"][0]["text"].as_str().unwrap()).unwrap())
}
