use serde_json::json;
use tantra_agent_mcp::{McpServer, RpcMessage};

async fn call(method: &str, params: serde_json::Value) -> (Option<serde_json::Value>, bool) {
    let msg = RpcMessage::Request {
        id: json!(1),
        method: method.to_string(),
        params,
    };
    match McpServer::new().handle_message(&msg).await {
        Some(RpcMessage::Response { result, error, .. }) => (result, error.is_some()),
        _ => (None, true),
    }
}

#[tokio::test]
async fn initialize_advertises_prompts() {
    let (r, err) = call("initialize", json!({})).await;
    assert!(!err);
    assert!(r.expect("result")["capabilities"].get("prompts").is_some());
}

#[tokio::test]
async fn list_has_four_prompts() {
    let (r, err) = call("prompts/list", json!({})).await;
    assert!(!err);
    let r = r.expect("result");
    let prompts = r["prompts"].as_array().expect("array");
    assert_eq!(prompts.len(), 4);
    let p = prompts
        .iter()
        .find(|p| p["name"] == "invest_lumpsum")
        .expect("invest_lumpsum");
    let a = p["arguments"]
        .as_array()
        .expect("args")
        .iter()
        .find(|a| a["name"] == "capital")
        .expect("capital");
    assert_eq!(a["required"], json!(true));
}

#[tokio::test]
async fn get_renders_prompt() {
    let (r, err) = call(
        "prompts/get",
        json!({"name": "invest_lumpsum", "arguments": {"capital": "100000"}}),
    )
    .await;
    assert!(!err);
    let r = r.expect("result");
    let text = r["messages"][0]["content"]["text"].as_str().expect("text");
    assert!(text.contains("100000"));
    assert!(text.contains("publish_research_dossier"));
}

#[tokio::test]
async fn get_errors() {
    let (_, err) = call("prompts/get", json!({"name": "invest_lumpsum"})).await;
    assert!(err);
    let (_, err) = call("prompts/get", json!({"name": "nope"})).await;
    assert!(err);
}
