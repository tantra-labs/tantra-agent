//! Tests for `build_http_client` and source-scan enforcement (Plan 0028 Phase C).

use std::net::{IpAddr, Ipv4Addr};
use std::path::Path;
use std::time::Duration;

use tantra_agent_llm::build_http_client;
use tantra_core::{EgressConfig, EgressError, SecretString};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

#[test]
fn build_http_client_rejects_invalid_egress_config() {
    let bad_scheme = EgressConfig {
        proxy_url: Some(SecretString::new("ftp://proxy.local:8080")),
        ..Default::default()
    };
    assert!(matches!(
        build_http_client(&bad_scheme, Some(Duration::from_secs(5))),
        Err(EgressError::InvalidConfig(_))
    ));

    let empty_no_proxy = EgressConfig {
        no_proxy: vec!["".to_owned()],
        ..Default::default()
    };
    assert!(matches!(
        build_http_client(&empty_no_proxy, None),
        Err(EgressError::InvalidConfig(_))
    ));

    let valid = EgressConfig {
        bind_addr: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        proxy_url: Some(SecretString::new("http://127.0.0.1:8888")),
        no_proxy: vec!["localhost".to_owned(), "127.0.0.1".to_owned()],
    };
    build_http_client(&valid, Some(Duration::from_secs(5)))
        .expect("valid egress config must build");
}

#[tokio::test]
async fn build_http_client_loopback_http_request() {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let addr = listener.local_addr().expect("local addr");

    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("accept");
        let mut buf = [0u8; 512];
        let _ = stream.read(&mut buf).await;
        let body = "ok";
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        stream.write_all(resp.as_bytes()).await.expect("write");
    });

    let client = build_http_client(&EgressConfig::default(), Some(Duration::from_secs(2)))
        .expect("default egress client");
    let url = format!("http://{addr}/health");

    let resp = client.get(&url).send().await.expect("loopback GET");
    assert_eq!(resp.text().await.expect("body"), "ok");

    server.await.expect("server task");
}

#[test]
fn no_reqwest_client_construction_outside_egress_module() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let crates_dir = manifest_dir
        .parent()
        .expect("crates dir")
        .canonicalize()
        .expect("canonicalize crates dir");

    let mut violations = Vec::new();
    for entry in std::fs::read_dir(&crates_dir).expect("read crates dir") {
        let entry = entry.expect("dir entry");
        let src_dir = entry.path().join("src");
        if !src_dir.is_dir() {
            continue;
        }
        collect_client_violations(&src_dir, &mut violations);
    }

    assert!(
        violations.is_empty(),
        "found reqwest::Client::builder or reqwest::Client::new outside egress.rs: {violations:?}"
    );
}

fn collect_client_violations(dir: &Path, violations: &mut Vec<String>) {
    for entry in std::fs::read_dir(dir).expect("read src dir") {
        let entry = entry.expect("entry");
        let path = entry.path();
        if path.is_dir() {
            collect_client_violations(&path, violations);
        } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
            let is_egress = path.file_name().and_then(|n| n.to_str()) == Some("egress.rs");
            if is_egress {
                continue;
            }
            let content = std::fs::read_to_string(&path).expect("read rs file");
            if content.contains("reqwest::Client::builder")
                || content.contains("reqwest::Client::new")
            {
                violations.push(path.display().to_string());
            }
        }
    }
}
