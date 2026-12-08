//! MCP Server and JSON-RPC 2.0 message handling.

use serde::{Deserialize, Serialize};
use serde_json::json;
use std::sync::Arc;
use tantra_agent_chat::event::{CallId, TurnId};
use tantra_agent_chat::permission::ToolRisk;
use tantra_agent_chat::{PlanContext, ToolContext, ToolSet};
use tantra_agent_core::indicators::IndicatorCatalog as CoreIndicatorCatalog;
use tantra_agent_core::library::{
    IndicatorComputeRequest, IndicatorLibraryPort, LibraryDescribeRequest, LibrarySearchRequest,
    SignalStudyRequest,
};
use tantra_agent_core::run_jobs::{
    BacktestJobRequest, RunJobPort, SweepJobRequest, validate_run_id,
};
use tantra_agent_core::strategy_loop::{
    SceneAnnotateRequest, StrategyHedgeRequest, StrategyLoopEvalRequest, StrategyLoopPort,
    StrategyLoopSweepRequest, scene_annotation,
};
use tantra_agent_core::{
    CatalogEntry, DossierSinkError, DossierSinkPort, SessionId, ToolError, ToolOrigin, ToolSpec,
    UnifiedToolCatalog, ViewKind,
};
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
    /// Ephemeral data reference store (`$tantra/ref/<uuid>`) for chaining
    /// large time-series between tools without token roundtrips.
    pub data_store: DataReferenceStore,
    /// Optional indicator library port (HTTP client to the runtime in production).
    library: Option<Arc<dyn IndicatorLibraryPort>>,
    loop_port: Option<Arc<dyn StrategyLoopPort>>,
    run_jobs: Option<Arc<dyn RunJobPort>>,
    dossier_sink: Option<Arc<dyn DossierSinkPort>>,
    decision_audit: Option<Arc<dyn DecisionAuditReader>>,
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
            data_store: DataReferenceStore::new(),
            library: None,
            loop_port: None,
            run_jobs: None,
            dossier_sink: None,
            decision_audit: None,
            library_catalog: OnceCell::new(),
            chat_tools: None,
        }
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
            match name {
                "publish_research_dossier" => {
                    return self.publish_research_dossier(arguments, session).await;
                }
                "get_research_dossier" => {
                    return self.get_research_dossier(arguments, session).await;
                }
                _ => {}
            }
            return self.call_tool(name, arguments).await;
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
            serde_json::to_value(TantraResultEnvelope::ok(
                format!("{name} result"),
                output.payload,
            ))
            .map_err(McpError::Json)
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

    fn dossier_sink(&self) -> Result<&Arc<dyn DossierSinkPort>, McpError> {
        self.dossier_sink.as_ref().ok_or_else(|| {
            McpError::Unavailable(
                "dossier store not configured; wired by the tantra-runtime composition root ; a standalone mcp_stdio_server has none (tantra-agent gap 0026)".into(),
            )
        })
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
        for id in receipt.data_ref_ids() {
            let uri = if id.starts_with("$tantra/ref/") {
                id.clone()
            } else {
                format!("$tantra/ref/{id}")
            };
            // The store is shared across sessions and nothing in production exports refs
            // yet: tantra-agent/docs/gaps/0027-no-session-scoped-data-ref-producer.md.
            if self.data_store.resolve(&uri).is_none() {
                return Err(McpError::UnbackedClaim(format!(
                    "data_ref_id {id} does not resolve in this session"
                )));
            }
            agent_checked.push(format!("data_ref:{id}"));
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
            .publish_dossier(session, dossier.clone())
            .await
            .map_err(map_dossier_err)?;
        agent_checked.append(&mut published.checked);
        published.checked = agent_checked;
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

    /// Call an MCP quantitative tool by name.
    ///
    /// Every result is wrapped in the universal [`TantraResultEnvelope`]
    /// (`tantra/result/v1`) so all tools conform to the same result contract.
    pub async fn call_tool(
        &self,
        name: &str,
        arguments: serde_json::Value,
    ) -> Result<serde_json::Value, McpError> {
        let data = match name {
            "tantra_library_search"
            | "tantra_library_describe"
            | "tantra_indicator_compute"
            | "tantra_signal_study" => return self.call_library_tool(name, arguments).await,
            "strategy_loop_eval"
            | "strategy_loop_sweep"
            | "strategy_hedge_recommend"
            | "chart_scene_annotate"
            | "present_view" => return self.call_loop_tool(name, arguments).await,
            "explain_decision" => return self.explain_decision(arguments).await,
            "publish_research_dossier" => {
                return self.publish_research_dossier(arguments, None).await;
            }
            "get_research_dossier" => return self.get_research_dossier(arguments, None).await,
            "run_backtest" | "get_backtest_run" | "optimize_strategy" | "get_sweep_job" => {
                return self.call_run_job_tool(name, arguments).await;
            }
            "get_indicator_catalog" => match self.library_catalog().await {
                Some(c) => self.indicator_catalog.get_catalog_json_with(c),
                None => self.indicator_catalog.get_catalog_json(),
            },
            "check_spec" => {
                let sm = arguments.get("strategy_manifest").ok_or_else(|| {
                    McpError::InvalidArguments("missing strategy_manifest".to_string())
                })?;
                match self.library_catalog().await {
                    Some(c) => self.spec_validator.validate_with(c, sm)?,
                    None => self.spec_validator.validate(sm)?,
                }
            }
            "evaluate_metrics" => {
                let tl = arguments
                    .get("trade_log")
                    .ok_or_else(|| McpError::InvalidArguments("missing trade_log".to_string()))?;
                let re = arguments.get("risk_engine_state");
                let cfg = arguments.get("config");
                self.metrics_calculator.compute(tl, re, cfg)?
            }
            "tantra_forecast_series" => {
                let envelope = self.forecast.forecast_series(&arguments)?;
                // `forecast_series` already returns a full envelope; serialize directly.
                return serde_json::to_value(envelope).map_err(McpError::Json);
            }
            "tantra_monte_carlo" => return self.analytics.monte_carlo(&arguments),
            "tantra_cointegration" => return self.analytics.cointegration(&arguments),
            "tantra_walk_forward" => return self.analytics.walk_forward(&arguments),
            "tantra_factor_attribution" => return self.analytics.factor_attribution(&arguments),
            "tantra_portfolio_optimize" => return self.allocation.optimize(&arguments),
            "tantra_multi_period_optimize" => {
                return self.allocation.multi_period_optimize(&arguments);
            }
            "tantra_detect_regimes" => return self.regime.detect_regimes(&arguments),
            "tantra_change_point" => return self.regime.change_point(&arguments),
            "tantra_copula_tail_risk" => return self.regime.copula_tail_risk(&arguments),
            "tantra_permutation_test" => return self.regime.permutation_test(&arguments),
            "tantra_price_derivatives" => return self.derivatives.price_derivatives(&arguments),
            "tantra_garch_volatility" => return self.volatility.garch_volatility(&arguments),
            "tantra_search_tools" => {
                let envelope = self.search_tools(&arguments)?;
                return serde_json::to_value(envelope).map_err(McpError::Json);
            }
            "tantra_describe_tool" => {
                let envelope = self.describe_tool(&arguments)?;
                return serde_json::to_value(envelope).map_err(McpError::Json);
            }
            "tantra_read_result" => {
                let envelope = self.read_result(&arguments)?;
                return serde_json::to_value(envelope).map_err(McpError::Json);
            }
            _ => return Err(McpError::MethodNotFound(format!("unknown tool: {name}"))),
        };

        // Wrap raw data payloads in the universal result envelope.
        let summary = match name {
            "get_indicator_catalog" => "Indicator catalog".to_string(),
            "check_spec" => "Strategy specification validation".to_string(),
            "evaluate_metrics" => "Performance metrics computed".to_string(),
            _ => name.to_string(),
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

    /// Read a previously exported data reference by its `$tantra/ref/<uuid>`
    /// URI, with optional offset/limit pagination for array payloads.
    pub fn read_result(
        &self,
        arguments: &serde_json::Value,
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
            .resolve(ref_id)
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
