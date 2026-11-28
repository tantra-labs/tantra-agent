# 0020 — MCP `evaluate_metrics` computes on `f64` and parses `risk_free_rate` / `pnl` as floats

**Status**: open
**Filed**: 2026-11-28 — split out of [0011](README.md#closed-gaps) item 3 · **Kind**: rule-violation · **Severity**: medium

## What's stubbed or hardcoded

- `crates/tantra-agent-mcp/src/tools.rs` `MetricsCalculatorService::compute` reads `pnl`, `price`, `quantity` and `config.risk_free_rate` with `as_f64()` (`risk_free_rate` defaults to `0.06`) and computes Sharpe, Sortino, max drawdown, DSR and PBO on `f64`.
- `otr` is hardcoded to `1.0` and PBO is a heuristic derived from DSR, not a CSCV estimate.

## Why

PnL and rates are financial values; `.agents/rules/interface-first-and-modularity.md` §2.3 forbids `f64` on them. The hardcoded OTR and heuristic PBO are presented as computed statistics.

## How to close it

1. Accept `pnl` / `risk_free_rate` as decimal strings and keep money in `Decimal`; compute ratio statistics through the existing `tantra-agent-analytics` validation helpers.
2. Either compute OTR from order/fill counts supplied in the trade log or omit it; replace the PBO heuristic with the analytics CSCV implementation or drop the field.

**Verification**: negative test that a JSON number `pnl` is rejected; golden vector for a fixed trade log; targeted `cargo test -p tantra-agent-mcp --profile prod`.
