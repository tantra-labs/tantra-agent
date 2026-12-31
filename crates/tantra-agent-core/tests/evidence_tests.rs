//! Tests for tool-output reference chaining (tantra-agent gap 0031, plan 0023).

use serde_json::{Value, json};
use tantra_agent_core::evidence::{EvidenceStore, PrevRefError};

fn store() -> EvidenceStore {
    let mut s = EvidenceStore::new();
    s.record(
        "c1",
        &json!({"bars": [1, 2, 3], "rows": [{"close": "9.5"}], "meta": {"sym": "X"}}),
    );
    s
}

#[test]
fn whole_output_ref() {
    let out = store().resolve(json!({"a": "prev:c1"})).unwrap();
    assert_eq!(out["a"]["bars"], json!([1, 2, 3]));
}

#[test]
fn key_and_index_paths() {
    let s = store();
    assert_eq!(s.resolve(json!("prev:c1.meta.sym")).unwrap(), json!("X"));
    assert_eq!(s.resolve(json!("prev:c1.bars")).unwrap(), json!([1, 2, 3]));
    assert_eq!(
        s.resolve(json!("prev:c1.rows.0.close")).unwrap(),
        json!("9.5")
    );
}

#[test]
fn nested_in_args() {
    let out = store()
        .resolve(json!({"o": {"l": ["prev:c1.bars", "keep"]}, "n": 3}))
        .unwrap();
    assert_eq!(out, json!({"o": {"l": [[1, 2, 3], "keep"]}, "n": 3}));
}

#[test]
fn non_prev_untouched() {
    let input = json!({"a": "hello", "b": "xprev:c1", "c": null, "d": 1.5});
    assert_eq!(store().resolve(input.clone()).unwrap(), input);
}

#[test]
fn malformed() {
    for r in ["prev:", "prev:c1.", "prev:c1..x", "prev:.x"] {
        assert!(
            matches!(
                store().resolve(json!(r)),
                Err(PrevRefError::Malformed { .. })
            ),
            "{r}"
        );
    }
}

#[test]
fn unknown_call() {
    assert!(matches!(
        store().resolve(json!("prev:nope.x")),
        Err(PrevRefError::UnknownCall { .. })
    ));
}

#[test]
fn path_not_found() {
    let s = store();
    for r in [
        "prev:c1.missing",
        "prev:c1.bars.9",
        "prev:c1.meta.sym.0",
        "prev:c1.bars.x",
    ] {
        assert!(
            matches!(s.resolve(json!(r)), Err(PrevRefError::PathNotFound { .. })),
            "{r}"
        );
    }
}

#[test]
fn too_large() {
    let mut s = EvidenceStore::with_limits(8, 10, 1000);
    s.record("big", &json!({"k": "0123456789abcdef"}));
    assert!(s.get("big").is_none());
    assert!(matches!(
        s.resolve(json!("prev:big")),
        Err(PrevRefError::TooLarge { .. })
    ));
}

#[test]
fn fifo_eviction_by_count() {
    let mut s = EvidenceStore::with_limits(2, 1000, 10_000);
    for id in ["a", "b", "c"] {
        s.record(id, &json!(1));
    }
    assert_eq!(s.len(), 2);
    assert!(s.get("a").is_none());
    assert!(s.get("b").is_some() && s.get("c").is_some());
}

#[test]
fn fifo_eviction_by_bytes() {
    let mut s = EvidenceStore::with_limits(10, 100, 12);
    s.record("a", &json!("123456")); // 8 bytes
    s.record("b", &json!("123456")); // 8 bytes -> evict a
    assert!(s.get("a").is_none());
    assert!(s.get("b").is_some());
    assert_eq!(s.total_bytes(), 8);
}

#[test]
fn re_record_replaces() {
    let mut s = EvidenceStore::new();
    s.record("a", &json!(1));
    s.record("a", &json!(2));
    assert_eq!(s.len(), 1);
    assert_eq!(s.get("a"), Some(&json!(2)));
    assert_eq!(s.total_bytes(), 1);
}

fn nest(levels: usize) -> Value {
    let mut v: Value = json!("leaf");
    for _ in 0..levels {
        let mut m = serde_json::Map::new();
        m.insert("n".into(), v);
        v = Value::Object(m);
    }
    v
}

#[test]
fn depth_boundary() {
    assert!(store().resolve(nest(128)).is_ok());
    assert_eq!(store().resolve(nest(129)), Err(PrevRefError::TooDeep));
}

#[test]
fn whitespace_strings_pass_through() {
    let input = json!({"a": "prev: close", "b": "prev:c1.bars now", "c": "prev:\tx"});
    assert_eq!(store().resolve(input.clone()).unwrap(), input);
}

#[test]
fn no_whitespace_remainder_fails_closed() {
    assert!(matches!(
        store().resolve(json!("prev:close")),
        Err(PrevRefError::UnknownCall { .. })
    ));
    assert!(matches!(
        store().resolve(json!("prev:")),
        Err(PrevRefError::Malformed { .. })
    ));
}

#[test]
fn index_must_be_ascii_digits() {
    assert!(matches!(
        store().resolve(json!("prev:c1.bars.+0")),
        Err(PrevRefError::PathNotFound { .. })
    ));
    assert_eq!(store().resolve(json!("prev:c1.bars.0")).unwrap(), json!(1));
}
