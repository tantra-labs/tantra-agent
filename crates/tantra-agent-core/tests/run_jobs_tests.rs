use rust_decimal::Decimal;
use serde_json::json;
use tantra_agent_core::run_jobs::{
    BacktestJobRequest, MAX_RUN_ID_LEN, SweepJobRequest, validate_run_id,
};

fn bt() -> serde_json::Value {
    json!({"strategy":"S","universe":"U","start":"2024-01-01","end":"2024-02-01",
           "initial_capital":"100000.50","seed":1})
}

#[test]
fn decimal_round_trips_as_string() {
    let r: BacktestJobRequest = serde_json::from_value(bt()).unwrap();
    assert_eq!(
        r.initial_capital,
        Some("100000.50".parse::<Decimal>().unwrap())
    );
    let v = serde_json::to_value(&r).unwrap();
    assert_eq!(v["initial_capital"], json!("100000.50"));
    assert!(v.get("bar_spec").is_none());
    r.validate().unwrap();
}

#[test]
fn number_and_bad_decimal_rejected() {
    let mut v = bt();
    v["initial_capital"] = json!(100000);
    assert!(serde_json::from_value::<BacktestJobRequest>(v).is_err());
    let mut v = bt();
    v["slippage_bps"] = json!("abc");
    assert!(serde_json::from_value::<BacktestJobRequest>(v).is_err());
}

#[test]
fn backtest_validate_negatives() {
    let base: BacktestJobRequest = serde_json::from_value(bt()).unwrap();
    let mut r = base.clone();
    r.seed = 0;
    assert!(r.validate().is_err());
    let mut r = base.clone();
    r.strategy = "  ".into();
    assert!(r.validate().is_err());
    let mut r = base.clone();
    r.initial_capital = Some(Decimal::ZERO);
    assert!(r.validate().is_err());
    let mut r = base;
    r.commission_per_fill = Some(Decimal::from(-1));
    assert!(r.validate().is_err());
}

#[test]
fn sweep_validate_negatives() {
    let base: SweepJobRequest =
        serde_json::from_value(json!({"strategy":"S","params":{"a":[1,2,1]},"trials":3,"seed":2}))
            .unwrap();
    base.validate().unwrap();
    let mut r = base.clone();
    r.params.clear();
    assert!(r.validate().is_err());
    let mut r = base.clone();
    for i in 0..17 {
        r.params.insert(format!("p{i}"), json!([1, 2, 1]));
    }
    assert!(r.validate().is_err());
    let mut r = base.clone();
    r.trials = 513;
    assert!(r.validate().is_err());
    let mut r = base;
    r.seed = 0;
    assert!(r.validate().is_err());
}

#[test]
fn run_id_validation() {
    assert!(validate_run_id("bt_1-A").is_ok());
    assert!(validate_run_id("").is_err());
    assert!(validate_run_id("a/b").is_err());
    assert!(validate_run_id(&"a".repeat(MAX_RUN_ID_LEN + 1)).is_err());
}

#[test]
fn oversized_fields_and_malformed_params_are_rejected() {
    use tantra_agent_core::run_jobs::MAX_TEXT_FIELD_LEN;
    let long = "x".repeat(MAX_TEXT_FIELD_LEN + 1);
    let bt: tantra_agent_core::BacktestJobRequest = serde_json::from_value(serde_json::json!({
        "strategy": long, "universe": "NIFTY50", "start": "2026-01-01",
        "end": "2026-02-01", "seed": 7
    }))
    .expect("parse");
    assert!(bt.validate().is_err());

    let sw: tantra_agent_core::SweepJobRequest = serde_json::from_value(serde_json::json!({
        "strategy": "s", "params": {"fast": [5, 20]}, "trials": 4, "seed": 7
    }))
    .expect("parse");
    assert!(sw.validate().is_err(), "a range must be [low, high, step]");

    let ok: tantra_agent_core::SweepJobRequest = serde_json::from_value(serde_json::json!({
        "strategy": "s", "params": {"fast": [5, 20, 5]}, "trials": 4, "seed": 7
    }))
    .expect("parse");
    assert!(ok.validate().is_ok());
}
