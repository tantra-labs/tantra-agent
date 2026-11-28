//! Decision audit WAL tests (gap 0011).

use chrono::{DateTime, Utc};
use rust_decimal_macros::dec;
use tantra_agent_replay::{
    DecisionAuditKey, DecisionAuditReader, DecisionAuditWriter, InMemoryDecisionAuditStore,
    LlmAuditRecord, ReplayError, RiskOutcome, SqliteDecisionAuditStore, parse_record_hash,
};
use tantra_core::Decision;
use tantra_risk::RiskRefusal;

fn ts() -> DateTime<Utc> {
    "2026-11-28T09:15:00Z".parse().expect("valid ts")
}

fn rec(tag: &str) -> LlmAuditRecord {
    LlmAuditRecord::new(
        ts(),
        "mock",
        dec!(0),
        7,
        "{}",
        format!("prompt-{tag}"),
        format!("response-{tag}"),
        Decision::Hold { reason: None },
    )
}

async fn exercise(store: &(impl DecisionAuditWriter + DecisionAuditReader)) {
    let a = store.append_decision(rec("a")).await.expect("append a");
    let b = store.append_decision(rec("b")).await.expect("append b");
    assert_eq!(a.sequence_number, 0);
    assert_eq!(a.prev_record_hash, [0u8; 32]);
    assert_eq!(b.sequence_number, 1);
    assert_eq!(b.prev_record_hash, a.record_hash);

    let by_hash = store
        .find_decision(DecisionAuditKey::RecordHash(b.record_hash))
        .await
        .expect("find")
        .expect("some");
    assert_eq!(by_hash.chained, b);
    assert!(by_hash.chain_verified && by_hash.prompt_verified);
    assert!(by_hash.risk.is_none());

    let by_seq = store
        .find_decision(DecisionAuditKey::Sequence(0))
        .await
        .expect("find")
        .expect("some");
    assert_eq!(by_seq.chained, a);
    assert!(by_seq.chain_verified && by_seq.prompt_verified);

    let outcome = RiskOutcome::Refused {
        refusal: RiskRefusal::InvalidOrder {
            error: "x".to_string(),
        },
    };
    store
        .record_risk_outcome(a.record_hash, ts(), outcome.clone())
        .await
        .expect("outcome");
    let read = store
        .find_decision(DecisionAuditKey::Sequence(0))
        .await
        .expect("find")
        .expect("some")
        .risk
        .expect("risk");
    assert_eq!(read.record_hash, a.record_hash);
    assert_eq!(read.evaluated_at, ts());
    assert_eq!(read.outcome, outcome);

    assert!(matches!(
        store
            .record_risk_outcome(a.record_hash, ts(), RiskOutcome::Passed)
            .await,
        Err(ReplayError::Duplicate(_))
    ));
    assert!(matches!(
        store
            .record_risk_outcome([9u8; 32], ts(), RiskOutcome::Passed)
            .await,
        Err(ReplayError::NoRecordFound(_))
    ));
    assert!(
        store
            .find_decision(DecisionAuditKey::Sequence(99))
            .await
            .expect("find")
            .is_none()
    );
    assert!(
        store
            .find_decision(DecisionAuditKey::RecordHash([1u8; 32]))
            .await
            .expect("find")
            .is_none()
    );
}

#[tokio::test]
async fn in_memory_store_contract() {
    exercise(&InMemoryDecisionAuditStore::new()).await;
}

#[tokio::test]
async fn sqlite_store_contract() {
    exercise(&SqliteDecisionAuditStore::in_memory().await.expect("db")).await;
}

#[tokio::test]
async fn sqlite_tamper_breaks_chain_verification() {
    let path = std::env::temp_dir().join(format!("{}.db", uuid::Uuid::new_v4()));
    let url = format!("sqlite://{}", path.display());
    let store = SqliteDecisionAuditStore::connect(&url).await.expect("db");
    let a = store.append_decision(rec("a")).await.expect("append");

    let raw = sqlx::SqlitePool::connect(&url).await.expect("raw");
    let row: (String,) = sqlx::query_as("SELECT record_json FROM decision_audit")
        .fetch_one(&raw)
        .await
        .expect("select");
    let tampered = row.0.replace("response-a", "response-X");
    assert_ne!(tampered, row.0);
    sqlx::query("UPDATE decision_audit SET record_json = ?")
        .bind(tampered)
        .execute(&raw)
        .await
        .expect("update");

    let entry = store
        .find_decision(DecisionAuditKey::RecordHash(a.record_hash))
        .await
        .expect("find")
        .expect("some");
    assert!(!entry.chain_verified);
    raw.close().await;
    drop(store);
    let _ = std::fs::remove_file(&path);
}

#[test]
fn parse_record_hash_roundtrip_and_negatives() {
    let hex = "ab".repeat(32);
    assert_eq!(parse_record_hash(&hex).expect("ok"), [0xab; 32]);
    assert_eq!(
        parse_record_hash(&hex.to_uppercase()).expect("ok"),
        [0xab; 32]
    );
    assert!(matches!(
        parse_record_hash(&hex[..63]),
        Err(ReplayError::InvalidKey(_))
    ));
    assert!(matches!(
        parse_record_hash(&"zz".repeat(32)),
        Err(ReplayError::InvalidKey(_))
    ));
}

#[tokio::test]
async fn sqlite_missing_predecessor_breaks_chain_verification() {
    let path = std::env::temp_dir().join(format!("{}.db", uuid::Uuid::new_v4()));
    let url = format!("sqlite://{}", path.display());
    let store = SqliteDecisionAuditStore::connect(&url).await.expect("db");
    store.append_decision(rec("a")).await.expect("append a");
    store.append_decision(rec("b")).await.expect("append b");

    let raw = sqlx::SqlitePool::connect(&url).await.expect("raw");
    sqlx::query("DELETE FROM decision_audit WHERE sequence_number = ?")
        .bind(0_i64)
        .execute(&raw)
        .await
        .expect("delete");

    let entry = store
        .find_decision(DecisionAuditKey::Sequence(1))
        .await
        .expect("find")
        .expect("some");
    assert!(
        !entry.chain_verified,
        "a deleted predecessor must not verify"
    );
    raw.close().await;
    drop(store);
    let _ = std::fs::remove_file(&path);
}
