use serde_json::json;
use tantra_agent_core::{CatalogEntry, ToolOrigin, ToolSpec, UnifiedToolCatalog};

fn entry(name: &str, desc: &str, cat: &str, origin: ToolOrigin) -> CatalogEntry {
    CatalogEntry {
        spec: ToolSpec::new(name, desc, json!({})),
        category: cat.to_string(),
        origin,
    }
}

fn sample() -> UnifiedToolCatalog {
    let mut c = UnifiedToolCatalog::new();
    c.insert(entry(
        "tantra_garch",
        "Volatility model",
        "volatility",
        ToolOrigin::Quant,
    ));
    c.insert(entry(
        "market_quote",
        "Live Quote",
        "market",
        ToolOrigin::Chat,
    ));
    c.insert(entry(
        "run_backtest",
        "Run a backtest",
        "quant",
        ToolOrigin::Quant,
    ));
    c
}

#[test]
fn first_insert_wins() {
    let mut c = UnifiedToolCatalog::new();
    assert!(c.insert(entry("x", "a", "quant", ToolOrigin::Quant)));
    assert!(!c.insert(entry("x", "b", "chat", ToolOrigin::Chat)));
    assert_eq!(c.len(), 1);
    assert_eq!(c.get("x").map(|e| e.origin), Some(ToolOrigin::Quant));
}

#[test]
fn get_resolves_prefix_both_ways() {
    let c = sample();
    assert!(c.get("garch").is_some());
    assert!(c.get("tantra_garch").is_some());
    assert!(c.get("tantra_market_quote").is_some());
    assert!(c.get("nope").is_none());
}

#[test]
fn search_query_and_category() {
    let c = sample();
    let hits = c.search("QUOTE", None);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].spec.name, "market_quote");
    assert_eq!(c.search("backtest", Some("market")).len(), 0);
    assert_eq!(c.search("backtest", Some("quant")).len(), 1);
    assert_eq!(c.search("volatility", None).len(), 1);
}

#[test]
fn all_category_and_empty_query() {
    let c = sample();
    assert_eq!(c.search("", Some("all")).len(), 3);
    assert_eq!(c.search("", None).len(), 3);
    assert!(!c.is_empty());
}

#[test]
fn categories_sorted_unique() {
    let mut c = sample();
    c.insert(entry("other", "d", "market", ToolOrigin::Chat));
    assert_eq!(c.categories(), vec!["market", "quant", "volatility"]);
    let names: Vec<_> = c.entries().map(|e| e.spec.name.clone()).collect();
    let mut sorted = names.clone();
    sorted.sort();
    assert_eq!(names, sorted);
}
