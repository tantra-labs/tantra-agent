//! Runs the Tantra MCP quantitative server over stdio (JSON-RPC 2.0).

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut server = tantra_agent_mcp::McpServer::new();
    if let Some(client) = tantra_agent_mcp::RuntimeLibraryClient::discover() {
        let client = std::sync::Arc::new(client);
        server = server
            .with_library_port(client.clone())
            .with_loop_port(client.clone())
            .with_run_job_port(client);
    }
    if let Ok(url) = std::env::var("TANTRA_DECISION_AUDIT_DB")
        && !url.trim().is_empty()
    {
        match tantra_agent_replay::SqliteDecisionAuditStore::connect(url.trim()).await {
            Ok(s) => server = server.with_decision_audit_reader(std::sync::Arc::new(s)),
            Err(e) => eprintln!("decision audit store disabled: {e}"),
        }
    }
    let server = std::sync::Arc::new(server);
    tantra_agent_mcp::run_stdio_server(server).await?;
    Ok(())
}
