//! Safe trade-intent chat tool (plan 0007 Track 5 Phase 12, NoFX approval-queue pattern).

use std::sync::Arc;

use async_trait::async_trait;
use rust_decimal::Decimal;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;
use tantra_agent_chat::permission::{ToolRisk, ToolTraits};
use tantra_agent_chat::tool::{ChatTool, PlanContext, ToolContext, ToolPlan};
use tantra_agent_core::{ToolError, ToolOutput, ToolSpec};
use tantra_core::order::OrderSide;
use tantra_core::{Price, Quantity};

use crate::market::parse_instrument;
use crate::ports::trade_intent::{
    IntentOrderType, IntentOrigin, TradeIntent, TradeIntentSink, TradeMode,
};

/// Input arguments for `propose_trade`.
///
/// The SEBI algo id is deliberately absent: the platform applies the operator's
/// registered id. There is no paper-trading bypass of the human gate.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProposeTradeInput {
    /// Instrument symbol (e.g. "NSE:RELIANCE", "TCS").
    pub instrument: String,
    /// "BUY" | "SELL".
    pub side: OrderSide,
    /// "market" | "limit".
    pub order_type: IntentOrderType,
    /// Quantity as a decimal string (e.g. "100").
    pub quantity: String,
    /// Limit price as a decimal string (required for limit orders, forbidden for market).
    pub limit_price: Option<String>,
    /// "paper" | "live" routing once a human approves.
    pub mode: TradeMode,
    /// Optional rationale. Shown to the approver as model-authored text; max 500 characters.
    pub rationale: Option<String>,
}

/// Chat tool submitting a validated trade intent into the approval queue or the
/// paper-trading sandbox (plan 0007 Track 5 Phase 12).
///
/// `ToolRisk::Trade` — every call prompts the operator; no session grant.
pub struct ProposeTradeTool {
    sink: Arc<dyn TradeIntentSink>,
    spec: ToolSpec,
}

impl ProposeTradeTool {
    /// Create new propose-trade tool.
    pub fn new(sink: Arc<dyn TradeIntentSink>) -> Self {
        let schema = schemars::schema_for!(ProposeTradeInput);
        let spec = ToolSpec::new(
            "propose_trade",
            "Queue a trade intent (paper or live) for human approval. The operator's registered algo id is applied by the platform and the pre-trade risk gate is checked before queueing; a refused intent is not queued. Never places an order autonomously.",
            serde_json::to_value(schema).unwrap_or_default(),
        );
        Self { sink, spec }
    }
}

#[async_trait]
impl ChatTool for ProposeTradeTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn traits(&self) -> ToolTraits {
        ToolTraits::new(ToolRisk::Trade).serial()
    }

    fn plan(&self, input: &Value, _ctx: &PlanContext<'_>) -> Result<ToolPlan, ToolError> {
        let s = |k: &str| {
            input
                .get(k)
                .and_then(Value::as_str)
                .unwrap_or("?")
                .to_string()
        };
        let mode = s("mode").to_uppercase();
        let price = match input.get("limit_price").and_then(Value::as_str) {
            Some(p) => format!("limit {p}"),
            None => "market".to_string(),
        };
        Ok(ToolPlan::new(format!(
            "Queue a {mode} trade intent for human approval: {} {} {} {price}",
            s("side").to_uppercase(),
            s("quantity"),
            s("instrument"),
        ))
        .confirm_each_call())
    }

    async fn execute(&self, input: Value, ctx: ToolContext) -> Result<ToolOutput, ToolError> {
        let bad = |message: String| ToolError::InvalidArguments {
            tool: "propose_trade".to_string(),
            message,
        };
        let args: ProposeTradeInput = serde_json::from_value(input)
            .map_err(|e| bad(format!("schema validation failure: {e}")))?;

        let instrument = parse_instrument(&args.instrument)?;
        let quantity = Quantity::try_new(parse_decimal(&args.quantity).map_err(&bad)?)
            .map_err(|e| bad(e.to_string()))?;
        let limit_price = args
            .limit_price
            .as_deref()
            .map(parse_decimal)
            .transpose()
            .map_err(&bad)?
            .map(Price::try_new)
            .transpose()
            .map_err(|e| bad(e.to_string()))?;

        let intent = TradeIntent::new(
            instrument,
            args.side,
            args.order_type,
            quantity,
            limit_price,
            args.mode,
            args.rationale,
        )
        .map_err(|e| bad(e.to_string()))?;
        let origin = IntentOrigin {
            session_id: ctx.session_id.as_ref().map(|s| s.as_uuid().to_string()),
        };
        let status = self
            .sink
            .propose_trade(&intent, &origin)
            .await
            .map_err(|e| e.into_tool_error("propose_trade"))?;

        Ok(ToolOutput::ok(
            "propose_trade",
            serde_json::json!({
                "intent_id": status.intent_id,
                "state": status.state,
                "message": status.message,
            }),
        ))
    }
}

/// Parses a decimal string (exact, never float).
pub(crate) fn parse_decimal(s: &str) -> Result<Decimal, String> {
    s.trim()
        .parse::<Decimal>()
        .map_err(|_| format!("`{s}` is not a valid decimal"))
}
