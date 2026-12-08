# 0021 — Wire `TraderLoop` with `DecisionAuditWriter` in `tantra-runtime`

**Status**: open (narrowed 2026-12-08)
**Filed**: 2026-11-28 — follow-up of gap 0011 (closed) · **Kind**: missing-wiring · **Severity**: medium

## Shipped Slices

- **2026-11-28**: `TraderLoop::with_decision_audit` records decisions and `RiskOutcome` fail-closed (`audit_tests`).
- **2026-12-08** (`477b333`): Added `TraderLoop::run_with_context(reference_price, price_band)` so callers ground `market_context_json` with typed `Price` / `PriceBand` values rather than `"{}"`.

## Remaining Scope

- `tantra-runtime` (Wave 3) does not yet compose a production `TraderLoop` actor wired with `SqliteDecisionAuditStore::connect(<TANTRA_DECISION_AUDIT_DB>)`, live reference `Price`/`PriceBand`, and operator-configured `SamplingFingerprint` (or `LlmProvider` sampling settings).

## How to Close

1. In `tantra-runtime`, build the trader-loop actor using `SqliteDecisionAuditStore` on `TANTRA_DECISION_AUDIT_DB` and invoke `TraderLoop::run_with_context`.
2. Add a `tantra-runtime` integration test verifying an actor turn emits an audit entry readable by MCP `explain_decision`.
