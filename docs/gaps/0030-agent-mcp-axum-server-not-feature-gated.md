# 0030 — `tantra-agent-mcp` pulls `axum` unconditionally into client-only consumers

**Status**: open (2026-12-20)
**Area**: `tantra-agent-mcp` (`Cargo.toml` `axum` dependency) · **Severity**: medium
**Plan**: root plan 0026 Ph 5.3 (`tantra-app` features `tui`/`serve`) · **Consumer**: `tantra-ui` `tantra-app`

## What's stubbed or hardcoded

`tantra-agent-mcp/Cargo.toml` lists `axum.workspace = true` as a normal dependency, so any consumer of the MCP crate
gets `axum`/`tower`/`hyper` even when it only needs the MCP client. `tantra-app` builds with
`--no-default-features` (and `--features tui`) still show `axum v0.7.9` in `cargo tree`, with `tantra-agent-mcp` as the
sole pulling edge (`cargo tree -i axum -p tantra-app --no-default-features --features tui -e normal`).
Plan 0026 Ph 5.3 requires CLI/TUI to avoid Axum unless `--features serve`.

## How to close it

1. Put the MCP HTTP/SSE server behind a `server` cargo feature (`axum = { workspace = true, optional = true }`); keep the client default.
2. Enable `server` only where the server is hosted (`tantra-runtime`, `tantra-app` `serve`).
3. Verify `cargo tree -i axum -p tantra-app --no-default-features -e normal` reports no match in `tantra-ui`.

**Verification**: `cargo check -p tantra-agent-mcp --no-default-features --profile prod`; the `cargo tree` check above; `make prod`.
