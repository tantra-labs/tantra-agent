//! Tests for Gap 0016 (MCP transport auth/lifecycle), Gap 0020 (Decimal metrics),
//! Gap 0027 (session-scoped data refs + TTL), and Plans 0013/0014 tools.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::Router;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::routing::get;
use chrono::{DateTime, Duration, TimeZone, Utc};
use rust_decimal::Decimal;
use serde_json::{Value, json};
use tantra_agent_core::jobs::scheduler::Clock;
use tantra_agent_core::library::IndicatorLibraryPort;
use tantra_agent_core::{
    AlertDigestPrefs, AlertEvent, AlertPresetInfo, AlertRule, AlertRulePort, AlertRuleSpec,
    AlertRuleUpdate, DossierSinkError, DossierSinkPort, InstrumentClassification, PatternPort,
    PatternScanRequest, PublishedDossier, QvmScore, ResearchPortError, ScreenCatalogEntry,
    ScreenerPort, SessionId, TradePlanPort, TradePlanPresetInfo, TradePlanRequest, UniversePort,
    UniverseResolveResult, Watchlist, WatchlistPort,
};
use tantra_agent_mcp::{
    AppState, BearerTokenAuth, MAX_HTTP_BODY_BYTES, McpAuth, McpError, McpServer,
    MetricsCalculatorService, RuntimeLibraryClient, SseSessionManager, bind_sse_server,
    create_router_with_state,
};
use tantra_core::chart_pattern::{ChartPattern, PatternKind, PatternStage};
use tantra_core::{
    Exchange, InstrumentId, Money, OrderSide, Price, Quantity, SignalDirection, Timeframe,
};
use tantra_research::{
    DossierId, MetricDefinition, ResearchDossier, ScreenerFilterGroup, ScreenerRow,
    ScreenerScanRequest, ScreenerScanResponse, TradePlan, TrailRule, TrailSpec,
};
use tokio::sync::Mutex as AsyncMutex;

// ============================================================================
// Gap 0016 — MCP HTTP/SSE Auth, Caller Scoping, Drop Guard, Body Limit, Token
// ============================================================================

#[tokio::test]
async fn gap_0016_unauthenticated_401_cross_caller_403_origin_403_body_limit_413_and_drop_cleanup()
{
    let server = Arc::new(McpServer::new());
    let mgr = Arc::new(SseSessionManager::new());
    let auth: Arc<dyn McpAuth> = Arc::new(BearerTokenAuth::new([
        ("tok-alice".to_string(), "alice".to_string()),
        ("tok-bob".to_string(), "bob".to_string()),
    ]));
    let router = create_router_with_state(AppState {
        server,
        session_manager: Arc::clone(&mgr),
        auth: Some(auth),
        allowed_origins: Arc::new(vec![]),
    });

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });

    let client = reqwest::Client::new();

    // 1. Unauthenticated /rpc, /sse, /message -> 401
    let r = client
        .post(format!("http://{addr}/rpc"))
        .json(&json!({"id": 1, "method": "ping", "params": {}}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), reqwest::StatusCode::UNAUTHORIZED);

    let r = client
        .get(format!("http://{addr}/sse"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), reqwest::StatusCode::UNAUTHORIZED);

    // /health remains open
    let h = client
        .get(format!("http://{addr}/health"))
        .send()
        .await
        .unwrap();
    assert_eq!(h.status(), reqwest::StatusCode::OK);

    // 2. Disallowed Origin -> 403
    let bad_origin = client
        .post(format!("http://{addr}/rpc"))
        .bearer_auth("tok-alice")
        .header("Origin", "https://evil.example")
        .json(&json!({"id": 2, "method": "ping", "params": {}}))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_origin.status(), reqwest::StatusCode::FORBIDDEN);

    // 3. Oversized request body (> 1 MiB) -> 413
    let huge = format!(
        r#"{{"id":1,"method":"ping","params":{{"pad":"{}"}}}}"#,
        "x".repeat(MAX_HTTP_BODY_BYTES + 128)
    );
    let over = client
        .post(format!("http://{addr}/rpc"))
        .bearer_auth("tok-alice")
        .header("Content-Type", "application/json")
        .body(huge)
        .send()
        .await
        .unwrap();
    assert_eq!(over.status(), reqwest::StatusCode::PAYLOAD_TOO_LARGE);

    // 4. Alice opens SSE stream -> receives endpoint event with sessionId
    let mut sse_resp = client
        .get(format!("http://{addr}/sse"))
        .bearer_auth("tok-alice")
        .send()
        .await
        .unwrap();
    assert_eq!(sse_resp.status(), reqwest::StatusCode::OK);
    let first_chunk = sse_resp.chunk().await.unwrap().expect("endpoint chunk");
    let chunk_text = String::from_utf8_lossy(&first_chunk);
    let sid = chunk_text
        .split("sessionId=")
        .nth(1)
        .unwrap()
        .trim()
        .lines()
        .next()
        .unwrap()
        .to_string();
    assert_eq!(mgr.session_count().await, 1);

    // 5. Bob tries to POST to Alice's sessionId -> 403 Forbidden
    let cross = client
        .post(format!("http://{addr}/message?sessionId={sid}"))
        .bearer_auth("tok-bob")
        .json(&json!({"id": 3, "method": "ping", "params": {}}))
        .send()
        .await
        .unwrap();
    assert_eq!(cross.status(), reqwest::StatusCode::FORBIDDEN);

    // 6. Unknown sessionId -> 404 Not Found
    let missing = client
        .post(format!("http://{addr}/message?sessionId=does-not-exist"))
        .bearer_auth("tok-bob")
        .json(&json!({"id": 4, "method": "ping", "params": {}}))
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), reqwest::StatusCode::NOT_FOUND);

    // 7. Alice's legitimate POST -> 200 OK
    let ok = client
        .post(format!("http://{addr}/message?sessionId={sid}"))
        .bearer_auth("tok-alice")
        .json(&json!({"id": 5, "method": "ping", "params": {}}))
        .send()
        .await
        .unwrap();
    assert_eq!(ok.status(), reqwest::StatusCode::OK);

    // 8. Dropping Alice's SSE stream cleans up session via drop guard
    drop(sse_resp);
    for _ in 0..20 {
        if mgr.session_count().await == 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(15)).await;
    }
    assert_eq!(mgr.session_count().await, 0);

    handle.abort();
}

#[tokio::test]
async fn gap_0016_non_loopback_bind_refuses_without_auth() {
    let server = Arc::new(McpServer::new());
    let err = bind_sse_server("0.0.0.0:0".parse().unwrap(), server, None)
        .await
        .unwrap_err();
    assert!(matches!(err, McpError::Unauthorized(_)), "{err:?}");
}

#[tokio::test]
async fn gap_0016_caller_token_forwarded_per_request_and_debug_redacted() {
    async fn capture_auth(
        State(seen): State<Arc<AsyncMutex<Vec<Option<String>>>>>,
        headers: HeaderMap,
    ) -> axum::Json<Value> {
        let auth = headers
            .get(axum::http::header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        seen.lock().await.push(auth);
        axum::Json(json!({"api_version": "v2", "data": []}))
    }

    let seen = Arc::new(AsyncMutex::new(Vec::new()));
    let app = Router::new()
        .route("/api/v2/studies/library/entries", get(capture_auth))
        .with_state(Arc::clone(&seen));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let rt_handle = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let base_client =
        RuntimeLibraryClient::new(format!("http://{addr}"), Some("static-default".into())).unwrap();
    let dbg_str = format!("{base_client:?}");
    assert!(!dbg_str.contains("static-default"));
    assert!(dbg_str.contains("[REDACTED]"));

    let mcp = Arc::new(McpServer::new().with_library_port(Arc::new(base_client.clone())));
    let auth: Arc<dyn McpAuth> = Arc::new(BearerTokenAuth::single("per-user-secret", "alice"));
    let mcp_router = create_router_with_state(AppState {
        server: mcp,
        session_manager: Arc::new(SseSessionManager::new()),
        auth: Some(auth),
        allowed_origins: Arc::new(vec![]),
    });
    let mcp_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mcp_addr = mcp_listener.local_addr().unwrap();
    let mcp_handle = tokio::spawn(async move {
        axum::serve(mcp_listener, mcp_router).await.unwrap();
    });

    let http = reqwest::Client::new();
    let resp = http
        .post(format!("http://{mcp_addr}/rpc"))
        .bearer_auth("per-user-secret")
        .json(&json!({
            "id": 1,
            "method": "tools/call",
            "params": { "name": "tantra_library_search", "arguments": { "query": "ema" } }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);

    // Also test explicit RuntimeLibraryClient::with_token
    let swapped = base_client.with_token(Some("explicit-token".into()));
    let _ = swapped.search(Default::default()).await.unwrap();

    let captured = seen.lock().await.clone();
    assert_eq!(
        captured,
        vec![
            Some("Bearer per-user-secret".to_string()),
            Some("Bearer explicit-token".to_string())
        ]
    );

    mcp_handle.abort();
    rt_handle.abort();
}

// ============================================================================
// Gap 0020 — evaluate_metrics Decimal-only rejection & CSCV/OTR behavior
// ============================================================================

#[test]
fn gap_0020_rejects_json_numbers_and_computes_conditional_otr_and_cscv_pbo() {
    let svc = MetricsCalculatorService::new();

    // Reject float/number pnl
    let err = svc
        .compute(&json!([{ "pnl": 1500.0 }]), None, None)
        .unwrap_err();
    assert!(matches!(err, McpError::InvalidArguments(_)), "{err:?}");

    // Reject number risk_free_rate
    let err = svc
        .compute(
            &json!([{ "pnl": "100" }]),
            None,
            Some(&json!({ "risk_free_rate": 0.06 })),
        )
        .unwrap_err();
    assert!(matches!(err, McpError::InvalidArguments(_)), "{err:?}");

    // Reject number price
    let err = svc
        .compute(&json!([{ "pnl": "100", "price": 2500.0 }]), None, None)
        .unwrap_err();
    assert!(matches!(err, McpError::InvalidArguments(_)), "{err:?}");

    // Valid Decimal strings + trial_returns (2 models x 8 periods -> CSCV PBO) + orders/fills
    let out = svc
        .compute(
            &json!([
                { "pnl": "1500" }, { "pnl": "-500" }, { "pnl": "2200" }, { "pnl": "800" }
            ]),
            None,
            Some(&json!({
                "risk_free_rate": "0",
                "periods_per_year": 4,
                "num_trials": 2,
                "orders_count": 6,
                "fills_count": 3,
                "pbo_slices": 4,
                "trial_returns": [
                    ["0.01", "0.02", "-0.01", "0.03", "0.01", "0.02", "-0.005", "0.015"],
                    ["-0.02", "-0.01", "0.005", "-0.015", "-0.01", "0.00", "-0.01", "0.005"]
                ]
            })),
        )
        .expect("compute");
    assert_eq!(out["otr"], json!("2"));
    let pbo_str = out["pbo"]
        .as_str()
        .expect("pbo string when trial_returns given");
    assert!(pbo_str.parse::<Decimal>().is_ok());
}

// ============================================================================
// Gap 0027 — Session-Scoped Data Ref Producer & TTL Expiration
// ============================================================================

struct MemDossierSink(AsyncMutex<Option<ResearchDossier>>);

#[async_trait]
impl DossierSinkPort for MemDossierSink {
    async fn publish_dossier(
        &self,
        _session: Option<SessionId>,
        dossier: ResearchDossier,
        _attested_data_refs: &[String],
    ) -> Result<PublishedDossier, DossierSinkError> {
        let id = dossier.dossier_id();
        let claimed = dossier.receipt().status();
        *self.0.lock().await = Some(dossier);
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
        self.0
            .lock()
            .await
            .clone()
            .filter(|d| d.dossier_id() == dossier_id)
            .ok_or_else(|| DossierSinkError::NotFound(dossier_id.to_string()))
    }
}

#[tokio::test]
async fn gap_0027_session_scoped_producer_isolation_and_ttl_expiry() {
    let now_cell = Arc::new(Mutex::new(
        Utc.with_ymd_and_hms(2026, 12, 1, 10, 0, 0).unwrap(),
    ));
    let clock: Clock = {
        let c = Arc::clone(&now_cell);
        Arc::new(move || *c.lock().unwrap())
    };
    let sink = Arc::new(MemDossierSink(AsyncMutex::new(None)));
    let server = McpServer::new().with_clock(clock).with_dossier_sink(sink);

    let session_a = SessionId::new();
    let session_b = SessionId::new();

    // Producer tool run in Session A automatically exports a session-scoped ref
    let res = server
        .call_tool_in_session(
            "evaluate_metrics",
            json!({
                "trade_log": [{ "pnl": "1500" }, { "pnl": "800" }]
            }),
            Some(session_a),
        )
        .await
        .expect("producer ok");
    let ref_uri = res["refs"]["result"]
        .as_str()
        .expect("producer exported refs.result")
        .to_string();
    assert!(ref_uri.starts_with("$tantra/ref/"));

    // Session A reads its own ref
    let read_a = server
        .call_tool_in_session(
            "tantra_read_result",
            json!({ "ref_id": ref_uri }),
            Some(session_a),
        )
        .await
        .expect("session A resolves");
    assert_eq!(read_a["data"]["data"]["total_trades"], 2);

    // Session B CANNOT read Session A's ref
    let read_b = server
        .call_tool_in_session(
            "tantra_read_result",
            json!({ "ref_id": ref_uri }),
            Some(session_b),
        )
        .await
        .unwrap_err();
    assert!(matches!(read_b, McpError::MethodNotFound(_)), "{read_b:?}");

    // Session B CANNOT cite Session A's ref in publish_research_dossier
    let dossier = |ref_id: &str| {
        json!({
            "dossier": {
                "dossier_id": uuid::Uuid::new_v4().to_string(),
                "use_case": "custom_research",
                "question": "Check metrics",
                "summary": "Positive",
                "receipt": {
                    "receipt_id": uuid::Uuid::new_v4().to_string(),
                    "as_of_ist": "2026-12-01T10:00:00+05:30",
                    "fee_schedule_id": "zerodha-2026-10",
                    "status": "verified",
                    "data_ref_ids": [ref_id]
                }
            }
        })
    };
    let pub_b = server
        .call_tool_in_session(
            "publish_research_dossier",
            dossier(&ref_uri),
            Some(session_b),
        )
        .await
        .unwrap_err();
    assert!(matches!(pub_b, McpError::UnbackedClaim(_)), "{pub_b:?}");

    // Session A CAN publish while unexpired
    let pub_a = server
        .call_tool_in_session(
            "publish_research_dossier",
            dossier(&ref_uri),
            Some(session_a),
        )
        .await
        .expect("session A publishes");
    assert!(pub_a["data"]["checked"].as_array().unwrap().len() >= 2);

    // Advance clock past TTL (DEFAULT_REF_TTL_SECS = 1800s) -> ref expires even for Session A
    *now_cell.lock().unwrap() += Duration::seconds(1801);
    let read_expired = server
        .call_tool_in_session(
            "tantra_read_result",
            json!({ "ref_id": ref_uri }),
            Some(session_a),
        )
        .await
        .unwrap_err();
    assert!(matches!(read_expired, McpError::MethodNotFound(_)));
    let pub_expired = server
        .call_tool_in_session(
            "publish_research_dossier",
            dossier(&ref_uri),
            Some(session_a),
        )
        .await
        .unwrap_err();
    assert!(matches!(pub_expired, McpError::UnbackedClaim(_)));
}

// ============================================================================
// Plans 0013 & 0014 — Screener, Alpha-Alerts, Watchlist, TradePlan, Patterns
// ============================================================================

struct MockResearchPorts;

#[async_trait]
impl ScreenerPort for MockResearchPorts {
    async fn catalog(
        &self,
        _category: Option<&str>,
        _query: Option<&str>,
    ) -> Result<Vec<ScreenCatalogEntry>, tantra_agent_core::ResearchPortError> {
        Ok(vec![ScreenCatalogEntry {
            id: "momentum_breakout".into(),
            category: "momentum".into(),
            title: "Momentum Breakout".into(),
            description: "20d breakout".into(),
            group: ScreenerFilterGroup::default(),
        }])
    }

    async fn metric_search(
        &self,
        _query: &str,
        _limit: usize,
    ) -> Result<Vec<MetricDefinition>, tantra_agent_core::ResearchPortError> {
        Ok(vec![])
    }

    async fn scan(
        &self,
        _request: ScreenerScanRequest,
    ) -> Result<ScreenerScanResponse, tantra_agent_core::ResearchPortError> {
        let rows: Vec<ScreenerRow> = (0..30)
            .map(|i| ScreenerRow {
                instrument: InstrumentId::try_new(Exchange::Nse, format!("SYM{i}-EQ")).unwrap(),
                metrics: Default::default(),
            })
            .collect();
        Ok(ScreenerScanResponse {
            total_matched: rows.len() as u32,
            rows,
        })
    }
}

#[async_trait]
impl UniversePort for MockResearchPorts {
    async fn resolve_universe(
        &self,
        name: &str,
        as_of: Option<DateTime<Utc>>,
    ) -> Result<UniverseResolveResult, tantra_agent_core::ResearchPortError> {
        Ok(UniverseResolveResult {
            name: name.into(),
            as_of,
            instruments: vec![InstrumentId::try_new(Exchange::Nse, "RELIANCE-EQ").unwrap()],
            total: 1,
        })
    }

    async fn classification_lookup(
        &self,
        instruments: &[InstrumentId],
    ) -> Result<Vec<InstrumentClassification>, tantra_agent_core::ResearchPortError> {
        Ok(instruments
            .iter()
            .map(|id| InstrumentClassification {
                instrument_id: id.clone(),
                sector: None,
                industry: None,
                market_cap: None,
                indices: vec![],
            })
            .collect())
    }

    async fn qvm_scores(
        &self,
        instruments: &[InstrumentId],
        as_of: Option<DateTime<Utc>>,
    ) -> Result<Vec<QvmScore>, tantra_agent_core::ResearchPortError> {
        Ok(instruments
            .iter()
            .map(|id| QvmScore {
                instrument_id: id.clone(),
                as_of,
                quality: Decimal::new(82, 0),
                value: Decimal::new(65, 0),
                momentum: Decimal::new(91, 0),
                composite: Decimal::new(79, 0),
            })
            .collect())
    }
}

#[async_trait]
impl AlertRulePort for MockResearchPorts {
    async fn list_presets(
        &self,
        _category: Option<&str>,
    ) -> Result<Vec<AlertPresetInfo>, ResearchPortError> {
        Ok(vec![])
    }

    async fn subscribe_preset(
        &self,
        caller_id: Option<&str>,
        preset_id: &str,
        universes: &[String],
        delivery_mode: &str,
        channels: &[String],
        workspace_id: Option<&str>,
    ) -> Result<AlertRule, ResearchPortError> {
        Ok(AlertRule {
            rule_id: "r-sub".into(),
            caller_id: caller_id.map(str::to_string),
            spec: AlertRuleSpec {
                name: preset_id.into(),
                universes: universes.to_vec(),
                condition: tantra_agent_core::AlertRuleCondition::ScreenEdge {
                    preset_id: Some(preset_id.into()),
                    group: None,
                },
                frequency: delivery_mode.into(),
                delivery: channels.to_vec(),
                cooldown_secs: None,
                workspace_id: workspace_id.map(str::to_string),
            },
            enabled: true,
            snoozed_until: None,
        })
    }

    async fn create_rule(
        &self,
        caller_id: Option<&str>,
        spec: AlertRuleSpec,
    ) -> Result<AlertRule, ResearchPortError> {
        Ok(AlertRule {
            rule_id: "r-1".into(),
            caller_id: caller_id.map(str::to_string),
            spec,
            enabled: true,
            snoozed_until: None,
        })
    }

    async fn list_rules(
        &self,
        _caller_id: Option<&str>,
        _universe: Option<&str>,
        _workspace_id: Option<&str>,
        _enabled: Option<bool>,
    ) -> Result<Vec<AlertRule>, ResearchPortError> {
        Ok(vec![])
    }

    async fn update_rule(
        &self,
        caller_id: Option<&str>,
        rule_id: &str,
        _patch: AlertRuleUpdate,
    ) -> Result<AlertRule, ResearchPortError> {
        Ok(AlertRule {
            rule_id: rule_id.into(),
            caller_id: caller_id.map(str::to_string),
            spec: AlertRuleSpec {
                name: "updated".into(),
                universes: vec![],
                condition: tantra_agent_core::AlertRuleCondition::ScreenEdge {
                    preset_id: None,
                    group: None,
                },
                frequency: "5m".into(),
                delivery: vec![],
                cooldown_secs: None,
                workspace_id: None,
            },
            enabled: true,
            snoozed_until: None,
        })
    }

    async fn snooze_rule(
        &self,
        caller_id: Option<&str>,
        rule_id: &str,
        until: DateTime<Utc>,
    ) -> Result<AlertRule, ResearchPortError> {
        Ok(AlertRule {
            rule_id: rule_id.into(),
            caller_id: caller_id.map(str::to_string),
            spec: AlertRuleSpec {
                name: "snoozed".into(),
                universes: vec![],
                condition: tantra_agent_core::AlertRuleCondition::ScreenEdge {
                    preset_id: None,
                    group: None,
                },
                frequency: "5m".into(),
                delivery: vec![],
                cooldown_secs: None,
                workspace_id: None,
            },
            enabled: true,
            snoozed_until: Some(until),
        })
    }

    async fn delete_rule(
        &self,
        _caller_id: Option<&str>,
        _rule_id: &str,
    ) -> Result<(), ResearchPortError> {
        Ok(())
    }

    async fn list_events(
        &self,
        _caller_id: Option<&str>,
        _rule_id: Option<&str>,
        _workspace_id: Option<&str>,
        _since: Option<DateTime<Utc>>,
        _limit: Option<usize>,
    ) -> Result<Vec<AlertEvent>, ResearchPortError> {
        Ok(vec![])
    }

    async fn update_digest_prefs(
        &self,
        _caller_id: Option<&str>,
        prefs: AlertDigestPrefs,
    ) -> Result<AlertDigestPrefs, ResearchPortError> {
        Ok(prefs)
    }
}

#[async_trait]
impl WatchlistPort for MockResearchPorts {
    async fn create_watchlist(
        &self,
        caller_id: Option<&str>,
        name: &str,
        instruments: &[InstrumentId],
    ) -> Result<Watchlist, ResearchPortError> {
        Ok(Watchlist {
            id: "wl-1".into(),
            name: name.into(),
            caller_id: caller_id.map(str::to_string),
            instruments: instruments.to_vec(),
        })
    }

    async fn list_watchlists(
        &self,
        _caller_id: Option<&str>,
    ) -> Result<Vec<Watchlist>, ResearchPortError> {
        Ok(vec![])
    }

    async fn add_instruments(
        &self,
        caller_id: Option<&str>,
        watchlist_id: &str,
        instruments: &[InstrumentId],
    ) -> Result<Watchlist, ResearchPortError> {
        Ok(Watchlist {
            id: watchlist_id.into(),
            name: "wl".into(),
            caller_id: caller_id.map(str::to_string),
            instruments: instruments.to_vec(),
        })
    }

    async fn remove_instruments(
        &self,
        caller_id: Option<&str>,
        watchlist_id: &str,
        _instruments: &[InstrumentId],
    ) -> Result<Watchlist, ResearchPortError> {
        Ok(Watchlist {
            id: watchlist_id.into(),
            name: "wl".into(),
            caller_id: caller_id.map(str::to_string),
            instruments: vec![],
        })
    }
}

#[async_trait]
impl TradePlanPort for MockResearchPorts {
    async fn plan(&self, req: TradePlanRequest) -> Result<TradePlan, ResearchPortError> {
        Ok(TradePlan {
            instrument: InstrumentId::parse_qualified(&req.symbol)
                .map_err(|e| ResearchPortError::InvalidArgument(e.to_string()))?,
            side: OrderSide::Buy,
            entry: Price::new(Decimal::new(2500, 0)),
            initial_stop: Price::new(Decimal::new(2450, 0)),
            risk_per_unit: Decimal::new(50, 0),
            quantity: Quantity::new(Decimal::new(100, 0)),
            risk_at_stake: Money::inr(Decimal::new(5000, 0)),
            targets: vec![],
            trail: TrailSpec {
                rule: TrailRule::Swing,
                activation_after_r: Decimal::new(15, 1),
                breakeven_after: None,
                time_stop: None,
            },
            reward_risk: Decimal::new(20, 1),
            spec_version: 1,
            rationale: format!("Mock trade plan ({})", req.preset),
        })
    }

    async fn presets(&self) -> Result<Vec<TradePlanPresetInfo>, ResearchPortError> {
        Ok(vec![])
    }
}

#[async_trait]
impl PatternPort for MockResearchPorts {
    async fn scan(&self, req: PatternScanRequest) -> Result<Vec<ChartPattern>, ResearchPortError> {
        let _ = InstrumentId::parse_qualified(&req.symbol)
            .map_err(|e| ResearchPortError::InvalidArgument(e.to_string()))?;
        let t = Utc.with_ymd_and_hms(2026, 12, 1, 10, 0, 0).unwrap();
        Ok(vec![ChartPattern {
            kind: PatternKind::CupAndHandle,
            direction: SignalDirection::Bullish,
            timeframe: Timeframe::D1,
            stage: PatternStage::BreakoutConfirmed,
            pivots: vec![],
            breakout_level: Price::new(Decimal::new(2550, 0)),
            invalidation_level: Price::new(Decimal::new(2450, 0)),
            measured_target: Some(Price::new(Decimal::new(2750, 0))),
            quality: 85,
            formed_from: t,
            armed_at: t,
            confirmed_at: Some(t),
        }])
    }
}

#[tokio::test]
async fn plans_0013_0014_unwired_fail_honestly_and_wired_enforces_caller_and_validation() {
    let bare = McpServer::new();
    for (tool, args) in [
        ("screen_catalog", json!({})),
        ("metric_search", json!({"query": "rsi"})),
        (
            "screen_run",
            json!({"preset_id": "mom", "universe": "NIFTY50"}),
        ),
        ("universe_resolve", json!({"name": "NIFTY50"})),
        (
            "classification_lookup",
            json!({"instruments": ["NSE:RELIANCE-EQ"]}),
        ),
        ("qvm_score", json!({"instruments": ["NSE:RELIANCE-EQ"]})),
        ("alert_preset_list", json!({})),
        ("watchlist_list", json!({})),
        (
            "trade_plan",
            json!({"symbol": "NSE:RELIANCE-EQ", "preset": "ee_plus"}),
        ),
        ("trade_plan_presets", json!({})),
        (
            "chart_patterns",
            json!({"symbol": "NSE:RELIANCE-EQ", "timeframe": "1d"}),
        ),
    ] {
        let err = bare.call_tool(tool, args).await.unwrap_err();
        assert!(matches!(err, McpError::Unavailable(_)), "{tool}: {err:?}");
    }

    let ports = Arc::new(MockResearchPorts);
    let wired = McpServer::new()
        .with_screener_port(ports.clone())
        .with_universe_port(ports.clone())
        .with_alert_rule_port(ports.clone())
        .with_watchlist_port(ports.clone())
        .with_trade_plan_port(ports.clone())
        .with_pattern_port(ports);

    // screen_run exports session-scoped $tantra/ref handle and compacts > 25 rows into preview
    let sid = SessionId::new();
    let scan = wired
        .call_tool_in_session(
            "screen_run",
            json!({"preset_id": "momentum_breakout", "universe": "NIFTY50"}),
            Some(sid),
        )
        .await
        .expect("screen_run ok");
    let ref_id = scan["data"]["ref_id"].as_str().expect("ref_id in preview");
    assert_eq!(scan["data"]["total_count"], 30);
    assert_eq!(scan["data"]["preview"].as_array().unwrap().len(), 25);
    assert_eq!(scan["refs"]["result"], ref_id);

    // Full 30 rows readable via tantra_read_result in the same session
    let full = wired
        .call_tool_in_session("tantra_read_result", json!({ "ref_id": ref_id }), Some(sid))
        .await
        .expect("read screen_run ref");
    assert_eq!(full["data"]["data"]["rows"].as_array().unwrap().len(), 30);

    // Caller-scoped writes refuse without a session
    let unauth = wired
        .call_tool(
            "watchlist_create",
            json!({"name": "core", "instruments": ["NSE:RELIANCE-EQ"]}),
        )
        .await
        .unwrap_err();
    assert!(matches!(unauth, McpError::Unauthorized(_)), "{unauth:?}");

    let wl = wired
        .call_tool_in_session(
            "watchlist_create",
            json!({"name": "core", "instruments": ["NSE:RELIANCE-EQ"]}),
            Some(sid),
        )
        .await
        .expect("watchlist_create ok");
    assert_eq!(wl["data"]["caller_id"], sid.0.to_string());

    // trade_plan & chart_patterns golden paths + strict override rejection
    let plan = wired
        .call_tool_in_session(
            "trade_plan",
            json!({"symbol": "NSE:RELIANCE-EQ", "preset": "ee_plus"}),
            Some(sid),
        )
        .await
        .expect("trade_plan ok");
    assert_eq!(plan["data"]["entry"], "2500");

    let bad_float = wired
        .call_tool_in_session(
            "trade_plan",
            json!({"symbol": "NSE:RELIANCE-EQ", "preset": "ee_plus", "capital": 100000.5}),
            Some(sid),
        )
        .await
        .unwrap_err();
    assert!(matches!(bad_float, McpError::InvalidArguments(_)));

    let patterns = wired
        .call_tool_in_session(
            "chart_patterns",
            json!({"symbol": "NSE:RELIANCE-EQ", "timeframe": "1d"}),
            Some(sid),
        )
        .await
        .expect("chart_patterns ok");
    assert_eq!(patterns["data"]["patterns"].as_array().unwrap().len(), 1);
}
