# 0027 — No production producer of data refs; the ref store is not session-scoped and never expires

**Status**: open
**Area**: `tantra-agent-core` (`ref_store.rs` `DataReferenceStore`), `tantra-agent-mcp` (`server.rs`: `publish_research_dossier`, `read_result`, `call_tool_in_session`) (high)
**Found**: 2026-11-30, while grounding `tantra-runtime` gap 0045 item 2 (now `tantra-runtime` gap 0049)

## What's missing

1. **No producer.** `DataReferenceStore::export` is called only from tests and from its own
   `FromIterator` impl. No production tool writes a ref. Yet the `publish_research_dossier` tool
   text ("data_ref_ids must resolve in this MCP session (tantra_read_result refs)") and
   `tantra_agent_core::prompt` `specialists.rs` both tell the model to cite `tantra_read_result` ref ids.
   In production, any dossier that cites `data_ref_ids` is therefore refused as `UnbackedClaim`.
2. **Not session-scoped.** The store is one `Arc<RwLock<HashMap<uri, RefEntry>>>` per `McpServer`.
   The runtime composes a single `McpServer` for `/api/v2/mcp` and for chat quant tools
   (`register_quant_chat_tools`), so a ref resolves for every session and caller on that server.
   `RefEntry` has no session field.
3. **No expiry.** `resolve` is a plain lookup, although its doc says "unknown or has expired".
   `created_at` comes from `Utc::now()` inside `tantra-agent-core`, a zero-clock crate.
4. **Sessions dropped.** `call_tool_in_session` forwards the session only to
   `publish_research_dossier` and `get_research_dossier`. Every other tool, `tantra_read_result`
   included, goes through `call_tool` without one.

## Why

Plan 0022 defined the ref-backed receipt contract before any tool exported its results as refs.

## How to close it

1. Add `RefEntry { session: Option<SessionId>, expires_at: DateTime<Utc>, .. }`.
   - `export_in_session(session, id, data, now, ttl)` takes an injected clock, using the
     `jobs::scheduler::Clock` pattern.
   - `resolve_in_session(session, uri, now)` returns a ref only to the session that exported it
     and before it expires.
   - Prune expired entries on write, and bound the store's size.
2. Choose the producers: which tool results become refs (quant tool outputs, `tantra_read_result`
   pages, …), and with what TTL. Thread `Option<SessionId>` through `call_tool_in_session` to them.
3. `publish_research_dossier` resolves with `resolve_in_session`. Then complete `tantra-runtime`
   gap 0049: attest the resolved refs to `DossierSinkPort`.
4. Tests:
   - a ref exported in session A does not resolve in session B, or after it expires;
   - a producer tool's output resolves in its own session.
