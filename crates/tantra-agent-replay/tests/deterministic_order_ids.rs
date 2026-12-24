//! Replayed decisions mint deterministic client order ids from the prompt seed.

use rust_decimal_macros::dec;
use tantra_agent_replay::PromptReplayer;
use tantra_core::{AlgoId, Decision, Exchange, InstrumentId, OrderSide, Quantity};

fn place_order() -> Decision {
    Decision::PlaceOrder {
        instrument: InstrumentId::try_new(Exchange::Nse, "RELIANCE").unwrap(),
        side: OrderSide::Buy,
        qty: Quantity::try_new(dec!(10)).expect("valid qty"),
        price_limit: None,
        algo_id: AlgoId::parse("ALGO-1").unwrap(),
        rationale: None,
    }
}

#[test]
fn same_seed_yields_identical_ids_and_different_seed_differs() {
    let d = place_order();
    let a = PromptReplayer::decision_to_orders(&d, "FB", "seed-a");
    let b = PromptReplayer::decision_to_orders(&d, "FB", "seed-a");
    let c = PromptReplayer::decision_to_orders(&d, "FB", "seed-b");
    assert_eq!(a.len(), 1);
    assert_eq!(a[0].client_order_id, b[0].client_order_id);
    assert_ne!(a[0].client_order_id, c[0].client_order_id);
    assert!(!a[0].client_order_id.is_nil());
}
