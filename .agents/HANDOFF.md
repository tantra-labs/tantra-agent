# HANDOFF — tantra-agent

**Status** (2026-12-29): `main`; REST/MCP clients regenerated from `tantra-runtime/.../schema/openapi.v2.json` (latest `6f97f64`, `GET /api/v2/session`); LLM and MCP HTTP clients route through `EgressConfig` (plan 0028 Phase C, `f2b3e58`). Root plan 0027 code items done; remaining step 8 items need the operator.

## Phase / Slice Status
Open docs (the only open work):
- **Plan 0023** (root plan 0037 step 53, Phase P4): gaps 0031 (deferred tools, `prev:` chaining, Provenance) and 0032 (read/write split, MCP read-only/kill switch, expiring proposals). Done for chat (2026-12-31): 0031 item 2 (`EvidenceStore` `prev:` chaining) and item 1 (Progressive disclosure default + built-in `tantra_load_tools`). Next: 0031 item 3 (Provenance/projections), then 0032, then the MCP deferred `tools/list`; 0032 proposals and `runtime_ops.rs` wait on runtime plan 0020.
- **Gap 0030** (`docs/gaps/`): AI strategy builder, bulk technicals, temp portfolio and trial scratchpad tools; owned by root plan 0035 (`0027` §4). Scope: `tantra-agent-core`, `-chat-tools`, `-mcp`, `-chat`.
- **Plan 0019** (`docs/plans/`): unified ACP agent protocol for TUI/web/CLI. Phases 0-2 done; Phase 3 done for the TUI, `tantra ask` remaining; Phases 4-6 open.
- **Plan 0012**: 14-persona desk roster (Prism + Fincept). Design only, no code landed; UI wiring is `tantra-ui` plan 0007.
- **Plan 0007**: MCP ecosystem master guide (active, long-running; Phase 16 SSE shipped, Tracks 1-5 tool surface shipped).

Done (one line each; see git history): plan 0022 quant ports, `UnifiedToolCatalog`, `DossierSinkPort`, `AgentSpec` specialists (`a2a7e7a`..`aee953d`); multimodal chat plumbing (`MessagePart::Image`); chat catalogue 32 read-only + alert + trade + strategy tools; Track 4 analytics engines; MCP stdio client; `_jq` filter; `tantra mcp` gateway.

## Decisions & Discoveries
- Dependency rules R1/R4 have no exceptions since `0c42bd2`; compute engines are injected through `quant_ports` (`docs/design/architecture.md` §2). Never weaken `dependency_rules.rs`.
- Chat catalogue size is pinned by `test_total_read_only_catalogue_count`; flat registry stands (revisit at ~40). `ToolRisk::LocalWrite` triggers the Interactive permission prompt and serial execution.
- Port semantics: `OptionContract.option_type` is "CE"/"PE"; list caps default 20 / max 50; news `instruments` are free-form tags, filings instruments canonical; chain cap 500.
- Stubs stay `PortError::unavailable` citing provider gaps; new chat-tool categories need a provider-repo gap before tool code.
- Clippy (rust-1.97): use `is_none_or`, not `map_or(true, ..)`.
- Live GGUF tests (`candle_gguf_tests::test_live_zenfinance_*`) are `#[ignore]`d (2 GB model, minutes of inference); run with `-- --ignored`.

## Immediate Next Step
- Plan 0023 (gap 0031 item 3). Then gap 0030 (root plan 0035), then plan 0019 Phase 3 remainder (`tantra ask` on ACP) and Phases 4-6.

## Operating Invariants
- Profile `prod` only: `make -C tantra-agent check|test|prod`; `make prod` before finishing a Rust turn.
- Tests in `tests/` only; zero floats (`rust_decimal::Decimal`); AI output is untrusted (closed `Decision`).
- `cargo fmt --check`; `cargo clippy --workspace --all-targets --profile prod -- -D warnings`.
- Gap/plan numbers are per-repo, sequential, never reused.
