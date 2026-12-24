//! Safe trade-intent bridge port (plan 0007 Track 5 Phase 12, NoFX approval-queue pattern).
//!
//! The model never chooses the SEBI algo id and never bypasses the human gate:
//! the intent is a closed domain type and the sink (composition root) injects
//! the operator-registered algo id.

use async_trait::async_trait;
use rust_decimal::Decimal;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tantra_core::decision::Decision;
use tantra_core::order::OrderSide;
use tantra_core::{AlgoId, InstrumentId, Money, Price, Quantity};

use crate::ports::error::PortError;

/// Maximum rationale length (characters) shown to the approver.
pub const MAX_RATIONALE_CHARS: usize = 500;

/// Paper or live routing of an approved intent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TradeMode {
    /// Paper-trading sandbox.
    Paper,
    /// Live market.
    Live,
}

/// Order type of an intent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum IntentOrderType {
    /// Market order (no limit price).
    Market,
    /// Limit order (positive limit price required).
    Limit,
}

/// Validation failure building a [`TradeIntent`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TradeIntentError {
    /// Quantity was zero or negative.
    #[error("quantity must be positive")]
    NonPositiveQuantity,
    /// Limit order without a positive price.
    #[error("limit orders require a positive limit_price")]
    LimitPriceRequired,
    /// Market order carrying a price.
    #[error("market orders must not carry a limit_price")]
    LimitPriceNotAllowed,
    /// Rationale too long.
    #[error("rationale exceeds {max} characters")]
    RationaleTooLong {
        /// Maximum allowed characters.
        max: usize,
    },
    /// Rationale contained control characters.
    #[error("rationale contains control characters")]
    RationaleControlChars,
    /// The closed `Decision` rejected the intent.
    #[error("invalid decision: {0}")]
    InvalidDecision(String),
}

/// A validated, pre-trade intent to place an order.
///
/// Fields are private; construct via [`TradeIntent::new`].
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TradeIntent {
    instrument: InstrumentId,
    side: OrderSide,
    order_type: IntentOrderType,
    quantity: Quantity,
    limit_price: Option<Price>,
    mode: TradeMode,
    rationale: Option<String>,
}

impl TradeIntent {
    /// Validate and build an intent.
    pub fn new(
        instrument: InstrumentId,
        side: OrderSide,
        order_type: IntentOrderType,
        quantity: Quantity,
        limit_price: Option<Price>,
        mode: TradeMode,
        rationale: Option<String>,
    ) -> Result<Self, TradeIntentError> {
        if quantity.value() <= Decimal::ZERO {
            return Err(TradeIntentError::NonPositiveQuantity);
        }
        match (order_type, limit_price) {
            (IntentOrderType::Limit, Some(p)) if p.value() > Decimal::ZERO => {}
            (IntentOrderType::Limit, _) => return Err(TradeIntentError::LimitPriceRequired),
            (IntentOrderType::Market, Some(_)) => {
                return Err(TradeIntentError::LimitPriceNotAllowed);
            }
            (IntentOrderType::Market, None) => {}
        }
        let rationale = match rationale {
            None => None,
            Some(r) => {
                let t = r.trim();
                if t.is_empty() {
                    None
                } else {
                    if t.chars().count() > MAX_RATIONALE_CHARS {
                        return Err(TradeIntentError::RationaleTooLong {
                            max: MAX_RATIONALE_CHARS,
                        });
                    }
                    if t.chars().any(|c| c.is_control() && c != '\n') {
                        return Err(TradeIntentError::RationaleControlChars);
                    }
                    Some(t.to_string())
                }
            }
        };
        Ok(Self {
            instrument,
            side,
            order_type,
            quantity,
            limit_price,
            mode,
            rationale,
        })
    }

    /// Instrument to trade.
    pub fn instrument(&self) -> &InstrumentId {
        &self.instrument
    }
    /// Buy or sell.
    pub fn side(&self) -> OrderSide {
        self.side
    }
    /// Market or limit.
    pub fn order_type(&self) -> IntentOrderType {
        self.order_type
    }
    /// Quantity (positive).
    pub fn quantity(&self) -> Quantity {
        self.quantity
    }
    /// Limit price, present only for limit orders.
    pub fn limit_price(&self) -> Option<Price> {
        self.limit_price
    }
    /// Paper or live.
    pub fn mode(&self) -> TradeMode {
        self.mode
    }
    /// Model-authored rationale (untrusted text).
    pub fn rationale(&self) -> Option<&str> {
        self.rationale.as_deref()
    }

    /// Formulate the closed `Decision` using the operator-registered `algo_id`.
    pub fn to_decision(&self, algo_id: &str) -> Result<Decision, TradeIntentError> {
        let decision = Decision::PlaceOrder {
            instrument: self.instrument.clone(),
            side: self.side,
            qty: self.quantity,
            price_limit: self.limit_price,
            algo_id: AlgoId::parse(algo_id)
                .map_err(|e| TradeIntentError::InvalidDecision(e.to_string()))?,
            rationale: self.rationale.clone(),
        };
        decision
            .validate()
            .map_err(|e| TradeIntentError::InvalidDecision(e.to_string()))?;
        Ok(decision)
    }
}

/// State of a submitted intent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TradeIntentState {
    /// Queued, awaiting human approval.
    PendingApproval,
    /// Refused by the pre-trade risk gate; not queued.
    RiskRejected,
}

/// Outcome of submitting a trade intent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TradeIntentStatus {
    /// Intent identifier when queued.
    pub intent_id: Option<String>,
    /// Resulting state.
    pub state: TradeIntentState,
    /// Human-readable message.
    pub message: String,
}

/// Where an intent came from (audit trail).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IntentOrigin {
    /// Originating chat session id.
    pub session_id: Option<String>,
}

/// Safe trade-intent sink port.
///
/// The sink (composition root) injects the operator-registered algo id, runs the
/// pre-trade risk gate as a dry run before queueing, and holds every intent
/// (paper or live) for human approval. Implementors without a sink must answer
/// `PortError::unavailable` citing `tantra-runtime/docs/gaps/0007` item 17.
#[async_trait]
pub trait TradeIntentSink: Send + Sync + 'static {
    /// Submit a validated trade intent for human approval.
    async fn propose_trade(
        &self,
        intent: &TradeIntent,
        origin: &IntentOrigin,
    ) -> Result<TradeIntentStatus, PortError>;
}

/// Estimated notional of a limit intent, used for display/validation.
pub fn intent_notional(intent: &TradeIntent) -> Option<Money> {
    match (intent.order_type, intent.limit_price) {
        (IntentOrderType::Limit, Some(p)) => Some(Money::inr(p.value() * intent.quantity.value())),
        _ => None,
    }
}
