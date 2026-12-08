//! Tests for Plan 0013 Phase C screener, Alpha-Alert, and watchlist chat tools
//! (`catalog_screen`, `alpha_alert`, `watchlist_manage`).

use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use serde_json::json;
use tantra_agent_chat::event::{CallId, TurnId};
use tantra_agent_chat::permission::ToolRisk;
use tantra_agent_chat::tool::{ChatTool, ToolContext, ToolRegistry};
use tantra_agent_chat_tools::{
    AlphaAlertTool, CatalogScreenTool, WatchlistTool, create_screener_tools,
    register_screener_tools,
};
use tantra_agent_core::{
    AlertDigestPrefs, AlertEvent, AlertPresetInfo, AlertRule, AlertRulePort, AlertRuleSpec,
    AlertRuleUpdate, InstrumentClassification, QvmScore, ResearchPortError, ScreenCatalogEntry,
    ScreenerPort, SessionId, ToolError, UnavailableScreenerPort, UniversePort,
    UniverseResolveResult, Watchlist, WatchlistPort,
};
use tantra_core::InstrumentId;
use tantra_research::{
    MetricDefinition, ScreenerFilterGroup, ScreenerRow, ScreenerScanRequest, ScreenerScanResponse,
};
use tokio::sync::mpsc;

struct MockPorts;

#[async_trait]
impl ScreenerPort for MockPorts {
    async fn catalog(
        &self,
        _category: Option<&str>,
        _query: Option<&str>,
    ) -> Result<Vec<ScreenCatalogEntry>, ResearchPortError> {
        Ok(vec![ScreenCatalogEntry {
            id: "momentum_breakout".into(),
            category: "momentum".into(),
            title: "Momentum Breakout".into(),
            description: "High relative strength breakouts".into(),
            group: ScreenerFilterGroup::empty(),
        }])
    }

    async fn metric_search(
        &self,
        _query: &str,
        _limit: usize,
    ) -> Result<Vec<MetricDefinition>, ResearchPortError> {
        Ok(vec![])
    }

    async fn scan(
        &self,
        request: ScreenerScanRequest,
    ) -> Result<ScreenerScanResponse, ResearchPortError> {
        let inst = request
            .universe
            .and_then(|u| u.into_iter().next())
            .unwrap_or_else(|| InstrumentId::parse_qualified("NSE:RELIANCE-EQ").unwrap());
        let mut metrics = std::collections::BTreeMap::new();
        metrics.insert("rsi_14".to_string(), Decimal::new(685, 1));
        Ok(ScreenerScanResponse {
            rows: vec![ScreenerRow {
                instrument: inst,
                metrics,
            }],
            total_matched: 1,
        })
    }
}

#[async_trait]
impl UniversePort for MockPorts {
    async fn resolve_universe(
        &self,
        name: &str,
        as_of: Option<DateTime<Utc>>,
    ) -> Result<UniverseResolveResult, ResearchPortError> {
        Ok(UniverseResolveResult {
            name: name.to_string(),
            as_of,
            instruments: vec![InstrumentId::parse_qualified("NSE:TCS-EQ").unwrap()],
            total: 1,
        })
    }

    async fn classification_lookup(
        &self,
        instruments: &[InstrumentId],
    ) -> Result<Vec<InstrumentClassification>, ResearchPortError> {
        Ok(instruments
            .iter()
            .cloned()
            .map(|instrument_id| InstrumentClassification {
                instrument_id,
                sector: None,
                industry: None,
                market_cap: None,
                indices: vec![],
            })
            .collect())
    }

    async fn qvm_scores(
        &self,
        instruments: &[InstrumentId],
        as_of: Option<DateTime<Utc>>,
    ) -> Result<Vec<QvmScore>, ResearchPortError> {
        Ok(instruments
            .iter()
            .cloned()
            .map(|instrument_id| QvmScore {
                instrument_id,
                as_of,
                quality: Decimal::new(82, 0),
                value: Decimal::new(71, 0),
                momentum: Decimal::new(88, 0),
                composite: Decimal::new(803, 1),
            })
            .collect())
    }
}

#[async_trait]
impl AlertRulePort for MockPorts {
    async fn list_presets(
        &self,
        _category: Option<&str>,
    ) -> Result<Vec<AlertPresetInfo>, ResearchPortError> {
        Ok(vec![AlertPresetInfo {
            id: "alpha_breakout".into(),
            category: "momentum".into(),
            title: "Alpha Breakout Pack".into(),
            description: "Flags daily breakouts".into(),
        }])
    }

    async fn subscribe_preset(
        &self,
        caller_id: Option<&str>,
        preset_id: &str,
        universes: &[String],
        delivery_mode: &str,
        channels: &[String],
        workspace_id: Option<&str>,
    ) -> Result<AlertRule, ResearchPortError> {
        Ok(AlertRule {
            rule_id: format!("rule-{preset_id}"),
            caller_id: caller_id.map(str::to_string),
            spec: AlertRuleSpec {
                name: format!("Sub {preset_id}"),
                universes: universes.to_vec(),
                condition: tantra_agent_core::AlertRuleCondition::EventMatch {
                    event_kind: delivery_mode.to_string(),
                    filter: json!({}),
                },
                frequency: "5m".into(),
                delivery: channels.to_vec(),
                cooldown_secs: None,
                workspace_id: workspace_id.map(str::to_string),
            },
            enabled: true,
            snoozed_until: None,
        })
    }

    async fn create_rule(
        &self,
        caller_id: Option<&str>,
        spec: AlertRuleSpec,
    ) -> Result<AlertRule, ResearchPortError> {
        Ok(AlertRule {
            rule_id: "rule-1".into(),
            caller_id: caller_id.map(str::to_string),
            spec,
            enabled: true,
            snoozed_until: None,
        })
    }

    async fn list_rules(
        &self,
        _caller_id: Option<&str>,
        _universe: Option<&str>,
        _workspace_id: Option<&str>,
        _enabled: Option<bool>,
    ) -> Result<Vec<AlertRule>, ResearchPortError> {
        Ok(vec![])
    }

    async fn update_rule(
        &self,
        _caller_id: Option<&str>,
        _rule_id: &str,
        _patch: AlertRuleUpdate,
    ) -> Result<AlertRule, ResearchPortError> {
        Err(ResearchPortError::NotFound("rule".into()))
    }

    async fn snooze_rule(
        &self,
        _caller_id: Option<&str>,
        _rule_id: &str,
        _until: DateTime<Utc>,
    ) -> Result<AlertRule, ResearchPortError> {
        Err(ResearchPortError::NotFound("rule".into()))
    }

    async fn delete_rule(
        &self,
        _caller_id: Option<&str>,
        _rule_id: &str,
    ) -> Result<(), ResearchPortError> {
        Ok(())
    }

    async fn list_events(
        &self,
        _caller_id: Option<&str>,
        _rule_id: Option<&str>,
        _workspace_id: Option<&str>,
        _since: Option<DateTime<Utc>>,
        _limit: Option<usize>,
    ) -> Result<Vec<AlertEvent>, ResearchPortError> {
        Ok(vec![])
    }

    async fn update_digest_prefs(
        &self,
        _caller_id: Option<&str>,
        prefs: AlertDigestPrefs,
    ) -> Result<AlertDigestPrefs, ResearchPortError> {
        Ok(prefs)
    }
}

#[async_trait]
impl WatchlistPort for MockPorts {
    async fn create_watchlist(
        &self,
        caller_id: Option<&str>,
        name: &str,
        instruments: &[InstrumentId],
    ) -> Result<Watchlist, ResearchPortError> {
        Ok(Watchlist {
            id: "wl-1".into(),
            name: name.to_string(),
            caller_id: caller_id.map(str::to_string),
            instruments: instruments.to_vec(),
        })
    }

    async fn list_watchlists(
        &self,
        _caller_id: Option<&str>,
    ) -> Result<Vec<Watchlist>, ResearchPortError> {
        Ok(vec![])
    }

    async fn add_instruments(
        &self,
        caller_id: Option<&str>,
        watchlist_id: &str,
        instruments: &[InstrumentId],
    ) -> Result<Watchlist, ResearchPortError> {
        Ok(Watchlist {
            id: watchlist_id.to_string(),
            name: "Main".into(),
            caller_id: caller_id.map(str::to_string),
            instruments: instruments.to_vec(),
        })
    }

    async fn remove_instruments(
        &self,
        caller_id: Option<&str>,
        watchlist_id: &str,
        _instruments: &[InstrumentId],
    ) -> Result<Watchlist, ResearchPortError> {
        Ok(Watchlist {
            id: watchlist_id.to_string(),
            name: "Main".into(),
            caller_id: caller_id.map(str::to_string),
            instruments: vec![],
        })
    }
}

fn ctx() -> ToolContext {
    let (tx, _) = mpsc::channel(4);
    ToolContext::new(Some(SessionId::new()), TurnId(1), CallId::new("c1"), tx)
}

#[tokio::test]
async fn unavailable_screener_alert_and_watchlist_tools_fail_honestly() {
    let u = Arc::new(UnavailableScreenerPort);
    let screen = CatalogScreenTool::new(u.clone(), u.clone());
    let alert = AlphaAlertTool::new(u.clone());
    let watchlist = WatchlistTool::new(u);

    assert_eq!(screen.traits().risk, ToolRisk::ReadOnly);
    assert!(screen.traits().untrusted_output);
    assert_eq!(alert.traits().risk, ToolRisk::LocalWrite);
    assert_eq!(watchlist.traits().risk, ToolRisk::LocalWrite);

    let err = screen
        .execute(json!({ "op": "browse_catalog" }), ctx())
        .await
        .expect_err("unwired catalog should fail honestly");
    assert!(err.to_string().contains("unavailable"));

    let err = alert
        .execute(json!({ "op": "list_presets" }), ctx())
        .await
        .expect_err("unwired alert should fail honestly");
    assert!(err.to_string().contains("unavailable"));

    let err = watchlist
        .execute(json!({ "op": "list" }), ctx())
        .await
        .expect_err("unwired watchlist should fail honestly");
    assert!(err.to_string().contains("unavailable"));
}

#[tokio::test]
async fn mock_screener_alert_and_watchlist_tools_execute_and_reject_bad_inputs() {
    let mock = Arc::new(MockPorts);
    let bundle = create_screener_tools(mock.clone(), mock.clone(), mock.clone(), mock.clone());
    assert_eq!(bundle.len(), 3);

    let mut reg = ToolRegistry::new();
    register_screener_tools(&mut reg, mock.clone(), mock.clone(), mock.clone(), mock);

    let screen = reg.get("catalog_screen").unwrap();
    let out = screen
        .execute(
            json!({
                "op": "run_screen",
                "preset_id": "momentum_breakout",
                "universe": "NIFTY50"
            }),
            ctx(),
        )
        .await
        .expect("run_screen succeeds");
    assert_eq!(out.payload["total_matched"], 1);
    assert_eq!(
        out.payload["rows"][0]["instrument"],
        json!({"exchange": "NSE", "symbol": "TCS-EQ"})
    );

    let alert = reg.get("alpha_alert").unwrap();
    let out = alert
        .execute(
            json!({
                "op": "subscribe_preset",
                "preset_id": "alpha_breakout",
                "universes": ["NIFTY50"]
            }),
            ctx(),
        )
        .await
        .expect("subscribe_preset succeeds");
    assert_eq!(out.payload["rule_id"], "rule-alpha_breakout");
    assert!(out.payload["caller_id"].is_string());

    // Negative: PriceThreshold float must be rejected by decimal_wire.
    let bad = alert
        .execute(
            json!({
                "op": "create_rule",
                "name": "bad float",
                "universes": ["NIFTY50"],
                "frequency": "5m",
                "condition": {
                    "kind": "price_threshold",
                    "instrument_id": "NSE:RELIANCE-EQ",
                    "operator": "above",
                    "threshold": 2980.5
                }
            }),
            ctx(),
        )
        .await;
    assert!(matches!(bad, Err(ToolError::InvalidArguments { .. })));

    let wl = reg.get("watchlist_manage").unwrap();
    let out = wl
        .execute(
            json!({
                "op": "create",
                "name": "Core",
                "instruments": ["NSE:RELIANCE-EQ"]
            }),
            ctx(),
        )
        .await
        .expect("create watchlist succeeds");
    assert_eq!(out.payload["id"], "wl-1");
}
