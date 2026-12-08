//! Async ports for typed trade planning (`trade_plan`, `strategy_suggest`) and
//! chart-pattern detection (`chart_patterns`) (`tantra-agent` Plan 0014).
//!
//! All wire contracts reuse `tantra_research::{TradePlan, TradePlanSpec}` and
//! `tantra_core::chart_pattern::ChartPattern` (zero floats, closed `deny_unknown_fields`
//! overrides). Default implementations fail honestly with [`ResearchPortError::Unavailable`]
//! referencing `tantra-runtime/docs/plans/0006-trade-manager-backtest-and-synthetic-brackets.md`.

use rust_decimal::Decimal;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tantra_core::chart_pattern::ChartPattern;
use tantra_research::{
    EntryRule, SizingSpec, StopRule, TargetLadder, TradePlan, TradePlanSpec, TrailSpec,
};

use crate::screener_ports::ResearchPortError;

/// Metadata describing a canonical trade plan preset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TradePlanPresetInfo {
    /// Canonical preset identifier (e.g. `"ee_plus"`, `"qullamaggie"`, `"atr_swing"`).
    pub id: String,
    /// Human-readable preset title.
    pub name: String,
    /// Concise strategy and exit discipline description.
    pub description: String,
    /// Default SSOT trade plan specification.
    pub default_spec: TradePlanSpec,
}

/// Strict closed override fields that an LLM or caller may propose for a trade plan.
///
/// Deserializes with `#[serde(deny_unknown_fields)]` and string-encoded `Decimal`s
/// so malformed or float fields fail closed before reaching [`TradePlanPort::plan`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TradePlanOverrides {
    /// Override entry rule.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry: Option<EntryRule>,
    /// Override initial stop rule.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop: Option<StopRule>,
    /// Override trailing-stop specification.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trail: Option<TrailSpec>,
    /// Override scale-out target ladder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub targets: Option<TargetLadder>,
    /// Override position sizing specification.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sizing: Option<SizingSpec>,
    /// Override minimum reward/risk threshold.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "tantra_core::decimal_wire::option"
    )]
    #[schemars(with = "Option<String>")]
    pub min_reward_risk: Option<Decimal>,
}

/// Closed input payload for requesting a typed [`TradePlan`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TradePlanRequest {
    /// Trading symbol / instrument identifier (e.g. `"NSE:RELIANCE-EQ"`).
    pub symbol: String,
    /// Preset / strategy identifier (e.g. `"ee_plus"`, `"qullamaggie"`, `"atr_swing"`).
    pub preset: String,
    /// Optional deployed capital in account currency (Decimal string).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "tantra_core::decimal_wire::option"
    )]
    #[schemars(with = "Option<String>")]
    pub capital: Option<Decimal>,
    /// Optional risk budget per trade as percentage of capital (Decimal string).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "tantra_core::decimal_wire::option"
    )]
    #[schemars(with = "Option<String>")]
    pub risk_pct: Option<Decimal>,
    /// Whether to anchor on the latest detected chart pattern when available.
    #[serde(default)]
    pub use_pattern: bool,
    /// Strict closed specification overrides.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overrides: Option<TradePlanOverrides>,
}

/// Closed input payload for scanning chart patterns (`chart_patterns`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PatternScanRequest {
    /// Trading symbol / instrument identifier.
    pub symbol: String,
    /// Bar timeframe (e.g. `"1d"`, `"15m"`, `"1h"`).
    pub timeframe: String,
    /// Optional bar lookback window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lookback_bars: Option<usize>,
    /// Whether to include forming/armed patterns alongside confirmed breakouts.
    #[serde(default)]
    pub include_forming: bool,
}

/// Async port for constructing risk-sized, tick-snapped [`TradePlan`]s.
#[async_trait::async_trait]
pub trait TradePlanPort: Send + Sync + 'static {
    /// Build a [`TradePlan`] from live market inputs and risk budget rules.
    async fn plan(&self, request: TradePlanRequest) -> Result<TradePlan, ResearchPortError>;

    /// List canonical trade-plan presets exposed by `tantra-core` / `tantra-research`.
    async fn presets(&self) -> Result<Vec<TradePlanPresetInfo>, ResearchPortError>;
}

/// Async port for scanning structural chart patterns (`ChartPattern`).
#[async_trait::async_trait]
pub trait PatternPort: Send + Sync + 'static {
    /// Scan bars for chart patterns matching `request`.
    async fn scan(
        &self,
        request: PatternScanRequest,
    ) -> Result<Vec<ChartPattern>, ResearchPortError>;
}

const RUNTIME_PLAN_0006_GAP: &str =
    "tantra-runtime/docs/plans/0006-trade-manager-backtest-and-synthetic-brackets.md";

/// Default fail-honest implementation returning [`ResearchPortError::Unavailable`]
/// until `tantra-runtime` wires the concrete trade planner and pattern detector.
#[derive(Debug, Default, Clone, Copy)]
pub struct UnavailableTradePlanPort;

#[async_trait::async_trait]
impl TradePlanPort for UnavailableTradePlanPort {
    async fn plan(&self, _request: TradePlanRequest) -> Result<TradePlan, ResearchPortError> {
        Err(ResearchPortError::unavailable(
            "trade_plan",
            RUNTIME_PLAN_0006_GAP,
        ))
    }

    async fn presets(&self) -> Result<Vec<TradePlanPresetInfo>, ResearchPortError> {
        Err(ResearchPortError::unavailable(
            "trade_plan_presets",
            RUNTIME_PLAN_0006_GAP,
        ))
    }
}

#[async_trait::async_trait]
impl PatternPort for UnavailableTradePlanPort {
    async fn scan(
        &self,
        _request: PatternScanRequest,
    ) -> Result<Vec<ChartPattern>, ResearchPortError> {
        Err(ResearchPortError::unavailable(
            "chart_patterns",
            RUNTIME_PLAN_0006_GAP,
        ))
    }
}
