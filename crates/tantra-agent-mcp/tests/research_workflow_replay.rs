//! Deterministic replay of the three research use cases across the in-process
//! chat path and the external MCP (JSON-RPC) path (plan 0022 Phase B item 3).

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use rust_decimal::Decimal;
use serde_json::{Value, json};
use tantra_agent_chat::permission::PermissionPolicy;
use tantra_agent_chat::{
    ChatAgent, ChatConfig, FakeChatTool, InMemorySessionStore, SessionEvent, SessionSelector,
    ToolRegistry, ToolRisk, TurnOutcome, run_turn_headless,
};
use tantra_agent_core::quant_ports::{
    AllocationEnginePort, AllocationProblem, MultiPeriodConfig, MultiPeriodPlan, MultiPeriodStep,
    OptionGreeks, OptionPricingParams, OptionPricingPort, QuantPortError,
};
use tantra_agent_core::{
    DossierSinkError, DossierSinkPort, PublishedDossier, RuntimeMode, SessionId, SessionScope,
};
use tantra_agent_llm::ScriptedFakeLlm;
use tantra_agent_mcp::{McpServer, RpcMessage, register_quant_chat_tools};
use tantra_core::{DossierId, InstrumentId, ResearchDossier, UseCaseKind};
use tokio::sync::Mutex;

#[derive(Default)]
struct RecordingSink {
    published: Mutex<Vec<(Option<SessionId>, ResearchDossier)>>,
}

#[async_trait::async_trait]
impl DossierSinkPort for RecordingSink {
    async fn publish_dossier(
        &self,
        session: Option<SessionId>,
        dossier: ResearchDossier,
    ) -> Result<PublishedDossier, DossierSinkError> {
        let id = dossier.dossier_id();
        let claimed = dossier.receipt().status();
        self.published.lock().await.push((session, dossier));
        Ok(PublishedDossier {
            dossier_id: id,
            claimed_status: claimed,
            effective_status: claimed,
            checked: vec![],
            unverifiable: vec![],
        })
    }

    async fn get_dossier(
        &self,
        _session: Option<SessionId>,
        dossier_id: DossierId,
    ) -> Result<ResearchDossier, DossierSinkError> {
        Err(DossierSinkError::NotFound(dossier_id.to_string()))
    }
}

struct FakeAlloc;

fn equal_weights(instruments: &[InstrumentId]) -> BTreeMap<InstrumentId, Decimal> {
    let n = Decimal::from(instruments.len().max(1) as u64);
    instruments
        .iter()
        .map(|i| (i.clone(), Decimal::ONE / n))
        .collect()
}

impl AllocationEnginePort for FakeAlloc {
    fn optimize(
        &self,
        problem: &AllocationProblem,
    ) -> Result<BTreeMap<InstrumentId, Decimal>, QuantPortError> {
        Ok(equal_weights(&problem.instruments))
    }

    fn multi_period_optimize(
        &self,
        problem: &AllocationProblem,
        config: &MultiPeriodConfig,
    ) -> Result<MultiPeriodPlan, QuantPortError> {
        let steps = (0..config.periods)
            .map(|period| MultiPeriodStep {
                period,
                target_weights: equal_weights(&problem.instruments),
                turnover: Decimal::ZERO,
                transaction_cost_incurred: Decimal::ZERO,
            })
            .collect();
        Ok(MultiPeriodPlan {
            steps,
            total_transaction_cost: Decimal::ZERO,
            total_turnover: Decimal::ZERO,
        })
    }
}

struct FakePricing;

impl OptionPricingPort for FakePricing {
    fn greeks(&self, _p: &OptionPricingParams) -> Result<OptionGreeks, QuantPortError> {
        Ok(OptionGreeks {
            price: Decimal::new(25050, 2),
            delta: Decimal::new(52, 2),
            gamma: Decimal::new(1, 3),
            theta: Decimal::new(-1250, 2),
            vega: Decimal::new(900, 2),
            rho: Decimal::new(300, 2),
        })
    }
}

const UCS: [UseCaseKind; 3] = [
    UseCaseKind::CapitalDeployment,
    UseCaseKind::OptionsSuitability,
    UseCaseKind::RecurringSavingsPlan,
];

fn uc_name(uc: UseCaseKind) -> &'static str {
    match uc {
        UseCaseKind::CapitalDeployment => "capital_deployment",
        UseCaseKind::OptionsSuitability => "options_suitability",
        UseCaseKind::RecurringSavingsPlan => "recurring_savings_plan",
        UseCaseKind::CustomResearch => "custom_research",
    }
}

fn specialist_id(uc: UseCaseKind) -> &'static str {
    match uc {
        UseCaseKind::CapitalDeployment => "capital_allocator",
        UseCaseKind::OptionsSuitability => "options_suitability_analyst",
        _ => "sip_swing_planner",
    }
}

fn inr(amount: &str) -> Value {
    json!({"amount": amount, "currency": "Inr"})
}

fn fixture(uc: UseCaseKind) -> Value {
    let mut d = json!({
        "dossier_id": "00000000-0000-4000-8000-0000000000a1",
        "use_case": uc_name(uc),
        "question": format!("replay question for {}", uc_name(uc)),
        "summary": "deterministic replay summary",
        "receipt": {
            "receipt_id": "00000000-0000-4000-8000-0000000000b1",
            "as_of_ist": "2026-11-29T10:00:00+05:30",
            "fee_schedule_id": "zerodha-2026-10",
            "status": "verified",
            "data_ref_ids": ["uc_ref"],
        }
    });
    match uc {
        UseCaseKind::CapitalDeployment => {
            d["portfolio_impact"] = json!({
                "total_equity_before": inr("100000"),
                "total_equity_after": inr("200000"),
                "hhi_before": "0.5",
                "hhi_after": "0.3",
                "effective_n_before": "2",
                "effective_n_after": "3.3",
                "max_single_weight_before": "0.6",
                "max_single_weight_after": "0.4",
            });
        }
        UseCaseKind::OptionsSuitability => {
            d["options_check"] = json!({
                "available_capital": inr("100000"),
                "required_premium_or_margin": inr("5000"),
                "round_trip_fees": inr("80"),
                "fee_drag_bps": "16",
                "max_loss": inr("5000"),
                "max_loss_pct_of_capital": "5",
                "breakeven_move_pct": "1.1",
                "iv_expected_move_1sigma_pct": "3.2",
                "theta_per_day": inr("-12.5"),
                "verdict": {"verdict": "suitable"},
            });
        }
        _ => {
            d["cash_flow"] = json!({
                "schedule": {
                    "initial_capital": inr("0"),
                    "periodic_amount": inr("10000"),
                    "cadence": {"kind": "monthly_ist_day", "day": 5},
                    "installments": 3,
                    "start_date_ist": "2026-12-05",
                },
                "total_contributed": inr("30000"),
            });
        }
    }
    d
}

fn opt_args() -> Value {
    json!({"objective":"risk_parity","covariance_matrix":[["0.04","0.01"],["0.01","0.09"]],"symbols":["INFY","TCS"]})
}

/// (tool name, args) for the quant step of each use case.
fn quant_step(uc: UseCaseKind) -> (&'static str, Value) {
    match uc {
        UseCaseKind::CapitalDeployment => ("tantra_portfolio_optimize", opt_args()),
        UseCaseKind::OptionsSuitability => (
            "tantra_price_derivatives",
            json!({"spot":"24000","strike":"24000","t_years":"0.02","risk_free_rate":"0.065","volatility":"0.14","option_type":"call"}),
        ),
        _ => {
            let mut a = opt_args();
            a["periods"] = json!(3);
            ("tantra_multi_period_optimize", a)
        }
    }
}

fn prompt_for(uc: UseCaseKind) -> (&'static str, Value, &'static str) {
    match uc {
        UseCaseKind::CapitalDeployment => {
            ("invest_lumpsum", json!({"capital": "100000"}), "100000")
        }
        UseCaseKind::OptionsSuitability => (
            "evaluate_options_budget",
            json!({"budget": "25000"}),
            "25000",
        ),
        _ => (
            "plan_monthly_sip_swing",
            json!({"monthly_amount": "10000", "months": "12"}),
            "10000",
        ),
    }
}

async fn build(_uc: UseCaseKind) -> (Arc<McpServer>, ToolRegistry, Arc<RecordingSink>) {
    let mut registry = ToolRegistry::new();
    let pv = Arc::new(FakeChatTool::new("portfolio_view", ToolRisk::ReadOnly));
    pv.set_result(Ok(json!({"accounts": [], "cash": "0"})));
    registry.register(pv);
    let sink = Arc::new(RecordingSink::default());
    let server = McpServer::new()
        .with_allocation_engine(Arc::new(FakeAlloc))
        .with_option_pricing(Arc::new(FakePricing))
        .with_dossier_sink(sink.clone())
        .with_chat_tools(registry.snapshot());
    server
        .data_store
        .export("uc_ref", json!({"uc": uc_name(_uc)}));
    let server = Arc::new(server);
    register_quant_chat_tools(&mut registry, server.clone());
    (server, registry, sink)
}

/// Runs the chat path; returns published dossiers and ToolFinished block JSON.
async fn run_chat(uc: UseCaseKind) -> (Vec<(Option<SessionId>, ResearchDossier)>, Value, String) {
    let (_server, mut registry, sink) = build(uc).await;
    let _ = &mut registry;
    let llm = Arc::new(ScriptedFakeLlm::new("test-model"));
    let (qname, qargs) = quant_step(uc);
    llm.push_tool_call_response("c1", "portfolio_view", json!({}));
    llm.push_tool_call_response("c2", qname, qargs);
    llm.push_tool_call_response(
        "c3",
        "publish_research_dossier",
        json!({"dossier": fixture(uc)}),
    );
    llm.push_text_response("done");

    let allow: HashSet<String> = [
        "portfolio_view",
        qname,
        "publish_research_dossier",
        "get_research_dossier",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    let cfg = ChatConfig {
        permission_policy: PermissionPolicy::NonInteractive { allow },
        base_prompt: tantra_agent_core::prompt::specialist_by_id(specialist_id(uc))
            .expect("specialist")
            .system_prompt
            .clone(),
        ..ChatConfig::default()
    };
    let store = Arc::new(InMemorySessionStore::new());
    let agent = ChatAgent::builder(llm.clone(), registry, store)
        .config(cfg)
        .build()
        .expect("agent");
    let (outcome, events) = run_turn_headless(
        &agent,
        SessionSelector::New(SessionScope::new("uc", RuntimeMode::Paper)),
        "run the research",
    )
    .await
    .expect("turn");
    assert_eq!(outcome, TurnOutcome::Completed, "{events:?}");
    let blocks: Vec<Value> = events
        .iter()
        .filter_map(|e| match e {
            SessionEvent::ToolFinished { blocks, .. } => {
                Some(serde_json::to_value(blocks).expect("blocks"))
            }
            _ => None,
        })
        .collect();
    let first_req = format!("{:?}", llm.served_requests()[0]);
    let published = sink.published.lock().await.clone();
    (published, Value::Array(blocks), first_req)
}

async fn rpc(server: &McpServer, id: u64, method: &str, params: Value) -> Value {
    let msg = RpcMessage::Request {
        id: json!(id),
        method: method.into(),
        params,
    };
    match server.handle_message(&msg).await {
        Some(RpcMessage::Response { result, error, .. }) => {
            assert!(error.is_none(), "{method} rpc error: {error:?}");
            result.expect("result")
        }
        other => panic!("unexpected {other:?}"),
    }
}

async fn run_mcp(uc: UseCaseKind) -> (Vec<(Option<SessionId>, ResearchDossier)>, Value) {
    let (server, _registry, sink) = build(uc).await;
    let (pname, pargs, needle) = prompt_for(uc);
    let p = rpc(
        &server,
        1,
        "prompts/get",
        json!({"name": pname, "arguments": pargs}),
    )
    .await;
    let text = p["messages"][0]["content"]["text"].as_str().expect("text");
    assert!(text.contains(needle), "{text}");

    let (qname, qargs) = quant_step(uc);
    let calls = [
        ("portfolio_view", json!({})),
        (qname, qargs),
        ("publish_research_dossier", json!({"dossier": fixture(uc)})),
    ];
    let mut payloads = Vec::new();
    for (i, (name, args)) in calls.into_iter().enumerate() {
        let r = rpc(
            &server,
            10 + i as u64,
            "tools/call",
            json!({"name": name, "arguments": args}),
        )
        .await;
        assert_ne!(r["isError"], json!(true), "{name}: {r}");
        payloads.push(r["structuredContent"].clone());
    }
    let published = sink.published.lock().await.clone();
    (published, Value::Array(payloads))
}

fn dossier_json(d: &ResearchDossier) -> Value {
    serde_json::to_value(d).expect("serialize dossier")
}

#[tokio::test]
async fn chat_path_publishes_dossier_per_use_case() {
    for uc in UCS {
        let (published, _blocks, first_req) = run_chat(uc).await;
        assert_eq!(published.len(), 1, "{uc:?}");
        assert_eq!(published[0].1.use_case(), uc);
        assert!(published[0].0.is_some(), "chat path must carry a session");
        // Tool specs always mention publish_research_dossier, so check the specialist's own
        // role sentence and the shared protocol header instead.
        let spec = tantra_agent_core::prompt::specialist_by_id(specialist_id(uc)).expect("spec");
        let role = spec.system_prompt.split('.').next().unwrap_or_default();
        assert!(
            first_req.contains(role) && first_req.contains("7-stage verifiable protocol"),
            "{uc:?}: specialist prompt missing from first request"
        );
    }
}

#[tokio::test]
async fn mcp_path_publishes_dossier_per_use_case() {
    for uc in UCS {
        let (published, _payloads) = run_mcp(uc).await;
        assert_eq!(published.len(), 1, "{uc:?}");
        assert_eq!(published[0].1.use_case(), uc);
        assert!(published[0].0.is_none(), "RPC path has no session");
    }
}

#[tokio::test]
async fn replay_is_deterministic_and_identical_across_paths() {
    for uc in UCS {
        let (a, blocks_a, _) = run_chat(uc).await;
        let (b, blocks_b, _) = run_chat(uc).await;
        assert_eq!(dossier_json(&a[0].1), dossier_json(&b[0].1), "{uc:?}");
        assert_eq!(blocks_a, blocks_b, "{uc:?} tool results differ");

        let (m1, p1) = run_mcp(uc).await;
        let (m2, p2) = run_mcp(uc).await;
        assert_eq!(dossier_json(&m1[0].1), dossier_json(&m2[0].1), "{uc:?}");
        assert_eq!(p1, p2, "{uc:?} mcp payloads differ");

        assert_eq!(
            dossier_json(&a[0].1),
            dossier_json(&m1[0].1),
            "{uc:?}: ACP/MCP dossiers differ"
        );
    }
}
