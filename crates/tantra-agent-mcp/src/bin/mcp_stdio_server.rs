//! Runs the Tantra MCP quantitative server over stdio (JSON-RPC 2.0).
//!
//! With `--runtime-url <url>` (or env `TANTRA_RUNTIME_URL`) the binary proxies to
//! the runtime's `/api/v2/mcp` (gap 0026), falling back to the in-process server
//! when the runtime is unreachable.

const USAGE: &str = "usage: mcp_stdio_server [--runtime-url <url>]";

fn parse_runtime_url() -> Result<Option<String>, String> {
    let mut url: Option<String> = None;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        if a == "--runtime-url" {
            url = Some(
                args.next()
                    .ok_or_else(|| "--runtime-url needs a value".to_string())?,
            );
        } else if let Some(v) = a.strip_prefix("--runtime-url=") {
            url = Some(v.to_string());
        } else {
            return Err(format!("unknown argument: {a}"));
        }
    }
    if url.is_none() {
        url = std::env::var("TANTRA_RUNTIME_URL").ok();
    }
    Ok(url.map(|u| u.trim().to_string()).filter(|u| !u.is_empty()))
}

fn env_nonempty(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|v| !v.trim().is_empty())
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let runtime_url = match parse_runtime_url() {
        Ok(u) => u,
        Err(e) => {
            eprintln!("{e}\n{USAGE}");
            std::process::exit(2);
        }
    };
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
    match runtime_url {
        Some(url) => {
            let token =
                env_nonempty("TANTRA_API_TOKEN").or_else(|| env_nonempty("TANTRA_RUNTIME_TOKEN"));
            let proxy = std::sync::Arc::new(tantra_agent_mcp::RuntimeMcpProxy::new(url, token)?);
            let stdin = tokio::io::BufReader::new(tokio::io::stdin());
            tantra_agent_mcp::run_stdio_proxy(proxy, server, stdin, tokio::io::stdout()).await?;
        }
        None => tantra_agent_mcp::run_stdio_server(server).await?,
    }
    Ok(())
}
