//! ACP (Agent Client Protocol) server and client for the Tantra chat agent.

pub mod agent;
pub mod binder;
pub mod catalog;
pub mod client;
pub mod error;
pub mod meta;

pub use agent::{AgentHost, DEFAULT_SESSION_IDLE_TTL, serve, serve_with_idle_ttl};
pub use binder::SessionBinder;
pub use catalog::{CatalogError, ModelCatalog, ModelInfo, StaticCatalog};
pub use client::{
    AcpClient, ClientEvent, ClientOptions, connect_embedded, connect_stdio, connect_ws,
};
pub use error::AcpError;
