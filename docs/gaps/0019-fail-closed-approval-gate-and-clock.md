# 0019 — Job scheduler wall-clock reads in stores and memory (fail-open gate closed)

**Status**: open
**Filed**: 2026-11-23 — workspace design review (root plan 0021) · **Kind**: design-flaw · **Severity**: medium
**Plan**: [0021](../plans/0021-design-review-2026-11.md)

## What's stubbed or hardcoded

Fail-open gate closed 2026-12-03 (root gap 0013 / ADR 0008): `JobScheduler<G>` has no default gate, the auto-approving gate is `AutoApproveGate` behind `cfg(any(test, feature = "testing"))`, and `JobSpec::new_at(.., now)` isolates the one clock read in `JobSpec::new`. Still open (narrowed):

- `crates/tantra-agent-core/src/jobs/sqlite_store.rs:237`, `jobs/memory_store.rs:93` and `memory/mod.rs:104` call `Utc::now()` inside the library; `ref_store.rs` likewise. `JobSpec::new` keeps its signature because callers in tantra-runtime-jobs, tantra-runtime-api-rest and tantra-ui use it.

## Why

A caller who writes `JobScheduler::<_>::default()` or `permissive()` auto-approves model-created jobs, including `trade-intent` jobs queued by `FeedTradeIntentSink`, which relies on `ApprovalPolicy::Manual`. The default is fail-open, contrary to the fail-closed posture in `.agents/rules/security-and-secrets.md` §1 and the untrusted-AI principle.

## How to close it

1. Thread the injected `Clock` into the stores and `RefStore` (and `memory/mod.rs`); migrate `JobSpec::new` callers to `new_at` in tantra-runtime-jobs, tantra-runtime-api-rest and tantra-ui, then retire `JobSpec::new`.

**Verification**: test in `crates/tantra-agent-core/tests/` that a `trade-intent` job is never approved by a scheduler built from production constructors; deterministic-clock tests for job ids and stores; `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `make check`, targeted `cargo test -p tantra-agent-core --profile prod`, `make prod`.

## Related

- Root gap 0013 (risk/approval gating must be single and fail-closed).
- 0012 (closed 2026-11-28): the chat-side approval boundary.
