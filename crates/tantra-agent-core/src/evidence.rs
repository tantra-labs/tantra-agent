//! Server-side tool-output reference chaining (tantra-agent gap 0031, plan 0023).
//!
//! Tool outputs of a turn are kept in a bounded [`EvidenceStore`]; later tool
//! arguments may contain whole-string `prev:<call_id>[.<path>]` references which
//! are substituted with the full stored value before execution. Pure: no I/O, no clock.

use std::collections::{HashMap, VecDeque};

use serde_json::Value;

/// Prefix marking a reference string (tantra-agent gap 0031, plan 0023).
pub const PREV_REF_PREFIX: &str = "prev:";
/// Max retained entries per turn (tantra-agent gap 0031, plan 0023).
pub const MAX_EVIDENCE_ENTRIES: usize = 64;
/// Max serialized bytes of one entry (tantra-agent gap 0031, plan 0023).
pub const MAX_EVIDENCE_ENTRY_BYTES: usize = 4 * 1024 * 1024;
/// Max serialized bytes retained in total (tantra-agent gap 0031, plan 0023).
pub const MAX_EVIDENCE_TOTAL_BYTES: usize = 16 * 1024 * 1024;
/// Max argument nesting walked during resolution; matches serde_json's parse recursion limit,
/// so arguments that parsed normally never hit it (tantra-agent gap 0031, plan 0023).
pub const MAX_PREV_REF_DEPTH: usize = 128;

/// System-prompt paragraph describing reference chaining (tantra-agent gap 0031, plan 0023).
pub const PREV_REF_GUIDE: &str = "Tool output references: earlier successful tool outputs in this turn can be passed to another tool without copying them. Set a JSON string argument value exactly equal to `prev:<call_id>` (the whole output) or `prev:<call_id>.<path>` (dot-separated object keys or numeric array indices, e.g. `prev:call_1.bars` or `prev:call_1.rows.0.close`). The server substitutes the full stored value, not the truncated preview you saw. Only whole-string values are substituted. References contain no spaces.";

/// Reference resolution failure (tantra-agent gap 0031, plan 0023).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PrevRefError {
    /// Reference is syntactically invalid.
    #[error(
        "malformed reference `{reference}`: use `prev:<call_id>` or `prev:<call_id>.<path>` with non-empty segments"
    )]
    Malformed {
        /// Offending reference string.
        reference: String,
    },
    /// No stored output for the call id.
    #[error(
        "unknown reference `{reference}`: call_id `{call_id}` is not an earlier successful call in this turn"
    )]
    UnknownCall {
        /// Offending reference string.
        reference: String,
        /// Referenced call id.
        call_id: String,
    },
    /// Path segment not found in the stored output.
    #[error(
        "reference `{reference}`: path segment `{segment}` not found in the stored output; check keys and array indices"
    )]
    PathNotFound {
        /// Offending reference string.
        reference: String,
        /// Segment that failed.
        segment: String,
    },
    /// Stored output exceeded the per-entry cap and was not retained.
    #[error(
        "reference `{reference}`: output of call `{call_id}` was too large to retain; re-run the tool with a narrower request"
    )]
    TooLarge {
        /// Offending reference string.
        reference: String,
        /// Referenced call id.
        call_id: String,
    },
    /// Arguments nested deeper than [`MAX_PREV_REF_DEPTH`].
    #[error("tool arguments nest deeper than 128 levels")]
    TooDeep,
}

#[derive(Debug, Clone)]
struct Entry {
    /// `None` marks an oversize entry.
    payload: Option<Value>,
    bytes: usize,
}

/// Bounded per-turn store of tool outputs (tantra-agent gap 0031, plan 0023).
///
/// Byte caps count serialized JSON size (actual heap use is higher). Oversize markers
/// count toward `max_entries`. Re-recording a call id replaces its entry. Call ids or
/// object keys containing `.` cannot be addressed by a reference path.
#[derive(Debug, Clone)]
pub struct EvidenceStore {
    order: VecDeque<String>,
    entries: HashMap<String, Entry>,
    total_bytes: usize,
    max_entries: usize,
    max_entry_bytes: usize,
    max_total_bytes: usize,
}

impl Default for EvidenceStore {
    fn default() -> Self {
        Self::new()
    }
}

impl EvidenceStore {
    /// Store with default caps.
    pub fn new() -> Self {
        Self::with_limits(
            MAX_EVIDENCE_ENTRIES,
            MAX_EVIDENCE_ENTRY_BYTES,
            MAX_EVIDENCE_TOTAL_BYTES,
        )
    }

    /// Store with explicit caps.
    pub fn with_limits(max_entries: usize, max_entry_bytes: usize, max_total_bytes: usize) -> Self {
        Self {
            order: VecDeque::new(),
            entries: HashMap::new(),
            total_bytes: 0,
            max_entries,
            max_entry_bytes,
            max_total_bytes,
        }
    }

    /// Record a successful tool output under its call id (replaces an existing entry).
    pub fn record(&mut self, call_id: impl Into<String>, payload: &Value) {
        let call_id = call_id.into();
        self.remove(&call_id);
        let entry = match serde_json::to_vec(payload) {
            Ok(v) if v.len() <= self.max_entry_bytes => Entry {
                payload: Some(payload.clone()),
                bytes: v.len(),
            },
            _ => Entry {
                payload: None,
                bytes: 0,
            },
        };
        self.total_bytes += entry.bytes;
        self.order.push_back(call_id.clone());
        self.entries.insert(call_id, entry);
        while self.order.len() > self.max_entries || self.total_bytes > self.max_total_bytes {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            if let Some(e) = self.entries.remove(&oldest) {
                self.total_bytes -= e.bytes;
            }
        }
    }

    fn remove(&mut self, call_id: &str) {
        if let Some(e) = self.entries.remove(call_id) {
            self.total_bytes -= e.bytes;
            self.order.retain(|id| id != call_id);
        }
    }

    /// Stored payload for a call id (None if unknown or oversize).
    pub fn get(&self, call_id: &str) -> Option<&Value> {
        self.entries.get(call_id).and_then(|e| e.payload.as_ref())
    }

    /// Number of retained entries.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// True when nothing is retained.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Serialized bytes retained.
    pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    /// Substitute every whole-string `prev:` reference in `input`; fails closed.
    pub fn resolve(&self, input: Value) -> Result<Value, PrevRefError> {
        self.walk(input, 0)
    }

    fn walk(&self, value: Value, depth: usize) -> Result<Value, PrevRefError> {
        if depth > MAX_PREV_REF_DEPTH {
            return Err(PrevRefError::TooDeep);
        }
        match value {
            Value::String(s) if is_reference(&s) => self.lookup(&s),
            Value::Array(items) => items
                .into_iter()
                .map(|v| self.walk(v, depth + 1))
                .collect::<Result<Vec<_>, _>>()
                .map(Value::Array),
            Value::Object(map) => map
                .into_iter()
                .map(|(k, v)| self.walk(v, depth + 1).map(|v| (k, v)))
                .collect::<Result<serde_json::Map<_, _>, _>>()
                .map(Value::Object),
            other => Ok(other),
        }
    }

    fn lookup(&self, reference: &str) -> Result<Value, PrevRefError> {
        let malformed = || PrevRefError::Malformed {
            reference: reference.to_string(),
        };
        let rest = &reference[PREV_REF_PREFIX.len()..];
        let (call_id, path) = match rest.split_once('.') {
            Some((c, p)) => (c, Some(p)),
            None => (rest, None),
        };
        if call_id.is_empty() {
            return Err(malformed());
        }
        let entry = self
            .entries
            .get(call_id)
            .ok_or_else(|| PrevRefError::UnknownCall {
                reference: reference.to_string(),
                call_id: call_id.to_string(),
            })?;
        let Some(mut cur) = entry.payload.as_ref() else {
            return Err(PrevRefError::TooLarge {
                reference: reference.to_string(),
                call_id: call_id.to_string(),
            });
        };
        if let Some(path) = path {
            for segment in path.split('.') {
                if segment.is_empty() {
                    return Err(malformed());
                }
                let next = match cur {
                    Value::Object(m) => m.get(segment),
                    Value::Array(a) if segment.bytes().all(|b| b.is_ascii_digit()) => {
                        segment.parse::<usize>().ok().and_then(|i| a.get(i))
                    }
                    _ => None,
                };
                cur = next.ok_or_else(|| PrevRefError::PathNotFound {
                    reference: reference.to_string(),
                    segment: segment.to_string(),
                })?;
            }
        }
        Ok(cur.clone())
    }
}

/// A reference is `prev:` plus a remainder without ASCII whitespace (empty remainder is
/// still a reference so that it fails closed as malformed).
fn is_reference(s: &str) -> bool {
    s.strip_prefix(PREV_REF_PREFIX)
        .is_some_and(|rest| !rest.bytes().any(|b| b.is_ascii_whitespace()))
}
