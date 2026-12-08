# 0029 — `CalendarReader` is not a `TradingCalendar` adapter; dossier producers omit display fields

**Status**: open (2026-12-08)
**Area**: `tantra-agent-chat-tools` (`CalendarReader`), dossier producers · **Severity**: medium
**Plan**: root plan 0026 (Wave 1 follow-up) · **Providers**: `tantra-core` 0006, 0013

## What's stubbed or hardcoded

1. `CalendarReader` in `tantra-agent-chat-tools` keeps its own calendar port instead of the canonical core `TradingCalendar` (core 0006 step 2).
2. Dossier producers (agent-research / publish path) do not fill the new core 0013 display fields (per-instrument weights, per-candidate validation/risk, SIP projection path, option lot/margin split). `tantra-ui-web` gap 0088 therefore keeps "not in dossier" placeholders.

## How to close it

1. Make `CalendarReader` an adapter over `Arc<dyn TradingCalendar>`; the runtime composition root (runtime gap 0026) injects the concrete calendar. Agent crates keep R1-R4 (no concrete wiring).
2. Fill every core 0013 field in the dossier producers; leave a field empty only when the source is genuinely unavailable (never fabricate). Golden dossier vectors updated.
3. Once landed, `tantra-ui-web` 0088 drops its placeholders.

## Verify

`cargo fmt --check`; `cargo clippy --workspace --all-targets --profile prod -- -D warnings`; `-p tantra-agent-chat-tools` and `-p tantra-agent-chat --test dependency_rules` under `--profile prod`; `make prod`.

## Dependencies

`tantra-core` 0006 (consumer step 2), `tantra-core` 0013; consumer `tantra-ui-web` 0088; wiring in `tantra-runtime` 0026.
