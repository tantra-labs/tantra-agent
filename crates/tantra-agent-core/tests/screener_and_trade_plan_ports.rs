//! Integration tests for Plan 0013 & 0014 shared ports, closed overrides, and
//! prompt template version replay hashing.

use chrono::Utc;
use rust_decimal::Decimal;
use serde_json::json;

use tantra_agent_core::screener_ports::{
    AlertDigestPrefs, AlertRuleCondition, AlertRulePort, ResearchPortError, ScreenerPort,
    UnavailableScreenerPort, UniversePort, WatchlistPort,
};
use tantra_agent_core::trade_plan_ports::{
    PatternPort, PatternScanRequest, TradePlanOverrides, TradePlanPort, TradePlanRequest,
    UnavailableTradePlanPort,
};
use tantra_agent_core::{PromptTemplate, TOOL_RESULT_TRUST_CONTRACT};
use tantra_core::InstrumentId;
use tantra_research::ScreenerScanRequest;

#[tokio::test]
async fn unavailable_screener_and_trade_plan_ports_fail_honestly() {
    let sp = UnavailableScreenerPort;
    assert!(matches!(
        sp.catalog(None, None).await,
        Err(ResearchPortError::Unavailable {
            capability: "screen_catalog",
            ..
        })
    ));
    assert!(matches!(
        sp.metric_search("pe", 5).await,
        Err(ResearchPortError::Unavailable {
            capability: "metric_search",
            ..
        })
    ));
    let scan_req: ScreenerScanRequest = serde_json::from_value(json!({
        "filters": {"items": []},
        "limit": 10
    }))
    .expect("valid scan request");
    assert!(matches!(
        sp.scan(scan_req).await,
        Err(ResearchPortError::Unavailable {
            capability: "screen_run",
            ..
        })
    ));
    assert!(matches!(
        sp.resolve_universe("NIFTY50", None).await,
        Err(ResearchPortError::Unavailable {
            capability: "universe_resolve",
            ..
        })
    ));
    assert!(matches!(
        sp.list_presets(None).await,
        Err(ResearchPortError::Unavailable {
            capability: "alert_preset_list",
            ..
        })
    ));
    assert!(matches!(
        sp.list_watchlists(Some("alice")).await,
        Err(ResearchPortError::Unavailable {
            capability: "watchlist_list",
            ..
        })
    ));

    let tp = UnavailableTradePlanPort;
    let plan_req = TradePlanRequest {
        symbol: "NSE:RELIANCE-EQ".to_string(),
        preset: "ee_plus".to_string(),
        capital: Some(Decimal::new(100_000, 0)),
        risk_pct: Some(Decimal::new(1, 0)),
        use_pattern: false,
        overrides: None,
    };
    assert!(matches!(
        tp.plan(plan_req).await,
        Err(ResearchPortError::Unavailable {
            capability: "trade_plan",
            ..
        })
    ));
    assert!(matches!(
        tp.presets().await,
        Err(ResearchPortError::Unavailable {
            capability: "trade_plan_presets",
            ..
        })
    ));
    assert!(matches!(
        tp.scan(PatternScanRequest {
            symbol: "NSE:RELIANCE-EQ".to_string(),
            timeframe: "1d".to_string(),
            lookback_bars: Some(60),
            include_forming: true,
        })
        .await,
        Err(ResearchPortError::Unavailable {
            capability: "chart_patterns",
            ..
        })
    ));
}

#[test]
fn trade_plan_overrides_reject_unknown_fields_and_floats() {
    // Unknown field must fail closed.
    let bad_field = serde_json::from_value::<TradePlanOverrides>(json!({
        "unknown_field": true
    }));
    assert!(bad_field.is_err());

    // Float number for min_reward_risk must fail closed (string Decimal only).
    let bad_float = serde_json::from_value::<TradePlanOverrides>(json!({
        "min_reward_risk": 2.5
    }));
    assert!(bad_float.is_err());

    let ok = serde_json::from_value::<TradePlanOverrides>(json!({
        "min_reward_risk": "2.5"
    }))
    .expect("decimal string accepted");
    assert_eq!(ok.min_reward_risk, Some(Decimal::new(25, 1)));
}

#[test]
fn alert_rule_condition_and_digest_prefs_round_trip() {
    let cond = AlertRuleCondition::PriceThreshold {
        instrument_id: InstrumentId::parse_qualified("NSE:INFY-EQ").expect("instrument"),
        operator: "above".to_string(),
        threshold: Decimal::new(185025, 2),
    };
    let val = serde_json::to_value(&cond).expect("serialize");
    let decoded: AlertRuleCondition = serde_json::from_value(val).expect("deserialize");
    assert_eq!(cond, decoded);

    let prefs = AlertDigestPrefs {
        mode: "daily_eod".to_string(),
        channels: vec!["in_app".to_string()],
        quiet_hours: Some("22:00-08:00".to_string()),
    };
    assert_eq!(
        serde_json::from_value::<AlertDigestPrefs>(serde_json::to_value(&prefs).unwrap()).unwrap(),
        prefs
    );
}

#[test]
fn versioned_prompt_hash_invalidates_across_versions() {
    let tmpl = PromptTemplate::new("audit", "Check {{context}}");
    let h1 = tmpl.replay_hash("v1", "NIFTY");
    let h2 = tmpl.replay_hash("v2", "NIFTY");
    assert_ne!(h1, h2);
    assert!(TOOL_RESULT_TRUST_CONTRACT.contains("TANTRA_TOOL_RESULT"));
    let _ = Utc::now();
}
