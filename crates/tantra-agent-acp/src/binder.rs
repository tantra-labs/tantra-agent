//! Hook for hosts to bind ACP sessions to the connection's authenticated caller.

use async_trait::async_trait;
use tantra_agent_core::{SessionId, SessionScope};

/// Per-connection session binding supplied by the host (R1: the runtime implements it).
#[async_trait]
pub trait SessionBinder: Send + Sync {
    /// Scope new sessions are stored under (the connection's caller/workspace).
    fn scope(&self) -> SessionScope;
    /// Bind `session` to the connection's caller; `false` refuses the session.
    async fn bind(&self, session: SessionId) -> bool;
    /// Release a binding made by `bind`.
    async fn release(&self, session: SessionId);
}
