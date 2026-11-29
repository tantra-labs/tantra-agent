use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};
use tantra_agent_chat::event::{CallId, TurnId};
use tantra_agent_chat::permission::{ToolRisk, ToolTraits};
use tantra_agent_chat::{ChatTool, ToolContext, ToolRegistry};
use tantra_agent_core::{SessionId, ToolError, ToolOrigin, ToolOutput, ToolSpec};
use tantra_agent_mcp::{
    McpError, McpServer, RpcMessage, list_tool_definitions, register_quant_chat_tools,
};

struct EchoTool {
    spec: ToolSpec,
    risk: ToolRisk,
}

impl EchoTool {
    fn arc(name: &str, desc: &str, risk: ToolRisk) -> Arc<dyn ChatTool> {
        Arc::new(Self {
            spec: ToolSpec::new(name, desc, json!({"type": "object"})),
            risk,
        })
    }
}

#[async_trait]
impl ChatTool for EchoTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }
    fn traits(&self) -> ToolTraits {
        ToolTraits {
            risk: self.risk,
            ..ToolTraits::default()
        }
    }
    async fn execute(&self, input: Value, ctx: ToolContext) -> Result<ToolOutput, ToolError> {
        Ok(ToolOutput::ok(
            self.spec.name.clone(),
            json!({"session": ctx.session_id.is_some(), "input": input}),
        ))
    }
}

fn server() -> McpServer {
    let mut reg = ToolRegistry::new();
    reg.register(EchoTool::arc(
        "echo_read",
        "echo reader",
        ToolRisk::ReadOnly,
    ));
    reg.register(EchoTool::arc("echo_trade", "echo trader", ToolRisk::Trade));
    reg.register(EchoTool::arc(
        "present_view",
        "chat present",
        ToolRisk::ReadOnly,
    ));
    McpServer::new().with_chat_tools(reg.snapshot())
}

async fn rpc(server: &McpServer, method: &str, params: Value) -> (Option<Value>, bool) {
    let msg = RpcMessage::Request {
        id: json!(1),
        method: method.into(),
        params,
    };
    match server.handle_message(&msg).await {
        Some(RpcMessage::Response { result, error, .. }) => (result, error.is_some()),
        other => panic!("unexpected {other:?}"),
    }
}

#[tokio::test]
async fn tools_list_filters_by_risk() {
    let s = server();
    let (result, err) = rpc(&s, "tools/list", json!({})).await;
    assert!(!err);
    let names: Vec<String> = result.unwrap()["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect();
    assert!(names.contains(&"echo_read".to_string()));
    assert!(!names.contains(&"echo_trade".to_string()));
    assert!(names.contains(&"tantra_portfolio_optimize".to_string()));
}

#[tokio::test]
async fn call_routes_to_chat_tool() {
    let s = server();
    let v = s
        .call_tool_in_session("echo_read", json!({"a": 1}), Some(SessionId::new()))
        .await
        .unwrap();
    assert_eq!(v["data"]["session"], json!(true));
    let (result, err) = rpc(
        &s,
        "tools/call",
        json!({"name": "echo_read", "arguments": {"a": 1}}),
    )
    .await;
    assert!(!err && result.is_some());
    let e = s
        .call_tool_in_session("echo_trade", json!({}), None)
        .await
        .unwrap_err();
    assert!(matches!(e, McpError::MethodNotFound(_)));
}

#[tokio::test]
async fn mcp_name_wins_collision() {
    let s = server();
    let cat = s.catalog();
    let e = cat.get("present_view").unwrap();
    assert_eq!(e.origin, ToolOrigin::Quant);
}

#[tokio::test]
async fn search_finds_chat_origin() {
    let s = server();
    let v = s
        .call_tool("tantra_search_tools", json!({"query": "echo"}))
        .await
        .unwrap();
    let tools = v["data"]["tools"].as_array().unwrap();
    let hit = tools.iter().find(|t| t["name"] == "echo_read").unwrap();
    assert_eq!(hit["origin"], "chat");
}

#[tokio::test]
async fn register_quant_tools_skips_existing() {
    let mut reg = ToolRegistry::new();
    reg.register(EchoTool::arc(
        "present_view",
        "chat present",
        ToolRisk::ReadOnly,
    ));
    let server = Arc::new(McpServer::new().with_chat_tools(reg.snapshot()));
    let n = register_quant_chat_tools(&mut reg, Arc::clone(&server));
    assert_eq!(n, list_tool_definitions().len() - 1);
    let set = reg.snapshot();
    assert_eq!(
        set.get("present_view").unwrap().spec().description,
        "chat present"
    );
    assert!(matches!(
        set.get("run_backtest").unwrap().traits().risk,
        ToolRisk::Execute
    ));
    let (tx, _rx) = tokio::sync::mpsc::channel(16);
    let ctx = ToolContext::new(None, TurnId(0), CallId::new("c1"), tx);
    let out = set
        .get("get_indicator_catalog")
        .unwrap()
        .execute(json!({}), ctx)
        .await
        .unwrap();
    assert!(out.ok);
}

/// Security invariant: MCP has no permission prompt, so no non-ReadOnly chat tool may be
/// listed, searched, described, or called over MCP, under any name spelling.
#[tokio::test]
async fn non_read_only_chat_tools_are_unreachable_over_mcp() {
    let mut reg = ToolRegistry::new();
    reg.register(EchoTool::arc(
        "echo_read",
        "echo reader",
        ToolRisk::ReadOnly,
    ));
    let blocked = [
        ("echo_write", ToolRisk::LocalWrite),
        ("echo_exec", ToolRisk::Execute),
        ("echo_ext", ToolRisk::External),
        ("echo_trade", ToolRisk::Trade),
    ];
    for (name, risk) in blocked {
        reg.register(EchoTool::arc(name, "echo blocked", risk));
    }
    let s = McpServer::new().with_chat_tools(reg.snapshot());

    let (result, err) = rpc(&s, "tools/list", json!({})).await;
    assert!(!err);
    let listed = result.unwrap()["tools"].to_string();
    assert!(listed.contains("echo_read"));

    let (search, err) = rpc(
        &s,
        "tools/call",
        json!({"name": "tantra_search_tools", "arguments": {"query": "echo"}}),
    )
    .await;
    assert!(!err);
    let found = search.unwrap()["structuredContent"].to_string();
    assert!(found.contains("echo_read"));

    for (name, _) in blocked {
        assert!(!listed.contains(name), "{name} listed over MCP");
        assert!(!found.contains(name), "{name} searchable over MCP");

        let (_, err) = rpc(
            &s,
            "tools/call",
            json!({"name": "tantra_describe_tool", "arguments": {"tool_name": name}}),
        )
        .await;
        assert!(err, "{name} describable over MCP");

        for spelling in [name.to_string(), format!("tantra_{name}")] {
            let res = s
                .call_tool_in_session(&spelling, json!({}), Some(SessionId::new()))
                .await;
            assert!(
                matches!(res, Err(McpError::MethodNotFound(_))),
                "{spelling} callable over MCP: {res:?}"
            );
            let (_, err) = rpc(&s, "tools/call", json!({"name": spelling, "arguments": {}})).await;
            assert!(err, "{spelling} callable over MCP RPC");
        }
    }
}

/// Calls resolve names the same way `tantra_describe_tool` does.
#[tokio::test]
async fn calls_accept_prefixed_and_unprefixed_catalog_names() {
    let s = server();
    let quant = s
        .call_tool_in_session("tantra_get_indicator_catalog", json!({}), None)
        .await;
    assert!(quant.is_ok(), "{quant:?}");
    let chat = s
        .call_tool_in_session("tantra_echo_read", json!({}), Some(SessionId::new()))
        .await
        .expect("prefixed read-only chat tool resolves");
    assert_eq!(chat["data"]["session"], json!(true));
}

/// `handle_message_in_session` forwards the session id to chat tools on `tools/call`.
#[tokio::test]
async fn rpc_in_session_forwards_session() {
    let s = server();
    let msg = RpcMessage::Request {
        id: json!(9),
        method: "tools/call".into(),
        params: json!({"name": "echo_read", "arguments": {}}),
    };
    let session_flag = |resp: Option<RpcMessage>| match resp {
        Some(RpcMessage::Response {
            result: Some(r), ..
        }) => r["structuredContent"]["data"]["session"].clone(),
        other => panic!("unexpected {other:?}"),
    };
    let with = s
        .handle_message_in_session(&msg, Some(SessionId::new()))
        .await;
    assert_eq!(session_flag(with), json!(true));
    let without = s.handle_message(&msg).await;
    assert_eq!(session_flag(without), json!(false));
}
