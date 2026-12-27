//! Outbound HTTP egress configuration for LLM and MCP clients (Plan 0028 Phase C).
//!
//! Centralizes `reqwest::Client` construction so every outbound HTTP client in
//! `tantra-agent` enforces [`tantra_core::EgressConfig`] (`bind_addr`,
//! `proxy_url`, `no_proxy`) and never silently inherits ambient proxy env vars.

use std::time::Duration;

use tantra_core::{EgressConfig, EgressError};

/// Configure a [`reqwest::ClientBuilder`] enforcing [`EgressConfig`] and an optional `timeout`.
pub fn http_client_builder(
    config: &EgressConfig,
    timeout: Option<Duration>,
) -> Result<reqwest::ClientBuilder, EgressError> {
    config.validate()?;

    let mut builder = reqwest::Client::builder();

    if let Some(t) = timeout {
        builder = builder.timeout(t);
    }

    if let Some(addr) = config.bind_addr {
        builder = builder.local_address(addr);
    }

    if let Some(proxy_url) = &config.proxy_url {
        let mut proxy = reqwest::Proxy::all(proxy_url.expose_secret())
            .map_err(|e| EgressError::InvalidConfig(format!("invalid proxy_url: {e}")))?;
        if !config.no_proxy.is_empty() {
            let no_proxy = reqwest::NoProxy::from_string(&config.no_proxy.join(","));
            proxy = proxy.no_proxy(no_proxy);
        }
        builder = builder.proxy(proxy);
    } else {
        // Explicit EgressConfig is authoritative; ignore ambient HTTP_PROXY env vars.
        builder = builder.no_proxy();
    }

    Ok(builder)
}

/// Build a [`reqwest::Client`] enforcing [`EgressConfig`] and an optional `timeout`.
pub fn build_http_client(
    config: &EgressConfig,
    timeout: Option<Duration>,
) -> Result<reqwest::Client, EgressError> {
    http_client_builder(config, timeout)?
        .build()
        .map_err(|e| EgressError::CheckFailed(format!("failed to build HTTP client: {e}")))
}
