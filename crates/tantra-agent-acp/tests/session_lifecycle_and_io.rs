//! Tests for Gap 0017 (ACP session/close & idle-TTL reaper) and Gap 0028
//! (prompt image/resource attachments and tool rawInput/rawOutput payloads).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};
use tantra_agent_acp::{AgentHost, SessionBinder, StaticCatalog, serve, serve_with_idle_ttl};
use tantra_agent_chat::{FakeChatTool, InMemorySessionStore, ToolRegistry, ToolRisk, TurnConfig};
use tantra_agent_core::{RuntimeMode, SessionId, SessionScope, TantraResultEnvelope};
use tantra_agent_llm::{MessagePart, ScriptedFakeLlm};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

#[derive(Default)]
struct RecordingBinder {
    bound: Mutex<Vec<SessionId>>,
    released: Mutex<Vec<SessionId>>,
}

#[async_trait]
impl SessionBinder for RecordingBinder {
    fn scope(&self) -> SessionScope {
        SessionScope::new("alice/ws", RuntimeMode::Live)
    }
    async fn bind(&self, session: SessionId) -> bool {
        self.bound.lock().unwrap().push(session);
        true
    }
    async fn release(&self, session: SessionId) {
        self.released.lock().unwrap().push(session);
    }
}

async fn rpc_and_notifications<
    R: tokio::io::AsyncBufRead + Unpin,
    W: tokio::io::AsyncWrite + Unpin,
>(
    rd: &mut R,
    w: &mut W,
    id: u64,
    method: &str,
    params: Value,
) -> (Value, Vec<Value>) {
    let msg = json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
    w.write_all(format!("{msg}\n").as_bytes()).await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        let mut notifications = Vec::new();
        let mut line = String::new();
        loop {
            line.clear();
            assert!(rd.read_line(&mut line).await.unwrap() > 0, "stream closed");
            let v: Value = serde_json::from_str(line.trim()).unwrap();
            if v.get("id") == Some(&json!(id)) {
                return (v, notifications);
            }
            notifications.push(v);
        }
    })
    .await
    .expect("rpc timeout")
}

async fn rpc<R: tokio::io::AsyncBufRead + Unpin, W: tokio::io::AsyncWrite + Unpin>(
    rd: &mut R,
    w: &mut W,
    id: u64,
    method: &str,
    params: Value,
) -> Value {
    rpc_and_notifications(rd, w, id, method, params).await.0
}

fn make_host(
    llm: Arc<ScriptedFakeLlm>,
    tools: ToolRegistry,
    max_sessions: usize,
) -> Arc<AgentHost> {
    Arc::new(AgentHost {
        system_prompt: "test".into(),
        tools: Arc::new(tools.snapshot()),
        store: Arc::new(InMemorySessionStore::new()),
        catalog: Arc::new(StaticCatalog::new().with_model("fake-a", "Fake A", llm)),
        turn_config: TurnConfig::default(),
        max_sessions,
    })
}

#[tokio::test]
async fn gap_0017_session_close_reclaims_slots_and_releases_binder() {
    let llm = Arc::new(ScriptedFakeLlm::new("fake-a"));
    let binder = Arc::new(RecordingBinder::default());
    let host = make_host(llm, ToolRegistry::new(), 2);

    let (client, agent) = tokio::io::duplex(64 * 1024);
    let (a_r, a_w) = tokio::io::split(agent);
    let (c_r, mut c_w) = tokio::io::split(client);
    let b: Arc<dyn SessionBinder> = binder.clone();
    let server = tokio::spawn(serve(host, a_r, a_w, Some(b)));
    let mut rd = BufReader::new(c_r);

    let init = rpc(
        &mut rd,
        &mut c_w,
        1,
        "initialize",
        json!({"protocolVersion":1,"clientCapabilities":{}}),
    )
    .await;
    assert_eq!(
        init["result"]["agentCapabilities"]["promptCapabilities"]["image"],
        json!(true)
    );

    // Open and close 17 sessions across max_sessions=2 to verify slots never leak.
    let mut rpc_id = 2u64;
    for _ in 0..17 {
        let created = rpc(
            &mut rd,
            &mut c_w,
            rpc_id,
            "session/new",
            json!({"cwd":"/","mcpServers":[]}),
        )
        .await;
        rpc_id += 1;
        let sid = created["result"]["sessionId"]
            .as_str()
            .expect("sessionId")
            .to_string();

        let closed = rpc(
            &mut rd,
            &mut c_w,
            rpc_id,
            "session/close",
            json!({"sessionId": sid}),
        )
        .await;
        rpc_id += 1;
        assert!(closed.get("error").is_none(), "close failed: {closed}");
    }
    assert_eq!(binder.bound.lock().unwrap().len(), 17);
    assert_eq!(binder.released.lock().unwrap().len(), 17);

    // Closing an unknown session fails cleanly.
    let unknown = rpc(
        &mut rd,
        &mut c_w,
        rpc_id,
        "session/close",
        json!({"sessionId": "missing-id"}),
    )
    .await;
    assert!(unknown.get("error").is_some());

    drop(c_w);
    drop(rd);
    let _ = tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .expect("serve ends")
        .unwrap();
}

#[tokio::test]
async fn gap_0017_idle_ttl_reaps_inactive_sessions_and_releases_binder() {
    let llm = Arc::new(ScriptedFakeLlm::new("fake-a"));
    let binder = Arc::new(RecordingBinder::default());
    let host = make_host(llm, ToolRegistry::new(), 1);

    let (client, agent) = tokio::io::duplex(64 * 1024);
    let (a_r, a_w) = tokio::io::split(agent);
    let (c_r, mut c_w) = tokio::io::split(client);
    let b: Arc<dyn SessionBinder> = binder.clone();
    let server = tokio::spawn(serve_with_idle_ttl(
        host,
        a_r,
        a_w,
        Some(b),
        Duration::from_millis(50),
    ));
    let mut rd = BufReader::new(c_r);

    rpc(
        &mut rd,
        &mut c_w,
        1,
        "initialize",
        json!({"protocolVersion":1,"clientCapabilities":{}}),
    )
    .await;

    let first = rpc(
        &mut rd,
        &mut c_w,
        2,
        "session/new",
        json!({"cwd":"/","mcpServers":[]}),
    )
    .await;
    let first_sid = first["result"]["sessionId"].as_str().unwrap().to_string();

    // Immediately opening a second session hits max_sessions=1.
    let blocked = rpc(
        &mut rd,
        &mut c_w,
        3,
        "session/new",
        json!({"cwd":"/","mcpServers":[]}),
    )
    .await;
    assert!(blocked.get("error").is_some(), "expected limit error");

    // Wait for the idle-TTL reaper to expire first_sid and release its binding.
    for _ in 0..40 {
        if !binder.released.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        binder.released.lock().unwrap().len(),
        1,
        "expected reaper to release {first_sid}"
    );

    // Slot is now free again!
    let second = rpc(
        &mut rd,
        &mut c_w,
        4,
        "session/new",
        json!({"cwd":"/","mcpServers":[]}),
    )
    .await;
    assert!(second["result"]["sessionId"].as_str().is_some(), "{second}");

    drop(c_w);
    drop(rd);
    let _ = tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .expect("serve ends")
        .unwrap();
}

#[tokio::test]
async fn gap_0028_prompt_images_and_tool_raw_io_forwarded() {
    let llm = Arc::new(ScriptedFakeLlm::new("fake-a").with_vision());
    llm.push_tool_call_response(
        "c1",
        "quote",
        json!({ "symbol": "NSE:RELIANCE-EQ", "depth": 5 }),
    );
    llm.push_text_response("Looked at chart and quote.");

    let tool = FakeChatTool::new("quote", ToolRisk::ReadOnly);
    let env = TantraResultEnvelope::ok(
        "quote",
        json!({ "ltp": "2950.25", "symbol": "NSE:RELIANCE-EQ" }),
    );
    tool.set_result(Ok(serde_json::to_value(env).unwrap()));
    let mut reg = ToolRegistry::new();
    reg.register_all(vec![Arc::new(tool)]);

    let host = make_host(llm.clone(), reg, 4);
    let (client, agent) = tokio::io::duplex(64 * 1024);
    let (a_r, a_w) = tokio::io::split(agent);
    let (c_r, mut c_w) = tokio::io::split(client);
    let server = tokio::spawn(serve(host, a_r, a_w, None));
    let mut rd = BufReader::new(c_r);

    rpc(
        &mut rd,
        &mut c_w,
        1,
        "initialize",
        json!({"protocolVersion":1,"clientCapabilities":{}}),
    )
    .await;
    let sess = rpc(
        &mut rd,
        &mut c_w,
        2,
        "session/new",
        json!({"cwd":"/","mcpServers":[]}),
    )
    .await;
    let sid = sess["result"]["sessionId"].as_str().unwrap().to_string();

    let (prompt_resp, notifs) = rpc_and_notifications(
        &mut rd,
        &mut c_w,
        3,
        "session/prompt",
        json!({
            "sessionId": sid,
            "prompt": [
                { "type": "text", "text": "Analyze this breakout" },
                { "type": "image", "mimeType": "image/png", "data": "iVBORw0KGgo=" },
                { "type": "resource_link", "name": "chart.json", "uri": "tantra://charts/1" }
            ]
        }),
    )
    .await;
    assert_eq!(prompt_resp["result"]["stopReason"], "end_turn");

    // Verify image part + resource link text reached the LLM request.
    let reqs = llm.served_requests();
    assert!(!reqs.is_empty());
    let user_msg = reqs[0]
        .messages
        .iter()
        .find(|m| {
            m.parts
                .iter()
                .any(|p| matches!(p, MessagePart::Image { .. }))
        })
        .expect("expected user message with MessagePart::Image");
    assert!(user_msg.content.contains("Analyze this breakout"));
    assert!(user_msg.content.contains("tantra://charts/1"));

    // Verify ToolCall carries rawInput and ToolCallUpdate carries rawOutput.
    let mut saw_raw_in = false;
    let mut saw_raw_out = false;
    for n in &notifs {
        let upd = &n["params"]["update"];
        if upd["sessionUpdate"] == "tool_call" {
            assert_eq!(upd["name"], "quote");
            assert_eq!(upd["rawInput"]["symbol"], "NSE:RELIANCE-EQ");
            saw_raw_in = true;
        }
        if upd["sessionUpdate"] == "tool_call_update" {
            assert_eq!(upd["name"], "quote");
            assert_eq!(upd["rawOutput"]["data"]["ltp"], "2950.25");
            saw_raw_out = true;
        }
    }
    assert!(saw_raw_in, "missing tool_call.rawInput in {notifs:?}");
    assert!(
        saw_raw_out,
        "missing tool_call_update.rawOutput in {notifs:?}"
    );

    drop(c_w);
    drop(rd);
    let _ = tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .expect("serve ends")
        .unwrap();
}
