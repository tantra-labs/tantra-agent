//! Caller-binding slice (agent gap 0017): `serve` binds sessions through a `SessionBinder`.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};
use tantra_agent_acp::{AgentHost, SessionBinder, StaticCatalog, serve};
use tantra_agent_chat::{InMemorySessionStore, ToolRegistry, TurnConfig};
use tantra_agent_core::{RuntimeMode, SessionId, SessionScope, SessionStore};
use tantra_agent_llm::ScriptedFakeLlm;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

#[derive(Default)]
struct FakeBinder {
    accept: bool,
    bound: Mutex<Vec<SessionId>>,
    released: Mutex<Vec<SessionId>>,
}

#[async_trait]
impl SessionBinder for FakeBinder {
    fn scope(&self) -> SessionScope {
        SessionScope::new("alice/ws", RuntimeMode::Live)
    }
    async fn bind(&self, session: SessionId) -> bool {
        if self.accept {
            self.bound.lock().unwrap().push(session);
        }
        self.accept
    }
    async fn release(&self, session: SessionId) {
        self.released.lock().unwrap().push(session);
    }
}

fn host(store: Arc<InMemorySessionStore>) -> Arc<AgentHost> {
    let llm = Arc::new(ScriptedFakeLlm::new("fake-a"));
    Arc::new(AgentHost {
        system_prompt: "test".into(),
        tools: Arc::new(ToolRegistry::new().snapshot()),
        store,
        catalog: Arc::new(StaticCatalog::new().with_model("fake-a", "Fake A", llm)),
        turn_config: TurnConfig::default(),
        max_sessions: 4,
    })
}

async fn rpc<R: tokio::io::AsyncBufRead + Unpin, W: tokio::io::AsyncWrite + Unpin>(
    rd: &mut R,
    w: &mut W,
    id: u64,
    method: &str,
    params: Value,
) -> Value {
    let msg = json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
    w.write_all(format!("{msg}\n").as_bytes()).await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        let mut line = String::new();
        loop {
            line.clear();
            assert!(rd.read_line(&mut line).await.unwrap() > 0, "closed");
            let v: Value = serde_json::from_str(line.trim()).unwrap();
            if v.get("id") == Some(&json!(id)) {
                return v;
            }
        }
    })
    .await
    .expect("timeout")
}

#[tokio::test]
async fn binder_binds_stores_and_releases_on_close() {
    let store = Arc::new(InMemorySessionStore::new());
    let binder = Arc::new(FakeBinder {
        accept: true,
        ..Default::default()
    });
    let (client, agent) = tokio::io::duplex(64 * 1024);
    let (a_r, a_w) = tokio::io::split(agent);
    let (c_r, mut c_w) = tokio::io::split(client);
    let b: Arc<dyn SessionBinder> = binder.clone();
    let server = tokio::spawn(serve(host(store.clone()), a_r, a_w, Some(b)));
    let mut rd = BufReader::new(c_r);

    rpc(
        &mut rd,
        &mut c_w,
        1,
        "initialize",
        json!({"protocolVersion":1,"clientCapabilities":{}}),
    )
    .await;
    let mut ids = Vec::new();
    for n in 2..4 {
        let v = rpc(
            &mut rd,
            &mut c_w,
            n,
            "session/new",
            json!({"cwd":"/","mcpServers":[]}),
        )
        .await;
        let s = v["result"]["sessionId"].as_str().expect("sessionId");
        ids.push(SessionId(s.parse::<uuid::Uuid>().expect("uuid id")));
    }
    assert_eq!(*binder.bound.lock().unwrap(), ids);
    for id in &ids {
        let info = store.get(*id).await.unwrap().expect("stored");
        assert_eq!(info.profile, "alice/ws");
    }
    assert!(binder.released.lock().unwrap().is_empty());

    drop(c_w);
    drop(rd);
    let _ = tokio::time::timeout(Duration::from_secs(10), server)
        .await
        .expect("serve ends");
    let mut released = binder.released.lock().unwrap().clone();
    let mut expected = ids.clone();
    released.sort_by_key(|s| s.0);
    expected.sort_by_key(|s| s.0);
    assert_eq!(released, expected);
}

#[tokio::test]
async fn refusing_binder_fails_session_new() {
    let store = Arc::new(InMemorySessionStore::new());
    let binder = Arc::new(FakeBinder::default());
    let (client, agent) = tokio::io::duplex(64 * 1024);
    let (a_r, a_w) = tokio::io::split(agent);
    let (c_r, mut c_w) = tokio::io::split(client);
    let b: Arc<dyn SessionBinder> = binder.clone();
    tokio::spawn(serve(host(store), a_r, a_w, Some(b)));
    let mut rd = BufReader::new(c_r);
    rpc(
        &mut rd,
        &mut c_w,
        1,
        "initialize",
        json!({"protocolVersion":1,"clientCapabilities":{}}),
    )
    .await;
    let v = rpc(
        &mut rd,
        &mut c_w,
        2,
        "session/new",
        json!({"cwd":"/","mcpServers":[]}),
    )
    .await;
    assert!(v.get("error").is_some(), "{v}");
    assert!(binder.bound.lock().unwrap().is_empty());
}

fn msg(seq: u64, role: &str, text: &str) -> tantra_agent_core::PersistedMessage {
    tantra_agent_core::PersistedMessage {
        seq,
        role: role.into(),
        content: json!({"text": text}),
        request_hash: None,
        input_tokens: None,
        output_tokens: None,
        created_at: chrono::Utc::now(),
    }
}

async fn seeded(store: &InMemorySessionStore, profile: &str) -> SessionId {
    let sid = SessionId::new();
    store
        .create(tantra_agent_core::NewSession {
            id: sid,
            profile: profile.into(),
            mode: RuntimeMode::Live,
            provider: "fake-a".into(),
            model: "fake-a".into(),
            title: None,
        })
        .await
        .unwrap();
    store
        .append(
            sid,
            &[msg(1, "user", "hello"), msg(2, "assistant", "world")],
        )
        .await
        .unwrap();
    sid
}

/// Send a request and collect every message seen until its response.
async fn rpc_collect<R: tokio::io::AsyncBufRead + Unpin, W: tokio::io::AsyncWrite + Unpin>(
    rd: &mut R,
    w: &mut W,
    id: u64,
    method: &str,
    params: Value,
) -> Vec<Value> {
    let msg = json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
    w.write_all(format!("{msg}\n").as_bytes()).await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        let mut seen = Vec::new();
        let mut line = String::new();
        loop {
            line.clear();
            assert!(rd.read_line(&mut line).await.unwrap() > 0, "closed");
            let v: Value = serde_json::from_str(line.trim()).unwrap();
            let done = v.get("id") == Some(&json!(id));
            seen.push(v);
            if done {
                return seen;
            }
        }
    })
    .await
    .expect("timeout")
}

#[tokio::test]
async fn session_load_replays_history_and_binds() {
    let store = Arc::new(InMemorySessionStore::new());
    let sid = seeded(&store, "alice/ws").await;
    let binder = Arc::new(FakeBinder {
        accept: true,
        ..Default::default()
    });
    let (client, agent) = tokio::io::duplex(64 * 1024);
    let (a_r, a_w) = tokio::io::split(agent);
    let (c_r, mut c_w) = tokio::io::split(client);
    let b: Arc<dyn SessionBinder> = binder.clone();
    tokio::spawn(serve(host(store), a_r, a_w, Some(b)));
    let mut rd = BufReader::new(c_r);
    let init = rpc(
        &mut rd,
        &mut c_w,
        1,
        "initialize",
        json!({"protocolVersion":1,"clientCapabilities":{}}),
    )
    .await;
    assert_eq!(init["result"]["agentCapabilities"]["loadSession"], true);
    let seen = rpc_collect(
        &mut rd,
        &mut c_w,
        2,
        "session/load",
        json!({"sessionId": sid.0.to_string(), "cwd":"/", "mcpServers":[]}),
    )
    .await;
    let kinds: Vec<(String, String)> = seen
        .iter()
        .filter(|v| v["method"] == "session/update")
        .map(|v| {
            (
                v["params"]["update"]["sessionUpdate"]
                    .as_str()
                    .unwrap()
                    .into(),
                v["params"]["update"]["content"]["text"]
                    .as_str()
                    .unwrap()
                    .into(),
            )
        })
        .collect();
    assert_eq!(
        kinds,
        vec![
            ("user_message_chunk".to_string(), "hello".to_string()),
            ("agent_message_chunk".to_string(), "world".to_string()),
        ]
    );
    let last = seen.last().unwrap();
    assert!(last.get("error").is_none(), "{last}");
    assert_eq!(*binder.bound.lock().unwrap(), vec![sid]);
}

#[tokio::test]
async fn session_load_other_profile_is_refused_without_bind() {
    let store = Arc::new(InMemorySessionStore::new());
    let sid = seeded(&store, "bob/ws").await;
    let binder = Arc::new(FakeBinder {
        accept: true,
        ..Default::default()
    });
    let (client, agent) = tokio::io::duplex(64 * 1024);
    let (a_r, a_w) = tokio::io::split(agent);
    let (c_r, mut c_w) = tokio::io::split(client);
    let b: Arc<dyn SessionBinder> = binder.clone();
    tokio::spawn(serve(host(store), a_r, a_w, Some(b)));
    let mut rd = BufReader::new(c_r);
    rpc(
        &mut rd,
        &mut c_w,
        1,
        "initialize",
        json!({"protocolVersion":1,"clientCapabilities":{}}),
    )
    .await;
    let v = rpc(
        &mut rd,
        &mut c_w,
        2,
        "session/load",
        json!({"sessionId": sid.0.to_string(), "cwd":"/", "mcpServers":[]}),
    )
    .await;
    assert!(v.get("error").is_some(), "{v}");
    assert!(binder.bound.lock().unwrap().is_empty());
}

#[tokio::test]
async fn without_binder_load_session_is_not_advertised() {
    let store = Arc::new(InMemorySessionStore::new());
    let (client, agent) = tokio::io::duplex(64 * 1024);
    let (a_r, a_w) = tokio::io::split(agent);
    let (c_r, mut c_w) = tokio::io::split(client);
    tokio::spawn(serve(host(store), a_r, a_w, None));
    let mut rd = BufReader::new(c_r);
    let init = rpc(
        &mut rd,
        &mut c_w,
        1,
        "initialize",
        json!({"protocolVersion":1,"clientCapabilities":{}}),
    )
    .await;
    assert_ne!(init["result"]["agentCapabilities"]["loadSession"], true);
}

#[tokio::test]
async fn concurrent_duplicate_load_binds_and_replays_once() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
    let store = Arc::new(InMemorySessionStore::new());
    let sid = seeded(&store, "alice/ws").await;
    let binder = Arc::new(FakeBinder {
        accept: true,
        ..Default::default()
    });
    let (client, agent) = tokio::io::duplex(64 * 1024);
    let (a_r, a_w) = tokio::io::split(agent);
    let (c_r, mut c_w) = tokio::io::split(client);
    let b: Arc<dyn SessionBinder> = binder.clone();
    tokio::spawn(serve(host(store), a_r, a_w, Some(b)));
    let mut rd = BufReader::new(c_r);
    rpc(
        &mut rd,
        &mut c_w,
        1,
        "initialize",
        json!({"protocolVersion":1,"clientCapabilities":{}}),
    )
    .await;
    let params = json!({"sessionId": sid.0.to_string(), "cwd":"/", "mcpServers":[]});
    for id in [2u64, 3] {
        let line = json!({"jsonrpc":"2.0","id":id,"method":"session/load","params":params})
            .to_string()
            + "\n";
        c_w.write_all(line.as_bytes()).await.unwrap();
    }
    let (mut ok, mut err, mut updates) = (0, 0, 0);
    while ok + err < 2 {
        let mut line = String::new();
        rd.read_line(&mut line).await.unwrap();
        let v: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
        if v["method"] == "session/update" {
            updates += 1;
        } else if v.get("error").is_some() {
            err += 1;
        } else if v.get("result").is_some() {
            ok += 1;
        }
    }
    assert_eq!((ok, err), (1, 1));
    assert_eq!(updates, 2, "the transcript is replayed once");
    assert_eq!(*binder.bound.lock().unwrap(), vec![sid]);
}
