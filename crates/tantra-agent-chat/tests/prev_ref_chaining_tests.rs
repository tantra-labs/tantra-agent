//! Server-side `prev:` reference chaining in the turn loop (tantra-agent gap 0031, plan 0023).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};
use tokio::time::timeout;

use tantra_agent_chat::{
    ChatAgent, ChatTool, InMemorySessionStore, PermissionDecision, PlanContext, SessionEvent,
    SessionSelector, ToolContext, ToolOutcome, ToolPlan, ToolRegistry, ToolRisk, ToolTraits,
    TurnOutcome,
};
use tantra_agent_core::evidence::PREV_REF_GUIDE;
use tantra_agent_core::{RuntimeMode, SessionScope, ToolError, ToolOutput, ToolSpec};
use tantra_agent_llm::ScriptedFakeLlm;

struct SinkTool {
    spec: ToolSpec,
    risk: ToolRisk,
    seen: Arc<Mutex<Option<Value>>>,
}

#[async_trait]
impl ChatTool for SinkTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }
    fn traits(&self) -> ToolTraits {
        ToolTraits::new(self.risk)
    }
    fn plan(&self, _i: &Value, _c: &PlanContext<'_>) -> Result<ToolPlan, ToolError> {
        Ok(ToolPlan::new("sink"))
    }
    async fn execute(&self, input: Value, _ctx: ToolContext) -> Result<ToolOutput, ToolError> {
        if let Ok(mut g) = self.seen.lock() {
            *g = Some(input);
        }
        Ok(ToolOutput::ok(&self.spec.name, json!({"done": true})))
    }
}

struct SourceTool {
    spec: ToolSpec,
    fail: bool,
}

#[async_trait]
impl ChatTool for SourceTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }
    fn traits(&self) -> ToolTraits {
        ToolTraits::new(ToolRisk::ReadOnly)
    }
    fn plan(&self, _i: &Value, _c: &PlanContext<'_>) -> Result<ToolPlan, ToolError> {
        Ok(ToolPlan::new("source"))
    }
    async fn execute(&self, _input: Value, _ctx: ToolContext) -> Result<ToolOutput, ToolError> {
        if self.fail {
            return Ok(ToolOutput::failed(
                &self.spec.name,
                json!({"error": "boom"}),
            ));
        }
        Ok(ToolOutput::ok(
            &self.spec.name,
            json!({"bars": [{"c": "1.5"}, {"c": "2.5"}, {"c": "3.5"}]}),
        ))
    }
}

struct Run {
    seen: Option<Value>,
    errors: Vec<String>,
    llm: Arc<ScriptedFakeLlm>,
    prompts: Vec<Value>,
}

async fn run(second_ref: &str) -> Run {
    run_with(second_ref, false, ToolRisk::ReadOnly).await
}

async fn run_with(second_ref: &str, source_fails: bool, sink_risk: ToolRisk) -> Run {
    let llm = Arc::new(ScriptedFakeLlm::new("test-claude"));
    llm.push_tool_call_response("call_a", "tool_a", json!({}));
    llm.push_tool_call_response("call_b", "tool_b", json!({ "series": second_ref }));
    llm.push_text_response("done");

    let seen = Arc::new(Mutex::new(None));
    let mut registry = ToolRegistry::new();
    registry.register(Arc::new(SourceTool {
        spec: ToolSpec::new("tool_a", "source", json!({"type": "object"})),
        fail: source_fails,
    }));
    registry.register(Arc::new(SinkTool {
        spec: ToolSpec::new("tool_b", "sink", json!({"type": "object"})),
        risk: sink_risk,
        seen: seen.clone(),
    }));
    let store = Arc::new(InMemorySessionStore::new());
    let agent = ChatAgent::builder(llm.clone(), registry, store)
        .build()
        .expect("agent build");
    let (handle, mut events) = agent
        .open(SessionSelector::New(SessionScope::new(
            "default",
            RuntimeMode::Paper,
        )))
        .await
        .expect("open");
    handle.submit("go").await.expect("submit");

    let mut errors = Vec::new();
    let mut prompts = Vec::new();
    while let Ok(Some(ev)) = timeout(Duration::from_secs(5), events.recv()).await {
        match ev {
            SessionEvent::ToolFinished {
                outcome: ToolOutcome::Error(m),
                ..
            } => errors.push(m),
            SessionEvent::PermissionRequested(mut p) => {
                prompts.push(p.input.clone());
                if let Some(r) = p.responder.take() {
                    let _ = r.respond(PermissionDecision::AllowOnce);
                }
            }
            SessionEvent::TurnEnded { outcome, .. } => {
                assert_eq!(outcome, TurnOutcome::Completed);
                break;
            }
            _ => {}
        }
    }
    let seen = seen.lock().ok().and_then(|g| g.clone());
    Run {
        seen,
        errors,
        llm,
        prompts,
    }
}

#[tokio::test]
async fn prev_ref_is_substituted_with_full_value() {
    let r = run("prev:call_a.bars").await;
    assert_eq!(
        r.seen,
        Some(json!({"series": [{"c": "1.5"}, {"c": "2.5"}, {"c": "3.5"}]}))
    );
    assert!(r.errors.is_empty());

    let reqs = r.llm.served_requests();
    let p1 = reqs[0].system_prompt.clone().unwrap_or_default();
    let p2 = reqs[1].system_prompt.clone().unwrap_or_default();
    assert!(!p1.contains(PREV_REF_GUIDE));
    assert!(p2.contains(PREV_REF_GUIDE));
}

#[tokio::test]
async fn unknown_ref_is_rejected_without_executing() {
    let r = run("prev:call_zzz.bars").await;
    assert!(r.seen.is_none());
    assert_eq!(r.errors.len(), 1);
    assert!(r.errors[0].contains("prev:call_zzz.bars"));
}

#[tokio::test]
async fn ref_to_failed_call_is_rejected() {
    let r = run_with("prev:call_a.bars", true, ToolRisk::ReadOnly).await;
    assert!(r.seen.is_none());
    assert!(r.errors.iter().any(|e| e.contains("prev:call_a.bars")));
}

#[tokio::test]
async fn permission_prompt_carries_resolved_value() {
    let r = run_with("prev:call_a.bars", false, ToolRisk::LocalWrite).await;
    let expected = json!({"series": [{"c": "1.5"}, {"c": "2.5"}, {"c": "3.5"}]});
    assert_eq!(r.prompts, vec![expected.clone()]);
    assert_eq!(r.seen, Some(expected));
}
