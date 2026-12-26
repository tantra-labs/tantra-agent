//! MCP Server and JSON-RPC 2.0 message handling.

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::Arc;
use tantra_agent_chat::event::{CallId, TurnId};
use tantra_agent_chat::permission::ToolRisk;
use tantra_agent_chat::{PlanContext, ToolContext, ToolSet};
use tantra_agent_core::indicators::IndicatorCatalog as CoreIndicatorCatalog;
use tantra_agent_core::jobs::scheduler::Clock;
use tantra_agent_core::library::{
    IndicatorComputeRequest, IndicatorLibraryPort, LibraryDescribeRequest, LibrarySearchRequest,
    SignalStudyRequest,
};
use tantra_agent_core::ref_store::DEFAULT_REF_TTL_SECS;
use tantra_agent_core::run_jobs::{
    BacktestJobRequest, RunJobPort, SweepJobRequest, validate_run_id,
};
use tantra_agent_core::strategy_loop::{
    SceneAnnotateRequest, StrategyHedgeRequest, StrategyLoopEvalRequest, StrategyLoopPort,
    StrategyLoopSweepRequest, scene_annotation,
};
use tantra_agent_core::{
    AlertDigestPrefs, AlertRulePort, AlertRuleSpec, AlertRuleUpdate, PatternPort,
    PatternScanRequest, ScreenerPort, TradePlanPort, TradePlanRequest, UniversePort, WatchlistPort,
};
use tantra_agent_core::{
    CatalogEntry, DossierSinkError, DossierSinkPort, SessionId, ToolError, ToolOrigin, ToolSpec,
    UnifiedToolCatalog, ViewKind,
};
use tantra_core::InstrumentId;
use tantra_research::{ScreenerFilterGroup, ScreenerScanRequest, SortSpec};
use tokio::sync::OnceCell;

use crate::chat_bridge::chat_tool_category;

use crate::error::McpError;
use crate::tools::{
    AllocationToolService, AnalyticsToolService, DerivativesToolService, ForecastService,
    IndicatorCatalogService, MetricsCalculatorService, RegimeToolService, SpecValidatorService,
    VolatilityToolService, explain_audit_entry, list_tool_definitions,
};
use tantra_agent_core::quant_ports::{AllocationEnginePort, OptionPricingPort};
use tantra_agent_core::{
    DataReferenceStore, DisplayBlock, MetricItem, TantraResultEnvelope,
    jq::apply_jq_filter as apply_jq,
};
use tantra_agent_replay::{DecisionAuditKey, DecisionAuditReader, parse_record_hash};

/// JSON-RPC 2.0 message envelope.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
#[serde(untagged)]
pub enum RpcMessage {
    Request {
        id: serde_json::Value,
        method: String,
        #[serde(default)]
        params: serde_json::Value,
    },
    Response {
        id: serde_json::Value,
        #[serde(skip_serializing_if = "Option::is_none")]
        result: Option<serde_json::Value>,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<RpcError>,
    },
    Notification {
        method: String,
        #[serde(default)]
        params: serde_json::Value,
    },
}

/// JSON-RPC 2.0 error object.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
pub struct RpcError {
    pub code: i32,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Value>,
}

impl RpcError {
    pub fn parse_error(msg: impl Into<String>) -> Self {
        Self {
            code: -32700,
            message: msg.into(),
            data: None,
        }
    }

    pub fn invalid_request(msg: impl Into<String>) -> Self {
        Self {
            code: -32600,
            message: msg.into(),
            data: None,
        }
    }

    pub fn method_not_found(method: &str) -> Self {
        Self {
            code: -32601,
            message: format!("Method not found: {method}"),
            data: None,
        }
    }

    pub fn invalid_params(msg: impl Into<String>) -> Self {
        Self {
            code: -32602,
            message: msg.into(),
            data: None,
        }
    }

    pub fn internal_error(msg: impl Into<String>) -> Self {
        Self {
            code: -32603,
            message: msg.into(),
            data: None,
        }
    }
}

/// Model Context Protocol quantitative server.
pub struct McpServer {
    pub indicator_catalog: IndicatorCatalogService,
    pub spec_validator: SpecValidatorService,
    pub metrics_calculator: MetricsCalculatorService,
    pub forecast: ForecastService,
    pub analytics: AnalyticsToolService,
    pub allocation: AllocationToolService,
    pub derivatives: DerivativesToolService,
    pub volatility: VolatilityToolService,
    pub regime: RegimeToolService,
    /// Ephemeral session-scoped data reference store (`$tantra/ref/<uuid>`) for
    /// chaining large payloads between tools without token roundtrips.
    pub data_store: DataReferenceStore,
    /// Injected clock controlling ref expiration in `data_store`.
    clock: Clock,
    /// Optional indicator library port (HTTP client to the runtime in production).
    library: Option<Arc<dyn IndicatorLibraryPort>>,
    loop_port: Option<Arc<dyn StrategyLoopPort>>,
    run_jobs: Option<Arc<dyn RunJobPort>>,
    dossier_sink: Option<Arc<dyn DossierSinkPort>>,
    research_progress: Option<Arc<dyn tantra_agent_core::ResearchProgressSink>>,
    decision_audit: Option<Arc<dyn DecisionAuditReader>>,
    screener: Option<Arc<dyn ScreenerPort>>,
    universe: Option<Arc<dyn UniversePort>>,
    alert_rules: Option<Arc<dyn AlertRulePort>>,
    watchlists: Option<Arc<dyn WatchlistPort>>,
    trade_plan: Option<Arc<dyn TradePlanPort>>,
    patterns: Option<Arc<dyn PatternPort>>,
    /// Lazily built library-extended catalog (populated on first use when a port is set).
    library_catalog: OnceCell<CoreIndicatorCatalog>,
    /// Optional in-process chat tools; only read-only ones are exposed over MCP.
    chat_tools: Option<ToolSet>,
}

impl Default for McpServer {
    fn default() -> Self {
        Self::new()
    }
}

impl McpServer {
    /// Create a new default MCP server instance.
    pub fn new() -> Self {
        let clock: Clock = Arc::new(Utc::now);
        Self {
            indicator_catalog: IndicatorCatalogService::new(),
            spec_validator: SpecValidatorService::new(None),
            metrics_calculator: MetricsCalculatorService::new(),
            forecast: ForecastService::new(),
            analytics: AnalyticsToolService::new(),
            allocation: AllocationToolService::new(),
            derivatives: DerivativesToolService::new(),
            volatility: VolatilityToolService::new(),
            regime: RegimeToolService::new(),
            data_store: DataReferenceStore::with_clock(Arc::clone(&clock)),
            clock,
            library: None,
            loop_port: None,
            run_jobs: None,
            dossier_sink: None,
            research_progress: None,
            decision_audit: None,
            screener: None,
            universe: None,
            alert_rules: None,
            watchlists: None,
            trade_plan: None,
            patterns: None,
            library_catalog: OnceCell::new(),
            chat_tools: None,
        }
    }

    /// Override the clock used for ephemeral reference TTLs (primarily for deterministic tests).
    pub fn with_clock(mut self, clock: Clock) -> Self {
        self.data_store = DataReferenceStore::with_clock(Arc::clone(&clock));
        self.clock = clock;
        self
    }

    /// Attach a screener port enabling `screen_catalog`, `metric_search`, and `screen_run`.
    pub fn with_screener_port(mut self, port: Arc<dyn ScreenerPort>) -> Self {
        self.screener = Some(port);
        self
    }

    /// Attach a universe port enabling `universe_resolve`, `classification_lookup`, and `qvm_score`.
    pub fn with_universe_port(mut self, port: Arc<dyn UniversePort>) -> Self {
        self.universe = Some(port);
        self
    }

    /// Attach a caller-scoped Alpha-Alert port enabling `alert_*` MCP tools.
    pub fn with_alert_rule_port(mut self, port: Arc<dyn AlertRulePort>) -> Self {
        self.alert_rules = Some(port);
        self
    }

    /// Attach a caller-scoped watchlist port enabling `watchlist_*` MCP tools.
    pub fn with_watchlist_port(mut self, port: Arc<dyn WatchlistPort>) -> Self {
        self.watchlists = Some(port);
        self
    }

    /// Attach a trade-plan port enabling `trade_plan` and `trade_plan_presets`.
    pub fn with_trade_plan_port(mut self, port: Arc<dyn TradePlanPort>) -> Self {
        self.trade_plan = Some(port);
        self
    }

    /// Attach a chart-pattern detection port enabling `chart_patterns`.
    pub fn with_pattern_port(mut self, port: Arc<dyn PatternPort>) -> Self {
        self.patterns = Some(port);
        self
    }

    /// Attach a chat tool snapshot. Only `ToolRisk::ReadOnly` chat tools are
    /// exposed over MCP (listed, searchable, callable); write, execute,
    /// external and trade tools are never exposed because MCP has no
    /// permission prompt. MCP quant tools win name collisions.
    pub fn with_chat_tools(mut self, tools: ToolSet) -> Self {
        self.chat_tools = Some(tools);
        self
    }

    /// Unified catalog of MCP quant tools plus MCP-exposable chat tools.
    pub fn catalog(&self) -> UnifiedToolCatalog {
        let mut catalog = UnifiedToolCatalog::new();
        for def in list_tool_definitions() {
            let name = def.get("name").and_then(|v| v.as_str()).unwrap_or("");
            if name.is_empty() {
                continue;
            }
            let description = def
                .get("description")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let schema = def.get("inputSchema").cloned().unwrap_or(json!({}));
            let category = def
                .get("category")
                .and_then(|v| v.as_str())
                .unwrap_or("quant")
                .to_string();
            catalog.insert(CatalogEntry {
                spec: ToolSpec::new(name, description, schema),
                category,
                origin: ToolOrigin::Quant,
            });
        }
        if let Some(chat) = &self.chat_tools {
            for spec in chat.specs() {
                let exposable = chat
                    .get(&spec.name)
                    .is_some_and(|t| matches!(t.traits().risk, ToolRisk::ReadOnly));
                if !exposable {
                    continue;
                }
                let category = chat_tool_category(&spec.name).to_string();
                catalog.insert(CatalogEntry {
                    spec,
                    category,
                    origin: ToolOrigin::Chat,
                });
            }
        }
        catalog
    }

    /// Call a tool by name, routing to MCP quant tools first and then to
    /// MCP-exposable (read-only) chat tools by exact name.
    pub async fn call_tool_in_session(
        &self,
        name: &str,
        arguments: serde_json::Value,
        session: Option<SessionId>,
    ) -> Result<serde_json::Value, McpError> {
        // Resolve through the catalog so calls accept the same names `tantra_describe_tool`
        // does (`x` / `tantra_x`). The catalog only holds MCP-exposable tools; the exact-name and
        // ReadOnly checks below are re-applied as defence in depth.
        let catalog = self.catalog();
        let Some(entry) = catalog.get(name) else {
            return Err(McpError::MethodNotFound(format!("unknown tool: {name}")));
        };
        let name = entry.spec.name.as_str();
        if entry.origin == ToolOrigin::Quant {
            return self.call_tool_inner(name, arguments, session).await;
        }
        let tool = self
            .chat_tools
            .as_ref()
            .and_then(|set| set.get(name))
            .filter(|t| t.spec().name == name && matches!(t.traits().risk, ToolRisk::ReadOnly));
        let Some(tool) = tool else {
            return Err(McpError::MethodNotFound(format!("unknown tool: {name}")));
        };
        let map_err = |e: ToolError| match e {
            ToolError::InvalidArguments { message, .. } => McpError::InvalidArguments(message),
            ToolError::UnknownTool(n) => McpError::MethodNotFound(format!("unknown tool: {n}")),
            ToolError::PermissionDenied(_, m) => McpError::Unavailable(m),
            other => McpError::Internal(other.to_string()),
        };
        tool.plan(&arguments, &PlanContext::new(session.as_ref()))
            .map_err(map_err)?;
        let (tx, _rx) = tokio::sync::mpsc::channel(16);
        let ctx = ToolContext::new(
            session,
            TurnId(0),
            CallId::new(uuid::Uuid::new_v4().to_string()),
            tx,
        );
        let output = tool.execute(arguments, ctx).await.map_err(map_err)?;
        if output.ok {
            let env = serde_json::to_value(TantraResultEnvelope::ok(
                format!("{name} result"),
                output.payload,
            ))
            .map_err(McpError::Json)?;
            Ok(self.maybe_export_tool_ref(name, session, env))
        } else {
            Err(McpError::Upstream(output.payload.to_string()))
        }
    }

    /// Attach an indicator library port enabling the library tools and library-backed
    /// spec validation.
    pub fn with_library_port(mut self, port: Arc<dyn IndicatorLibraryPort>) -> Self {
        self.library = Some(port);
        self
    }

    /// Attach a strategy loop port enabling the `strategy_loop_*` / `strategy_hedge_recommend`
    /// tools.
    pub fn with_loop_port(mut self, port: Arc<dyn StrategyLoopPort>) -> Self {
        self.loop_port = Some(port);
        self
    }

    /// Attach the allocation engine backing `tantra_portfolio_optimize` and
    /// `tantra_multi_period_optimize`.
    pub fn with_allocation_engine(mut self, engine: Arc<dyn AllocationEnginePort>) -> Self {
        self.allocation = AllocationToolService::with_engine(engine);
        self
    }

    /// Attach the option pricing engine backing `tantra_price_derivatives`.
    pub fn with_option_pricing(mut self, pricing: Arc<dyn OptionPricingPort>) -> Self {
        self.derivatives = DerivativesToolService::with_pricing(pricing);
        self
    }

    /// Attach the runtime run-job port enabling `run_backtest`, `get_backtest_run`,
    /// `optimize_strategy` and `get_sweep_job`.
    pub fn with_run_job_port(mut self, port: Arc<dyn RunJobPort>) -> Self {
        self.run_jobs = Some(port);
        self
    }

    /// Attach the dossier sink enabling `publish_research_dossier` / `get_research_dossier`.
    pub fn with_dossier_sink(mut self, sink: Arc<dyn DossierSinkPort>) -> Self {
        self.dossier_sink = Some(sink);
        self
    }

    /// Attach the research progress sink enabling `report_research_step`.
    pub fn with_research_progress_sink(
        mut self,
        sink: Arc<dyn tantra_agent_core::ResearchProgressSink>,
    ) -> Self {
        self.research_progress = Some(sink);
        self
    }

    fn dossier_sink(&self) -> Result<&Arc<dyn DossierSinkPort>, McpError> {
        self.dossier_sink.as_ref().ok_or_else(|| {
            McpError::Unavailable(
                "dossier store not configured; wired by the tantra-runtime composition root ; a standalone mcp_stdio_server has none (tantra-agent gap 0026)".into(),
            )
        })
    }

    fn research_progress_sink(
        &self,
    ) -> Result<&Arc<dyn tantra_agent_core::ResearchProgressSink>, McpError> {
        self.research_progress
            .as_ref()
            .ok_or_else(|| McpError::Unavailable("research progress sink not configured".into()))
    }

    async fn publish_research_dossier(
        &self,
        arguments: serde_json::Value,
        session: Option<SessionId>,
    ) -> Result<serde_json::Value, McpError> {
        use tantra_research::{ResearchDossier, VerificationStatus};
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Args {
            dossier: ResearchDossier,
        }
        let Args { dossier } = serde_json::from_value(arguments)
            .map_err(|e| McpError::InvalidArguments(e.to_string()))?;
        let receipt = dossier.receipt();
        let mut agent_checked = Vec::new();
        let mut attested_ids = Vec::new();
        for id in receipt.data_ref_ids() {
            let uri = if id.starts_with("$tantra/ref/") {
                id.clone()
            } else {
                format!("$tantra/ref/{id}")
            };
            if self
                .data_store
                .resolve_in_session(session, &uri, (self.clock)())
                .is_none()
            {
                return Err(McpError::UnbackedClaim(format!(
                    "data_ref_id {id} does not resolve in this session"
                )));
            }
            agent_checked.push(format!("data_ref:{id}"));
            attested_ids.push(id.clone());
        }
        // Defence in depth: tantra-core already rejects an evidence-free verified receipt at
        // deserialization (InvalidArguments); keep the gate here in case that invariant loosens.
        if receipt.status() == VerificationStatus::Verified
            && receipt.backtest_run_ids().is_empty()
            && receipt.data_ref_ids().is_empty()
            && receipt.lakehouse_commit_sha().is_none()
        {
            return Err(McpError::UnbackedClaim(
                "a verified receipt must cite at least one backtest run, data ref, or lakehouse commit".into(),
            ));
        }
        let sink = self.dossier_sink()?;
        let mut published = sink
            .publish_dossier(session, dossier.clone(), &attested_ids)
            .await
            .map_err(map_dossier_err)?;
        let mut merged_checked = Vec::with_capacity(agent_checked.len() + published.checked.len());
        for item in agent_checked.into_iter().chain(published.checked) {
            if !merged_checked.contains(&item) {
                merged_checked.push(item);
            }
        }
        published.checked = merged_checked;
        let id = published.dossier_id.to_string();
        let status = serde_json::to_value(published.effective_status)
            .ok()
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_default();
        let envelope = TantraResultEnvelope::ok(
            format!("Published research dossier {id}"),
            serde_json::to_value(&published)?,
        )
        .with_block(DisplayBlock::View {
            kind: ViewKind::Report,
            title: dossier.question().to_string(),
            symbols: vec![],
            summary: dossier.summary().to_string(),
            highlights: vec![
                MetricItem {
                    label: "dossier_id".into(),
                    value: id,
                },
                MetricItem {
                    label: "status".into(),
                    value: status,
                },
            ],
            include_tools: vec![],
        });
        serde_json::to_value(envelope).map_err(McpError::Json)
    }

    async fn report_research_step(
        &self,
        arguments: serde_json::Value,
        session: Option<SessionId>,
    ) -> Result<serde_json::Value, McpError> {
        use tantra_agent_core::{ResearchProgressEvent, ResearchStepStatus};
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Args {
            step: String,
            status: ResearchStepStatus,
            message: String,
            #[serde(default)]
            fraction: Option<serde_json::Value>,
        }
        let args: Args = serde_json::from_value(arguments)
            .map_err(|e| McpError::InvalidArguments(e.to_string()))?;
        let trimmed_step = args.step.trim();
        if trimmed_step.is_empty() || args.step.chars().count() > 128 {
            return Err(McpError::InvalidArguments(
                "step must be non-empty and at most 128 characters".into(),
            ));
        }
        if args.message.chars().count() > 1024 {
            return Err(McpError::InvalidArguments(
                "message must be at most 1024 characters".into(),
            ));
        }
        let fraction = match args.fraction.as_ref() {
            None | Some(Value::Null) => None,
            Some(v) => Some(parse_progress_fraction(v)?),
        };
        let event = ResearchProgressEvent {
            step: trimmed_step.to_string(),
            status: args.status,
            message: args.message,
            fraction,
        };
        self.research_progress_sink()?
            .report_progress(session, event.clone())
            .await
            .map_err(map_dossier_err)?;
        let envelope = TantraResultEnvelope::ok(
            format!("Research step '{}'", event.step),
            serde_json::to_value(&event)?,
        );
        serde_json::to_value(envelope).map_err(McpError::Json)
    }

    async fn get_research_dossier(
        &self,
        arguments: serde_json::Value,
        session: Option<SessionId>,
    ) -> Result<serde_json::Value, McpError> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Args {
            dossier_id: tantra_research::DossierId,
        }
        let Args { dossier_id } = serde_json::from_value(arguments)
            .map_err(|e| McpError::InvalidArguments(e.to_string()))?;
        let sink = self.dossier_sink()?;
        let dossier = sink
            .get_dossier(session, dossier_id)
            .await
            .map_err(map_dossier_err)?;
        let envelope = TantraResultEnvelope::ok(
            format!("Research dossier {dossier_id}"),
            serde_json::to_value(&dossier)?,
        );
        serde_json::to_value(envelope).map_err(McpError::Json)
    }

    /// Attach the decision audit reader enabling `explain_decision`.
    pub fn with_decision_audit_reader(mut self, reader: Arc<dyn DecisionAuditReader>) -> Self {
        self.decision_audit = Some(reader);
        self
    }

    fn decision_audit_reader(&self) -> Result<&Arc<dyn DecisionAuditReader>, McpError> {
        self.decision_audit.as_ref().ok_or_else(|| {
            McpError::Unavailable(
                "decision audit store not configured (set TANTRA_DECISION_AUDIT_DB)".into(),
            )
        })
    }

    async fn explain_decision(
        &self,
        arguments: serde_json::Value,
    ) -> Result<serde_json::Value, McpError> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct ExplainArgs {
            record_hash: Option<String>,
            sequence_number: Option<u64>,
        }
        let args: ExplainArgs = serde_json::from_value(arguments)
            .map_err(|e| McpError::InvalidArguments(e.to_string()))?;
        let (key, label) = match (args.record_hash, args.sequence_number) {
            (Some(h), None) => {
                let parsed =
                    parse_record_hash(&h).map_err(|e| McpError::InvalidArguments(e.to_string()))?;
                (
                    DecisionAuditKey::RecordHash(parsed),
                    format!("record_hash {h}"),
                )
            }
            (None, Some(n)) => (
                DecisionAuditKey::Sequence(n),
                format!("sequence_number {n}"),
            ),
            _ => {
                return Err(McpError::InvalidArguments(
                    "provide exactly one of record_hash or sequence_number".into(),
                ));
            }
        };
        let reader = self.decision_audit_reader()?;
        let entry = reader
            .find_decision(key)
            .await
            .map_err(|e| McpError::Internal(e.to_string()))?
            .ok_or_else(|| McpError::NotFound(format!("no decision audit record for {label}")))?;
        let envelope = TantraResultEnvelope::ok(
            "Decision explanation (recorded)".to_string(),
            explain_audit_entry(&entry),
        );
        serde_json::to_value(envelope).map_err(McpError::Json)
    }

    fn run_job_port(&self) -> Result<&Arc<dyn RunJobPort>, McpError> {
        self.run_jobs.as_ref().ok_or_else(|| {
            McpError::Unavailable(
                "runtime run jobs not configured (set the tantra.jsonc runtime block)".to_string(),
            )
        })
    }

    async fn call_run_job_tool(
        &self,
        name: &str,
        arguments: serde_json::Value,
    ) -> Result<serde_json::Value, McpError> {
        let bad = |e: serde_json::Error| McpError::InvalidArguments(e.to_string());
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct RunIdArgs {
            run_id: String,
        }
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct JobIdArgs {
            job_id: String,
        }
        let (summary, data) = match name {
            "run_backtest" => {
                let req: BacktestJobRequest = serde_json::from_value(arguments).map_err(bad)?;
                req.validate().map_err(McpError::from)?;
                let data = self.run_job_port()?.submit_backtest(req).await;
                ("Backtest job submitted to runtime", data)
            }
            "optimize_strategy" => {
                let req: SweepJobRequest = serde_json::from_value(arguments).map_err(bad)?;
                req.validate().map_err(McpError::from)?;
                let data = self.run_job_port()?.submit_sweep(req).await;
                ("Sweep job submitted to runtime", data)
            }
            "get_backtest_run" => {
                let a: RunIdArgs = serde_json::from_value(arguments).map_err(bad)?;
                validate_run_id(&a.run_id).map_err(McpError::from)?;
                let data = self.run_job_port()?.backtest_status(&a.run_id).await;
                ("Backtest run status", data)
            }
            _ => {
                let a: JobIdArgs = serde_json::from_value(arguments).map_err(bad)?;
                validate_run_id(&a.job_id).map_err(McpError::from)?;
                let data = self.run_job_port()?.sweep_status(&a.job_id).await;
                ("Sweep job status", data)
            }
        };
        let data = data.map_err(McpError::from)?;
        let envelope = TantraResultEnvelope::ok(summary.to_string(), data);
        serde_json::to_value(envelope).map_err(McpError::Json)
    }

    fn loop_port(&self) -> Result<&Arc<dyn StrategyLoopPort>, McpError> {
        self.loop_port.as_ref().ok_or_else(|| {
            McpError::Unavailable(
                "strategy loop not configured (set TANTRA_RUNTIME_URL)".to_string(),
            )
        })
    }

    async fn call_loop_tool(
        &self,
        name: &str,
        arguments: serde_json::Value,
    ) -> Result<serde_json::Value, McpError> {
        let bad = |e: serde_json::Error| McpError::InvalidArguments(e.to_string());
        if name == "chart_scene_annotate" {
            let req: SceneAnnotateRequest = serde_json::from_value(arguments).map_err(bad)?;
            let envelope = scene_annotation(&req).map_err(McpError::from)?;
            return serde_json::to_value(envelope).map_err(McpError::Json);
        }
        if name == "present_view" {
            let req: tantra_agent_core::PresentViewRequest =
                serde_json::from_value(arguments).map_err(bad)?;
            let envelope = tantra_agent_core::present_view(&req)
                .map_err(|e| McpError::InvalidArguments(e.to_string()))?;
            return serde_json::to_value(envelope).map_err(McpError::Json);
        }
        let port = self.loop_port()?;
        let result = match name {
            "strategy_loop_eval" => {
                let req: StrategyLoopEvalRequest =
                    serde_json::from_value(arguments).map_err(bad)?;
                req.validate().map_err(McpError::from)?;
                port.evaluate(req).await
            }
            "strategy_loop_sweep" => {
                let req: StrategyLoopSweepRequest =
                    serde_json::from_value(arguments).map_err(bad)?;
                req.validate().map_err(McpError::from)?;
                port.sweep(req).await
            }
            _ => {
                let req: StrategyHedgeRequest = serde_json::from_value(arguments).map_err(bad)?;
                req.validate().map_err(McpError::from)?;
                port.recommend_hedge(req).await
            }
        };
        let data = result.map_err(McpError::from)?;
        let envelope = TantraResultEnvelope::ok(name.to_string(), data);
        serde_json::to_value(envelope).map_err(McpError::Json)
    }

    async fn library_catalog(&self) -> Option<&CoreIndicatorCatalog> {
        let port = self.library.as_ref()?;
        Some(
            self.library_catalog
                .get_or_init(|| CoreIndicatorCatalog::with_library(port.as_ref(), 500))
                .await,
        )
    }

    fn library_port(&self) -> Result<&Arc<dyn IndicatorLibraryPort>, McpError> {
        self.library.as_ref().ok_or_else(|| {
            McpError::Unavailable(
                "indicator library not configured (set TANTRA_RUNTIME_URL)".to_string(),
            )
        })
    }

    async fn call_library_tool(
        &self,
        name: &str,
        arguments: serde_json::Value,
    ) -> Result<serde_json::Value, McpError> {
        let port = self.library_port()?;
        let bad = |e: serde_json::Error| McpError::InvalidArguments(e.to_string());
        let result = match name {
            "tantra_library_search" => {
                let req: LibrarySearchRequest = serde_json::from_value(arguments).map_err(bad)?;
                if matches!(req.limit, Some(l) if l == 0 || l > 200) {
                    return Err(McpError::InvalidArguments(
                        "limit must be within 1..=200".to_string(),
                    ));
                }
                port.search(req).await
            }
            "tantra_library_describe" => {
                let req: LibraryDescribeRequest = serde_json::from_value(arguments).map_err(bad)?;
                port.describe(req).await
            }
            "tantra_indicator_compute" => {
                let req: IndicatorComputeRequest =
                    serde_json::from_value(arguments).map_err(bad)?;
                req.validate().map_err(McpError::from)?;
                port.compute(req).await
            }
            _ => {
                let req: SignalStudyRequest = serde_json::from_value(arguments).map_err(bad)?;
                req.validate().map_err(McpError::from)?;
                port.signal_study(req).await
            }
        };
        let data = result.map_err(McpError::from)?;
        let envelope = TantraResultEnvelope::ok(name.to_string(), data);
        serde_json::to_value(envelope).map_err(McpError::Json)
    }

    /// Handle an incoming JSON-RPC 2.0 message and generate a response (no session: chat tools
    /// that need a caller, and dossier publishing, refuse).
    pub async fn handle_message(&self, message: &RpcMessage) -> Option<RpcMessage> {
        self.handle_message_in_session(message, None).await
    }

    /// Handle a JSON-RPC 2.0 message on behalf of `session`. Hosts that bind MCP sessions to
    /// callers (the `tantra-runtime` `/api/v2/mcp` route) pass the bound session so `tools/call`
    /// reaches chat tools and `publish_research_dossier` scoped to that caller.
    pub async fn handle_message_in_session(
        &self,
        message: &RpcMessage,
        session: Option<SessionId>,
    ) -> Option<RpcMessage> {
        match message {
            RpcMessage::Request { id, method, params } => {
                let resp = self
                    .dispatch(method, params.clone(), id.clone(), session)
                    .await;
                Some(resp)
            }
            RpcMessage::Notification { method, params } => {
                // Notifications do not return responses per JSON-RPC 2.0
                let _ = self
                    .dispatch(method, params.clone(), json!(null), session)
                    .await;
                None
            }
            RpcMessage::Response { .. } => None,
        }
    }

    /// Dispatch a JSON-RPC method call to the appropriate tool handler.
    async fn dispatch(
        &self,
        method: &str,
        params: serde_json::Value,
        id: serde_json::Value,
        session: Option<SessionId>,
    ) -> RpcMessage {
        match method {
            "initialize" => {
                let result = json!({
                    "protocolVersion": "2024-11-05",
                    "capabilities": {
                        "tools": { "listChanged": false },
                        "prompts": { "listChanged": false },
                        "logging": {}
                    },
                    "serverInfo": {
                        "name": "tantra-agent",
                        "version": env!("CARGO_PKG_VERSION")
                    }
                });
                RpcMessage::Response {
                    id,
                    result: Some(result),
                    error: None,
                }
            }
            "prompts/list" => {
                let prompts: Vec<serde_json::Value> = tantra_agent_core::prompt::specialist_specs()
                    .into_iter()
                    .filter_map(|s| s.prompt)
                    .map(|p| {
                        json!({
                            "name": p.name,
                            "description": p.description,
                            "arguments": p.arguments.iter().map(|a| json!({
                                "name": a.name,
                                "description": a.description,
                                "required": a.required,
                            })).collect::<Vec<_>>(),
                        })
                    })
                    .collect();
                RpcMessage::Response {
                    id,
                    result: Some(json!({ "prompts": prompts })),
                    error: None,
                }
            }
            "prompts/get" => {
                let name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
                let Some((spec, prompt)) = tantra_agent_core::prompt::prompt_by_name(name) else {
                    return RpcMessage::Response {
                        id,
                        result: None,
                        error: Some(RpcError::invalid_params(format!("unknown prompt: {name}"))),
                    };
                };
                let mut args = std::collections::BTreeMap::new();
                if let Some(obj) = params.get("arguments").and_then(|v| v.as_object()) {
                    for (k, v) in obj {
                        let val = v.as_str().map_or_else(|| v.to_string(), str::to_string);
                        args.insert(k.clone(), val);
                    }
                }
                match tantra_agent_core::prompt::render_prompt(&prompt, &args) {
                    Ok(text) => RpcMessage::Response {
                        id,
                        result: Some(json!({
                            "description": prompt.description,
                            "messages": [{
                                "role": "user",
                                "content": {
                                    "type": "text",
                                    "text": format!("{}\n\n{}", spec.system_prompt, text),
                                }
                            }]
                        })),
                        error: None,
                    },
                    Err(err) => RpcMessage::Response {
                        id,
                        result: None,
                        error: Some(RpcError::invalid_params(err)),
                    },
                }
            }
            "tools/list" => {
                let tools: Vec<serde_json::Value> = self
                    .catalog()
                    .entries()
                    .map(|e| {
                        json!({
                            "name": e.spec.name,
                            "description": e.spec.description,
                            "inputSchema": e.spec.parameters,
                            "category": e.category,
                        })
                    })
                    .collect();
                let result = json!({ "tools": tools });
                RpcMessage::Response {
                    id,
                    result: Some(result),
                    error: None,
                }
            }
            "tools/call" => {
                let name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
                let arguments = params.get("arguments").cloned().unwrap_or(json!({}));
                // Universal `_jq` response filter (plan 0007 Track 6 Phase 15):
                // an optional JSONPath applied to the result envelope's `data`
                // payload before serialization, slashing token usage on large
                // envelopes.
                let jq_filter: Option<String> = arguments
                    .get("_jq")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);

                match self.call_tool_in_session(name, arguments, session).await {
                    Ok(tool_result) => {
                        let tool_result = match jq_filter {
                            Some(filter) => match apply_jq_to_envelope(tool_result, &filter) {
                                Ok(filtered) => filtered,
                                Err(err) => {
                                    return RpcMessage::Response {
                                        id,
                                        result: None,
                                        error: Some(RpcError::invalid_params(err.to_string())),
                                    };
                                }
                            },
                            None => tool_result,
                        };
                        let result = json!({
                            "content": [
                                {
                                    "type": "text",
                                    "text": serde_json::to_string_pretty(&tool_result).unwrap_or_default()
                                }
                            ],
                            "structuredContent": tool_result
                        });
                        RpcMessage::Response {
                            id,
                            result: Some(result),
                            error: None,
                        }
                    }
                    Err(err) => RpcMessage::Response {
                        id,
                        result: None,
                        error: Some(RpcError::internal_error(err.to_string())),
                    },
                }
            }
            "ping" => RpcMessage::Response {
                id,
                result: Some(json!({})),
                error: None,
            },
            _ => RpcMessage::Response {
                id,
                result: None,
                error: Some(RpcError::method_not_found(method)),
            },
        }
    }

    /// Call an MCP quantitative tool by name without a bound session.
    ///
    /// Every result is wrapped in the universal [`TantraResultEnvelope`]
    /// (`tantra/result/v1`) so all tools conform to the same result contract.
    pub async fn call_tool(
        &self,
        name: &str,
        arguments: serde_json::Value,
    ) -> Result<serde_json::Value, McpError> {
        self.call_tool_inner(name, arguments, None).await
    }

    async fn call_tool_inner(
        &self,
        name: &str,
        arguments: serde_json::Value,
        session: Option<SessionId>,
    ) -> Result<serde_json::Value, McpError> {
        let env = match name {
            "tantra_library_search"
            | "tantra_library_describe"
            | "tantra_indicator_compute"
            | "tantra_signal_study" => self.call_library_tool(name, arguments).await?,
            "strategy_loop_eval"
            | "strategy_loop_sweep"
            | "strategy_hedge_recommend"
            | "chart_scene_annotate"
            | "present_view" => self.call_loop_tool(name, arguments).await?,
            "screen_catalog"
            | "metric_search"
            | "screen_run"
            | "universe_resolve"
            | "classification_lookup"
            | "qvm_score"
            | "alert_preset_list"
            | "alert_preset_subscribe"
            | "alert_rule_create"
            | "alert_rule_list"
            | "alert_rule_update"
            | "alert_rule_snooze"
            | "alert_rule_delete"
            | "alert_events_list"
            | "alert_digest_prefs"
            | "watchlist_create"
            | "watchlist_list"
            | "watchlist_add"
            | "watchlist_remove" => self.call_screener_tool(name, arguments, session).await?,
            "trade_plan" | "trade_plan_presets" | "chart_patterns" => {
                self.call_trade_plan_tool(name, arguments).await?
            }
            "explain_decision" => return self.explain_decision(arguments).await,
            "publish_research_dossier" => {
                return self.publish_research_dossier(arguments, session).await;
            }
            "get_research_dossier" => {
                return self.get_research_dossier(arguments, session).await;
            }
            "report_research_step" => {
                return self.report_research_step(arguments, session).await;
            }
            "run_backtest" | "get_backtest_run" | "optimize_strategy" | "get_sweep_job" => {
                self.call_run_job_tool(name, arguments).await?
            }
            "get_indicator_catalog" => {
                let data = match self.library_catalog().await {
                    Some(c) => self.indicator_catalog.get_catalog_json_with(c),
                    None => self.indicator_catalog.get_catalog_json(),
                };
                return serde_json::to_value(TantraResultEnvelope::ok(
                    "Indicator catalog".to_string(),
                    data,
                ))
                .map_err(McpError::Json);
            }
            "check_spec" => {
                let sm = arguments.get("strategy_manifest").ok_or_else(|| {
                    McpError::InvalidArguments("missing strategy_manifest".to_string())
                })?;
                let data = match self.library_catalog().await {
                    Some(c) => self.spec_validator.validate_with(c, sm)?,
                    None => self.spec_validator.validate(sm)?,
                };
                return serde_json::to_value(TantraResultEnvelope::ok(
                    "Strategy specification validation".to_string(),
                    data,
                ))
                .map_err(McpError::Json);
            }
            "evaluate_metrics" => {
                let tl = arguments
                    .get("trade_log")
                    .ok_or_else(|| McpError::InvalidArguments("missing trade_log".to_string()))?;
                let re = arguments.get("risk_engine_state");
                let cfg = arguments.get("config");
                let data = self.metrics_calculator.compute(tl, re, cfg)?;
                serde_json::to_value(TantraResultEnvelope::ok(
                    "Performance metrics computed".to_string(),
                    data,
                ))
                .map_err(McpError::Json)?
            }
            "tantra_forecast_series" => {
                let envelope = self.forecast.forecast_series(&arguments)?;
                serde_json::to_value(envelope).map_err(McpError::Json)?
            }
            "tantra_monte_carlo" => self.analytics.monte_carlo(&arguments)?,
            "tantra_cointegration" => self.analytics.cointegration(&arguments)?,
            "tantra_walk_forward" => self.analytics.walk_forward(&arguments)?,
            "tantra_factor_attribution" => self.analytics.factor_attribution(&arguments)?,
            "tantra_portfolio_optimize" => self.allocation.optimize(&arguments)?,
            "tantra_multi_period_optimize" => self.allocation.multi_period_optimize(&arguments)?,
            "tantra_detect_regimes" => self.regime.detect_regimes(&arguments)?,
            "tantra_change_point" => self.regime.change_point(&arguments)?,
            "tantra_copula_tail_risk" => self.regime.copula_tail_risk(&arguments)?,
            "tantra_permutation_test" => self.regime.permutation_test(&arguments)?,
            "tantra_price_derivatives" => self.derivatives.price_derivatives(&arguments)?,
            "tantra_garch_volatility" => self.volatility.garch_volatility(&arguments)?,
            "tantra_search_tools" => {
                let envelope = self.search_tools(&arguments)?;
                return serde_json::to_value(envelope).map_err(McpError::Json);
            }
            "tantra_describe_tool" => {
                let envelope = self.describe_tool(&arguments)?;
                return serde_json::to_value(envelope).map_err(McpError::Json);
            }
            "tantra_read_result" => {
                let envelope = self.read_result_in_session(&arguments, session)?;
                return serde_json::to_value(envelope).map_err(McpError::Json);
            }
            _ => return Err(McpError::MethodNotFound(format!("unknown tool: {name}"))),
        };
        Ok(self.maybe_export_tool_ref(name, session, env))
    }

    fn maybe_export_tool_ref(
        &self,
        name: &str,
        session: Option<SessionId>,
        mut envelope: serde_json::Value,
    ) -> serde_json::Value {
        const DATA_REF_INLINE_BYTES: usize = 32 * 1024;
        const SCREEN_PREVIEW_ROWS: usize = 25;

        let should_export = !matches!(
            name,
            "present_view"
                | "chart_scene_annotate"
                | "tantra_search_tools"
                | "tantra_describe_tool"
                | "tantra_read_result"
                | "publish_research_dossier"
                | "get_research_dossier"
                | "report_research_step"
                | "get_indicator_catalog"
                | "check_spec"
        );
        if !should_export {
            return envelope;
        }
        let Some(data) = envelope.get("data").cloned() else {
            return envelope;
        };
        if data.is_null() {
            return envelope;
        }

        let now = (self.clock)();
        let ref_id = uuid::Uuid::new_v4().to_string();
        let uri = self.data_store.export_in_session(
            session,
            ref_id,
            data.clone(),
            now,
            Duration::seconds(DEFAULT_REF_TTL_SECS),
        );

        if let Some(obj) = envelope.as_object_mut() {
            let refs = obj
                .entry("refs")
                .or_insert_with(|| Value::Object(serde_json::Map::new()));
            if let Some(refs_map) = refs.as_object_mut() {
                refs_map.insert("result".to_string(), json!(uri));
            }

            let serialized_len = serde_json::to_string(&data).map(|s| s.len()).unwrap_or(0);
            if name == "screen_run" {
                if let Some(rows) = data.get("rows").and_then(Value::as_array) {
                    if rows.len() > SCREEN_PREVIEW_ROWS || serialized_len > DATA_REF_INLINE_BYTES {
                        let preview = rows[..rows.len().min(SCREEN_PREVIEW_ROWS)].to_vec();
                        obj.insert(
                            "data".to_string(),
                            json!({
                                "ref_id": uri,
                                "total_count": rows.len(),
                                "preview": preview,
                                "truncated": true
                            }),
                        );
                    }
                }
            } else if serialized_len > DATA_REF_INLINE_BYTES {
                if let Some(arr) = data.as_array() {
                    let preview = arr[..arr.len().min(SCREEN_PREVIEW_ROWS)].to_vec();
                    obj.insert(
                        "data".to_string(),
                        json!({
                            "ref_id": uri,
                            "total_count": arr.len(),
                            "preview": preview,
                            "truncated": true
                        }),
                    );
                } else {
                    obj.insert(
                        "data".to_string(),
                        json!({
                            "ref_id": uri,
                            "size_bytes": serialized_len,
                            "truncated": true
                        }),
                    );
                }
            }
        }
        envelope
    }

    async fn call_screener_tool(
        &self,
        name: &str,
        arguments: serde_json::Value,
        session: Option<SessionId>,
    ) -> Result<serde_json::Value, McpError> {
        let bad = |e: serde_json::Error| McpError::InvalidArguments(e.to_string());
        let require_caller = || {
            session
                .map(|s| s.0.to_string())
                .ok_or_else(|| McpError::Unauthorized("caller session required".to_string()))
        };
        let parse_insts = |list: &[String]| -> Result<Vec<InstrumentId>, McpError> {
            if list.is_empty() {
                return Err(McpError::InvalidArguments(
                    "instruments must not be empty".to_string(),
                ));
            }
            list.iter()
                .map(|s| {
                    InstrumentId::parse_qualified(s).map_err(|e| {
                        McpError::InvalidArguments(format!("invalid instrument `{s}`: {e}"))
                    })
                })
                .collect()
        };

        let (summary, data) = match name {
            "screen_catalog" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Args {
                    category: Option<String>,
                    query: Option<String>,
                }
                let Args { category, query } = serde_json::from_value(arguments).map_err(bad)?;
                let port = self.screener.as_ref().ok_or_else(|| {
                    McpError::Unavailable(
                        "screen_catalog unavailable (see tantra-runtime/docs/plans/0007-group-screener-alerts.md)".into(),
                    )
                })?;
                let presets = port
                    .catalog(category.as_deref(), query.as_deref())
                    .await
                    .map_err(McpError::from)?;
                ("Screen catalog".to_string(), json!({ "presets": presets }))
            }
            "metric_search" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Args {
                    query: String,
                    limit: Option<usize>,
                }
                let Args { query, limit } = serde_json::from_value(arguments).map_err(bad)?;
                let port = self.screener.as_ref().ok_or_else(|| {
                    McpError::Unavailable(
                        "metric_search unavailable (see tantra-runtime/docs/plans/0007-group-screener-alerts.md)".into(),
                    )
                })?;
                let metrics = port
                    .metric_search(&query, limit.unwrap_or(20).clamp(1, 100))
                    .await
                    .map_err(McpError::from)?;
                (
                    format!("Screener metrics matching '{query}'"),
                    json!({ "metrics": metrics }),
                )
            }
            "screen_run" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Args {
                    preset_id: Option<String>,
                    group: Option<ScreenerFilterGroup>,
                    universe: Option<String>,
                    sort: Option<SortSpec>,
                    limit: Option<u32>,
                }
                let Args {
                    preset_id,
                    group,
                    universe,
                    sort,
                    limit,
                } = serde_json::from_value(arguments).map_err(bad)?;
                let port = self.screener.as_ref().ok_or_else(|| {
                    McpError::Unavailable(
                        "screen_run unavailable (see tantra-runtime/docs/plans/0007-group-screener-alerts.md)".into(),
                    )
                })?;
                let filters = if let Some(g) = group {
                    g
                } else if let Some(pid) = preset_id {
                    let presets = port
                        .catalog(None, Some(&pid))
                        .await
                        .map_err(McpError::from)?;
                    presets
                        .into_iter()
                        .find(|e| e.id == pid)
                        .map(|e| e.group)
                        .ok_or_else(|| {
                            McpError::NotFound(format!("unknown screen preset: {pid}"))
                        })?
                } else {
                    return Err(McpError::InvalidArguments(
                        "provide either preset_id or group".to_string(),
                    ));
                };
                let resolved_universe = match universe.as_deref() {
                    Some(u) if !u.trim().is_empty() && !u.eq_ignore_ascii_case("ALL") => {
                        let u_port = self.universe.as_ref().ok_or_else(|| {
                            McpError::Unavailable(
                                "universe_resolve unavailable (see tantra-runtime/docs/plans/0007-group-screener-alerts.md)".into(),
                            )
                        })?;
                        let res = u_port
                            .resolve_universe(u.trim(), None)
                            .await
                            .map_err(McpError::from)?;
                        Some(res.instruments)
                    }
                    _ => None,
                };
                let resp = port
                    .scan(ScreenerScanRequest {
                        universe: resolved_universe,
                        filters,
                        sort,
                        limit: Some(limit.unwrap_or(50).min(500)),
                    })
                    .await
                    .map_err(McpError::from)?;
                (
                    "Screen scan completed".to_string(),
                    serde_json::to_value(resp)?,
                )
            }
            "universe_resolve" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Args {
                    name: String,
                    as_of: Option<DateTime<Utc>>,
                }
                let Args { name: uname, as_of } = serde_json::from_value(arguments).map_err(bad)?;
                let port = self.universe.as_ref().ok_or_else(|| {
                    McpError::Unavailable(
                        "universe_resolve unavailable (see tantra-runtime/docs/plans/0007-group-screener-alerts.md)".into(),
                    )
                })?;
                let res = port
                    .resolve_universe(&uname, as_of)
                    .await
                    .map_err(McpError::from)?;
                (format!("Universe {uname}"), serde_json::to_value(res)?)
            }
            "classification_lookup" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Args {
                    instruments: Vec<String>,
                }
                let Args { instruments } = serde_json::from_value(arguments).map_err(bad)?;
                let port = self.universe.as_ref().ok_or_else(|| {
                    McpError::Unavailable(
                        "classification_lookup unavailable (see tantra-runtime/docs/plans/0007-group-screener-alerts.md)".into(),
                    )
                })?;
                let parsed = parse_insts(&instruments)?;
                let rows = port
                    .classification_lookup(&parsed)
                    .await
                    .map_err(McpError::from)?;
                (
                    "Instrument classifications".to_string(),
                    json!({ "classifications": rows }),
                )
            }
            "qvm_score" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Args {
                    instruments: Vec<String>,
                    as_of: Option<DateTime<Utc>>,
                }
                let Args { instruments, as_of } = serde_json::from_value(arguments).map_err(bad)?;
                let port = self.universe.as_ref().ok_or_else(|| {
                    McpError::Unavailable(
                        "qvm_score unavailable (see tantra-runtime/docs/plans/0007-group-screener-alerts.md)".into(),
                    )
                })?;
                let parsed = parse_insts(&instruments)?;
                let scores = port
                    .qvm_scores(&parsed, as_of)
                    .await
                    .map_err(McpError::from)?;
                ("QVM scores".to_string(), json!({ "scores": scores }))
            }
            "alert_preset_list" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Args {
                    category: Option<String>,
                }
                let Args { category } = serde_json::from_value(arguments).map_err(bad)?;
                let port = self.alert_rules.as_ref().ok_or_else(|| {
                    McpError::Unavailable(
                        "alert_preset_list unavailable (see tantra-runtime/docs/plans/0007-group-screener-alerts.md)".into(),
                    )
                })?;
                let presets = port
                    .list_presets(category.as_deref())
                    .await
                    .map_err(McpError::from)?;
                (
                    "Alpha-Alert presets".to_string(),
                    json!({ "presets": presets }),
                )
            }
            "alert_preset_subscribe" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Args {
                    preset_id: String,
                    universes: Vec<String>,
                    delivery_mode: String,
                    #[serde(default)]
                    channels: Vec<String>,
                    workspace_id: Option<String>,
                }
                let args: Args = serde_json::from_value(arguments).map_err(bad)?;
                let port = self.alert_rules.as_ref().ok_or_else(|| {
                    McpError::Unavailable(
                        "alert_preset_subscribe unavailable (see tantra-runtime/docs/plans/0007-group-screener-alerts.md)".into(),
                    )
                })?;
                let caller = require_caller()?;
                let rule = port
                    .subscribe_preset(
                        Some(&caller),
                        &args.preset_id,
                        &args.universes,
                        &args.delivery_mode,
                        &args.channels,
                        args.workspace_id.as_deref(),
                    )
                    .await
                    .map_err(McpError::from)?;
                (
                    "Subscribed to Alpha-Alert preset".to_string(),
                    serde_json::to_value(rule)?,
                )
            }
            "alert_rule_create" => {
                let spec: AlertRuleSpec = serde_json::from_value(arguments).map_err(bad)?;
                let port = self.alert_rules.as_ref().ok_or_else(|| {
                    McpError::Unavailable(
                        "alert_rule_create unavailable (see tantra-runtime/docs/plans/0007-group-screener-alerts.md)".into(),
                    )
                })?;
                let caller = require_caller()?;
                let rule = port
                    .create_rule(Some(&caller), spec)
                    .await
                    .map_err(McpError::from)?;
                (
                    "Alpha-Alert rule created".to_string(),
                    serde_json::to_value(rule)?,
                )
            }
            "alert_rule_list" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Args {
                    universe: Option<String>,
                    workspace_id: Option<String>,
                    enabled: Option<bool>,
                }
                let args: Args = serde_json::from_value(arguments).map_err(bad)?;
                let port = self.alert_rules.as_ref().ok_or_else(|| {
                    McpError::Unavailable(
                        "alert_rule_list unavailable (see tantra-runtime/docs/plans/0007-group-screener-alerts.md)".into(),
                    )
                })?;
                let caller = require_caller()?;
                let rules = port
                    .list_rules(
                        Some(&caller),
                        args.universe.as_deref(),
                        args.workspace_id.as_deref(),
                        args.enabled,
                    )
                    .await
                    .map_err(McpError::from)?;
                ("Alpha-Alert rules".to_string(), json!({ "rules": rules }))
            }
            "alert_rule_update" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Args {
                    rule_id: String,
                    name: Option<String>,
                    universes: Option<Vec<String>>,
                    frequency: Option<String>,
                    enabled: Option<bool>,
                }
                let args: Args = serde_json::from_value(arguments).map_err(bad)?;
                let port = self.alert_rules.as_ref().ok_or_else(|| {
                    McpError::Unavailable(
                        "alert_rule_update unavailable (see tantra-runtime/docs/plans/0007-group-screener-alerts.md)".into(),
                    )
                })?;
                let caller = require_caller()?;
                let rule = port
                    .update_rule(
                        Some(&caller),
                        &args.rule_id,
                        AlertRuleUpdate {
                            name: args.name,
                            universes: args.universes,
                            frequency: args.frequency,
                            enabled: args.enabled,
                        },
                    )
                    .await
                    .map_err(McpError::from)?;
                (
                    "Alpha-Alert rule updated".to_string(),
                    serde_json::to_value(rule)?,
                )
            }
            "alert_rule_snooze" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Args {
                    rule_id: String,
                    until: DateTime<Utc>,
                }
                let args: Args = serde_json::from_value(arguments).map_err(bad)?;
                let port = self.alert_rules.as_ref().ok_or_else(|| {
                    McpError::Unavailable(
                        "alert_rule_snooze unavailable (see tantra-runtime/docs/plans/0007-group-screener-alerts.md)".into(),
                    )
                })?;
                let caller = require_caller()?;
                let rule = port
                    .snooze_rule(Some(&caller), &args.rule_id, args.until)
                    .await
                    .map_err(McpError::from)?;
                (
                    "Alpha-Alert rule snoozed".to_string(),
                    serde_json::to_value(rule)?,
                )
            }
            "alert_rule_delete" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Args {
                    rule_id: String,
                }
                let args: Args = serde_json::from_value(arguments).map_err(bad)?;
                let port = self.alert_rules.as_ref().ok_or_else(|| {
                    McpError::Unavailable(
                        "alert_rule_delete unavailable (see tantra-runtime/docs/plans/0007-group-screener-alerts.md)".into(),
                    )
                })?;
                let caller = require_caller()?;
                port.delete_rule(Some(&caller), &args.rule_id)
                    .await
                    .map_err(McpError::from)?;
                (
                    "Alpha-Alert rule deleted".to_string(),
                    json!({ "deleted": args.rule_id }),
                )
            }
            "alert_events_list" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Args {
                    rule_id: Option<String>,
                    workspace_id: Option<String>,
                    since: Option<DateTime<Utc>>,
                    limit: Option<usize>,
                }
                let args: Args = serde_json::from_value(arguments).map_err(bad)?;
                let port = self.alert_rules.as_ref().ok_or_else(|| {
                    McpError::Unavailable(
                        "alert_events_list unavailable (see tantra-runtime/docs/plans/0007-group-screener-alerts.md)".into(),
                    )
                })?;
                let caller = require_caller()?;
                let events = port
                    .list_events(
                        Some(&caller),
                        args.rule_id.as_deref(),
                        args.workspace_id.as_deref(),
                        args.since,
                        args.limit,
                    )
                    .await
                    .map_err(McpError::from)?;
                (
                    "Alpha-Alert events".to_string(),
                    json!({ "events": events }),
                )
            }
            "alert_digest_prefs" => {
                let prefs: AlertDigestPrefs = serde_json::from_value(arguments).map_err(bad)?;
                let port = self.alert_rules.as_ref().ok_or_else(|| {
                    McpError::Unavailable(
                        "alert_digest_prefs unavailable (see tantra-runtime/docs/plans/0007-group-screener-alerts.md)".into(),
                    )
                })?;
                let caller = require_caller()?;
                let saved = port
                    .update_digest_prefs(Some(&caller), prefs)
                    .await
                    .map_err(McpError::from)?;
                (
                    "Alpha-Alert digest preferences updated".to_string(),
                    serde_json::to_value(saved)?,
                )
            }
            "watchlist_create" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Args {
                    name: String,
                    instruments: Vec<String>,
                }
                let args: Args = serde_json::from_value(arguments).map_err(bad)?;
                let port = self.watchlists.as_ref().ok_or_else(|| {
                    McpError::Unavailable(
                        "watchlist_create unavailable (see tantra-runtime/docs/plans/0007-group-screener-alerts.md)".into(),
                    )
                })?;
                let caller = require_caller()?;
                let parsed = parse_insts(&args.instruments)?;
                let wl = port
                    .create_watchlist(Some(&caller), &args.name, &parsed)
                    .await
                    .map_err(McpError::from)?;
                ("Watchlist created".to_string(), serde_json::to_value(wl)?)
            }
            "watchlist_list" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Args {}
                let _: Args = serde_json::from_value(arguments).map_err(bad)?;
                let port = self.watchlists.as_ref().ok_or_else(|| {
                    McpError::Unavailable(
                        "watchlist_list unavailable (see tantra-runtime/docs/plans/0007-group-screener-alerts.md)".into(),
                    )
                })?;
                let caller = require_caller()?;
                let watchlists = port
                    .list_watchlists(Some(&caller))
                    .await
                    .map_err(McpError::from)?;
                (
                    "Watchlists".to_string(),
                    json!({ "watchlists": watchlists }),
                )
            }
            "watchlist_add" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Args {
                    watchlist_id: String,
                    instruments: Vec<String>,
                }
                let args: Args = serde_json::from_value(arguments).map_err(bad)?;
                let port = self.watchlists.as_ref().ok_or_else(|| {
                    McpError::Unavailable(
                        "watchlist_add unavailable (see tantra-runtime/docs/plans/0007-group-screener-alerts.md)".into(),
                    )
                })?;
                let caller = require_caller()?;
                let parsed = parse_insts(&args.instruments)?;
                let wl = port
                    .add_instruments(Some(&caller), &args.watchlist_id, &parsed)
                    .await
                    .map_err(McpError::from)?;
                ("Watchlist updated".to_string(), serde_json::to_value(wl)?)
            }
            "watchlist_remove" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Args {
                    watchlist_id: String,
                    instruments: Vec<String>,
                }
                let args: Args = serde_json::from_value(arguments).map_err(bad)?;
                let port = self.watchlists.as_ref().ok_or_else(|| {
                    McpError::Unavailable(
                        "watchlist_remove unavailable (see tantra-runtime/docs/plans/0007-group-screener-alerts.md)".into(),
                    )
                })?;
                let caller = require_caller()?;
                let parsed = parse_insts(&args.instruments)?;
                let wl = port
                    .remove_instruments(Some(&caller), &args.watchlist_id, &parsed)
                    .await
                    .map_err(McpError::from)?;
                ("Watchlist updated".to_string(), serde_json::to_value(wl)?)
            }
            _ => return Err(McpError::MethodNotFound(format!("unknown tool: {name}"))),
        };
        let envelope = TantraResultEnvelope::ok(summary, data);
        serde_json::to_value(envelope).map_err(McpError::Json)
    }

    async fn call_trade_plan_tool(
        &self,
        name: &str,
        arguments: serde_json::Value,
    ) -> Result<serde_json::Value, McpError> {
        let bad = |e: serde_json::Error| McpError::InvalidArguments(e.to_string());
        let (summary, data) = match name {
            "trade_plan" => {
                let req: TradePlanRequest = serde_json::from_value(arguments).map_err(bad)?;
                let port = self.trade_plan.as_ref().ok_or_else(|| {
                    McpError::Unavailable(
                        "trade_plan unavailable (see tantra-runtime/docs/plans/0006-trade-manager-backtest-and-synthetic-brackets.md)".into(),
                    )
                })?;
                let plan = port.plan(req).await.map_err(McpError::from)?;
                ("Trade plan built".to_string(), serde_json::to_value(plan)?)
            }
            "trade_plan_presets" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Args {}
                let _: Args = serde_json::from_value(arguments).map_err(bad)?;
                let port = self.trade_plan.as_ref().ok_or_else(|| {
                    McpError::Unavailable(
                        "trade_plan_presets unavailable (see tantra-runtime/docs/plans/0006-trade-manager-backtest-and-synthetic-brackets.md)".into(),
                    )
                })?;
                let presets = port.presets().await.map_err(McpError::from)?;
                (
                    "Trade plan presets".to_string(),
                    json!({ "presets": presets }),
                )
            }
            "chart_patterns" => {
                let req: PatternScanRequest = serde_json::from_value(arguments).map_err(bad)?;
                let port = self.patterns.as_ref().ok_or_else(|| {
                    McpError::Unavailable(
                        "chart_patterns unavailable (see tantra-runtime/docs/plans/0006-trade-manager-backtest-and-synthetic-brackets.md)".into(),
                    )
                })?;
                let mut patterns = port.scan(req).await.map_err(McpError::from)?;
                // Keep pivot lists bounded per Plan 0014 P3.
                const MAX_PIVOTS_PER_PATTERN: usize = 32;
                for pat in &mut patterns {
                    if pat.pivots.len() > MAX_PIVOTS_PER_PATTERN {
                        pat.pivots.truncate(MAX_PIVOTS_PER_PATTERN);
                    }
                }
                (
                    format!("Scanned {} chart pattern(s)", patterns.len()),
                    json!({ "patterns": patterns }),
                )
            }
            _ => return Err(McpError::MethodNotFound(format!("unknown tool: {name}"))),
        };
        let envelope = TantraResultEnvelope::ok(summary, data);
        serde_json::to_value(envelope).map_err(McpError::Json)
    }

    // -----------------------------------------------------------------------
    // Two-Tier Gateway Discovery Protocol
    // -----------------------------------------------------------------------

    /// Search tools by natural language query, asset class, or analytical
    /// category. Returns a ranked list of tool names, categories, and concise
    /// 1-line taglines — the compact discovery surface used instead of
    /// advertising 100+ static schemas in `tools/list`.
    pub fn search_tools(
        &self,
        arguments: &serde_json::Value,
    ) -> Result<serde_json::Value, McpError> {
        let query = arguments
            .get("query")
            .and_then(|v| v.as_str())
            .ok_or_else(|| McpError::InvalidArguments("missing query".to_string()))?;
        let category = arguments.get("category").and_then(|v| v.as_str());

        let query_lower = query.to_lowercase();
        let catalog = self.catalog();

        let mut matches: Vec<serde_json::Value> = catalog
            .search(query, category)
            .into_iter()
            .map(|e| {
                serde_json::json!({
                    "name": e.spec.name,
                    "category": e.category,
                    "tagline": e.spec.description,
                    "origin": e.origin,
                })
            })
            .collect();

        // Rank exact name matches first, then prefix matches, then substring.
        matches.sort_by(|a, b| {
            let a_name = a["name"].as_str().unwrap_or("").to_lowercase();
            let b_name = b["name"].as_str().unwrap_or("").to_lowercase();
            let a_exact = a_name == query_lower;
            let b_exact = b_name == query_lower;
            let a_prefix = a_name.starts_with(&query_lower);
            let b_prefix = b_name.starts_with(&query_lower);
            b_exact.cmp(&a_exact).then(b_prefix.cmp(&a_prefix))
        });

        let envelope = TantraResultEnvelope::ok(
            format!("Found {} tool(s) matching '{}'", matches.len(), query),
            serde_json::json!({
                "query": query,
                "category": category.unwrap_or("all"),
                "count": matches.len(),
                "tools": matches,
            }),
        )
        .with_block(DisplayBlock::Table {
            title: "Tool Discovery Results".to_string(),
            columns: vec![
                "name".to_string(),
                "category".to_string(),
                "tagline".to_string(),
            ],
            rows: matches
                .iter()
                .map(|t| {
                    vec![
                        t["name"].as_str().unwrap_or("").to_string(),
                        t["category"].as_str().unwrap_or("all").to_string(),
                        t["tagline"].as_str().unwrap_or("").to_string(),
                    ]
                })
                .collect(),
        });

        serde_json::to_value(envelope).map_err(McpError::Json)
    }

    /// Return the full JSON-Schema, parameter constraints, mathematical
    /// definitions, and examples for a chosen tool.
    pub fn describe_tool(
        &self,
        arguments: &serde_json::Value,
    ) -> Result<serde_json::Value, McpError> {
        let tool_name = arguments
            .get("tool_name")
            .and_then(|v| v.as_str())
            .ok_or_else(|| McpError::InvalidArguments("missing tool_name".to_string()))?;

        let catalog = self.catalog();
        let entry = catalog
            .get(tool_name)
            .ok_or_else(|| McpError::MethodNotFound(format!("unknown tool: {tool_name}")))?;
        let tool = json!({
            "name": entry.spec.name,
            "description": entry.spec.description,
            "inputSchema": entry.spec.parameters,
            "category": entry.category,
            "origin": entry.origin,
        });

        let envelope = TantraResultEnvelope::ok(
            format!("Tool schema for '{tool_name}'"),
            serde_json::json!({
                "tool_name": tool_name,
                "schema": tool,
            }),
        )
        .with_block(DisplayBlock::MetricGrid {
            items: vec![
                MetricItem {
                    label: "name".to_string(),
                    value: tool_name.to_string(),
                },
                MetricItem {
                    label: "description".to_string(),
                    value: tool["description"].as_str().unwrap_or("").to_string(),
                },
                MetricItem {
                    label: "category".to_string(),
                    value: tool
                        .get("category")
                        .and_then(|v| v.as_str())
                        .unwrap_or("all")
                        .to_string(),
                },
            ],
        });

        serde_json::to_value(envelope).map_err(McpError::Json)
    }

    /// Read a previously exported unscoped data reference by its `$tantra/ref/<uuid>` URI.
    pub fn read_result(
        &self,
        arguments: &serde_json::Value,
    ) -> Result<serde_json::Value, McpError> {
        self.read_result_in_session(arguments, None)
    }

    /// Read a previously exported session-scoped data reference by its `$tantra/ref/<uuid>`
    /// URI, with optional offset/limit pagination for array payloads.
    pub fn read_result_in_session(
        &self,
        arguments: &serde_json::Value,
        session: Option<SessionId>,
    ) -> Result<serde_json::Value, McpError> {
        let ref_id = arguments
            .get("ref_id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| McpError::InvalidArguments("missing ref_id".to_string()))?;
        let offset = arguments
            .get("offset")
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as usize;
        let limit = arguments
            .get("limit")
            .and_then(|v| v.as_u64())
            .map(|v| v as usize);

        let data = self
            .data_store
            .resolve_in_session(session, ref_id, (self.clock)())
            .ok_or_else(|| McpError::MethodNotFound(format!("unknown reference: {ref_id}")))?;

        let paginated = if let Some(limit) = limit {
            if let Some(arr) = data.as_array() {
                let end = (offset + limit).min(arr.len());
                if offset >= arr.len() {
                    serde_json::json!([])
                } else {
                    serde_json::json!(arr[offset..end])
                }
            } else {
                // Non-array payloads are returned whole; offset/limit ignored.
                data
            }
        } else {
            data
        };

        let envelope = TantraResultEnvelope::ok(
            format!("Reference '{ref_id}' resolved"),
            serde_json::json!({
                "ref_id": ref_id,
                "data": paginated,
            }),
        );

        serde_json::to_value(envelope).map_err(McpError::Json)
    }
}

/// Apply a `_jq` JSONPath filter to a result envelope (plan 0007 Track 6
/// Phase 15): the filter runs against the full envelope (so `$.data.<field>`
/// extracts a field from the typed payload), and the first matched node is
/// written back into the `"data"` field. Invalid expressions and empty
/// matches surface as informative [`McpError::InvalidArguments`] JSON-RPC
/// errors instead of panics.
fn apply_jq_to_envelope(
    mut envelope: serde_json::Value,
    filter: &str,
) -> Result<serde_json::Value, McpError> {
    let filtered =
        apply_jq(&envelope, filter).map_err(|e| McpError::InvalidArguments(format!("_jq: {e}")))?;
    envelope["data"] = filtered;
    Ok(envelope)
}

fn parse_progress_fraction(v: &serde_json::Value) -> Result<rust_decimal::Decimal, McpError> {
    use rust_decimal::Decimal;
    use std::str::FromStr;

    let d = match v {
        Value::String(s) => {
            let trimmed = s.trim();
            Decimal::from_str(trimmed)
                .or_else(|_| Decimal::from_scientific(trimmed))
                .map_err(|_| {
                    McpError::InvalidArguments(format!("fraction '{s}' is not a valid Decimal"))
                })?
        }
        Value::Number(n) => {
            if let Some(u) = n.as_u64() {
                Decimal::from(u)
            } else if let Some(i) = n.as_i64() {
                Decimal::from(i)
            } else {
                let raw = n.to_string();
                Decimal::from_str(&raw)
                    .or_else(|_| Decimal::from_scientific(&raw))
                    .map_err(|_| {
                        McpError::InvalidArguments(format!(
                            "fraction '{raw}' is not a valid Decimal"
                        ))
                    })?
            }
        }
        _ => {
            return Err(McpError::InvalidArguments(
                "fraction must be a decimal string or number".into(),
            ));
        }
    };
    if d < Decimal::ZERO || d > Decimal::ONE {
        return Err(McpError::InvalidArguments(format!(
            "fraction must be in [0, 1], got {d}"
        )));
    }
    Ok(d)
}

fn map_dossier_err(e: DossierSinkError) -> McpError {
    match e {
        DossierSinkError::UnbackedClaim(m) => McpError::UnbackedClaim(m),
        DossierSinkError::Invalid(m) => McpError::InvalidArguments(m),
        DossierSinkError::NotFound(m) => McpError::NotFound(m),
        DossierSinkError::Unavailable {
            capability,
            gap_ref,
        } => McpError::Unavailable(format!("{capability} unavailable (see {gap_ref})")),
        other => McpError::Internal(other.to_string()),
    }
}
