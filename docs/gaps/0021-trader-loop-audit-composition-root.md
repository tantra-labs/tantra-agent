# 0021 — No composition root runs a `TraderLoop` with the decision audit writer attached

**Status**: open
**Filed**: 2026-11-28 — follow-up of gap 0011 (closed) · **Kind**: missing-wiring · **Severity**: medium

## What's stubbed or hardcoded

- `TraderLoop::with_decision_audit` (`crates/tantra-agent-trader-loop/src/lib.rs`) records every decision and its risk outcome into a `DecisionAuditWriter`, fail-closed. Nothing in production constructs a `TraderLoop` at all, so no audit records are written and MCP `explain_decision` (reading `TANTRA_DECISION_AUDIT_DB`) answers `NotFound` for every key.
- The audited `run()` records `market_context_json` as `"{}"`: the loop has no market context to pass yet (`run_decision(None, None)`).
- The `SamplingFingerprint` (temperature, seed) must be supplied by the operator because `LlmProvider` does not expose its sampling settings.

## Why

The audit pipeline exists end to end in tests only. Until a runtime actor drives the trader loop, there is nothing to explain.

## How to close it

1. In `tantra-runtime` (the composition root), build the trader-loop actor with `SqliteDecisionAuditStore::connect(<same path as TANTRA_DECISION_AUDIT_DB>)` as its writer and the provider's configured temperature/seed.
2. Pass the reference price / price band the actor holds into the loop and record them as `market_context_json`.
3. Optionally expose sampling settings on `LlmProvider` so the fingerprint is not operator-supplied.

**Verification**: runtime integration test that one actor turn produces a record `explain_decision` can read back by sequence number.
