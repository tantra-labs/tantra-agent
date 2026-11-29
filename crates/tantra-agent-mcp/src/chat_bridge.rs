//! Bridge exposing MCP quant tools to the in-process chat/ACP host as [`ChatTool`]s.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;
use tantra_agent_chat::permission::{ToolRisk, ToolTraits};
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
        "propose_trade" => "trade",
        n if n.starts_with("market_") => "market",
        n if n.ends_with("_view") => "portfolio",
        n if n.starts_with("ipo_") => "calendar",
        n if n.starts_with("strategy_") => "strategy",
        n if n.starts_with("price_alert") => "alerts",
        _ => "chat",
    }
}

fn quant_tool_risk(name: &str) -> ToolRisk {
    match name {
        "run_backtest" | "optimize_strategy" | "strategy_loop_sweep" => ToolRisk::Execute,
        "present_view" | "chart_scene_annotate" | "publish_research_dossier" => {
            ToolRisk::LocalWrite
        }
        _ => ToolRisk::ReadOnly,
    }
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
        ToolTraits {
            risk: self.risk,
            ..ToolTraits::default()
        }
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
