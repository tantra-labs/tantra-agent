# 0017 — ACP host: sessions never freed, in-memory store, no caller scoping, divergent system prompt

**Status**: open — caller-binding slice and caller-scoped `session/load` done 2026-12-01 (see below); items 1, 3 and 4 remain
**Filed**: 2026-11-23 — workspace design review (root plan 0021) · **Kind**: design-flaw · **Severity**: medium
**Plan**: [0021](../plans/0021-design-review-2026-11.md)

## What's stubbed or hardcoded

- `crates/tantra-agent-acp/src/agent.rs:42,163-185`: sessions live in `Arc<Mutex<HashMap>>`. `max_sessions` is enforced on `session/new`, but there is no `.remove`, no close and no idle TTL. After 16 (`crates/tantra-agent-acp/src/bin/tantra-acp.rs:65`) `session/new` calls the host refuses everyone until restart.
- `crates/tantra-agent-acp/src/bin/tantra-acp.rs:60-66`: `InMemorySessionStore`, a one-line hard-coded `SYSTEM_PROMPT` (not the `tantra_agent_core::prompt` personas) and `create_strategy_tools(None)` (stub runner). History lives in `SessionState` and is lost on restart.
- `crates/tantra-agent-acp/src/agent.rs:188-206`: no authenticated caller; any peer on the connection can drive any session id. `grants` (`allow_always`) are persisted in the session map without audit.
- `tantra-runtime/crates/tantra-runtime-api-rest/Cargo.toml:27` embeds this host, so the same limits apply server-side.

## Why

A slot leak is a trivial denial of service. In-memory history is not restart-safe or horizontally scalable, violating `.agents/rules/scalability-and-concurrency.md` §4 for any hosted use.

## How to close it

1. Handle `session/close`, add an idle-TTL sweeper task and a `Drop` guard on connection end.
2. Give `AgentHost` a `SessionStore` backed by runtime persistence (`tantra-runtime-persistence/src/sessions.rs` already exists), keyed by `(caller_id, session_id)`.
3. Build the system prompt from `tantra_agent_core::prompt`.
4. Audit `allow_always` grants (who granted which tool, when).

### Caller-binding slice (decided 2026-12-01, root plan 0024 Phase 4 / `tantra-ui-web` gap 0089) — done 2026-12-01

Covers item 2 and the "no authenticated caller" bullet; items 1 (beyond per-connection cleanup), 3 and 4 stay open.

- `tantra-agent-acp` gains a `SessionBinder` port (`scope() -> SessionScope`, `async bind(SessionId) -> bool`, `async release(SessionId)`); `serve(host, reader, writer, binder: Option<Arc<dyn SessionBinder>>)`. The stdio binary passes `None` and behaves as today.
- With a binder, `session/new` mints a `tantra_agent_core::SessionId`, creates it in `host.store` under `binder.scope()` (so the turn's messages persist where `/ws/chat` sessions do), binds it, and uses its UUID as the ACP session id. `session/prompt` passes `Some(session_id)` to `run_turn`, so tools see the session (caller-scoped portfolio tools stop refusing). Every binding is released when the connection ends.
- `tantra-runtime` (`chat.rs` `acp_ws_handler`, gap 0043 item 7) implements the binder over `SessionCallers` with `chat_scope_name(caller, ?workspace)`, refusing workspaces containing `/` like `/ws/chat`.

- `session/load` (2026-12-01): on bound connections only (`loadSession` is advertised then). The id is reserved under the sessions lock before any I/O; the stored session must be in the binder's scope and not archived (every refusal is the same "session not found"); it is bound, its history restored and its user/assistant text replayed as `session/update` chunks.

**Verification**: test in `crates/tantra-agent-acp/tests/` with a fake client that opens 17 sessions, closing some, and asserts slots are reclaimed; cross-caller session access is rejected; `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `make check`, targeted `cargo test -p tantra-agent-acp --profile prod`, `make prod`.

## Related

- Plan [0019](../plans/0019-unified-acp-agent-protocol.md) covers the protocol, not session lifecycle.
- 0012 (closed 2026-11-28): grant semantics for `allow_always`.
- [0013](0013-llm-context-budget-retries-cost.md): history growth.
