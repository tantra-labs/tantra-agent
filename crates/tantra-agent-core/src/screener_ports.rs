//! Async ports for screener catalog, universes, alpha-alerts, and watchlists
//! (`tantra-agent` Plan 0013).
//!
//! Defined in `tantra-agent-core` so both `tantra-agent-chat-tools` and
//! `tantra-agent-mcp` share one typed contract without violating Tier Rules R1–R4.
//! Default implementations fail honestly with [`ResearchPortError::Unavailable`]
//! referencing `tantra-runtime/docs/plans/0007-group-screener-alerts.md`.

use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use tantra_core::classification::{IndexId, Industry, MarketCapBucket, Sector};
use tantra_core::types::InstrumentId;
use tantra_research::{
    MetricDefinition, ScreenerFilterGroup, ScreenerScanRequest, ScreenerScanResponse,
};

/// Typed errors for shared research / screener / trade-plan ports.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ResearchPortError {
    /// Upstream runtime port is not wired.
    #[error("{capability} unavailable (see {gap_ref})")]
    Unavailable {
        /// Missing capability identifier.
        capability: &'static str,
        /// Plan or gap document reference.
        gap_ref: &'static str,
    },
    /// Invalid request arguments supplied by caller or model.
    #[error("invalid argument: {0}")]
    InvalidArgument(String),
    /// Target resource does not exist or is not visible to caller.
    #[error("not found: {0}")]
    NotFound(String),
    /// Upstream storage or runtime error.
    #[error("port error: {0}")]
    Internal(String),
}

impl ResearchPortError {
    /// Construct an honest `Unavailable` error citing `gap_ref`.
    pub const fn unavailable(capability: &'static str, gap_ref: &'static str) -> Self {
        Self::Unavailable {
            capability,
            gap_ref,
        }
    }
}

/// A catalog preset entry for screening (`screen_catalog`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ScreenCatalogEntry {
    /// Stable preset identifier.
    pub id: String,
    /// Category slug (e.g. `"momentum"`, `"value"`, `"quality"`, `"technicals"`).
    pub category: String,
    /// Display title.
    pub title: String,
    /// Short description of the screen logic.
    pub description: String,
    /// Canonical filter AST group.
    pub group: ScreenerFilterGroup,
}

/// Point-in-time resolved universe membership (`universe_resolve`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UniverseResolveResult {
    /// Universe identifier (e.g. `"NIFTY50"`, `"NIFTY500"`).
    pub name: String,
    /// Point-in-time timestamp, if applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub as_of: Option<DateTime<Utc>>,
    /// Member instruments.
    pub instruments: Vec<InstrumentId>,
    /// Total member count before truncation.
    pub total: usize,
}

/// Classification breakdown for a single instrument (`classification_lookup`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct InstrumentClassification {
    /// Target instrument.
    pub instrument_id: InstrumentId,
    /// Equity sector label, if classified.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sector: Option<Sector>,
    /// Industry label, if classified.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub industry: Option<Industry>,
    /// Market-cap bucket.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub market_cap: Option<MarketCapBucket>,
    /// Indices containing this instrument.
    #[serde(default)]
    pub indices: Vec<IndexId>,
}

/// Quality-Value-Momentum composite score (`qvm_score`). Zero floats (`Decimal`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct QvmScore {
    /// Target instrument.
    pub instrument_id: InstrumentId,
    /// Observation timestamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub as_of: Option<DateTime<Utc>>,
    /// Quality pillar score (0..=100).
    #[serde(with = "tantra_core::decimal_wire")]
    #[schemars(with = "String")]
    pub quality: Decimal,
    /// Value pillar score (0..=100).
    #[serde(with = "tantra_core::decimal_wire")]
    #[schemars(with = "String")]
    pub value: Decimal,
    /// Momentum pillar score (0..=100).
    #[serde(with = "tantra_core::decimal_wire")]
    #[schemars(with = "String")]
    pub momentum: Decimal,
    /// Composite QVM score (0..=100).
    #[serde(with = "tantra_core::decimal_wire")]
    #[schemars(with = "String")]
    pub composite: Decimal,
}

/// Pre-configured Alpha-Alert subscription pack (`alert_preset_list`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AlertPresetInfo {
    /// Preset identifier.
    pub id: String,
    /// Category slug.
    pub category: String,
    /// Display title.
    pub title: String,
    /// Description of trigger and frequency.
    pub description: String,
}

/// Condition evaluated by a caller-scoped Alpha-Alert rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum AlertRuleCondition {
    /// Match instruments passing a screen preset or inline screener AST group.
    ScreenEdge {
        /// Optional preset identifier.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        preset_id: Option<String>,
        /// Optional inline filter group.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        group: Option<ScreenerFilterGroup>,
    },
    /// Match discrete market / fundamental events (`corp_action`, `filing`, `qvm_shift`).
    EventMatch {
        /// Event category name.
        event_kind: String,
        /// Additional structured event filter.
        #[serde(default)]
        filter: Value,
    },
    /// Single-instrument price threshold alert.
    PriceThreshold {
        /// Instrument identifier.
        instrument_id: InstrumentId,
        /// Comparison (`above` or `below`).
        operator: String,
        /// Threshold price (`Decimal` string).
        #[serde(with = "tantra_core::decimal_wire")]
        #[schemars(with = "String")]
        threshold: Decimal,
    },
}

/// Input specification to create an Alpha-Alert rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AlertRuleSpec {
    /// Human-readable rule name.
    pub name: String,
    /// Target universes or watchlist identifiers.
    pub universes: Vec<String>,
    /// Evaluation condition.
    pub condition: AlertRuleCondition,
    /// Evaluation cadence (e.g. `"5m"`, `"1d"`, `"realtime"`).
    pub frequency: String,
    /// Delivery channel configuration (`in_app`, `webhook`, `digest`).
    #[serde(default)]
    pub delivery: Vec<String>,
    /// Optional cooldown between triggers in seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cooldown_secs: Option<u64>,
    /// Optional workspace isolation identifier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
}

/// Persisted Alpha-Alert rule record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AlertRule {
    /// Unique rule identifier.
    pub rule_id: String,
    /// Owning caller/tenant scope.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caller_id: Option<String>,
    /// Rule specification.
    pub spec: AlertRuleSpec,
    /// Whether the rule is active.
    pub enabled: bool,
    /// Optional snooze expiry timestamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snoozed_until: Option<DateTime<Utc>>,
}

/// Partial update payload for an existing Alpha-Alert rule.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AlertRuleUpdate {
    /// New rule name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Updated universes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub universes: Option<Vec<String>>,
    /// Updated frequency.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frequency: Option<String>,
    /// Updated enabled flag.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

/// Recorded alert trigger event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AlertEvent {
    /// Unique event identifier.
    pub event_id: String,
    /// Rule that fired.
    pub rule_id: String,
    /// Matching instruments.
    pub instruments: Vec<InstrumentId>,
    /// Trigger summary.
    pub summary: String,
    /// Event timestamp.
    pub triggered_at: DateTime<Utc>,
}

/// Caller digest notification preferences (`alert_digest_prefs`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AlertDigestPrefs {
    /// Delivery mode (`"immediate"`, `"hourly"`, `"daily_eod"`).
    pub mode: String,
    /// Enabled delivery channels.
    pub channels: Vec<String>,
    /// Optional quiet-hours window (`"22:00-08:00"` IST).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet_hours: Option<String>,
}

/// Caller-scoped instrument watchlist.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Watchlist {
    /// Unique watchlist identifier.
    pub id: String,
    /// Watchlist name.
    pub name: String,
    /// Owning caller/tenant scope.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caller_id: Option<String>,
    /// Member instruments.
    pub instruments: Vec<InstrumentId>,
}

/// Async port for market screening catalog, metric discovery, and scans.
#[async_trait::async_trait]
pub trait ScreenerPort: Send + Sync + 'static {
    /// Browse catalog screening presets filtered by category and/or search query.
    async fn catalog(
        &self,
        category: Option<&str>,
        query: Option<&str>,
    ) -> Result<Vec<ScreenCatalogEntry>, ResearchPortError>;

    /// Search available screener metrics by name/slug.
    async fn metric_search(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<Vec<MetricDefinition>, ResearchPortError>;

    /// Run a screener scan over a universe.
    async fn scan(
        &self,
        request: ScreenerScanRequest,
    ) -> Result<ScreenerScanResponse, ResearchPortError>;
}

/// Async port for point-in-time universes, classification lookups, and QVM scores.
#[async_trait::async_trait]
pub trait UniversePort: Send + Sync + 'static {
    /// Resolve universe constituents at an optional historical timestamp.
    async fn resolve_universe(
        &self,
        name: &str,
        as_of: Option<DateTime<Utc>>,
    ) -> Result<UniverseResolveResult, ResearchPortError>;

    /// Look up sector/industry/market-cap/index classification for instruments.
    async fn classification_lookup(
        &self,
        instruments: &[InstrumentId],
    ) -> Result<Vec<InstrumentClassification>, ResearchPortError>;

    /// Fetch QVM scores for instruments.
    async fn qvm_scores(
        &self,
        instruments: &[InstrumentId],
        as_of: Option<DateTime<Utc>>,
    ) -> Result<Vec<QvmScore>, ResearchPortError>;
}

/// Async port for caller-scoped Alpha-Alert rules, presets, events, and digests.
#[async_trait::async_trait]
pub trait AlertRulePort: Send + Sync + 'static {
    /// List pre-built Alpha-Alert packs.
    async fn list_presets(
        &self,
        category: Option<&str>,
    ) -> Result<Vec<AlertPresetInfo>, ResearchPortError>;

    /// Subscribe to a one-click Alpha-Alert preset pack over target universes.
    async fn subscribe_preset(
        &self,
        caller_id: Option<&str>,
        preset_id: &str,
        universes: &[String],
        delivery_mode: &str,
        channels: &[String],
        workspace_id: Option<&str>,
    ) -> Result<AlertRule, ResearchPortError>;

    /// Create a new Alpha-Alert rule.
    async fn create_rule(
        &self,
        caller_id: Option<&str>,
        spec: AlertRuleSpec,
    ) -> Result<AlertRule, ResearchPortError>;

    /// List caller-visible Alpha-Alert rules.
    async fn list_rules(
        &self,
        caller_id: Option<&str>,
        universe: Option<&str>,
        workspace_id: Option<&str>,
        enabled: Option<bool>,
    ) -> Result<Vec<AlertRule>, ResearchPortError>;

    /// Update an existing Alpha-Alert rule.
    async fn update_rule(
        &self,
        caller_id: Option<&str>,
        rule_id: &str,
        patch: AlertRuleUpdate,
    ) -> Result<AlertRule, ResearchPortError>;

    /// Snooze an Alpha-Alert rule until `until`.
    async fn snooze_rule(
        &self,
        caller_id: Option<&str>,
        rule_id: &str,
        until: DateTime<Utc>,
    ) -> Result<AlertRule, ResearchPortError>;

    /// Delete an Alpha-Alert rule.
    async fn delete_rule(
        &self,
        caller_id: Option<&str>,
        rule_id: &str,
    ) -> Result<(), ResearchPortError>;

    /// List fired Alpha-Alert events.
    async fn list_events(
        &self,
        caller_id: Option<&str>,
        rule_id: Option<&str>,
        workspace_id: Option<&str>,
        since: Option<DateTime<Utc>>,
        limit: Option<usize>,
    ) -> Result<Vec<AlertEvent>, ResearchPortError>;

    /// Persist digest notification preferences.
    async fn update_digest_prefs(
        &self,
        caller_id: Option<&str>,
        prefs: AlertDigestPrefs,
    ) -> Result<AlertDigestPrefs, ResearchPortError>;
}

/// Async port for caller-scoped watchlists (`watchlist_*`).
#[async_trait::async_trait]
pub trait WatchlistPort: Send + Sync + 'static {
    /// Create a new watchlist.
    async fn create_watchlist(
        &self,
        caller_id: Option<&str>,
        name: &str,
        instruments: &[InstrumentId],
    ) -> Result<Watchlist, ResearchPortError>;

    /// List watchlists owned by caller.
    async fn list_watchlists(
        &self,
        caller_id: Option<&str>,
    ) -> Result<Vec<Watchlist>, ResearchPortError>;

    /// Add instruments to a watchlist.
    async fn add_instruments(
        &self,
        caller_id: Option<&str>,
        watchlist_id: &str,
        instruments: &[InstrumentId],
    ) -> Result<Watchlist, ResearchPortError>;

    /// Remove instruments from a watchlist.
    async fn remove_instruments(
        &self,
        caller_id: Option<&str>,
        watchlist_id: &str,
        instruments: &[InstrumentId],
    ) -> Result<Watchlist, ResearchPortError>;
}

const RUNTIME_PLAN_0007_GAP: &str = "tantra-runtime/docs/plans/0007-group-screener-alerts.md";

/// Default fail-honest implementation returning [`ResearchPortError::Unavailable`]
/// until `tantra-runtime` wires the concrete screener/alert stores.
#[derive(Debug, Default, Clone, Copy)]
pub struct UnavailableScreenerPort;

#[async_trait::async_trait]
impl ScreenerPort for UnavailableScreenerPort {
    async fn catalog(
        &self,
        _category: Option<&str>,
        _query: Option<&str>,
    ) -> Result<Vec<ScreenCatalogEntry>, ResearchPortError> {
        Err(ResearchPortError::unavailable(
            "screen_catalog",
            RUNTIME_PLAN_0007_GAP,
        ))
    }

    async fn metric_search(
        &self,
        _query: &str,
        _limit: usize,
    ) -> Result<Vec<MetricDefinition>, ResearchPortError> {
        Err(ResearchPortError::unavailable(
            "metric_search",
            RUNTIME_PLAN_0007_GAP,
        ))
    }

    async fn scan(
        &self,
        _request: ScreenerScanRequest,
    ) -> Result<ScreenerScanResponse, ResearchPortError> {
        Err(ResearchPortError::unavailable(
            "screen_run",
            RUNTIME_PLAN_0007_GAP,
        ))
    }
}

#[async_trait::async_trait]
impl UniversePort for UnavailableScreenerPort {
    async fn resolve_universe(
        &self,
        _name: &str,
        _as_of: Option<DateTime<Utc>>,
    ) -> Result<UniverseResolveResult, ResearchPortError> {
        Err(ResearchPortError::unavailable(
            "universe_resolve",
            RUNTIME_PLAN_0007_GAP,
        ))
    }

    async fn classification_lookup(
        &self,
        _instruments: &[InstrumentId],
    ) -> Result<Vec<InstrumentClassification>, ResearchPortError> {
        Err(ResearchPortError::unavailable(
            "classification_lookup",
            RUNTIME_PLAN_0007_GAP,
        ))
    }

    async fn qvm_scores(
        &self,
        _instruments: &[InstrumentId],
        _as_of: Option<DateTime<Utc>>,
    ) -> Result<Vec<QvmScore>, ResearchPortError> {
        Err(ResearchPortError::unavailable(
            "qvm_score",
            RUNTIME_PLAN_0007_GAP,
        ))
    }
}

#[async_trait::async_trait]
impl AlertRulePort for UnavailableScreenerPort {
    async fn list_presets(
        &self,
        _category: Option<&str>,
    ) -> Result<Vec<AlertPresetInfo>, ResearchPortError> {
        Err(ResearchPortError::unavailable(
            "alert_preset_list",
            RUNTIME_PLAN_0007_GAP,
        ))
    }

    async fn subscribe_preset(
        &self,
        _caller_id: Option<&str>,
        _preset_id: &str,
        _universes: &[String],
        _delivery_mode: &str,
        _channels: &[String],
        _workspace_id: Option<&str>,
    ) -> Result<AlertRule, ResearchPortError> {
        Err(ResearchPortError::unavailable(
            "alert_preset_subscribe",
            RUNTIME_PLAN_0007_GAP,
        ))
    }

    async fn create_rule(
        &self,
        _caller_id: Option<&str>,
        _spec: AlertRuleSpec,
    ) -> Result<AlertRule, ResearchPortError> {
        Err(ResearchPortError::unavailable(
            "alert_rule_create",
            RUNTIME_PLAN_0007_GAP,
        ))
    }

    async fn list_rules(
        &self,
        _caller_id: Option<&str>,
        _universe: Option<&str>,
        _workspace_id: Option<&str>,
        _enabled: Option<bool>,
    ) -> Result<Vec<AlertRule>, ResearchPortError> {
        Err(ResearchPortError::unavailable(
            "alert_rule_list",
            RUNTIME_PLAN_0007_GAP,
        ))
    }

    async fn update_rule(
        &self,
        _caller_id: Option<&str>,
        _rule_id: &str,
        _patch: AlertRuleUpdate,
    ) -> Result<AlertRule, ResearchPortError> {
        Err(ResearchPortError::unavailable(
            "alert_rule_update",
            RUNTIME_PLAN_0007_GAP,
        ))
    }

    async fn snooze_rule(
        &self,
        _caller_id: Option<&str>,
        _rule_id: &str,
        _until: DateTime<Utc>,
    ) -> Result<AlertRule, ResearchPortError> {
        Err(ResearchPortError::unavailable(
            "alert_rule_snooze",
            RUNTIME_PLAN_0007_GAP,
        ))
    }

    async fn delete_rule(
        &self,
        _caller_id: Option<&str>,
        _rule_id: &str,
    ) -> Result<(), ResearchPortError> {
        Err(ResearchPortError::unavailable(
            "alert_rule_delete",
            RUNTIME_PLAN_0007_GAP,
        ))
    }

    async fn list_events(
        &self,
        _caller_id: Option<&str>,
        _rule_id: Option<&str>,
        _workspace_id: Option<&str>,
        _since: Option<DateTime<Utc>>,
        _limit: Option<usize>,
    ) -> Result<Vec<AlertEvent>, ResearchPortError> {
        Err(ResearchPortError::unavailable(
            "alert_events_list",
            RUNTIME_PLAN_0007_GAP,
        ))
    }

    async fn update_digest_prefs(
        &self,
        _caller_id: Option<&str>,
        _prefs: AlertDigestPrefs,
    ) -> Result<AlertDigestPrefs, ResearchPortError> {
        Err(ResearchPortError::unavailable(
            "alert_digest_prefs",
            RUNTIME_PLAN_0007_GAP,
        ))
    }
}

#[async_trait::async_trait]
impl WatchlistPort for UnavailableScreenerPort {
    async fn create_watchlist(
        &self,
        _caller_id: Option<&str>,
        _name: &str,
        _instruments: &[InstrumentId],
    ) -> Result<Watchlist, ResearchPortError> {
        Err(ResearchPortError::unavailable(
            "watchlist_create",
            RUNTIME_PLAN_0007_GAP,
        ))
    }

    async fn list_watchlists(
        &self,
        _caller_id: Option<&str>,
    ) -> Result<Vec<Watchlist>, ResearchPortError> {
        Err(ResearchPortError::unavailable(
            "watchlist_list",
            RUNTIME_PLAN_0007_GAP,
        ))
    }

    async fn add_instruments(
        &self,
        _caller_id: Option<&str>,
        _watchlist_id: &str,
        _instruments: &[InstrumentId],
    ) -> Result<Watchlist, ResearchPortError> {
        Err(ResearchPortError::unavailable(
            "watchlist_add",
            RUNTIME_PLAN_0007_GAP,
        ))
    }

    async fn remove_instruments(
        &self,
        _caller_id: Option<&str>,
        _watchlist_id: &str,
        _instruments: &[InstrumentId],
    ) -> Result<Watchlist, ResearchPortError> {
        Err(ResearchPortError::unavailable(
            "watchlist_remove",
            RUNTIME_PLAN_0007_GAP,
        ))
    }
}
