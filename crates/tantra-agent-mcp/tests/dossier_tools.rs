//! Tests for `publish_research_dossier` / `get_research_dossier`.

use std::collections::HashMap;
use std::sync::Arc;

use serde_json::{Value, json};
use tantra_agent_chat::ToolRegistry;
use tantra_agent_chat::permission::ToolRisk;
use tantra_agent_core::{DossierSinkError, DossierSinkPort, PublishedDossier, SessionId};
use tantra_agent_mcp::{McpError, McpServer, RpcMessage, register_quant_chat_tools};
use tantra_research::{DossierId, ResearchDossier};
use tokio::sync::Mutex;

type Store = Mutex<HashMap<DossierId, (Option<SessionId>, ResearchDossier)>>;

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
    ) -> Result<PublishedDossier, DossierSinkError> {
        let id = dossier.dossier_id();
        let claimed = dossier.receipt().status();
        self.store.lock().await.insert(id, (session, dossier));
        Ok(PublishedDossier {
            dossier_id: id,
            claimed_status: claimed,
            effective_status: claimed,
            checked: vec!["sink".into()],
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
            .map(|(_, d)| d.clone())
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
    assert!(checked.contains(&json!("data_ref:r1")));
    assert!(checked.contains(&json!("sink")));
    let store = sink.store.lock().await;
    assert!(store.values().all(|(s, _)| s.is_some()));
    assert_eq!(store.len(), 1);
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
