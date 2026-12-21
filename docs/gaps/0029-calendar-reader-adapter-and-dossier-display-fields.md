# 0029 — Dossier producers leave the display fields empty

**Status**: open (narrowed 2026-12-21) · **Severity**: medium
**Area**: dossier producers in `tantra-agent-research` and the publish path

The calendar half of this gap is withdrawn: `CalendarReader` reads scheduled economic events, not trading days, so it is not a duplicate of `TradingCalendar`.

## What's stubbed or hardcoded

`ResearchDossier` has had optional display fields since core schema v17 (instrument weights before and after, per-candidate validation and marginal risk, projection path, TWRR and benchmark, option lot cost and margin split). No producer fills them. The web dossier views show "not in dossier", and `tantra-risk` passes `None`.

## How to close it

1. Fill each field from data the producer already has. Leave a field empty only when its source is really unavailable; never invent a value.
2. Update the golden dossiers.
3. `tantra-ui-web`: check that the views show the fields.

**Verification**: golden dossier tests; `dependency_rules`; `make prod`.
