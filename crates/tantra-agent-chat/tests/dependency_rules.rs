//! Architectural Tier and Dependency Rule verification (Rules R1–R5, Plan 0021 R1).
//!
//! Verifies BOTH direct manifest dependencies AND the full resolved transitive
//! runtime dependency graph via `cargo metadata --format-version 1`, plus a static
//! stdlib I/O deny-list check over `tantra-agent-tools/src`.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::process::Command;

#[test]
fn test_architectural_dependency_rules() {
    let output = Command::new("cargo")
        .args(["metadata", "--format-version", "1"])
        .output()
        .expect("failed to execute cargo metadata");

    assert!(output.status.success(), "cargo metadata must succeed");

    let metadata: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("valid json metadata");

    let packages = metadata["packages"]
        .as_array()
        .expect("packages array in metadata");

    let mut id_to_name: HashMap<&str, &str> = HashMap::new();
    for pkg in packages {
        if let (Some(id), Some(name)) = (pkg["id"].as_str(), pkg["name"].as_str()) {
            id_to_name.insert(id, name);
        }
    }

    // Build adjacency list over resolved normal runtime dependencies (excluding `dev` deps).
    let mut adj: HashMap<&str, Vec<&str>> = HashMap::new();
    if let Some(nodes) = metadata["resolve"]["nodes"].as_array() {
        for node in nodes {
            let Some(id) = node["id"].as_str() else {
                continue;
            };
            let mut edges = Vec::new();
            if let Some(deps) = node["deps"].as_array() {
                for dep in deps {
                    let Some(dep_id) = dep["pkg"].as_str() else {
                        continue;
                    };
                    let kinds = dep["dep_kinds"].as_array();
                    let is_runtime = kinds.is_none_or(|arr| {
                        arr.iter()
                            .any(|k| k["kind"].is_null() || k["kind"].as_str() == Some("build"))
                    });
                    if is_runtime {
                        edges.push(dep_id);
                    }
                }
            }
            adj.insert(id, edges);
        }
    }

    // 1. Direct manifest rules (normal dependencies, non-dev).
    for pkg in packages {
        let pkg_name = pkg["name"].as_str().unwrap_or("");
        if !pkg_name.starts_with("tantra-agent") {
            continue;
        }

        let deps = pkg["dependencies"].as_array().expect("dependencies array");

        for dep in deps {
            if dep["kind"].as_str() == Some("dev") {
                continue;
            }
            let dep_name = dep["name"].as_str().unwrap_or("");

            // Rule R1 (direct): no tantra-agent-* crate depends on runtime, exec, market, ffi, or ui.
            assert!(
                !dep_name.starts_with("tantra-runtime"),
                "Violation of Rule R1: `{pkg_name}` cannot depend on `{dep_name}`"
            );
            assert!(
                !dep_name.starts_with("tantra-exec"),
                "Violation of Rule R1: `{pkg_name}` cannot depend on `{dep_name}`"
            );
            assert!(
                !dep_name.starts_with("tantra-market"),
                "Violation of Rule R1: `{pkg_name}` cannot depend on `{dep_name}`"
            );
            assert!(
                !dep_name.starts_with("tantra-ffi") && !dep_name.starts_with("tantra-ui"),
                "Violation of tier upward-edge rule: `{pkg_name}` cannot depend on `{dep_name}`"
            );

            // Rule R4 (direct): only tantra-agent-chat-tools may depend directly on tantra-ledger*.
            if dep_name.starts_with("tantra-ledger") {
                assert_eq!(
                    pkg_name, "tantra-agent-chat-tools",
                    "Violation of Rule R4: only tantra-agent-chat-tools (types only) may depend on tantra-ledger, found `{pkg_name}` -> `{dep_name}`"
                );
            }
        }
    }

    // 2. Resolved transitive runtime graph rules across all tantra-agent-* workspace crates.
    for pkg in packages {
        let pkg_name = pkg["name"].as_str().unwrap_or("");
        if !pkg_name.starts_with("tantra-agent") {
            continue;
        }
        let Some(root_id) = pkg["id"].as_str() else {
            continue;
        };

        let mut visited: HashSet<&str> = HashSet::new();
        let mut queue = VecDeque::new();
        queue.push_back(root_id);
        while let Some(cur) = queue.pop_front() {
            if !visited.insert(cur) {
                continue;
            }
            if let Some(nexts) = adj.get(cur) {
                for &nxt in nexts {
                    if !visited.contains(nxt) {
                        queue.push_back(nxt);
                    }
                }
            }
        }
        visited.remove(root_id);

        for dep_id in visited {
            let dep_name = id_to_name.get(dep_id).copied().unwrap_or("");

            // Rule R1 (transitive): no tantra-agent-* reaches runtime, exec, market, ffi, or ui.
            assert!(
                !dep_name.starts_with("tantra-runtime")
                    && !dep_name.starts_with("tantra-exec")
                    && !dep_name.starts_with("tantra-market")
                    && !dep_name.starts_with("tantra-ffi")
                    && !dep_name.starts_with("tantra-ui"),
                "Transitive Rule R1 / tier violation: `{pkg_name}` transitively reaches `{dep_name}`"
            );

            // Rule R2 (transitive): chat / chat-tools and trader-loop stay decoupled.
            if pkg_name == "tantra-agent-chat" || pkg_name == "tantra-agent-chat-tools" {
                assert_ne!(
                    dep_name, "tantra-agent-trader-loop",
                    "Violation of Rule R2: {pkg_name} transitively depends on tantra-agent-trader-loop"
                );
            }
            if pkg_name == "tantra-agent-trader-loop" {
                assert!(
                    dep_name != "tantra-agent-chat" && dep_name != "tantra-agent-chat-tools",
                    "Violation of Rule R2: tantra-agent-trader-loop transitively depends on {dep_name}"
                );
            }

            // Rule R3 (transitive): tantra-agent-tools stays pure (no async/HTTP/DB runtime crates).
            if pkg_name == "tantra-agent-tools" {
                let forbidden = [
                    "tokio",
                    "async-trait",
                    "reqwest",
                    "sqlx",
                    "ureq",
                    "hyper",
                    "axum",
                ];
                assert!(
                    !forbidden.contains(&dep_name),
                    "Rule R3 transitive violation: tantra-agent-tools reaches `{dep_name}`"
                );
            }

            // Rule R4 (transitive): only tantra-agent-chat-tools (and tantra-agent-acp hosting it)
            // may transitively touch tantra-ledger*.
            if dep_name.starts_with("tantra-ledger") {
                assert!(
                    pkg_name == "tantra-agent-chat-tools" || pkg_name == "tantra-agent-acp",
                    "Violation of Rule R4 (transitive): `{pkg_name}` reaches `{dep_name}`"
                );
            }
        }
    }

    // 3. Rule R3 source I/O deny-list for `tantra-agent-tools/src`.
    let tools_src = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../tantra-agent-tools/src");
    assert!(tools_src.exists(), "missing {:?}", tools_src);
    check_dir_pure(&tools_src);
}

fn check_dir_pure(dir: &std::path::Path) {
    for entry in std::fs::read_dir(dir).expect("read_dir") {
        let entry = entry.expect("dir entry");
        let path = entry.path();
        if path.is_dir() {
            check_dir_pure(&path);
        } else if path.extension().and_then(|s| s.to_str()) == Some("rs") {
            let src = std::fs::read_to_string(&path).expect("read rs");
            for banned in [
                "std::fs",
                "std::net",
                "std::process",
                "tokio::",
                "TcpStream",
                "UdpSocket",
                "Command::new",
            ] {
                assert!(
                    !src.contains(banned),
                    "Rule R3 source I/O violation: `{banned}` found in {:?}",
                    path
                );
            }
        }
    }
}
