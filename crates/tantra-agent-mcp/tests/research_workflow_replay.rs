//! Deterministic replay of the three research use cases across the in-process
//! chat path and the external MCP (JSON-RPC) path (plan 0022 Phase B item 3).

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use rust_decimal::Decimal;
use serde_json::{Value, json};
use tantra_agent_acp::{AgentHost, StaticCatalog, serve};
use tantra_agent_chat::permission::PermissionPolicy;
use tantra_agent_chat::{
    ChatAgent, ChatConfig, FakeChatTool, InMemorySessionStore, SessionEvent, SessionSelector,
    ToolRegistry, ToolRisk, TurnConfig, TurnOutcome, run_turn_headless,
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
use tantra_core::InstrumentId;
use tantra_research::{DossierId, ResearchDossier, UseCaseKind};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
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
        _attested_data_refs: &[String],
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

fn specialist_id(uc: UseCaseKind) -> &'static str {
    match uc {
        UseCaseKind::CapitalDeployment => "capital_allocator",
        UseCaseKind::OptionsSuitability => "options_suitability_analyst",
        _ => "sip_swing_planner",
    }
}

/// Replay fixtures in `golden/` are synthetic, not market data: deterministic
/// numbers that exercise the dossier grammar only.
#[derive(Clone, Copy)]
struct Case {
    name: &'static str,
    uc: UseCaseKind,
    golden: &'static str,
    refused: bool,
}

const UCS: [Case; 4] = [
    Case {
        name: "uc1_capital_deployment",
        uc: UseCaseKind::CapitalDeployment,
        golden: include_str!("golden/research_uc1_capital_deployment.json"),
        refused: false,
    },
    Case {
        name: "uc2_options_accepted",
        uc: UseCaseKind::OptionsSuitability,
        golden: include_str!("golden/research_uc2_options_accepted.json"),
        refused: false,
    },
    Case {
        name: "uc2_options_refused",
        uc: UseCaseKind::OptionsSuitability,
        golden: include_str!("golden/research_uc2_options_refused.json"),
        refused: true,
    },
    Case {
        name: "uc3_sip_swing",
        uc: UseCaseKind::RecurringSavingsPlan,
        golden: include_str!("golden/research_uc3_sip_swing.json"),
        refused: false,
    },
];

fn fixture(case: Case) -> Value {
    serde_json::from_str(case.golden).expect("golden json")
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
            json!({"monthly_amount": "10000", "months": "24"}),
            "10000",
        ),
    }
}

async fn build(case: Case) -> (Arc<McpServer>, ToolRegistry, Arc<RecordingSink>) {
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
    server.data_store.export("uc_ref", json!({"uc": case.name}));
    let server = Arc::new(server);
    register_quant_chat_tools(&mut registry, server.clone());
    (server, registry, sink)
}

/// Runs the chat path; returns published dossiers and ToolFinished block JSON.
async fn run_chat(case: Case) -> (Vec<(Option<SessionId>, ResearchDossier)>, Value, String) {
    let uc = case.uc;
    let (_server, mut registry, sink) = build(case).await;
    let _ = &mut registry;
    let llm = Arc::new(ScriptedFakeLlm::new("test-model"));
    let (qname, qargs) = quant_step(uc);
    llm.push_tool_call_response("c1", "portfolio_view", json!({}));
    llm.push_tool_call_response("c2", qname, qargs);
    llm.push_tool_call_response(
        "c3",
        "publish_research_dossier",
        json!({"dossier": fixture(case)}),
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

async fn run_mcp(case: Case) -> (Vec<(Option<SessionId>, ResearchDossier)>, Value) {
    let uc = case.uc;
    let (server, _registry, sink) = build(case).await;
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
        (
            "publish_research_dossier",
            json!({"dossier": fixture(case)}),
        ),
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

/// Send one JSON-RPC request over the ACP duplex and return its response.
async fn acp_rpc<R: tokio::io::AsyncBufRead + Unpin, W: tokio::io::AsyncWrite + Unpin>(
    rd: &mut R,
    w: &mut W,
    id: u64,
    method: &str,
    params: Value,
) -> Value {
    let msg = json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
    w.write_all(format!("{msg}\n").as_bytes())
        .await
        .expect("write");
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        let mut line = String::new();
        loop {
            line.clear();
            assert!(rd.read_line(&mut line).await.expect("read") > 0, "closed");
            let v: Value = serde_json::from_str(line.trim()).expect("json line");
            if v.get("id") == Some(&json!(id)) {
                return v;
            }
        }
    })
    .await
    .expect("acp timeout")
}

/// Runs the real ACP JSON-RPC server (`session/new` then `session/prompt`).
async fn run_acp(case: Case) -> Vec<(Option<SessionId>, ResearchDossier)> {
    let uc = case.uc;
    let (_server, registry, sink) = build(case).await;
    let llm = Arc::new(ScriptedFakeLlm::new("fake-a"));
    let (qname, qargs) = quant_step(uc);
    llm.push_tool_call_response("c1", "portfolio_view", json!({}));
    llm.push_tool_call_response("c2", qname, qargs);
    llm.push_tool_call_response(
        "c3",
        "publish_research_dossier",
        json!({"dossier": fixture(case)}),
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
    let host = Arc::new(AgentHost {
        system_prompt: tantra_agent_core::prompt::specialist_by_id(specialist_id(uc))
            .expect("specialist")
            .system_prompt
            .clone(),
        tools: Arc::new(registry.snapshot()),
        store: Arc::new(InMemorySessionStore::new()),
        catalog: Arc::new(StaticCatalog::new().with_model("fake-a", "Fake A", llm)),
        turn_config: TurnConfig {
            permission_policy: PermissionPolicy::NonInteractive { allow },
            ..TurnConfig::default()
        },
        max_sessions: 4,
    });
    let (client, agent) = tokio::io::duplex(1024 * 1024);
    let (a_r, a_w) = tokio::io::split(agent);
    let (c_r, mut c_w) = tokio::io::split(client);
    let server = tokio::spawn(serve(host, a_r, a_w, None));
    let mut rd = BufReader::new(c_r);
    acp_rpc(
        &mut rd,
        &mut c_w,
        1,
        "initialize",
        json!({"protocolVersion":1,"clientCapabilities":{}}),
    )
    .await;
    let new = acp_rpc(
        &mut rd,
        &mut c_w,
        2,
        "session/new",
        json!({"cwd":"/","mcpServers":[]}),
    )
    .await;
    let sid = new["result"]["sessionId"].as_str().expect("sessionId");
    let resp = acp_rpc(
        &mut rd,
        &mut c_w,
        3,
        "session/prompt",
        json!({"sessionId": sid, "prompt":[{"type":"text","text":"run the research"}]}),
    )
    .await;
    assert!(resp.get("error").is_none(), "{resp}");
    assert_eq!(resp["result"]["stopReason"], "end_turn", "{resp}");
    drop(c_w);
    drop(rd);
    let _ = tokio::time::timeout(std::time::Duration::from_secs(10), server).await;
    sink.published.lock().await.clone()
}

fn dossier_json(d: &ResearchDossier) -> Value {
    serde_json::to_value(d).expect("serialize dossier")
}

fn scrub_ephemeral_refs(mut v: Value) -> Value {
    if let Some(arr) = v.as_array_mut() {
        for item in arr {
            if let Some(refs) = item.get_mut("refs").and_then(Value::as_object_mut)
                && let Some(res) = refs.get_mut("result")
            {
                let s = res.as_str().expect("refs.result must be string");
                assert!(s.starts_with("$tantra/ref/"), "unexpected ref URI: {s}");
                *res = Value::String("$tantra/ref/<ephemeral>".to_string());
            }
        }
    }
    v
}

#[tokio::test]
async fn chat_path_publishes_dossier_per_use_case() {
    for case in UCS {
        let uc = case.uc;
        let (published, _blocks, first_req) = run_chat(case).await;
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
    for case in UCS {
        let uc = case.uc;
        let (published, _payloads) = run_mcp(case).await;
        assert_eq!(published.len(), 1, "{uc:?}");
        assert_eq!(published[0].1.use_case(), uc);
        assert!(published[0].0.is_none(), "RPC path has no session");
    }
}

#[tokio::test]
async fn replay_is_deterministic_and_identical_across_paths() {
    for case in UCS {
        let uc = case.uc;
        let (a, blocks_a, _) = run_chat(case).await;
        let (b, blocks_b, _) = run_chat(case).await;
        assert_eq!(dossier_json(&a[0].1), dossier_json(&b[0].1), "{uc:?}");
        assert_eq!(blocks_a, blocks_b, "{uc:?} tool results differ");

        let (m1, p1) = run_mcp(case).await;
        let (m2, p2) = run_mcp(case).await;
        assert_eq!(dossier_json(&m1[0].1), dossier_json(&m2[0].1), "{uc:?}");
        assert_eq!(
            scrub_ephemeral_refs(p1),
            scrub_ephemeral_refs(p2),
            "{uc:?} mcp payloads differ"
        );

        assert_eq!(
            dossier_json(&a[0].1),
            dossier_json(&m1[0].1),
            "{uc:?}: ACP/MCP dossiers differ"
        );
    }
}

#[tokio::test]
async fn golden_dossiers_parse_and_replay_matches() {
    for case in UCS {
        let expected: ResearchDossier =
            serde_json::from_value(fixture(case)).expect("golden parses as ResearchDossier");
        assert_eq!(expected.use_case(), case.uc, "{}", case.name);
        let expected_json = dossier_json(&expected);
        let (chat, _, _) = run_chat(case).await;
        let (mcp, _) = run_mcp(case).await;
        assert_eq!(
            dossier_json(&chat[0].1),
            expected_json,
            "{} chat",
            case.name
        );
        assert_eq!(dossier_json(&mcp[0].1), expected_json, "{} mcp", case.name);

        let published = &chat[0].1;
        if case.refused {
            let check = published.options_check().expect("options check");
            assert!(check.verdict().is_refused(), "{}", case.name);
            assert!(published.candidates().is_empty(), "{}", case.name);
            assert!(!published.is_actionable(), "{}", case.name);
        }
        if case.name == "uc1_capital_deployment" {
            let pi = published.portfolio_impact().expect("portfolio impact");
            assert_eq!(pi.instrument_weights_before().len(), 2);
            assert_eq!(pi.instrument_weights_after().len(), 3);
        }
        if case.name == "uc2_options_accepted" {
            let check = published.options_check().expect("options check");
            assert_eq!(check.lot_size(), Some(25));
            assert_eq!(
                check.lot_cost().map(|m| m.amount()),
                Some(Decimal::from(5000))
            );
            assert_eq!(check.span_margin().map(|m| m.amount()), Some(Decimal::ZERO));
            assert_eq!(
                check.exposure_margin().map(|m| m.amount()),
                Some(Decimal::ZERO)
            );
        }
        if case.name == "uc3_sip_swing" {
            let pi = published.portfolio_impact().expect("portfolio impact");
            assert!(pi.hhi_after() < pi.hhi_before());
            assert!(pi.effective_n_after() > pi.effective_n_before());
            assert_eq!(pi.sector_weights_before()[0].weight, Decimal::new(6, 1));
            assert_eq!(pi.instrument_weights_before().len(), 3);
            assert_eq!(pi.instrument_weights_after().len(), 3);
            let cf = published.cash_flow().expect("cash flow");
            assert_eq!(cf.total_contributed().amount(), Decimal::from(240_000));
            assert_eq!(cf.path().len(), 2);
            assert_eq!(cf.twrr(), Some(Decimal::new(12, 2)));
            assert_eq!(cf.benchmark_xirr(), Some(Decimal::new(1, 1)));
        }
    }
}

#[tokio::test]
async fn acp_path_publishes_dossier_per_use_case() {
    for case in UCS {
        let published = run_acp(case).await;
        assert_eq!(published.len(), 1, "{}", case.name);
        assert_eq!(published[0].1.use_case(), case.uc);
        let expected: ResearchDossier = serde_json::from_value(fixture(case)).expect("golden");
        assert_eq!(
            dossier_json(&published[0].1),
            dossier_json(&expected),
            "{} acp vs golden",
            case.name
        );
    }
}

#[tokio::test]
async fn replay_identical_across_acp_and_mcp() {
    for case in UCS {
        let acp = run_acp(case).await;
        let (mcp, _) = run_mcp(case).await;
        assert_eq!(
            serde_json::to_string(&dossier_json(&acp[0].1)).expect("acp json"),
            serde_json::to_string(&dossier_json(&mcp[0].1)).expect("mcp json"),
            "{}: ACP/MCP dossier bytes differ",
            case.name
        );
    }
}
