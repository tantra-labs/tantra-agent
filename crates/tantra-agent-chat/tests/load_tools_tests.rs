//! Built-in `tantra_load_tools` and Progressive default (tantra-agent gap 0031, plan 0023).

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::time::timeout;

use tantra_agent_chat::context::{DEFAULT_CORE_TOOLS, LOAD_TOOLS_NAME};
use tantra_agent_chat::{
    ChatAgent, ChatConfig, FakeChatTool, InMemorySessionStore, SessionEvent, SessionSelector,
    ToolDisclosurePolicy, ToolOutcome, ToolRegistry, ToolRisk, TurnOutcome,
};
use tantra_agent_core::{RuntimeMode, SessionScope};
use tantra_agent_llm::{ChatRequest, ScriptedFakeLlm};

struct Run {
    requests: Vec<ChatRequest>,
    finished: Vec<(String, ToolOutcome, Option<Value>)>,
}

async fn run(disclosure: ToolDisclosurePolicy, script: Vec<(&str, &str, Value)>) -> Run {
    let llm = Arc::new(ScriptedFakeLlm::new("test-claude"));
    for (id, name, args) in script {
        llm.push_tool_call_response(id, name, args);
    }
    llm.push_text_response("done");
    let mut registry = ToolRegistry::new();
    registry.register(Arc::new(FakeChatTool::new("tool_a", ToolRisk::ReadOnly)));
    registry.register(Arc::new(FakeChatTool::new("tool_b", ToolRisk::ReadOnly)));
    let config = ChatConfig {
        disclosure,
        ..ChatConfig::default()
    };
    let agent = ChatAgent::builder(llm.clone(), registry, Arc::new(InMemorySessionStore::new()))
        .config(config)
        .build()
        .expect("build");
    let (handle, mut events) = agent
        .open(SessionSelector::New(SessionScope::new(
            "default",
            RuntimeMode::Paper,
        )))
        .await
        .expect("open");
    handle.submit("go").await.expect("submit");
    let mut finished = Vec::new();
    while let Ok(Some(ev)) = timeout(Duration::from_secs(5), events.recv()).await {
        match ev {
            SessionEvent::ToolFinished {
                name,
                outcome,
                raw_output,
                ..
            } => finished.push((name, outcome, raw_output)),
            SessionEvent::TurnEnded { outcome, .. } => {
                assert_eq!(outcome, TurnOutcome::Completed);
                break;
            }
            _ => {}
        }
    }
    Run {
        requests: llm.served_requests(),
        finished,
    }
}

fn progressive() -> ToolDisclosurePolicy {
    ToolDisclosurePolicy::Progressive {
        core_tools: vec!["tool_a".into()],
    }
}

fn tool_names(r: &ChatRequest) -> Vec<String> {
    r.tools.iter().map(|t| t.name.clone()).collect()
}

#[tokio::test]
async fn load_tools_unlocks_schemas_for_next_round() {
    let r = run(
        progressive(),
        vec![
            ("c1", LOAD_TOOLS_NAME, json!({"names": ["tool_b", "nope"]})),
            ("c2", "tool_b", json!({})),
        ],
    )
    .await;
    let r1 = tool_names(&r.requests[0]);
    assert!(r1.contains(&"tool_a".to_string()));
    assert!(r1.contains(&LOAD_TOOLS_NAME.to_string()));
    assert!(!r1.contains(&"tool_b".to_string()));
    let sys = r.requests[0].system_prompt.clone().unwrap_or_default();
    assert!(sys.contains("- tool_b:"));

    let (_, outcome, raw) = &r.finished[0];
    assert_eq!(*outcome, ToolOutcome::Success);
    let raw = raw.clone().expect("raw output");
    assert_eq!(raw["loaded"][0]["name"], "tool_b");
    assert_eq!(raw["unknown"], json!(["nope"]));

    assert!(tool_names(&r.requests[1]).contains(&"tool_b".to_string()));
    assert_eq!(r.finished[1].0, "tool_b");
    assert_eq!(r.finished[1].1, ToolOutcome::Success);
}

#[tokio::test]
async fn load_tools_rejects_bad_names_without_unlock() {
    let too_many: Vec<String> = (0..17).map(|i| format!("t{i}")).collect();
    for args in [
        json!({"names": []}),
        json!({"names": too_many}),
        json!({"names": [1]}),
        json!({}),
    ] {
        let r = run(progressive(), vec![("c1", LOAD_TOOLS_NAME, args)]).await;
        assert!(matches!(r.finished[0].1, ToolOutcome::Error(_)));
        assert!(!tool_names(&r.requests[1]).contains(&"tool_b".to_string()));
    }
}

#[tokio::test]
async fn load_tools_all_unknown_is_error() {
    let r = run(
        progressive(),
        vec![("c1", LOAD_TOOLS_NAME, json!({"names": ["nope"]}))],
    )
    .await;
    assert!(matches!(r.finished[0].1, ToolOutcome::Error(_)));
}

#[tokio::test]
async fn all_policy_does_not_inject_load_tools() {
    let r = run(ToolDisclosurePolicy::All, vec![("c1", "tool_a", json!({}))]).await;
    let names = tool_names(&r.requests[0]);
    assert!(!names.contains(&LOAD_TOOLS_NAME.to_string()));
    assert!(names.contains(&"tool_b".to_string()));
}

#[test]
fn progressive_is_the_default() {
    assert_eq!(
        ChatConfig::default().disclosure,
        ToolDisclosurePolicy::progressive_default()
    );
    let ToolDisclosurePolicy::Progressive { core_tools } =
        ToolDisclosurePolicy::progressive_default()
    else {
        panic!("not progressive");
    };
    assert_eq!(core_tools.len(), 12);
    assert_eq!(core_tools, DEFAULT_CORE_TOOLS);
}
