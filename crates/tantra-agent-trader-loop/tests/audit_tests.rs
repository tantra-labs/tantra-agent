//! Trader loop decision-audit tests (gap 0011, gap 0021).

use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use rust_decimal_macros::dec;
use tantra_agent_llm::{LlmError, LlmProvider};
use tantra_agent_replay::{
    ChainedLlmAuditRecord, DecisionAuditKey, DecisionAuditReader, DecisionAuditWriter,
    InMemoryDecisionAuditStore, LlmAuditRecord, ReplayError, RiskOutcome,
};
use tantra_agent_trader_loop::{SamplingFingerprint, TraderConfig, TraderError, TraderLoop};
use tantra_core::{
    AlgoId, Decision, Exchange, InstrumentId, OrderSide, Price, PriceBand, Quantity,
};
use tantra_risk::{OtrConfig, RiskEngine, RiskLimits, RiskRefusal};

struct MockLlm {
    algo: &'static str,
}

#[async_trait]
impl LlmProvider for MockLlm {
    fn model_name(&self) -> &str {
        "mock"
    }

    async fn generate(&self, _prompt: &str) -> Result<(String, Decision), LlmError> {
        Ok((
            "{}".to_string(),
            Decision::PlaceOrder {
                instrument: InstrumentId::try_new(Exchange::Nse, "TCS").expect("instrument"),
                side: OrderSide::Buy,
                qty: Quantity::try_new(dec!(20)).expect("qty"),
                price_limit: Some(Price::try_new(dec!(3500)).expect("price")),
                algo_id: AlgoId::new(self.algo),
                rationale: None,
            },
        ))
    }

    fn context_window(&self) -> usize {
        4096
    }
}

struct FailingWriter;

#[async_trait]
impl DecisionAuditWriter for FailingWriter {
    async fn append_decision(
        &self,
        _record: LlmAuditRecord,
    ) -> Result<ChainedLlmAuditRecord, ReplayError> {
        Err(ReplayError::Io("disk full".to_string()))
    }

    async fn record_risk_outcome(
        &self,
        _record_hash: [u8; 32],
        _evaluated_at: DateTime<Utc>,
        _outcome: RiskOutcome,
    ) -> Result<(), ReplayError> {
        Err(ReplayError::Io("disk full".to_string()))
    }
}

fn now() -> DateTime<Utc> {
    "2026-11-28T09:15:00Z".parse().expect("ts")
}

fn sampling() -> SamplingFingerprint {
    SamplingFingerprint {
        temperature: dec!(0),
        seed: 42,
    }
}

fn trader(algo: &'static str, writer: Arc<dyn DecisionAuditWriter>) -> TraderLoop {
    TraderLoop::new(TraderConfig {
        name: "t".to_string(),
        universe: vec!["TCS".to_string()],
        llm: Arc::new(MockLlm { algo }),
        risk_limits: RiskLimits::default(),
    })
    .with_decision_audit(writer, sampling())
}

fn engine() -> RiskEngine {
    let mut e = RiskEngine::new(RiskLimits::default(), OtrConfig::default());
    e.register_algo_by(
        &tantra_risk::OperatorId::service("test"),
        &tantra_core::AlgoId::new("ALGO_01"),
        chrono::Utc::now(),
    );
    e
}

#[tokio::test]
async fn passed_decision_records_passed_outcome() {
    let store = Arc::new(InMemoryDecisionAuditStore::new());
    let t = trader("ALGO_01", store.clone());
    let mut e = engine();
    t.run(&mut e, now()).await.expect("run ok");
    let entry = store
        .find_decision(DecisionAuditKey::Sequence(0))
        .await
        .expect("find")
        .expect("some");
    assert!(entry.chain_verified && entry.prompt_verified);
    assert_eq!(entry.chained.record.seed, 42);
    assert_eq!(entry.risk.expect("risk").outcome, RiskOutcome::Passed);
}

#[tokio::test]
async fn refused_decision_records_refusal() {
    let store = Arc::new(InMemoryDecisionAuditStore::new());
    let t = trader("NOPE", store.clone());
    let mut e = engine();
    assert!(t.run(&mut e, now()).await.is_err());
    let entry = store
        .find_decision(DecisionAuditKey::Sequence(0))
        .await
        .expect("find")
        .expect("some");
    assert!(matches!(
        entry.risk.expect("risk").outcome,
        RiskOutcome::Refused {
            refusal: RiskRefusal::AlgoNotRegistered { .. }
        }
    ));
}

#[tokio::test]
async fn audit_failure_fails_closed_before_risk_check() {
    let t = trader("NOPE", Arc::new(FailingWriter));
    let mut e = engine();
    let res = t.run(&mut e, now()).await;
    assert!(matches!(res, Err(TraderError::Audit(_))));
    assert_eq!(e.total_refusals(), 0);
}

#[tokio::test]
async fn validation_failure_is_not_recorded_as_a_risk_refusal() {
    let store = Arc::new(InMemoryDecisionAuditStore::new());
    // An empty algo id fails closed-grammar validation before the risk gate runs.
    let t = trader("", store.clone());
    let mut e = engine();
    assert!(t.run(&mut e, now()).await.is_err());
    assert_eq!(e.total_refusals(), 0, "the risk gate must not have run");
    let entry = store
        .find_decision(DecisionAuditKey::Sequence(0))
        .await
        .expect("find")
        .expect("some");
    assert!(matches!(
        entry.risk.expect("risk").outcome,
        RiskOutcome::ValidationFailed { .. }
    ));
}

#[tokio::test]
async fn run_with_context_records_market_context_and_enforces_price_band() {
    let store = Arc::new(InMemoryDecisionAuditStore::new());
    let t = trader("ALGO_01", store.clone());
    let mut e = engine();
    let band = PriceBand::try_new(
        Price::try_new(dec!(3000)).unwrap(),
        Price::try_new(dec!(3400)).unwrap(),
        Price::try_new(dec!(3200)).unwrap(),
    )
    .unwrap();
    let ctx_json = r#"{"symbol":"TCS","ltp":"3200"}"#;

    // Order price 3500 exceeds upper circuit 3400 -> ValidationFailed with recorded context.
    let err = t
        .run_with_context(
            &mut e,
            now(),
            ctx_json,
            Some(Price::try_new(dec!(3200)).unwrap()),
            Some(&band),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, TraderError::Decision(_)), "{err:?}");

    let entry = store
        .find_decision(DecisionAuditKey::Sequence(0))
        .await
        .expect("find")
        .expect("some");
    assert_eq!(entry.chained.record.market_context_json, ctx_json);
    assert!(matches!(
        entry.risk.expect("risk").outcome,
        RiskOutcome::ValidationFailed { .. }
    ));
}
