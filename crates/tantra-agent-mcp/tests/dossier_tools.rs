//! Tests for `publish_research_dossier`, `get_research_dossier`, and `report_research_step`.

use std::collections::HashMap;
use std::sync::Arc;

use rust_decimal::Decimal;
use serde_json::{Value, json};
use tantra_agent_chat::ToolRegistry;
use tantra_agent_chat::permission::ToolRisk;
use tantra_agent_core::{
    DossierSinkError, DossierSinkPort, PublishedDossier, ResearchProgressEvent,
    ResearchProgressSink, ResearchStepStatus, SessionId,
};
use tantra_agent_mcp::{McpError, McpServer, RpcMessage, register_quant_chat_tools};
use tantra_research::{DossierId, ResearchDossier};
use tokio::sync::Mutex;

type StoreEntry = (Option<SessionId>, ResearchDossier, Vec<String>);
type Store = Mutex<HashMap<DossierId, StoreEntry>>;

#[derive(Default)]
struct FakeSink {
    store: Store,
}

#[async_trait::async_trait]
impl DossierSinkPort for FakeSink {
    async fn publish_dossier(
        &self,
        session: Option<SessionId>,
        dossier: ResearchDossier,
        attested_data_refs: &[String],
    ) -> Result<PublishedDossier, DossierSinkError> {
        let id = dossier.dossier_id();
        let claimed = dossier.receipt().status();
        let mut checked: Vec<String> = attested_data_refs
            .iter()
            .map(|r| format!("data_ref:{r}"))
            .collect();
        checked.push("sink".into());
        self.store
            .lock()
            .await
            .insert(id, (session, dossier, attested_data_refs.to_vec()));
        Ok(PublishedDossier {
            dossier_id: id,
            claimed_status: claimed,
            effective_status: claimed,
            checked,
            unverifiable: vec![],
        })
    }

    async fn get_dossier(
        &self,
        _session: Option<SessionId>,
        dossier_id: DossierId,
    ) -> Result<ResearchDossier, DossierSinkError> {
        self.store
            .lock()
            .await
            .get(&dossier_id)
            .map(|(_, d, _)| d.clone())
            .ok_or_else(|| DossierSinkError::NotFound(dossier_id.to_string()))
    }
}

fn dossier_json(id: &str, status: &str, refs: &[&str]) -> Value {
    json!({
        "dossier_id": id,
        "use_case": "custom_research",
        "question": "Does X beat Y?",
        "summary": "X beats Y.",
        "receipt": {
            "receipt_id": uuid::Uuid::new_v4().to_string(),
            "as_of_ist": "2026-11-29T10:00:00+05:30",
            "fee_schedule_id": "zerodha-2026-10",
            "status": status,
            "data_ref_ids": refs,
        }
    })
}

fn server_with_sink() -> (McpServer, Arc<FakeSink>) {
    let sink = Arc::new(FakeSink::default());
    let server = McpServer::new().with_dossier_sink(sink.clone());
    server.data_store.export("r1", json!([1, 2, 3]));
    (server, sink)
}

#[tokio::test]
async fn publish_happy_path() {
    let (server, sink) = server_with_sink();
    let id = uuid::Uuid::new_v4().to_string();
    let out = server
        .call_tool_in_session(
            "publish_research_dossier",
            json!({"dossier": dossier_json(&id, "verified", &["r1"])}),
            Some(SessionId::new()),
        )
        .await
        .expect("publish ok");
    assert_eq!(out["data"]["dossier_id"], json!(id));
    let checked = out["data"]["checked"].as_array().expect("checked array");
    assert_eq!(checked, &vec![json!("data_ref:r1"), json!("sink")]);
    let store = sink.store.lock().await;
    assert!(store.values().all(|(s, _, _)| s.is_some()));
    assert!(
        store
            .values()
            .all(|(_, _, attested)| attested == &vec!["r1".to_string()])
    );
    assert_eq!(store.len(), 1);
}

#[tokio::test]
async fn publish_forwards_attested_data_refs_and_deduplicates_checked() {
    let (server, sink) = server_with_sink();
    server.data_store.export("r2", json!({"bars": 42}));
    let id = uuid::Uuid::new_v4().to_string();
    let sid = SessionId::new();
    let out = server
        .call_tool_in_session(
            "publish_research_dossier",
            json!({"dossier": dossier_json(&id, "verified", &["r1", "$tantra/ref/r2"])}),
            Some(sid),
        )
        .await
        .expect("publish ok");
    let checked = out["data"]["checked"].as_array().expect("checked array");
    assert_eq!(
        checked,
        &vec![
            json!("data_ref:r1"),
            json!("data_ref:$tantra/ref/r2"),
            json!("sink"),
        ]
    );
    let store = sink.store.lock().await;
    let parsed_id: DossierId = serde_json::from_value(json!(id)).expect("dossier id");
    let (recorded_session, _, attested) = store.get(&parsed_id).expect("stored entry");
    assert_eq!(*recorded_session, Some(sid));
    assert_eq!(
        attested,
        &vec!["r1".to_string(), "$tantra/ref/r2".to_string()]
    );
}

#[tokio::test]
async fn unknown_data_ref_is_unbacked() {
    let (server, sink) = server_with_sink();
    let id = uuid::Uuid::new_v4().to_string();
    let err = server
        .call_tool_in_session(
            "publish_research_dossier",
            json!({"dossier": dossier_json(&id, "verified", &["nope"])}),
            Some(SessionId::new()),
        )
        .await
        .expect_err("must fail");
    assert!(matches!(err, McpError::UnbackedClaim(_)), "{err:?}");
    assert!(sink.store.lock().await.is_empty());
}

#[tokio::test]
async fn verified_without_evidence_is_rejected() {
    let (server, sink) = server_with_sink();
    let id = uuid::Uuid::new_v4().to_string();
    let err = server
        .call_tool_in_session(
            "publish_research_dossier",
            json!({"dossier": dossier_json(&id, "verified", &[])}),
            Some(SessionId::new()),
        )
        .await
        .expect_err("must fail");
    assert!(matches!(err, McpError::InvalidArguments(_)), "{err:?}");
    assert!(sink.store.lock().await.is_empty());
}

#[tokio::test]
async fn unknown_top_level_field_is_invalid() {
    let (server, _sink) = server_with_sink();
    let id = uuid::Uuid::new_v4().to_string();
    let err = server
        .call_tool_in_session(
            "publish_research_dossier",
            json!({"dossier": dossier_json(&id, "verified", &["r1"]), "extra": 1}),
            Some(SessionId::new()),
        )
        .await
        .expect_err("must fail");
    assert!(matches!(err, McpError::InvalidArguments(_)), "{err:?}");
}

#[tokio::test]
async fn no_sink_is_unavailable() {
    let server = McpServer::new();
    server.data_store.export("r1", json!([1]));
    let id = uuid::Uuid::new_v4().to_string();
    let err = server
        .call_tool_in_session(
            "publish_research_dossier",
            json!({"dossier": dossier_json(&id, "verified", &["r1"])}),
            Some(SessionId::new()),
        )
        .await
        .expect_err("must fail");
    match err {
        McpError::Unavailable(m) => assert!(m.contains("not configured"), "{m}"),
        other => panic!("unexpected {other:?}"),
    }
}

#[tokio::test]
async fn get_round_trips_and_unknown_is_not_found() {
    let (server, _sink) = server_with_sink();
    let id = uuid::Uuid::new_v4().to_string();
    server
        .call_tool_in_session(
            "publish_research_dossier",
            json!({"dossier": dossier_json(&id, "verified", &["r1"])}),
            Some(SessionId::new()),
        )
        .await
        .expect("publish ok");
    let out = server
        .call_tool_in_session(
            "get_research_dossier",
            json!({"dossier_id": id}),
            Some(SessionId::new()),
        )
        .await
        .expect("get ok");
    assert_eq!(out["data"]["dossier_id"], json!(id));
    let err = server
        .call_tool_in_session(
            "get_research_dossier",
            json!({"dossier_id": uuid::Uuid::new_v4().to_string()}),
            None,
        )
        .await
        .expect_err("must fail");
    assert!(matches!(err, McpError::NotFound(_)), "{err:?}");
}

#[tokio::test]
async fn tools_list_includes_both() {
    let server = McpServer::new();
    let resp = server
        .handle_message(&RpcMessage::Request {
            id: json!(1),
            method: "tools/list".into(),
            params: json!({}),
        })
        .await
        .expect("response");
    let RpcMessage::Response { result, .. } = resp else {
        panic!("not a response");
    };
    let text = format!("{result:?}");
    assert!(text.contains("publish_research_dossier"));
    assert!(text.contains("get_research_dossier"));
    assert!(text.contains("report_research_step"));
}

#[tokio::test]
async fn publish_is_local_write_chat_tool() {
    let mut registry = ToolRegistry::new();
    let n = register_quant_chat_tools(&mut registry, Arc::new(McpServer::new()));
    assert!(n > 0);
    let tool = registry
        .get("publish_research_dossier")
        .expect("registered");
    assert_eq!(tool.traits().risk, ToolRisk::LocalWrite);
}

#[derive(Default)]
struct RecordingProgressSink {
    events: Mutex<Vec<(Option<SessionId>, ResearchProgressEvent)>>,
}

#[async_trait::async_trait]
impl ResearchProgressSink for RecordingProgressSink {
    async fn report_progress(
        &self,
        session: Option<SessionId>,
        event: ResearchProgressEvent,
    ) -> Result<(), DossierSinkError> {
        self.events.lock().await.push((session, event));
        Ok(())
    }
}

#[tokio::test]
async fn report_research_step_delivers_lifecycle_events_with_session_and_decimal_fraction() {
    let progress = Arc::new(RecordingProgressSink::default());
    let server = McpServer::new().with_research_progress_sink(progress.clone());
    let sid = SessionId::new();

    // Running with string fraction
    let out1 = server
        .call_tool_in_session(
            "report_research_step",
            json!({
                "step": "fetch_market_data",
                "status": "running",
                "message": "Fetching NSE daily bars",
                "fraction": "0.25"
            }),
            Some(sid),
        )
        .await
        .expect("running step ok");
    assert_eq!(out1["status"], json!("ok"));

    // Completed with JSON number fraction
    server
        .call_tool_in_session(
            "report_research_step",
            json!({
                "step": "run_portfolio_opt",
                "status": "completed",
                "message": "Optimization converged",
                "fraction": 1
            }),
            Some(sid),
        )
        .await
        .expect("completed step ok");

    // Failed without fraction
    server
        .call_tool_in_session(
            "report_research_step",
            json!({
                "step": "backtest_verify",
                "status": "failed",
                "message": "Insufficient bar history"
            }),
            Some(sid),
        )
        .await
        .expect("failed step ok");

    let recorded = progress.events.lock().await;
    assert_eq!(recorded.len(), 3);
    assert_eq!(
        recorded[0],
        (
            Some(sid),
            ResearchProgressEvent {
                step: "fetch_market_data".into(),
                status: ResearchStepStatus::Running,
                message: "Fetching NSE daily bars".into(),
                fraction: Some(Decimal::new(25, 2)),
            }
        )
    );
    assert_eq!(
        recorded[1],
        (
            Some(sid),
            ResearchProgressEvent {
                step: "run_portfolio_opt".into(),
                status: ResearchStepStatus::Completed,
                message: "Optimization converged".into(),
                fraction: Some(Decimal::ONE),
            }
        )
    );
    assert_eq!(
        recorded[2],
        (
            Some(sid),
            ResearchProgressEvent {
                step: "backtest_verify".into(),
                status: ResearchStepStatus::Failed,
                message: "Insufficient bar history".into(),
                fraction: None,
            }
        )
    );
}

#[tokio::test]
async fn report_research_step_rejects_invalid_inputs_and_unconfigured_sink() {
    let progress = Arc::new(RecordingProgressSink::default());
    let server = McpServer::new().with_research_progress_sink(progress.clone());

    // Out-of-range fraction > 1 (number and string)
    for bad_frac in [json!(1.5), json!("1.5"), json!(-0.1), json!("-0.1")] {
        let err = server
            .call_tool_in_session(
                "report_research_step",
                json!({
                    "step": "s1",
                    "status": "running",
                    "message": "working",
                    "fraction": bad_frac
                }),
                None,
            )
            .await
            .expect_err("out-of-range fraction must fail");
        assert!(matches!(err, McpError::InvalidArguments(_)), "{err:?}");
    }

    // Empty / whitespace step and oversized step (> 128 chars)
    for bad_step in ["", "   ", &"x".repeat(129)] {
        let err = server
            .call_tool_in_session(
                "report_research_step",
                json!({
                    "step": bad_step,
                    "status": "running",
                    "message": "working"
                }),
                None,
            )
            .await
            .expect_err("invalid step must fail");
        assert!(matches!(err, McpError::InvalidArguments(_)), "{err:?}");
    }

    // Oversized message (> 1024 chars)
    let err = server
        .call_tool_in_session(
            "report_research_step",
            json!({
                "step": "s1",
                "status": "running",
                "message": "m".repeat(1025)
            }),
            None,
        )
        .await
        .expect_err("oversized message must fail");
    assert!(matches!(err, McpError::InvalidArguments(_)), "{err:?}");

    assert!(progress.events.lock().await.is_empty());

    // Unconfigured sink -> Unavailable
    let unconfigured = McpServer::new();
    let err = unconfigured
        .call_tool_in_session(
            "report_research_step",
            json!({
                "step": "s1",
                "status": "running",
                "message": "working",
                "fraction": 0.5
            }),
            None,
        )
        .await
        .expect_err("unconfigured sink must fail");
    match err {
        McpError::Unavailable(msg) => {
            assert_eq!(msg, "research progress sink not configured");
        }
        other => panic!("expected Unavailable, got {other:?}"),
    }
}
