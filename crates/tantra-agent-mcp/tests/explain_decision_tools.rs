//! `explain_decision` reads the recorded decision + risk outcome from the audit store.

use std::sync::Arc;

use chrono::{DateTime, Utc};
use rust_decimal_macros::dec;
use serde_json::{Value, json};
use tantra_agent_mcp::tools::list_tool_definitions;
use tantra_agent_mcp::{McpError, McpServer};
use tantra_agent_replay::{
    DecisionAuditWriter, InMemoryDecisionAuditStore, LlmAuditRecord, RiskOutcome,
};
use tantra_core::{AlgoId, Decision, Exchange, InstrumentId, OrderSide, Price, Quantity};
use tantra_risk::RiskRefusal;

const TS: &str = "2026-11-28T09:15:00Z";

fn ts() -> DateTime<Utc> {
    TS.parse().expect("ts")
}

fn record() -> LlmAuditRecord {
    LlmAuditRecord::new(
        ts(),
        "mock-model",
        dec!(0.2),
        7,
        r#"{"ltp":"3498.50"}"#,
        "PROMPT",
        "RESPONSE",
        Decision::PlaceOrder {
            instrument: InstrumentId::try_new(Exchange::Nse, "TCS").expect("instrument"),
            side: OrderSide::Buy,
            qty: Quantity::try_new(dec!(20)).expect("qty"),
            price_limit: Some(Price::try_new(dec!(3500)).expect("px")),
            algo_id: AlgoId::parse("ALGO_X").expect("algo"),
            rationale: None,
        },
    )
}

fn refused() -> RiskOutcome {
    RiskOutcome::Refused {
        refusal: RiskRefusal::AlgoNotRegistered {
            algo_id: "ALGO_X".into(),
            reason: "not registered with broker".into(),
        },
    }
}

async fn setup(outcome: Option<RiskOutcome>) -> (McpServer, String) {
    let store = Arc::new(InMemoryDecisionAuditStore::new());
    let chained = store.append_decision(record()).await.expect("append");
    if let Some(o) = outcome {
        store
            .record_risk_outcome(chained.record_hash, ts(), o)
            .await
            .expect("risk");
    }
    let hash = chained.record_hash_hex();
    (McpServer::new().with_decision_audit_reader(store), hash)
}

async fn data(server: &McpServer, args: Value) -> Value {
    let out = server
        .call_tool("explain_decision", args)
        .await
        .expect("ok");
    out["data"].clone()
}

#[tokio::test]
async fn golden_refused_by_hash() {
    let (s, h) = setup(Some(refused())).await;
    let d = data(&s, json!({ "record_hash": h })).await;
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/golden/explain_decision_refused.json"
    );
    let pretty = serde_json::to_string_pretty(&d).expect("json") + "\n";
    if std::env::var("UPDATE_GOLDEN").as_deref() == Ok("1") {
        std::fs::write(path, &pretty).expect("write golden");
    }
    let want = std::fs::read_to_string(path).expect("golden");
    assert_eq!(
        serde_json::from_str::<Value>(&want).expect("golden json"),
        d
    );
    assert!(!pretty.contains("ALL PASSED"));
}

#[tokio::test]
async fn lookup_by_sequence_matches_hash() {
    let (s, h) = setup(Some(refused())).await;
    let a = data(&s, json!({ "record_hash": h })).await;
    let b = data(&s, json!({ "sequence_number": 0 })).await;
    assert_eq!(a, b);
}

#[tokio::test]
async fn passed_and_not_recorded() {
    let (s, _) = setup(Some(RiskOutcome::Passed)).await;
    let d = data(&s, json!({ "sequence_number": 0 })).await;
    assert_eq!(d["risk_check"]["status"], "passed");
    let (s, _) = setup(None).await;
    let d = data(&s, json!({ "sequence_number": 0 })).await;
    assert_eq!(d["risk_check"]["status"], "not_recorded");
}

#[tokio::test]
async fn negatives() {
    let (s, h) = setup(None).await;
    let call = |a: Value| s.call_tool("explain_decision", a);
    assert!(matches!(
        call(json!({ "record_hash": h, "sequence_number": 0 })).await,
        Err(McpError::InvalidArguments(_))
    ));
    assert!(matches!(
        call(json!({})).await,
        Err(McpError::InvalidArguments(_))
    ));
    assert!(matches!(
        call(json!({ "record_hash": "zz" })).await,
        Err(McpError::InvalidArguments(_))
    ));
    assert!(matches!(
        call(json!({ "sequence_number": 0, "extra": 1 })).await,
        Err(McpError::InvalidArguments(_))
    ));
    assert!(matches!(
        call(json!({ "sequence_number": 99 })).await,
        Err(McpError::NotFound(_))
    ));
    assert!(matches!(
        McpServer::new()
            .call_tool("explain_decision", json!({ "sequence_number": 0 }))
            .await,
        Err(McpError::Unavailable(_))
    ));
}

#[test]
fn tool_def_is_closed() {
    let defs = list_tool_definitions();
    let d = defs
        .iter()
        .find(|d| d["name"] == "explain_decision")
        .expect("def");
    assert_eq!(d["inputSchema"]["additionalProperties"], false);
}
