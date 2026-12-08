# 0013 — Screener, Universe, Alpha-Alerts & Watchlist MCP Tools

**Status**: Partial — Agent Ports & Tools Implemented (`2773d26`, `477b333` on 2026-12-08); Runtime Wiring Open

## 0. Executive Summary & Remaining Scope

All `tantra-agent` interfaces and tools for full-market screening, universe/classification/QVM lookup, Alpha-Alerts, and watchlists are implemented and verified:

- **Ports (`tantra-agent-core::screener_ports`, `2773d26`)**: `ScreenerPort`, `UniversePort`, `AlertRulePort`, `WatchlistPort` with unavailable defaults (never fake empties), keeping `tantra-agent-tools` sync/pure per Rule R3.
- **Chat tools (`tantra-agent-chat-tools::screener`, `477b333`)**: `CatalogScreenTool`, `AlphaAlertTool`, `WatchlistManageTool` registered in catalog (`unit_tests`, `screener_tools_tests`).
- **MCP tools (`tantra-agent-mcp`, `477b333`)**: 14 tools (`screen_catalog`, `metric_search`, `screen_run`, `universe_resolve`, `classification_lookup`, `qvm_score`, `alert_preset_list`, `alert_preset_subscribe`, `alert_rule_create|list|update|snooze|delete`, `alert_events_list`, `alert_digest_prefs`, `watchlist_create|list|add|remove`), including session-scoped `$tantra/ref` overflow in `screen_run` (`hardening_and_screener_tests`).

## Remaining Work (Upstream / Wave 3 Runtime)

- Wire concrete implementations of `ScreenerPort`, `UniversePort`, `AlertRulePort`, and `WatchlistPort` into `McpServer` and chat catalogs inside [`tantra-runtime` plan 0007](../../../tantra-runtime/docs/plans/0007-group-screener-alerts.md).
- Downstream roadmap tracker: [`docs/plans/0010`](../../../docs/plans/0010-screener-taxonomy-and-alerts.md).
