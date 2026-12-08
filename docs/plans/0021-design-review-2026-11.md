# 0021 — tantra-agent design review (2026-11): untrusted-AI boundary, honest tools, context budgets & MCP/ACP hardening

**Status**: Partial — Phases A & B, C1–C2, C4, and R1–R3 Implemented in `tantra-agent` (`2773d26`, `b133cbe`, `944cc19`, `477b333`); Remaining Runtime Composition Items Tracked Below
**Scope**: `tantra-agent` · **Umbrella**: root `docs/plans/0021-workspace-design-review-2026-11.md`

## Shipped in `tantra-agent` (2026-11-28 .. 2026-12-08)

- **Gaps Closed (`0011`–`0018`, `0020`, `0024`, `0027`, `0028`)**: Honest stub gating + `TradeRisk::Trade` + `OpenAiCompatibleProvider` secret redaction & byte caps + `ContextBudget`/`RetryingProvider`/`FallbackProvider` + `<<<TANTRA_TOOL_RESULT>>>` trust spotlighting/tainting + `McpAuth` session-bound HTTP/SSE + ACP `session/close` & idle-TTL & media + validated Python/Typst codegen & comment-stripping verifier + `Decimal` `evaluate_metrics` (OTR & CSCV PBO) + progressive tool disclosure + session-scoped TTL `DataReferenceStore`.
- **R1 (`b133cbe`)**: `dependency_rules.rs` checks the full transitive runtime dependency graph (`cargo metadata`) for Rules R1–R5 and enforces stdlib I/O deny-list over `tantra-agent-tools/src`.
- **R2 (`477b333`)**: Unified `MetricsCalculatorService` over `tantra-core` + `tantra-agent-analytics` in `Decimal` and routed quant/chat tools through `UnifiedToolCatalog`.
- **R3 (`b133cbe`, `477b333`)**: Removed `Default` from `ToolTraits`, classified `strategy_loop_eval`/`strategy_loop_sweep` as `ToolRisk::Execute`, and split pure `ManifestGenerator::render_all` in `frontier.rs`.
- **C4 (`2773d26`)**: Added `PROMPT_TEMPLATE_VERSION`, `PromptHash::compute_versioned`, and `PromptTemplate::replay_hash` for versioned replay keys.

## Remaining Scope (Downstream / `tantra-runtime` Composition)

1. **Gap [0019](../gaps/0019-fail-closed-approval-gate-and-clock.md)**: Migrate remaining `JobSpec::new` callers in `tantra-runtime` and `tantra-ui` to `JobSpec::new_at`, then remove `JobSpec::new`.
2. **R1 runtime mirror**: Add the mirrored resolved-graph dependency test in `tantra-runtime` (`tantra-runtime-api` -> `tantra-agent-chat-tools`).
3. **Phase C3 (server operations)**: Add readiness, metrics, per-turn tracing spans, and graceful shutdown drain when mounting HTTP/SSE `tantra-agent-mcp` in `tantra-runtime`.
4. **Phase C4 (durable chat audit)**: Persist structured chat-turn tool-call & permission-decision audit events into `tantra-runtime` durable audit storage.
