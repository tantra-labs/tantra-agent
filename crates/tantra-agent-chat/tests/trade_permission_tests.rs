//! Per-call confirmation semantics for `ToolRisk::Trade` and `confirm_each_call`.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use tokio::time::timeout;

use tantra_agent_chat::{
    ChatAgent, ChatConfig, ConfirmOverride, FakeChatTool, InMemorySessionStore, PermissionDecision,
    PermissionPolicy, SessionEvent, SessionSelector, ToolOutcome, ToolRegistry, ToolRisk,
};
use tantra_agent_core::{RuntimeMode, SessionScope};
use tantra_agent_llm::ScriptedFakeLlm;

struct Run {
    prompts: Vec<(ToolRisk, bool)>,
    finished: Vec<ToolOutcome>,
}

async fn run(
    name: &str,
    tool: FakeChatTool,
    policy: PermissionPolicy,
    respond: PermissionDecision,
) -> Run {
    let llm = Arc::new(ScriptedFakeLlm::new("test-claude"));
    llm.push_tool_call_response("call_1", name, json!({"n": 1}));
    llm.push_tool_call_response("call_2", name, json!({"n": 2}));
    llm.push_text_response("done");
    let store = Arc::new(InMemorySessionStore::new());
    let mut registry = ToolRegistry::new();
    registry.register(Arc::new(tool));
    let config = ChatConfig {
        permission_policy: policy,
        ..ChatConfig::default()
    };
    let agent = ChatAgent::builder(llm, registry, store)
        .config(config)
        .build()
        .expect("build");
    let scope = SessionScope::new("default", RuntimeMode::Paper);
    let (handle, mut events) = agent.open(SessionSelector::New(scope)).await.expect("open");
    handle.submit("go").await.expect("submit");
    let mut out = Run {
        prompts: Vec::new(),
        finished: Vec::new(),
    };
    while let Ok(Some(event)) = timeout(Duration::from_secs(5), events.recv()).await {
        match event {
            SessionEvent::PermissionRequested(mut p) => {
                out.prompts.push((p.risk, p.allow_session_grant));
                p.responder
                    .take()
                    .unwrap()
                    .respond(respond.clone())
                    .unwrap();
            }
            SessionEvent::ToolFinished { outcome, .. } => out.finished.push(outcome),
            SessionEvent::TurnEnded { .. } => break,
            _ => {}
        }
    }
    out
}

#[tokio::test]
async fn trade_tool_prompts_every_call_despite_session_grant() {
    let r = run(
        "propose_trade",
        FakeChatTool::new("propose_trade", ToolRisk::Trade),
        PermissionPolicy::Interactive,
        PermissionDecision::AllowForSession,
    )
    .await;
    assert_eq!(r.prompts.len(), 2);
    assert!(
        r.prompts
            .iter()
            .all(|(risk, g)| *risk == ToolRisk::Trade && !g)
    );
}

#[tokio::test]
async fn local_write_tool_honours_session_grant() {
    let r = run(
        "watchlist_edit",
        FakeChatTool::new("watchlist_edit", ToolRisk::LocalWrite),
        PermissionPolicy::Interactive,
        PermissionDecision::AllowForSession,
    )
    .await;
    assert_eq!(r.prompts.len(), 1);
    assert!(r.prompts[0].1);
}

#[tokio::test]
async fn trade_tool_ignores_confirm_never() {
    let r = run(
        "propose_trade",
        FakeChatTool::new("propose_trade", ToolRisk::Trade).with_confirm(ConfirmOverride::Never),
        PermissionPolicy::Interactive,
        PermissionDecision::AllowOnce,
    )
    .await;
    assert_eq!(r.prompts.len(), 2);
}

#[tokio::test]
async fn non_interactive_allow_list_never_permits_trade() {
    let allow: HashSet<String> = ["propose_trade".to_string()].into_iter().collect();
    let r = run(
        "propose_trade",
        FakeChatTool::new("propose_trade", ToolRisk::Trade),
        PermissionPolicy::NonInteractive { allow },
        PermissionDecision::AllowOnce,
    )
    .await;
    assert!(r.prompts.is_empty());
    assert!(
        r.finished
            .iter()
            .all(|o| matches!(o, ToolOutcome::Denied(_))),
        "trade tool must be denied, got {:?}",
        r.finished
    );
}
