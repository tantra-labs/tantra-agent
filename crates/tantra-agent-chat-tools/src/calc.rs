//! Deterministic quantitative financial calculation tool (`research_calc`) (§4.3, §6.5).

use std::sync::Arc;

use async_trait::async_trait;
use rust_decimal::Decimal;
use rust_decimal::MathematicalOps;
use rust_decimal::prelude::ToPrimitive;
use rust_decimal_macros::dec;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tantra_agent_chat::permission::{ToolRisk, ToolTraits};
use tantra_agent_chat::tool::{ChatTool, PlanContext, ToolContext, ToolPlan};
use tantra_agent_core::{ToolError, ToolOutput, ToolSpec};
use tantra_core::ports::{FeeEstimateRequest, FeeProduct, FeeSchedulePort};
use tantra_core::sizing::{
    PositionSizingRequest, RiskBudget, SizingMethod, calculate_position_size,
};
use tantra_core::{
    Exchange, InstrumentId, InstrumentKind, Money, OrderSide, PositionSide, Price, Quantity,
};

/// Supported calculation operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CalcOperation {
    /// Compound Annual Growth Rate.
    Cagr,
    /// Risk-based position sizing and share quantity.
    PositionSizing,
    /// Indian statutory market charges breakdown.
    StatutoryCosts,
    /// Holding period returns and metrics.
    ReturnMetrics,
}

/// Market segment for statutory cost calculation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MarketSegment {
    /// Equity delivery (CNC).
    Delivery,
    /// Equity intraday (MIS).
    Intraday,
    /// Equity futures.
    Futures,
    /// Equity options.
    Options,
}

/// Order trade side.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TradeSide {
    /// Buy side.
    Buy,
    /// Sell side.
    Sell,
}

/// Inputs for CAGR calculation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CagrArgs {
    /// Starting capital or investment amount.
    pub start_value: Decimal,
    /// Ending or current portfolio value.
    pub end_value: Decimal,
    /// Time period in years.
    pub years: Decimal,
}

/// Inputs for risk-based position sizing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PositionSizingArgs {
    /// Total trading account capital.
    pub capital: Decimal,
    /// Percentage of account capital willing to risk on trade (e.g. 1.0 for 1%).
    pub risk_percent: Decimal,
    /// Intended entry price per share.
    pub entry_price: Decimal,
    /// Stop loss exit price per share.
    pub stop_loss: Decimal,
    /// Minimum lot size (default 1).
    pub lot_size: Option<u64>,
    /// Optional symbol label (default `UNSPECIFIED`, NSE).
    #[serde(default)]
    pub symbol: Option<String>,
}

/// Inputs for statutory transaction costs in Indian equities.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StatutoryCostsArgs {
    /// Market segment (delivery, intraday, futures, options).
    pub segment: MarketSegment,
    /// Trade side (buy or sell).
    pub side: TradeSide,
    /// Total trade notional value in INR.
    pub notional: Decimal,
    /// Optional symbol label (default `UNSPECIFIED`).
    #[serde(default)]
    pub symbol: Option<String>,
}

/// Inputs for basic return metrics.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReturnMetricsArgs {
    /// Cost basis / invested amount.
    pub cost_basis: Decimal,
    /// Current market value.
    pub current_value: Decimal,
    /// Cumulative dividends or cash flows.
    pub cash_flow: Option<Decimal>,
    /// Days held.
    pub days_held: Option<u64>,
}

/// Input parameters for `research_calc`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ResearchCalcInput {
    /// Operation to perform.
    pub operation: CalcOperation,
    /// Arguments for CAGR.
    pub cagr: Option<CagrArgs>,
    /// Arguments for position sizing.
    pub position_sizing: Option<PositionSizingArgs>,
    /// Arguments for statutory transaction costs.
    pub statutory_costs: Option<StatutoryCostsArgs>,
    /// Arguments for return metrics.
    pub return_metrics: Option<ReturnMetricsArgs>,
}

/// Pure quantitative research calculator tool (`research_calc`) (§6.5).
pub struct ResearchCalcTool {
    spec: ToolSpec,
    fee_schedule: Option<Arc<dyn FeeSchedulePort>>,
}

fn invalid(message: impl Into<String>) -> ToolError {
    ToolError::InvalidArguments {
        tool: "research_calc".to_string(),
        message: message.into(),
    }
}

fn exec_err(message: impl Into<String>) -> ToolError {
    ToolError::Execution("research_calc".to_string(), message.into())
}

/// `ratio^(1/years) - 1` in percent, exact decimal arithmetic.
fn annualized_percent(ratio: Decimal, years: Decimal) -> Result<Decimal, ToolError> {
    let exp = Decimal::ONE
        .checked_div(years)
        .ok_or_else(|| exec_err("overflow in exponent computation"))?;
    let grown = ratio
        .checked_powd(exp)
        .ok_or_else(|| exec_err("overflow in growth computation"))?;
    Ok(((grown - Decimal::ONE) * dec!(100)).round_dp(4))
}

impl ResearchCalcTool {
    /// Construct a new calculator tool without a fee schedule (statutory costs fail closed).
    pub fn new() -> Self {
        let schema = schemars::schema_for!(ResearchCalcInput);
        let spec = ToolSpec::new(
            "research_calc",
            "Deterministic financial calculations using exact Decimal arithmetic: CAGR, risk-based position sizing (risk_percent is a percentage, 1.0 = 1%), statutory costs from the injected fee schedule, and return metrics.",
            serde_json::to_value(schema).unwrap_or_default(),
        );
        Self {
            spec,
            fee_schedule: None,
        }
    }

    /// Construct a calculator backed by an injected fee schedule.
    pub fn with_fee_schedule(fees: Arc<dyn FeeSchedulePort>) -> Self {
        let mut tool = Self::new();
        tool.fee_schedule = Some(fees);
        tool
    }
}

impl Default for ResearchCalcTool {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl ChatTool for ResearchCalcTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn traits(&self) -> ToolTraits {
        ToolTraits::new(ToolRisk::ReadOnly)
    }

    fn plan(&self, _input: &Value, _ctx: &PlanContext<'_>) -> Result<ToolPlan, ToolError> {
        Ok(ToolPlan::new("Execute financial calculations"))
    }

    async fn execute(&self, input: Value, _ctx: ToolContext) -> Result<ToolOutput, ToolError> {
        let args: ResearchCalcInput = serde_json::from_value(input)
            .map_err(|e| invalid(format!("schema validation failure: {e}")))?;

        match args.operation {
            CalcOperation::Cagr => {
                let c = args
                    .cagr
                    .ok_or_else(|| invalid("missing required `cagr` parameters"))?;
                if c.start_value <= Decimal::ZERO {
                    return Err(invalid("`start_value` must be greater than zero"));
                }
                if c.end_value <= Decimal::ZERO {
                    return Err(invalid("`end_value` must be greater than zero"));
                }
                if c.years <= Decimal::ZERO {
                    return Err(invalid("`years` must be greater than zero"));
                }
                let ratio = c
                    .end_value
                    .checked_div(c.start_value)
                    .ok_or_else(|| exec_err("overflow in ratio computation"))?;
                let cagr_pct = annualized_percent(ratio, c.years)?;
                let total_return = ((c.end_value - c.start_value) / c.start_value) * dec!(100);

                Ok(ToolOutput::ok(
                    "research_calc",
                    serde_json::json!({
                        "operation": "cagr",
                        "start_value": c.start_value,
                        "end_value": c.end_value,
                        "years": c.years,
                        "cagr_percent": cagr_pct,
                        "total_return_percent": total_return.round_dp(4),
                        "absolute_gain": c.end_value - c.start_value
                    }),
                ))
            }

            CalcOperation::PositionSizing => {
                let ps = args
                    .position_sizing
                    .ok_or_else(|| invalid("missing required `position_sizing` parameters"))?;
                if ps.capital <= Decimal::ZERO {
                    return Err(invalid("`capital` must be positive"));
                }
                if ps.risk_percent <= Decimal::ZERO || ps.risk_percent > dec!(100) {
                    return Err(invalid(
                        "`risk_percent` is a percentage and must be in (0, 100]",
                    ));
                }
                if ps.entry_price <= Decimal::ZERO || ps.stop_loss <= Decimal::ZERO {
                    return Err(invalid("`entry_price` and `stop_loss` must be positive"));
                }
                if ps.entry_price == ps.stop_loss {
                    return Err(invalid("`entry_price` cannot equal `stop_loss`"));
                }
                let lot = ps.lot_size.unwrap_or(1);
                if lot == 0 {
                    return Err(invalid("`lot_size` must be at least 1"));
                }
                let per_share_risk = (ps.entry_price - ps.stop_loss).abs();
                let side = if ps.stop_loss < ps.entry_price {
                    PositionSide::Long
                } else {
                    PositionSide::Short
                };
                let fraction = ps.risk_percent / dec!(100);

                let instrument = InstrumentId::try_new(
                    Exchange::Nse,
                    ps.symbol.as_deref().unwrap_or("UNSPECIFIED"),
                )
                .map_err(|e| invalid(e.to_string()))?;
                let entry = Price::try_new(ps.entry_price).map_err(|e| invalid(e.to_string()))?;
                let stop = Price::try_new(ps.stop_loss).map_err(|e| invalid(e.to_string()))?;
                let equity = Money::inr(ps.capital);
                let mut budget = RiskBudget::new(equity, fraction, Quantity::from_u64(lot));
                budget.max_position_notional = Some(Money::inr(ps.capital));
                let mut request = PositionSizingRequest::new(
                    instrument,
                    side,
                    entry,
                    equity,
                    budget,
                    SizingMethod::FixedFractional { risk_pct: fraction },
                );
                request.stop_loss = Some(stop);
                let result =
                    calculate_position_size(&request).map_err(|e| exec_err(e.to_string()))?;

                let quantity = result
                    .quantity
                    .value()
                    .to_u64()
                    .ok_or_else(|| exec_err("sized quantity is not a whole share count"))?;
                let risk_capital = ps.capital * fraction;
                let actual_risk = result.risk_at_stake.amount();
                let actual_risk_pct = (actual_risk / ps.capital) * dec!(100);

                Ok(ToolOutput::ok(
                    "research_calc",
                    serde_json::json!({
                        "operation": "position_sizing",
                        "capital": ps.capital,
                        "risk_capital": risk_capital.round_dp(2),
                        "entry_price": ps.entry_price,
                        "stop_loss": ps.stop_loss,
                        "per_share_risk": per_share_risk,
                        "quantity": quantity,
                        "position_value": result.allocated_notional.amount().round_dp(2),
                        "actual_risk_amount": actual_risk.round_dp(2),
                        "actual_risk_percent": actual_risk_pct.round_dp(4),
                        "capped_by_limit": result.capped_by_limit,
                        "reason": result.reason,
                    }),
                ))
            }

            CalcOperation::StatutoryCosts => {
                let sc = args
                    .statutory_costs
                    .ok_or_else(|| invalid("missing required `statutory_costs` parameters"))?;
                if sc.notional <= Decimal::ZERO {
                    return Err(invalid("`notional` must be positive"));
                }
                // fee schedule injected by the tantra-runtime composition root; hosts without it
                // (standalone tools) fail closed (tantra-agent gap 0026)
                let fees = self.fee_schedule.as_ref().ok_or_else(|| {
                    exec_err(
                        tantra_core::ports::PortError::Unavailable {
                            capability: "fee_schedule",
                            gap_ref: "tantra-agent/docs/gaps/0026",
                        }
                        .to_string(),
                    )
                })?;

                let (kind, product, exchange) = match sc.segment {
                    MarketSegment::Delivery => {
                        (InstrumentKind::Equity, FeeProduct::Delivery, Exchange::Nse)
                    }
                    MarketSegment::Intraday => {
                        (InstrumentKind::Equity, FeeProduct::Intraday, Exchange::Nse)
                    }
                    MarketSegment::Futures => (
                        InstrumentKind::Future,
                        FeeProduct::Carryforward,
                        Exchange::Nfo,
                    ),
                    MarketSegment::Options => (
                        InstrumentKind::Option,
                        FeeProduct::Carryforward,
                        Exchange::Nfo,
                    ),
                };
                let instrument =
                    InstrumentId::try_new(exchange, sc.symbol.as_deref().unwrap_or("UNSPECIFIED"))
                        .map_err(|e| invalid(e.to_string()))?;
                let request = FeeEstimateRequest {
                    instrument,
                    instrument_kind: kind,
                    side: match sc.side {
                        TradeSide::Buy => OrderSide::Buy,
                        TradeSide::Sell => OrderSide::Sell,
                    },
                    // One notional-priced leg: the schedule's turnover is price × quantity.
                    price: Price::try_new(sc.notional).map_err(|e| invalid(e.to_string()))?,
                    quantity: Quantity::from_u64(1),
                    product,
                    commodity_class: None,
                };
                let b = fees
                    .estimate_order_fees(&request)
                    .map_err(|e| exec_err(e.to_string()))?;

                let total = b.brokerage.amount()
                    + b.stt.amount()
                    + b.exchange_charges.amount()
                    + b.gst.amount()
                    + b.stamp_duty.amount()
                    + b.sebi_charges.amount();
                let cost_bps = (total / sc.notional) * dec!(10000);

                Ok(ToolOutput::ok(
                    "research_calc",
                    serde_json::json!({
                        "operation": "statutory_costs",
                        "segment": sc.segment,
                        "side": sc.side,
                        "notional": sc.notional,
                        "fee_schedule_id": fees.schedule_id(),
                        "charges": {
                            "stt": b.stt.amount().round_dp(2),
                            "stamp_duty": b.stamp_duty.amount().round_dp(2),
                            "exchange_charges": b.exchange_charges.amount().round_dp(2),
                            "sebi_turnover": b.sebi_charges.amount().round_dp(2),
                            "brokerage": b.brokerage.amount().round_dp(2),
                            "gst": b.gst.amount().round_dp(2),
                        },
                        "total_cost": total.round_dp(2),
                        "cost_basis_points": cost_bps.round_dp(2),
                    }),
                ))
            }

            CalcOperation::ReturnMetrics => {
                let rm = args
                    .return_metrics
                    .ok_or_else(|| invalid("missing required `return_metrics` parameters"))?;
                if rm.cost_basis <= Decimal::ZERO {
                    return Err(invalid("`cost_basis` must be positive"));
                }

                let cash_flow = rm.cash_flow.unwrap_or(Decimal::ZERO);
                let capital_gain = rm.current_value - rm.cost_basis;
                let total_profit = capital_gain + cash_flow;
                let total_return_pct = (total_profit / rm.cost_basis) * dec!(100.0);

                let annualized_pct = match rm.days_held {
                    Some(days) if days > 0 => {
                        let years = Decimal::from(days) / dec!(365.25);
                        let ratio = (rm.current_value + cash_flow) / rm.cost_basis;
                        if ratio > Decimal::ZERO {
                            Some(annualized_percent(ratio, years)?)
                        } else {
                            None
                        }
                    }
                    _ => None,
                };

                Ok(ToolOutput::ok(
                    "research_calc",
                    serde_json::json!({
                        "operation": "return_metrics",
                        "cost_basis": rm.cost_basis,
                        "current_value": rm.current_value,
                        "cash_flow": cash_flow,
                        "capital_gain": capital_gain,
                        "total_profit": total_profit,
                        "return_percent": total_return_pct.round_dp(4),
                        "annualized_return_percent": annualized_pct,
                        "days_held": rm.days_held,
                    }),
                ))
            }
        }
    }
}
