# 0019 — Retire legacy unclocked `JobSpec::new` callers in downstream crates

**Status**: open (narrowed 2026-12-08)
**Filed**: 2026-11-23 — workspace design review (root plan 0021) · **Kind**: design-flaw · **Severity**: low
**Plan**: [0021](../plans/0021-design-review-2026-11.md)
**Checked against the code 2026-12-21**: Callers of `JobSpec::new` left outside tests: `tantra-ui/crates/tantra-app/src/jobs_runtime.rs` and `tantra-runtime` `actors/day_end.rs`.

## Shipped Slices

- **2026-12-03** (root gap 0013 / ADR 0008): `JobScheduler<G>` has no default gate, `AutoApproveGate` is gated behind `cfg(any(test, feature = "testing"))`, and `JobSpec::new_at(.., now)` isolates the single clock read in `JobSpec::new`.
- **2026-12-08** (`2773d26`): Eliminated all `Utc::now()` calls inside `InMemoryJobStore`, `JobStoreSqlite`, `MemoryEngine`, and `DataReferenceStore`; added `with_clock` / `connect_with_clock` and `record_run_at` / `remember_at` / `export_in_session` with epoch fallback when unclocked.

## Remaining Scope

- `crates/tantra-agent-core/src/jobs/spec.rs`: `JobSpec::new` retains its signature only because external crates (`tantra-runtime-jobs`, `tantra-runtime-api-rest`, `tantra-ui`) still call it instead of `JobSpec::new_at`.

## How to Close

1. Migrate all `JobSpec::new` callers in `tantra-runtime` and `tantra-ui` to `JobSpec::new_at(.., now)` and delete `JobSpec::new`.
2. Re-run `cargo fmt --check`, `cargo clippy --workspace --all-targets --profile prod -- -D warnings`, `make test`, and `make prod`.
