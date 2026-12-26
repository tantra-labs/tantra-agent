//! Bridge exposing MCP quant tools to the in-process chat/ACP host as [`ChatTool`]s.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;
use tantra_agent_chat::permission::{ConfirmOverride, ToolRisk, ToolTraits};
use tantra_agent_chat::{ChatTool, ToolContext, ToolRegistry};
use tantra_agent_core::{ToolError, ToolOutput, ToolSpec};

use crate::error::McpError;
use crate::server::McpServer;
use crate::tools::list_tool_definitions;

/// Map a chat tool name to its catalog category.
pub fn chat_tool_category(name: &str) -> &'static str {
    match name {
        "options_chain"
        | "oi_buildup"
        | "oi_walls"
        | "block_deals"
        | "delivery_analysis"
        | "institutional_flows"
        | "corporate_actions"
        | "level_map"
        | "macro_series" => "market",
        "ledger_statement" | "tax_report" => "portfolio",
        "fundamental_ratios" | "financial_statements" | "fund_search" | "fund_holdings" => {
            "fundamentals"
        }
        "news_search"
        | "filings_search"
        | "historical_outlier_news"
        | "experimental_study_summary" => "research",
        "economic_calendar" => "calendar",
        "screener_scan" | "regime_check" | "risk_inspect" => "screener",
        "research_calc" => "calc",
        "propose_trade" | "trade_plan" | "trade_plan_presets" => "trade",
        "chart_patterns" => "market",
        n if n.starts_with("market_") => "market",
        n if n.ends_with("_view") => "portfolio",
        n if n.starts_with("ipo_") => "calendar",
        n if n.starts_with("strategy_") => "strategy",
        n if n.starts_with("price_alert") => "alerts",
        n if n.starts_with("alert_") => "alerts",
        n if n.starts_with("screen_")
            || matches!(
                n,
                "metric_search" | "universe_resolve" | "classification_lookup" | "qvm_score"
            ) =>
        {
            "screener"
        }
        n if n.starts_with("watchlist_") => "alerts",
        _ => "chat",
    }
}

fn quant_tool_risk(name: &str) -> ToolRisk {
    match name {
        "run_backtest" | "optimize_strategy" | "strategy_loop_eval" | "strategy_loop_sweep" => {
            ToolRisk::Execute
        }
        "present_view"
        | "chart_scene_annotate"
        | "publish_research_dossier"
        | "alert_preset_subscribe"
        | "alert_rule_create"
        | "alert_rule_update"
        | "alert_rule_snooze"
        | "alert_rule_delete"
        | "alert_digest_prefs"
        | "watchlist_create"
        | "watchlist_add"
        | "watchlist_remove" => ToolRisk::LocalWrite,
        _ => ToolRisk::ReadOnly,
    }
}

fn is_untrusted_quant_tool(name: &str, risk: ToolRisk) -> bool {
    if matches!(risk, ToolRisk::Execute | ToolRisk::External) {
        return true;
    }
    if matches!(risk, ToolRisk::LocalWrite) {
        return false;
    }
    // Fail closed: any content/external/unrecognized tool defaults to untrusted;
    // only deterministic internal Rust math, catalog metadata, and verified internal
    // query helpers are exempt from tainting the turn.
    !matches!(
        name,
        "get_indicator_catalog"
            | "check_spec"
            | "evaluate_metrics"
            | "tantra_search_tools"
            | "tantra_describe_tool"
            | "tantra_forecast_series"
            | "tantra_monte_carlo"
            | "tantra_cointegration"
            | "tantra_walk_forward"
            | "tantra_factor_attribution"
            | "tantra_portfolio_optimize"
            | "tantra_multi_period_optimize"
            | "tantra_detect_regimes"
            | "tantra_change_point"
            | "tantra_copula_tail_risk"
            | "tantra_permutation_test"
            | "tantra_price_derivatives"
            | "tantra_garch_volatility"
            | "get_research_dossier"
            | "report_research_step"
            | "explain_decision"
            | "get_backtest_run"
            | "get_sweep_job"
            | "trade_plan"
            | "trade_plan_presets"
            | "chart_patterns"
            | "strategy_hedge_recommend"
    )
}

/// An MCP quant tool presented as a chat tool.
pub struct QuantChatTool {
    server: Arc<McpServer>,
    spec: ToolSpec,
    risk: ToolRisk,
}

#[async_trait]
impl ChatTool for QuantChatTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn traits(&self) -> ToolTraits {
        let mut traits = ToolTraits::new(self.risk);
        if is_untrusted_quant_tool(&self.spec.name, self.risk) {
            traits = traits.untrusted_output();
        }
        if self.spec.name == "alert_rule_delete" {
            traits = traits.confirm(ConfirmOverride::Always);
        }
        traits
    }

    async fn execute(&self, input: Value, ctx: ToolContext) -> Result<ToolOutput, ToolError> {
        let name = self.spec.name.clone();
        match self
            .server
            .call_tool_in_session(&name, input, ctx.session_id)
            .await
        {
            Ok(v) => Ok(ToolOutput::ok(name, v)),
            Err(McpError::InvalidArguments(message)) => Err(ToolError::InvalidArguments {
                tool: name,
                message,
            }),
            Err(McpError::MethodNotFound(_)) => Err(ToolError::UnknownTool(name)),
            Err(McpError::Unauthorized(message)) => Err(ToolError::PermissionDenied(name, message)),
            Err(e) => Err(ToolError::Execution(name, e.to_string())),
        }
    }
}

/// Register one [`QuantChatTool`] per MCP definition, skipping names already in
/// `registry` (existing chat tools win). Returns the number registered.
///
/// Composition order: build chat registry -> `snapshot()` ->
/// `McpServer::with_chat_tools(snapshot)` -> `Arc` ->
/// `register_quant_chat_tools(&mut registry, server)` -> host uses
/// `registry.snapshot()`.
pub fn register_quant_chat_tools(registry: &mut ToolRegistry, server: Arc<McpServer>) -> usize {
    let existing: std::collections::HashSet<String> =
        registry.specs().into_iter().map(|s| s.name).collect();
    let mut count = 0;
    for def in list_tool_definitions() {
        let Some(name) = def.get("name").and_then(Value::as_str) else {
            continue;
        };
        if existing.contains(name) {
            continue;
        }
        let description = def
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let schema = def.get("inputSchema").cloned().unwrap_or(Value::Null);
        registry.register(Arc::new(QuantChatTool {
            server: Arc::clone(&server),
            spec: ToolSpec::new(name, description, schema),
            risk: quant_tool_risk(name),
        }));
        count += 1;
    }
    count
}
