# 0025 — Wire `tantra.jsonc` specialist registry and `CoordinationMode` in `tantra-runtime`

**Status**: open (narrowed 2026-12-08)
**Area**: `tantra-runtime` (Wave 3 orchestration wiring) · **Severity**: low
**Plan**: `0022` Phase B item 2 follow-up; root design [`0005`](../../../docs/design/0005-agent-orchestration-over-acp.md) §4.3 / P3

## Shipped Slices

- **2026-12-08** (`2773d26`, `b133cbe`): Implemented `DelegateTool`, `CoordinationMode::{Delegate, Inline}`, intersection tool-allowlist enforcement (`spec.tools ∩ host_tools`), child `CancellationToken` & non-escalating permissions, `AgentBudget` enforcement, and `OutputContract::validate_json` in `tantra-agent-core` and `tantra-agent-chat`, verified in `hardening_and_delegation_tests`.

## Remaining Scope

- Wire `tantra.jsonc` per-model `CoordinationMode` selection and specialist registry loading in `tantra-runtime` (Wave 3).

## How to Close

1. Load specialist definitions and `CoordinationMode` overrides from `tantra.jsonc` at runtime composition and mount `DelegateTool` / inline specs into ACP/chat hosts.
2. Add an end-to-end runtime test covering `Delegate` and `Inline` specialist routing.
