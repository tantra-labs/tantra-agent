# tantra-agent

**L3 Agent (Rust + Python).** Research loop, MCP server, prompt replayer, chat tools, Odysseus synthesizer.

## Invariants
* AI output is untrusted: parse into closed `tantra_core::Decision`; no shell, no risk bypass.
* Prompts/completions/seeds/temperatures SHA-256 hashed and archived for deterministic replay (regression tests required).
* Dependency rules R1-R4 enforced by `tantra-agent-chat/tests/dependency_rules.rs`; never weaken.
* MCP server exposes depth, indicators, account status, order tools.

## Required skills & rules
* Skills: `simplify` and `code-review` (reviewing subagent, after non-trivial implementation).
* Rules (`.agents/rules/`, read when touching matching files): build-discipline (`--profile prod`, `make prod` before finishing), testing-and-verification (tests only in `tests/`), architecture-and-coupling, interface-first-and-modularity, coding-and-ddd, scalability-and-concurrency, security-and-secrets.
* Always `gap-tracking` / `handoff-hygiene` when touching `docs/{gaps,plans}` or `HANDOFF.md`; `subagent-discipline` when delegating.
* Verify: `make -C tantra-agent check`, `make -C tantra-agent test`, `make -C tantra-agent prod`.
