//! Append-only, hash-chained decision audit WAL plus the pre-trade risk outcome
//! recorded for each decision; read by MCP `explain_decision` (gap 0011).

use std::collections::HashMap;
use std::str::FromStr;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sqlx::Row;
use sqlx::sqlite::{
    SqliteConnectOptions, SqliteJournalMode, SqlitePool, SqlitePoolOptions, SqliteSynchronous,
};
use tantra_agent_core::sha256_hex;
use tantra_risk::RiskRefusal;

use crate::audit::{AuditChainLedger, ChainedLlmAuditRecord, LlmAuditRecord, compute_record_hash};
use crate::error::ReplayError;

/// Pre-trade risk outcome for a recorded decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum RiskOutcome {
    /// The decision passed validation and the risk gate.
    Passed,
    /// The risk gate refused the decision.
    Refused {
        /// The refusal reason.
        refusal: RiskRefusal,
    },
    /// The decision failed closed-grammar validation before the risk gate ran.
    ValidationFailed {
        /// The validation error.
        error: String,
    },
}

/// A risk outcome bound to the audit record it concerns.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RecordedRiskOutcome {
    /// Hash of the audit record this outcome belongs to.
    pub record_hash: [u8; 32],
    /// When the risk gate evaluated the decision.
    pub evaluated_at: DateTime<Utc>,
    /// The outcome.
    pub outcome: RiskOutcome,
}

/// A stored decision with verification flags and its risk outcome (if recorded).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionAuditEntry {
    /// The chained audit record.
    pub chained: ChainedLlmAuditRecord,
    /// Whether the record hash and chain link verify.
    pub chain_verified: bool,
    /// Whether the prompt hash matches the stored prompt.
    pub prompt_verified: bool,
    /// Recorded risk outcome, if any.
    pub risk: Option<RecordedRiskOutcome>,
}

/// Lookup key for a stored decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecisionAuditKey {
    /// By record hash.
    RecordHash([u8; 32]),
    /// By 0-indexed sequence number.
    Sequence(u64),
}

/// Parse a 64-char hex record hash (either case).
pub fn parse_record_hash(hex: &str) -> Result<[u8; 32], ReplayError> {
    if hex.len() != 64 || !hex.is_ascii() {
        return Err(ReplayError::InvalidKey(format!(
            "record hash must be 64 hex characters, got {}",
            hex.len()
        )));
    }
    let mut out = [0u8; 32];
    for (i, slot) in out.iter_mut().enumerate() {
        let pair = &hex[i * 2..i * 2 + 2];
        *slot = u8::from_str_radix(pair, 16)
            .map_err(|_| ReplayError::InvalidKey("record hash contains non-hex".to_string()))?;
    }
    Ok(out)
}

/// Write side of the decision audit WAL.
#[async_trait]
pub trait DecisionAuditWriter: Send + Sync {
    /// Append a decision record to the hash chain.
    async fn append_decision(
        &self,
        record: LlmAuditRecord,
    ) -> Result<ChainedLlmAuditRecord, ReplayError>;

    /// Record the risk outcome for an existing record (once only).
    async fn record_risk_outcome(
        &self,
        record_hash: [u8; 32],
        evaluated_at: DateTime<Utc>,
        outcome: RiskOutcome,
    ) -> Result<(), ReplayError>;
}

/// Read side of the decision audit WAL.
#[async_trait]
pub trait DecisionAuditReader: Send + Sync {
    /// Find a decision by key.
    async fn find_decision(
        &self,
        key: DecisionAuditKey,
    ) -> Result<Option<DecisionAuditEntry>, ReplayError>;
}

fn verify_link(chained: &ChainedLlmAuditRecord, stored_prev_hash: Option<[u8; 32]>) -> bool {
    let hash_ok = compute_record_hash(
        &chained.prev_record_hash,
        chained.sequence_number,
        &chained.record,
    ) == chained.record_hash;
    let link_ok = if chained.sequence_number == 0 {
        chained.prev_record_hash == [0u8; 32]
    } else {
        // A missing predecessor row is a broken chain, never a verified link.
        stored_prev_hash == Some(chained.prev_record_hash)
    };
    hash_ok && link_ok
}

/// In-memory store (tests, ephemeral runs).
#[derive(Debug, Default)]
pub struct InMemoryDecisionAuditStore {
    state: tokio::sync::Mutex<(AuditChainLedger, HashMap<[u8; 32], RecordedRiskOutcome>)>,
}

impl InMemoryDecisionAuditStore {
    /// Empty store.
    pub fn new() -> Self {
        Self::default()
    }
}

#[async_trait]
impl DecisionAuditWriter for InMemoryDecisionAuditStore {
    async fn append_decision(
        &self,
        record: LlmAuditRecord,
    ) -> Result<ChainedLlmAuditRecord, ReplayError> {
        record.verify_prompt_integrity()?;
        let mut guard = self.state.lock().await;
        Ok(guard.0.append(record).clone())
    }

    async fn record_risk_outcome(
        &self,
        record_hash: [u8; 32],
        evaluated_at: DateTime<Utc>,
        outcome: RiskOutcome,
    ) -> Result<(), ReplayError> {
        let mut guard = self.state.lock().await;
        let hex = sha256_hex(&record_hash);
        if !guard
            .0
            .records()
            .iter()
            .any(|r| r.record_hash == record_hash)
        {
            return Err(ReplayError::NoRecordFound(hex));
        }
        if guard.1.contains_key(&record_hash) {
            return Err(ReplayError::Duplicate(hex));
        }
        guard.1.insert(
            record_hash,
            RecordedRiskOutcome {
                record_hash,
                evaluated_at,
                outcome,
            },
        );
        Ok(())
    }
}

#[async_trait]
impl DecisionAuditReader for InMemoryDecisionAuditStore {
    async fn find_decision(
        &self,
        key: DecisionAuditKey,
    ) -> Result<Option<DecisionAuditEntry>, ReplayError> {
        let guard = self.state.lock().await;
        let records = guard.0.records();
        let found = match key {
            DecisionAuditKey::RecordHash(h) => records.iter().find(|r| r.record_hash == h),
            DecisionAuditKey::Sequence(s) => usize::try_from(s).ok().and_then(|i| records.get(i)),
        };
        let Some(chained) = found else {
            return Ok(None);
        };
        let prev = usize::try_from(chained.sequence_number)
            .ok()
            .and_then(|i| i.checked_sub(1))
            .and_then(|i| records.get(i))
            .map(|r| r.record_hash);
        Ok(Some(DecisionAuditEntry {
            chain_verified: verify_link(chained, prev),
            prompt_verified: chained.record.verify_prompt_integrity().is_ok(),
            risk: guard.1.get(&chained.record_hash).cloned(),
            chained: chained.clone(),
        }))
    }
}

/// SQLite-backed store (WAL).
pub struct SqliteDecisionAuditStore {
    pool: SqlitePool,
    append_lock: tokio::sync::Mutex<()>,
}

fn db_err(e: sqlx::Error) -> ReplayError {
    ReplayError::Database(e.to_string())
}

fn json_err(e: serde_json::Error) -> ReplayError {
    ReplayError::Json(e.to_string())
}

impl SqliteDecisionAuditStore {
    /// Connect to (creating if needed) the database at `url`.
    pub async fn connect(url: &str) -> Result<Self, ReplayError> {
        let options = SqliteConnectOptions::from_str(url)
            .map_err(|e| ReplayError::Database(e.to_string()))?
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Normal);
        let pool = SqlitePoolOptions::new()
            .max_connections(5)
            .connect_with(options)
            .await
            .map_err(db_err)?;
        Self::init(pool).await
    }

    /// Private in-memory database (single pooled connection).
    pub async fn in_memory() -> Result<Self, ReplayError> {
        let options = SqliteConnectOptions::from_str("sqlite::memory:")
            .map_err(|e| ReplayError::Database(e.to_string()))?;
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .map_err(db_err)?;
        Self::init(pool).await
    }

    async fn init(pool: SqlitePool) -> Result<Self, ReplayError> {
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS decision_audit (sequence_number INTEGER PRIMARY KEY, record_hash_hex TEXT NOT NULL UNIQUE, prev_record_hash_hex TEXT NOT NULL, record_json TEXT NOT NULL)",
        )
        .execute(&pool)
        .await
        .map_err(db_err)?;
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS decision_risk_outcome (record_hash_hex TEXT PRIMARY KEY, evaluated_at TEXT NOT NULL, outcome_json TEXT NOT NULL)",
        )
        .execute(&pool)
        .await
        .map_err(db_err)?;
        Ok(Self {
            pool,
            append_lock: tokio::sync::Mutex::new(()),
        })
    }
}

#[async_trait]
impl DecisionAuditWriter for SqliteDecisionAuditStore {
    async fn append_decision(
        &self,
        record: LlmAuditRecord,
    ) -> Result<ChainedLlmAuditRecord, ReplayError> {
        record.verify_prompt_integrity()?;
        let _guard = self.append_lock.lock().await;
        let last = sqlx::query(
            "SELECT sequence_number, record_hash_hex FROM decision_audit ORDER BY sequence_number DESC LIMIT 1",
        )
        .fetch_optional(&self.pool)
        .await
        .map_err(db_err)?;
        let (seq, prev) = match last {
            None => (0u64, [0u8; 32]),
            Some(row) => {
                let s: i64 = row.try_get("sequence_number").map_err(db_err)?;
                let h: String = row.try_get("record_hash_hex").map_err(db_err)?;
                let next = u64::try_from(s)
                    .map_err(|e| ReplayError::Database(e.to_string()))?
                    .checked_add(1)
                    .ok_or_else(|| ReplayError::Database("sequence overflow".to_string()))?;
                (next, parse_record_hash(&h)?)
            }
        };
        let record_hash = compute_record_hash(&prev, seq, &record);
        let chained = ChainedLlmAuditRecord {
            sequence_number: seq,
            prev_record_hash: prev,
            record_hash,
            record,
        };
        let json = serde_json::to_string(&chained.record).map_err(json_err)?;
        let seq_i = i64::try_from(seq).map_err(|e| ReplayError::Database(e.to_string()))?;
        sqlx::query(
            "INSERT INTO decision_audit (sequence_number, record_hash_hex, prev_record_hash_hex, record_json) VALUES (?, ?, ?, ?)",
        )
        .bind(seq_i)
        .bind(sha256_hex(&record_hash))
        .bind(sha256_hex(&prev))
        .bind(json)
        .execute(&self.pool)
        .await
        .map_err(db_err)?;
        Ok(chained)
    }

    async fn record_risk_outcome(
        &self,
        record_hash: [u8; 32],
        evaluated_at: DateTime<Utc>,
        outcome: RiskOutcome,
    ) -> Result<(), ReplayError> {
        let hex = sha256_hex(&record_hash);
        let exists = sqlx::query("SELECT 1 AS one FROM decision_audit WHERE record_hash_hex = ?")
            .bind(&hex)
            .fetch_optional(&self.pool)
            .await
            .map_err(db_err)?;
        if exists.is_none() {
            return Err(ReplayError::NoRecordFound(hex));
        }
        let json = serde_json::to_string(&outcome).map_err(json_err)?;
        let res = sqlx::query(
            "INSERT INTO decision_risk_outcome (record_hash_hex, evaluated_at, outcome_json) VALUES (?, ?, ?)",
        )
        .bind(&hex)
        .bind(evaluated_at.to_rfc3339())
        .bind(json)
        .execute(&self.pool)
        .await;
        match res {
            Ok(_) => Ok(()),
            Err(sqlx::Error::Database(d)) if d.is_unique_violation() => {
                Err(ReplayError::Duplicate(hex))
            }
            Err(e) => Err(db_err(e)),
        }
    }
}

#[async_trait]
impl DecisionAuditReader for SqliteDecisionAuditStore {
    async fn find_decision(
        &self,
        key: DecisionAuditKey,
    ) -> Result<Option<DecisionAuditEntry>, ReplayError> {
        let row = match key {
            DecisionAuditKey::RecordHash(h) => {
                sqlx::query(
                    "SELECT sequence_number, record_hash_hex, prev_record_hash_hex, record_json FROM decision_audit WHERE record_hash_hex = ?",
                )
                .bind(sha256_hex(&h))
                .fetch_optional(&self.pool)
                .await
            }
            DecisionAuditKey::Sequence(s) => {
                let s = i64::try_from(s).map_err(|e| ReplayError::Database(e.to_string()))?;
                sqlx::query(
                    "SELECT sequence_number, record_hash_hex, prev_record_hash_hex, record_json FROM decision_audit WHERE sequence_number = ?",
                )
                .bind(s)
                .fetch_optional(&self.pool)
                .await
            }
        }
        .map_err(db_err)?;
        let Some(row) = row else {
            return Ok(None);
        };
        let seq_i: i64 = row.try_get("sequence_number").map_err(db_err)?;
        let seq = u64::try_from(seq_i).map_err(|e| ReplayError::Database(e.to_string()))?;
        let hash_hex: String = row.try_get("record_hash_hex").map_err(db_err)?;
        let prev_hex: String = row.try_get("prev_record_hash_hex").map_err(db_err)?;
        let json: String = row.try_get("record_json").map_err(db_err)?;
        let record: LlmAuditRecord = serde_json::from_str(&json).map_err(json_err)?;
        let record_hash = parse_record_hash(&hash_hex)?;
        let chained = ChainedLlmAuditRecord {
            sequence_number: seq,
            prev_record_hash: parse_record_hash(&prev_hex)?,
            record_hash,
            record,
        };
        let prev_row = if seq > 0 {
            sqlx::query("SELECT record_hash_hex FROM decision_audit WHERE sequence_number = ?")
                .bind(seq_i - 1)
                .fetch_optional(&self.pool)
                .await
                .map_err(db_err)?
        } else {
            None
        };
        let stored_prev = match prev_row {
            Some(r) => {
                let h: String = r.try_get("record_hash_hex").map_err(db_err)?;
                Some(parse_record_hash(&h)?)
            }
            None => None,
        };
        let risk_row = sqlx::query(
            "SELECT evaluated_at, outcome_json FROM decision_risk_outcome WHERE record_hash_hex = ?",
        )
        .bind(&hash_hex)
        .fetch_optional(&self.pool)
        .await
        .map_err(db_err)?;
        let risk = match risk_row {
            Some(r) => {
                let at: String = r.try_get("evaluated_at").map_err(db_err)?;
                let oj: String = r.try_get("outcome_json").map_err(db_err)?;
                let evaluated_at = DateTime::parse_from_rfc3339(&at)
                    .map_err(|e| ReplayError::Database(e.to_string()))?
                    .with_timezone(&Utc);
                Some(RecordedRiskOutcome {
                    record_hash,
                    evaluated_at,
                    outcome: serde_json::from_str(&oj).map_err(json_err)?,
                })
            }
            None => None,
        };
        Ok(Some(DecisionAuditEntry {
            chain_verified: verify_link(&chained, stored_prev),
            prompt_verified: chained.record.verify_prompt_integrity().is_ok(),
            risk,
            chained,
        }))
    }
}
