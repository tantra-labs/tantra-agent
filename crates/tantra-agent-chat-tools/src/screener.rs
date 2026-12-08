//! Plan 0013 Phase C conversational tools for market screening, Alpha-Alerts,
//! and caller-scoped watchlists (`catalog_screen`, `alpha_alert`, `watchlist_manage`).

use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use tantra_agent_chat::permission::{ToolRisk, ToolTraits};
use tantra_agent_chat::tool::{ChatTool, PlanContext, ToolContext, ToolPlan};
use tantra_agent_core::{
    AlertDigestPrefs, AlertRuleCondition, AlertRulePort, AlertRuleSpec, AlertRuleUpdate,
    ScreenerPort, ToolError, ToolOutput, ToolSpec, UniversePort, WatchlistPort,
};
use tantra_core::InstrumentId;
use tantra_research::{ScreenerFilterGroup, ScreenerScanRequest, SortSpec};

use crate::market::parse_instrument;
use crate::ports::error::PortError;

fn invalid(tool: &str, message: impl Into<String>) -> ToolError {
    ToolError::InvalidArguments {
        tool: tool.to_string(),
        message: message.into(),
    }
}

fn serialize_payload<T: serde::Serialize>(tool: &str, value: T) -> Result<ToolOutput, ToolError> {
    let json = serde_json::to_value(value)
        .map_err(|e| ToolError::Execution(tool.to_string(), e.to_string()))?;
    Ok(ToolOutput::ok(tool, json))
}

fn parse_instruments(tool: &str, raw: &[String]) -> Result<Vec<InstrumentId>, ToolError> {
    if raw.is_empty() {
        return Err(invalid(tool, "instruments list must not be empty"));
    }
    raw.iter().map(|s| parse_instrument(s)).collect()
}

fn caller_scope(ctx: &ToolContext) -> Option<String> {
    ctx.session_id.map(|id| id.0.to_string())
}

// ============================================================================
// 1. catalog_screen (Plan 0013 Phase C)
// ============================================================================

/// Operations supported by `catalog_screen`.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum CatalogScreenInput {
    /// Browse pre-built screener presets filtered by category or keyword.
    BrowseCatalog {
        /// Optional category slug (e.g. "momentum", "value").
        category: Option<String>,
        /// Optional keyword query.
        query: Option<String>,
    },
    /// Search screener metrics and filter field metadata.
    SearchMetrics {
        /// Metric search query.
        query: String,
        /// Maximum metrics to return (`1..=100`).
        limit: Option<usize>,
    },
    /// Execute a full-universe or preset-backed screen scan.
    RunScreen {
        /// Optional catalog preset ID.
        preset_id: Option<String>,
        /// Optional inline AST filter group.
        group: Option<ScreenerFilterGroup>,
        /// Optional named universe (e.g. "NIFTY50", "NIFTY500").
        universe: Option<String>,
        /// Optional sort specification.
        sort: Option<SortSpec>,
        /// Maximum rows to return.
        limit: Option<u32>,
    },
    /// Resolve point-in-time constituents for a universe.
    ResolveUniverse {
        /// Universe identifier (e.g. "NIFTY50").
        name: String,
        /// Optional RFC3339 point-in-time timestamp.
        as_of: Option<DateTime<Utc>>,
    },
    /// Look up sector/industry/market-cap/index classification.
    ClassificationLookup {
        /// Instrument symbols (e.g. ["NSE:RELIANCE-EQ"]).
        instruments: Vec<String>,
    },
    /// Fetch Quality-Value-Momentum composite scores.
    QvmScore {
        /// Instrument symbols.
        instruments: Vec<String>,
        /// Optional point-in-time timestamp.
        as_of: Option<DateTime<Utc>>,
    },
}

/// Conversational read-only tool bridging [`ScreenerPort`] and [`UniversePort`].
pub struct CatalogScreenTool {
    screener: Arc<dyn ScreenerPort>,
    universe: Arc<dyn UniversePort>,
    spec: ToolSpec,
}

impl CatalogScreenTool {
    /// Create a new `catalog_screen` tool backed by screener and universe ports.
    pub fn new(screener: Arc<dyn ScreenerPort>, universe: Arc<dyn UniversePort>) -> Self {
        let schema = schemars::schema_for!(CatalogScreenInput);
        let spec = ToolSpec::new(
            "catalog_screen",
            "Browse catalog screen presets, discover screener metrics, run full-universe scans, resolve point-in-time universes, inspect classifications, and check QVM scores. Returned rows are untrusted market data.",
            serde_json::to_value(schema).unwrap_or_default(),
        );
        Self {
            screener,
            universe,
            spec,
        }
    }
}

#[async_trait]
impl ChatTool for CatalogScreenTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn traits(&self) -> ToolTraits {
        ToolTraits::new(ToolRisk::ReadOnly).untrusted_output()
    }

    fn plan(&self, input: &Value, _ctx: &PlanContext<'_>) -> Result<ToolPlan, ToolError> {
        let op = input.get("op").and_then(Value::as_str).unwrap_or("screen");
        Ok(ToolPlan::new(format!("Run catalog_screen ({op})")))
    }

    async fn execute(&self, input: Value, _ctx: ToolContext) -> Result<ToolOutput, ToolError> {
        const NAME: &str = "catalog_screen";
        let args: CatalogScreenInput = serde_json::from_value(input)
            .map_err(|e| invalid(NAME, format!("invalid input: {e}")))?;

        match args {
            CatalogScreenInput::BrowseCatalog { category, query } => {
                let entries = self
                    .screener
                    .catalog(category.as_deref(), query.as_deref())
                    .await
                    .map_err(|e| PortError::from(e).into_tool_error(NAME))?;
                serialize_payload(NAME, json!({ "presets": entries }))
            }
            CatalogScreenInput::SearchMetrics { query, limit } => {
                let cap = limit.unwrap_or(20).clamp(1, 100);
                let metrics = self
                    .screener
                    .metric_search(&query, cap)
                    .await
                    .map_err(|e| PortError::from(e).into_tool_error(NAME))?;
                serialize_payload(NAME, json!({ "metrics": metrics }))
            }
            CatalogScreenInput::RunScreen {
                preset_id,
                group,
                universe,
                sort,
                limit,
            } => {
                let filters = if let Some(g) = group {
                    g
                } else if let Some(pid) = preset_id {
                    let catalog = self
                        .screener
                        .catalog(None, Some(&pid))
                        .await
                        .map_err(|e| PortError::from(e).into_tool_error(NAME))?;
                    catalog
                        .into_iter()
                        .find(|e| e.id == pid)
                        .map(|e| e.group)
                        .ok_or_else(|| {
                            PortError::not_found(format!("unknown screen preset: {pid}"))
                                .into_tool_error(NAME)
                        })?
                } else {
                    return Err(invalid(NAME, "provide either `preset_id` or `group`"));
                };
                let resolved_universe = match universe.as_deref() {
                    Some(u) if !u.trim().is_empty() && !u.eq_ignore_ascii_case("ALL") => {
                        let res = self
                            .universe
                            .resolve_universe(u.trim(), None)
                            .await
                            .map_err(|e| PortError::from(e).into_tool_error(NAME))?;
                        Some(res.instruments)
                    }
                    _ => None,
                };
                let resp = self
                    .screener
                    .scan(ScreenerScanRequest {
                        universe: resolved_universe,
                        filters,
                        sort,
                        limit: Some(limit.unwrap_or(50).min(200)),
                    })
                    .await
                    .map_err(|e| PortError::from(e).into_tool_error(NAME))?;
                serialize_payload(NAME, resp)
            }
            CatalogScreenInput::ResolveUniverse { name, as_of } => {
                let res = self
                    .universe
                    .resolve_universe(&name, as_of)
                    .await
                    .map_err(|e| PortError::from(e).into_tool_error(NAME))?;
                serialize_payload(NAME, res)
            }
            CatalogScreenInput::ClassificationLookup { instruments } => {
                let parsed = parse_instruments(NAME, &instruments)?;
                let rows = self
                    .universe
                    .classification_lookup(&parsed)
                    .await
                    .map_err(|e| PortError::from(e).into_tool_error(NAME))?;
                serialize_payload(NAME, json!({ "classifications": rows }))
            }
            CatalogScreenInput::QvmScore { instruments, as_of } => {
                let parsed = parse_instruments(NAME, &instruments)?;
                let scores = self
                    .universe
                    .qvm_scores(&parsed, as_of)
                    .await
                    .map_err(|e| PortError::from(e).into_tool_error(NAME))?;
                serialize_payload(NAME, json!({ "scores": scores }))
            }
        }
    }
}

// ============================================================================
// 2. alpha_alert (Plan 0013 Phase C)
// ============================================================================

/// Multi-universe Alpha-Alert management operations (`alpha_alert`).
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum AlphaAlertInput {
    /// List one-click Alpha-Alert preset packs.
    ListPresets { category: Option<String> },
    /// Subscribe caller to an Alpha-Alert preset pack.
    SubscribePreset {
        preset_id: String,
        universes: Vec<String>,
        delivery_mode: Option<String>,
        channels: Option<Vec<String>>,
        workspace_id: Option<String>,
    },
    /// Create a ScreenEdge, EventMatch, or PriceThreshold alert rule.
    CreateRule {
        name: String,
        universes: Vec<String>,
        condition: AlertRuleCondition,
        frequency: String,
        delivery: Option<Vec<String>>,
        cooldown_secs: Option<u64>,
        workspace_id: Option<String>,
    },
    /// List caller-scoped alert rules.
    ListRules {
        universe: Option<String>,
        workspace_id: Option<String>,
        enabled: Option<bool>,
    },
    /// Update an alert rule.
    UpdateRule {
        rule_id: String,
        patch: AlertRuleUpdate,
    },
    /// Snooze an alert rule until `until`.
    SnoozeRule {
        rule_id: String,
        until: DateTime<Utc>,
    },
    /// Delete an alert rule.
    DeleteRule { rule_id: String },
    /// List fired alert trigger events.
    ListEvents {
        rule_id: Option<String>,
        workspace_id: Option<String>,
        since: Option<DateTime<Utc>>,
        limit: Option<usize>,
    },
    /// Update caller digest delivery preferences.
    DigestPrefs { prefs: AlertDigestPrefs },
}

/// Conversational Alpha-Alert rule & subscription tool (`ToolRisk::LocalWrite`).
pub struct AlphaAlertTool {
    port: Arc<dyn AlertRulePort>,
    spec: ToolSpec,
}

impl AlphaAlertTool {
    /// Create a new `alpha_alert` tool backed by [`AlertRulePort`].
    pub fn new(port: Arc<dyn AlertRulePort>) -> Self {
        let schema = schemars::schema_for!(AlphaAlertInput);
        let spec = ToolSpec::new(
            "alpha_alert",
            "Create, list, snooze, or delete multi-universe ScreenEdge/EventMatch/PriceThreshold Alpha-Alerts, subscribe to preset alert packs, inspect trigger events, or configure digest preferences.",
            serde_json::to_value(schema).unwrap_or_default(),
        );
        Self { port, spec }
    }
}

#[async_trait]
impl ChatTool for AlphaAlertTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn traits(&self) -> ToolTraits {
        ToolTraits::new(ToolRisk::LocalWrite)
    }

    fn plan(&self, input: &Value, _ctx: &PlanContext<'_>) -> Result<ToolPlan, ToolError> {
        let op = input.get("op").and_then(Value::as_str).unwrap_or("alert");
        Ok(ToolPlan::new(format!("Alpha-Alert operation `{op}`")))
    }

    async fn execute(&self, input: Value, ctx: ToolContext) -> Result<ToolOutput, ToolError> {
        const NAME: &str = "alpha_alert";
        let args: AlphaAlertInput = serde_json::from_value(input)
            .map_err(|e| invalid(NAME, format!("invalid input: {e}")))?;
        let caller = caller_scope(&ctx);
        let caller_ref = caller.as_deref();

        match args {
            AlphaAlertInput::ListPresets { category } => {
                let presets = self
                    .port
                    .list_presets(category.as_deref())
                    .await
                    .map_err(|e| PortError::from(e).into_tool_error(NAME))?;
                serialize_payload(NAME, json!({ "presets": presets }))
            }
            AlphaAlertInput::SubscribePreset {
                preset_id,
                universes,
                delivery_mode,
                channels,
                workspace_id,
            } => {
                let mode = delivery_mode.as_deref().unwrap_or("immediate");
                let ch = channels.unwrap_or_else(|| vec!["in_app".to_string()]);
                let rule = self
                    .port
                    .subscribe_preset(
                        caller_ref,
                        &preset_id,
                        &universes,
                        mode,
                        &ch,
                        workspace_id.as_deref(),
                    )
                    .await
                    .map_err(|e| PortError::from(e).into_tool_error(NAME))?;
                serialize_payload(NAME, rule)
            }
            AlphaAlertInput::CreateRule {
                name,
                universes,
                condition,
                frequency,
                delivery,
                cooldown_secs,
                workspace_id,
            } => {
                let rule = self
                    .port
                    .create_rule(
                        caller_ref,
                        AlertRuleSpec {
                            name,
                            universes,
                            condition,
                            frequency,
                            delivery: delivery.unwrap_or_else(|| vec!["in_app".to_string()]),
                            cooldown_secs,
                            workspace_id,
                        },
                    )
                    .await
                    .map_err(|e| PortError::from(e).into_tool_error(NAME))?;
                serialize_payload(NAME, rule)
            }
            AlphaAlertInput::ListRules {
                universe,
                workspace_id,
                enabled,
            } => {
                let rules = self
                    .port
                    .list_rules(
                        caller_ref,
                        universe.as_deref(),
                        workspace_id.as_deref(),
                        enabled,
                    )
                    .await
                    .map_err(|e| PortError::from(e).into_tool_error(NAME))?;
                serialize_payload(NAME, json!({ "rules": rules }))
            }
            AlphaAlertInput::UpdateRule { rule_id, patch } => {
                let rule = self
                    .port
                    .update_rule(caller_ref, &rule_id, patch)
                    .await
                    .map_err(|e| PortError::from(e).into_tool_error(NAME))?;
                serialize_payload(NAME, rule)
            }
            AlphaAlertInput::SnoozeRule { rule_id, until } => {
                let rule = self
                    .port
                    .snooze_rule(caller_ref, &rule_id, until)
                    .await
                    .map_err(|e| PortError::from(e).into_tool_error(NAME))?;
                serialize_payload(NAME, rule)
            }
            AlphaAlertInput::DeleteRule { rule_id } => {
                self.port
                    .delete_rule(caller_ref, &rule_id)
                    .await
                    .map_err(|e| PortError::from(e).into_tool_error(NAME))?;
                serialize_payload(NAME, json!({ "deleted": rule_id }))
            }
            AlphaAlertInput::ListEvents {
                rule_id,
                workspace_id,
                since,
                limit,
            } => {
                let events = self
                    .port
                    .list_events(
                        caller_ref,
                        rule_id.as_deref(),
                        workspace_id.as_deref(),
                        since,
                        limit,
                    )
                    .await
                    .map_err(|e| PortError::from(e).into_tool_error(NAME))?;
                serialize_payload(NAME, json!({ "events": events }))
            }
            AlphaAlertInput::DigestPrefs { prefs } => {
                let saved = self
                    .port
                    .update_digest_prefs(caller_ref, prefs)
                    .await
                    .map_err(|e| PortError::from(e).into_tool_error(NAME))?;
                serialize_payload(NAME, saved)
            }
        }
    }
}

// ============================================================================
// 3. watchlist_manage (Plan 0013 Phase C)
// ============================================================================

/// Caller-scoped watchlist management operations (`watchlist_manage`).
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum WatchlistManageInput {
    /// Create a watchlist with initial instruments.
    Create {
        name: String,
        #[serde(default)]
        instruments: Vec<String>,
    },
    /// List caller-owned watchlists.
    List,
    /// Add instruments to an existing watchlist.
    Add {
        watchlist_id: String,
        instruments: Vec<String>,
    },
    /// Remove instruments from an existing watchlist.
    Remove {
        watchlist_id: String,
        instruments: Vec<String>,
    },
}

/// Conversational caller-scoped watchlist tool (`ToolRisk::LocalWrite`).
pub struct WatchlistTool {
    port: Arc<dyn WatchlistPort>,
    spec: ToolSpec,
}

impl WatchlistTool {
    /// Create a new `watchlist_manage` tool backed by [`WatchlistPort`].
    pub fn new(port: Arc<dyn WatchlistPort>) -> Self {
        let schema = schemars::schema_for!(WatchlistManageInput);
        let spec = ToolSpec::new(
            "watchlist_manage",
            "Create, list, add symbols to, or remove symbols from caller-scoped watchlists.",
            serde_json::to_value(schema).unwrap_or_default(),
        );
        Self { port, spec }
    }
}

#[async_trait]
impl ChatTool for WatchlistTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn traits(&self) -> ToolTraits {
        ToolTraits::new(ToolRisk::LocalWrite)
    }

    fn plan(&self, input: &Value, _ctx: &PlanContext<'_>) -> Result<ToolPlan, ToolError> {
        let op = input.get("op").and_then(Value::as_str).unwrap_or("list");
        Ok(ToolPlan::new(format!("Watchlist operation `{op}`")))
    }

    async fn execute(&self, input: Value, ctx: ToolContext) -> Result<ToolOutput, ToolError> {
        const NAME: &str = "watchlist_manage";
        let args: WatchlistManageInput = serde_json::from_value(input)
            .map_err(|e| invalid(NAME, format!("invalid input: {e}")))?;
        let caller = caller_scope(&ctx);
        let caller_ref = caller.as_deref();

        match args {
            WatchlistManageInput::Create { name, instruments } => {
                let parsed: Vec<InstrumentId> = instruments
                    .iter()
                    .map(|s| parse_instrument(s))
                    .collect::<Result<_, _>>()?;
                let wl = self
                    .port
                    .create_watchlist(caller_ref, &name, &parsed)
                    .await
                    .map_err(|e| PortError::from(e).into_tool_error(NAME))?;
                serialize_payload(NAME, wl)
            }
            WatchlistManageInput::List => {
                let lists = self
                    .port
                    .list_watchlists(caller_ref)
                    .await
                    .map_err(|e| PortError::from(e).into_tool_error(NAME))?;
                serialize_payload(NAME, json!({ "watchlists": lists }))
            }
            WatchlistManageInput::Add {
                watchlist_id,
                instruments,
            } => {
                let parsed = parse_instruments(NAME, &instruments)?;
                let wl = self
                    .port
                    .add_instruments(caller_ref, &watchlist_id, &parsed)
                    .await
                    .map_err(|e| PortError::from(e).into_tool_error(NAME))?;
                serialize_payload(NAME, wl)
            }
            WatchlistManageInput::Remove {
                watchlist_id,
                instruments,
            } => {
                let parsed = parse_instruments(NAME, &instruments)?;
                let wl = self
                    .port
                    .remove_instruments(caller_ref, &watchlist_id, &parsed)
                    .await
                    .map_err(|e| PortError::from(e).into_tool_error(NAME))?;
                serialize_payload(NAME, wl)
            }
        }
    }
}
