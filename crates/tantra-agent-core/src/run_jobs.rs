//! Typed, bounded boundary to the runtime's `/api/v2/backtests` and `/api/v2/sweeps` jobs.
//!
//! Everything returned through [`RunJobPort`] is untrusted runtime data and is passed through
//! without added claims. The agent mirrors only the runtime wire shape; it never simulates or
//! fabricates job state. Errors reuse [`StrategyLoopPortError`].

use std::str::FromStr;

use rust_decimal::Decimal;
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};

use crate::strategy_loop::StrategyLoopPortError;

/// Maximum sweep trials accepted by the agent boundary.
pub const MAX_SWEEP_TRIALS: u64 = 512;
/// Maximum number of swept parameters.
pub const MAX_SWEEP_PARAMS: usize = 16;
/// Maximum length of a run / job id.
pub const MAX_RUN_ID_LEN: usize = 128;
/// Maximum length of any free-text request field (strategy, universe, dates, specs).
pub const MAX_TEXT_FIELD_LEN: usize = 256;

fn de_decimal_str_opt<'de, D>(d: D) -> Result<Option<Decimal>, D::Error>
where
    D: Deserializer<'de>,
{
    let s: Option<String> = Option::deserialize(d)?;
    s.map(|t| Decimal::from_str(t.trim()).map_err(serde::de::Error::custom))
        .transpose()
}

fn ser_decimal_str_opt<S>(v: &Option<Decimal>, s: S) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    match v {
        Some(d) => s.serialize_str(&d.to_string()),
        None => s.serialize_none(),
    }
}

fn invalid(msg: impl Into<String>) -> StrategyLoopPortError {
    StrategyLoopPortError::invalid_request(msg)
}

fn non_empty(name: &str, v: &str) -> Result<(), StrategyLoopPortError> {
    if v.trim().is_empty() {
        return Err(invalid(format!("{name} must not be empty")));
    }
    bounded(name, Some(v))
}

fn bounded(name: &str, v: Option<&str>) -> Result<(), StrategyLoopPortError> {
    match v {
        Some(t) if t.len() > MAX_TEXT_FIELD_LEN => Err(invalid(format!(
            "{name} must be at most {MAX_TEXT_FIELD_LEN} bytes"
        ))),
        _ => Ok(()),
    }
}

/// Request to start a backtest job in the runtime (`POST /api/v2/backtests`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BacktestJobRequest {
    pub strategy: String,
    pub universe: String,
    pub start: String,
    pub end: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bar_spec: Option<String>,
    #[serde(
        default,
        deserialize_with = "de_decimal_str_opt",
        serialize_with = "ser_decimal_str_opt",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "Option<String>")]
    pub initial_capital: Option<Decimal>,
    pub seed: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fill_model: Option<String>,
    #[serde(
        default,
        deserialize_with = "de_decimal_str_opt",
        serialize_with = "ser_decimal_str_opt",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "Option<String>")]
    pub commission_per_fill: Option<Decimal>,
    #[serde(
        default,
        deserialize_with = "de_decimal_str_opt",
        serialize_with = "ser_decimal_str_opt",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "Option<String>")]
    pub slippage_bps: Option<Decimal>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_ref: Option<String>,
}

impl BacktestJobRequest {
    /// Validate bounds before the request leaves the agent.
    pub fn validate(&self) -> Result<(), StrategyLoopPortError> {
        non_empty("strategy", &self.strategy)?;
        non_empty("universe", &self.universe)?;
        non_empty("start", &self.start)?;
        non_empty("end", &self.end)?;
        bounded("bar_spec", self.bar_spec.as_deref())?;
        bounded("fill_model", self.fill_model.as_deref())?;
        bounded("data_ref", self.data_ref.as_deref())?;
        if self.seed == 0 {
            return Err(invalid("seed must be non-zero"));
        }
        if matches!(self.initial_capital, Some(c) if c <= Decimal::ZERO) {
            return Err(invalid("initial_capital must be positive"));
        }
        if matches!(self.commission_per_fill, Some(c) if c < Decimal::ZERO) {
            return Err(invalid("commission_per_fill must be non-negative"));
        }
        if matches!(self.slippage_bps, Some(c) if c < Decimal::ZERO) {
            return Err(invalid("slippage_bps must be non-negative"));
        }
        Ok(())
    }
}

/// Request to start a parameter sweep job in the runtime (`POST /api/v2/sweeps`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SweepJobRequest {
    pub strategy: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub universe: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bar_spec: Option<String>,
    #[serde(
        default,
        deserialize_with = "de_decimal_str_opt",
        serialize_with = "ser_decimal_str_opt",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "Option<String>")]
    pub initial_capital: Option<Decimal>,
    /// Parameter name to `[low, high, step]`.
    pub params: Map<String, Value>,
    pub trials: u64,
    pub seed: u64,
}

impl SweepJobRequest {
    /// Validate bounds before the request leaves the agent.
    pub fn validate(&self) -> Result<(), StrategyLoopPortError> {
        non_empty("strategy", &self.strategy)?;
        if self.params.is_empty() {
            return Err(invalid("params must not be empty"));
        }
        if self.params.len() > MAX_SWEEP_PARAMS {
            return Err(invalid(format!(
                "params must have at most {MAX_SWEEP_PARAMS} entries"
            )));
        }
        bounded("universe", self.universe.as_deref())?;
        bounded("start", self.start.as_deref())?;
        bounded("end", self.end.as_deref())?;
        bounded("bar_spec", self.bar_spec.as_deref())?;
        for (name, range) in &self.params {
            bounded("params key", Some(name))?;
            if !range.as_array().is_some_and(|a| a.len() == 3) {
                return Err(invalid(format!("params.{name} must be [low, high, step]")));
            }
        }
        if self.trials == 0 || self.trials > MAX_SWEEP_TRIALS {
            return Err(invalid(format!(
                "trials must be within 1..={MAX_SWEEP_TRIALS}"
            )));
        }
        if self.seed == 0 {
            return Err(invalid("seed must be non-zero"));
        }
        if matches!(self.initial_capital, Some(c) if c <= Decimal::ZERO) {
            return Err(invalid("initial_capital must be positive"));
        }
        Ok(())
    }
}

/// Validate a run / job id used as a URL path segment.
pub fn validate_run_id(id: &str) -> Result<(), StrategyLoopPortError> {
    if id.is_empty() || id.len() > MAX_RUN_ID_LEN {
        return Err(invalid(format!(
            "id must be 1..={MAX_RUN_ID_LEN} characters"
        )));
    }
    if !id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return Err(invalid("id may only contain [A-Za-z0-9_-]"));
    }
    Ok(())
}

/// Port to the runtime's backtest / sweep jobs. Results are untrusted runtime data.
#[async_trait::async_trait]
pub trait RunJobPort: Send + Sync {
    async fn submit_backtest(
        &self,
        req: BacktestJobRequest,
    ) -> Result<Value, StrategyLoopPortError>;
    async fn backtest_status(&self, run_id: &str) -> Result<Value, StrategyLoopPortError>;
    async fn submit_sweep(&self, req: SweepJobRequest) -> Result<Value, StrategyLoopPortError>;
    async fn sweep_status(&self, job_id: &str) -> Result<Value, StrategyLoopPortError>;
}
