//! Tests for tantra-agent-trader-loop.

use std::sync::Arc;

use async_trait::async_trait;
use chrono::Utc;
use rust_decimal_macros::dec;
use tantra_agent_llm::{LlmError, LlmProvider};
use tantra_agent_trader_loop::{TraderConfig, TraderLoop};
use tantra_core::{AlgoId, Decision, Exchange, InstrumentId, OrderSide, Price, Quantity};
use tantra_risk::{OtrConfig, RiskEngine, RiskLimits};

struct MockLlm;

#[async_trait]
impl LlmProvider for MockLlm {
    fn model_name(&self) -> &str {
        "mock"
    }

    async fn generate(&self, _prompt: &str) -> Result<(String, Decision), LlmError> {
        Ok((
            "{}".to_string(),
            Decision::Hold {
                reason: Some("Mock hold".into()),
            },
        ))
    }

    fn context_window(&self) -> usize {
        4096
    }
}

#[test]
fn test_trader_loop_evaluates_decision_against_risk_engine() {
    let config = TraderConfig {
        name: "test_trader".to_string(),
        universe: vec!["TCS".to_string()],
        llm: Arc::new(MockLlm),
        risk_limits: RiskLimits::default(),
    };

    let trader = TraderLoop::new(config);
    let limits = RiskLimits {
        max_quantity_per_order: Some(Quantity::try_new(dec!(50)).unwrap()),
        ..RiskLimits::default()
    };

    let mut risk_engine = RiskEngine::new(limits, OtrConfig::default());
    risk_engine.register_algo_by(
        &tantra_risk::OperatorId::service("test"),
        &tantra_core::AlgoId::new("ALGO_01"),
        chrono::Utc::now(),
    );

    let valid_decision = Decision::PlaceOrder {
        instrument: InstrumentId::try_new(Exchange::Nse, "TCS").expect("instrument"),
        side: OrderSide::Buy,
        qty: Quantity::try_new(dec!(20)).unwrap(),
        price_limit: Some(Price::try_new(dec!(3500)).unwrap()),
        algo_id: AlgoId::parse("ALGO_01").expect("algo"),
        rationale: None,
    };

    let now = Utc::now();
    assert!(
        trader
            .evaluate_decision(&valid_decision, &mut risk_engine, now)
            .is_ok()
    );

    let oversized_decision = Decision::PlaceOrder {
        instrument: InstrumentId::try_new(Exchange::Nse, "TCS").expect("instrument"),
        side: OrderSide::Buy,
        qty: Quantity::try_new(dec!(100)).unwrap(),
        price_limit: Some(Price::try_new(dec!(3500)).unwrap()),
        algo_id: AlgoId::parse("ALGO_01").expect("algo"),
        rationale: None,
    };

    assert!(
        trader
            .evaluate_decision(&oversized_decision, &mut risk_engine, now)
            .is_err()
    );
}

#[tokio::test]
async fn test_trader_loop_run_wires_prompt_generate_validate_risk() {
    let config = TraderConfig {
        name: "test_trader".to_string(),
        universe: vec!["TCS".to_string()],
        llm: Arc::new(MockLlm),
        risk_limits: RiskLimits::default(),
    };

    let trader = TraderLoop::new(config);

    // The prompt reflects the loop name and universe.
    let prompt = trader.build_prompt();
    assert!(prompt.contains("test_trader"));
    assert!(prompt.contains("TCS"));

    let mut risk_engine = RiskEngine::new(RiskLimits::default(), OtrConfig::default());
    risk_engine.register_algo_by(
        &tantra_risk::OperatorId::service("test"),
        &tantra_core::AlgoId::new("ALGO_01"),
        chrono::Utc::now(),
    );

    let decision = trader.run(&mut risk_engine, Utc::now()).await.expect("run");
    assert_eq!(
        decision,
        Decision::Hold {
            reason: Some("Mock hold".into())
        }
    );

    // run_decision performs structural validation without the risk gate.
    let decision = trader.run_decision(None, None).await.expect("run_decision");
    assert_eq!(
        decision,
        Decision::Hold {
            reason: Some("Mock hold".into())
        }
    );
}
