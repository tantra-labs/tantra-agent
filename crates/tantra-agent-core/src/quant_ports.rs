//! Ports for allocation and option-pricing engines.
//!
//! Implemented by the `tantra-runtime` composition root so that `tantra-agent-*`
//! never depends on `tantra-ledger-allocation` or `tantra-market-compute::finance::pricing`
//! (Agent Tier Rules R1/R4, tantra-agent gap 0022). Pure, synchronous, zero I/O,
//! zero floats.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use tantra_core::{InstrumentId, OptionType, Price};

/// Allocation objective selector.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum AllocationObjectiveSpec {
    /// Mean-variance (max Sharpe) with the given risk-free rate.
    MeanVariance {
        /// Risk-free rate used by the Sharpe objective.
        risk_free_rate: Decimal,
    },
    /// Equal risk contribution.
    RiskParity,
    /// Hierarchical risk parity.
    Hrp,
}

/// Per-instrument weight bound.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WeightBound {
    /// Bounded instrument.
    pub instrument: InstrumentId,
    /// Minimum weight.
    pub min: Decimal,
    /// Maximum weight.
    pub max: Decimal,
}

/// Fully specified allocation problem.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AllocationProblem {
    /// Observation timestamp (injected by the caller).
    pub as_of: DateTime<Utc>,
    /// Objective to optimise.
    pub objective: AllocationObjectiveSpec,
    /// Universe, in caller order.
    pub instruments: Vec<InstrumentId>,
    /// Current portfolio weights.
    pub current_weights: BTreeMap<InstrumentId, Decimal>,
    /// Expected returns per instrument.
    pub expected_returns: BTreeMap<InstrumentId, Decimal>,
    /// Covariance matrix keyed by instrument.
    pub covariance: BTreeMap<InstrumentId, BTreeMap<InstrumentId, Decimal>>,
    /// Weight bounds.
    pub weight_bounds: Vec<WeightBound>,
}

/// Multi-period optimisation configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MultiPeriodConfig {
    /// Number of rebalance periods.
    pub periods: usize,
    /// Proportional transaction cost.
    pub transaction_cost: Decimal,
    /// Turnover penalty.
    pub turnover_penalty: Decimal,
    /// Optional per-period L1 turnover cap.
    pub max_turnover_per_period: Option<Decimal>,
}

/// One step of a multi-period plan.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MultiPeriodStep {
    /// Zero-based period index.
    pub period: usize,
    /// Target weights after this step.
    pub target_weights: BTreeMap<InstrumentId, Decimal>,
    /// L1 turnover of this step.
    pub turnover: Decimal,
    /// Friction cost incurred.
    pub transaction_cost_incurred: Decimal,
}

/// Multi-period rebalance plan.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MultiPeriodPlan {
    /// Steps in order.
    pub steps: Vec<MultiPeriodStep>,
    /// Sum of friction costs.
    pub total_transaction_cost: Decimal,
    /// Sum of turnover.
    pub total_turnover: Decimal,
}

/// European option pricing inputs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OptionPricingParams {
    /// Spot price.
    pub spot: Price,
    /// Strike price.
    pub strike: Price,
    /// Time to expiry in years.
    pub time_to_expiry: Decimal,
    /// Risk-free rate.
    pub risk_free_rate: Decimal,
    /// Continuous dividend yield.
    pub dividend_yield: Decimal,
    /// Volatility.
    pub volatility: Decimal,
    /// Call or put.
    pub option_type: OptionType,
}

/// Option price and Greeks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OptionGreeks {
    /// Theoretical price.
    pub price: Decimal,
    /// Delta.
    pub delta: Decimal,
    /// Gamma.
    pub gamma: Decimal,
    /// Theta (per year).
    pub theta: Decimal,
    /// Vega (per 1.00 vol).
    pub vega: Decimal,
    /// Rho (per 1.00 rate).
    pub rho: Decimal,
}

/// Typed errors for quant engine ports.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum QuantPortError {
    /// Caller supplied an invalid argument.
    #[error("invalid argument: {0}")]
    InvalidArgument(String),
    /// Constraints cannot be satisfied.
    #[error("infeasible constraints: {0}")]
    Infeasible(String),
    /// Requested objective/feature is not implemented.
    #[error("not implemented: {0}")]
    NotImplemented(String),
    /// Covariance matrix is singular or not positive-definite.
    #[error("covariance matrix is singular or not positive-definite")]
    SingularCovariance,
    /// Not enough history.
    #[error("insufficient history: needed {needed}, got {got}")]
    InsufficientHistory {
        /// Required observations.
        needed: usize,
        /// Available observations.
        got: usize,
    },
    /// Numerical calculation failure.
    #[error("calculation error: {0}")]
    Calculation(String),
    /// Capability not wired.
    #[error("{capability} unavailable (see {gap_ref})")]
    Unavailable {
        /// Missing capability.
        capability: &'static str,
        /// Gap document reference.
        gap_ref: &'static str,
    },
}

/// Allocation engine port.
pub trait AllocationEnginePort: Send + Sync {
    /// Single-period optimisation; returns target weights.
    fn optimize(
        &self,
        problem: &AllocationProblem,
    ) -> Result<BTreeMap<InstrumentId, Decimal>, QuantPortError>;

    /// Multi-period optimisation under costs and turnover caps.
    fn multi_period_optimize(
        &self,
        problem: &AllocationProblem,
        config: &MultiPeriodConfig,
    ) -> Result<MultiPeriodPlan, QuantPortError>;
}

/// Option pricing port.
pub trait OptionPricingPort: Send + Sync {
    /// Price and Greeks for a European option.
    fn greeks(&self, params: &OptionPricingParams) -> Result<OptionGreeks, QuantPortError>;
}
