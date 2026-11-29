//! Unified tool catalog shared by the MCP server and the in-process chat/ACP host.
//!
//! Pure data: no I/O, no clocks. Entries are keyed by exact tool name; the
//! first insert for a name wins so callers control precedence by insert order.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::tool::ToolSpec;

/// Which tool family a catalog entry originates from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolOrigin {
    /// MCP quantitative tool.
    Quant,
    /// In-process chat tool.
    Chat,
}

/// One tool in the unified catalog.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CatalogEntry {
    pub spec: ToolSpec,
    pub category: String,
    pub origin: ToolOrigin,
}

/// Name-keyed catalog of tools from every origin.
#[derive(Debug, Clone, Default)]
pub struct UnifiedToolCatalog {
    entries: BTreeMap<String, CatalogEntry>,
}

impl UnifiedToolCatalog {
    pub fn new() -> Self {
        Self::default()
    }

    /// Insert an entry. The first insert for a name wins; returns `false` (and
    /// keeps the existing entry) on collision.
    pub fn insert(&mut self, entry: CatalogEntry) -> bool {
        if self.entries.contains_key(&entry.spec.name) {
            return false;
        }
        self.entries.insert(entry.spec.name.clone(), entry);
        true
    }

    /// Resolve by exact name, then with the `tantra_` prefix stripped, then
    /// with `tantra_` prepended.
    pub fn get(&self, name: &str) -> Option<&CatalogEntry> {
        if let Some(e) = self.entries.get(name) {
            return Some(e);
        }
        if let Some(stripped) = name.strip_prefix("tantra_") {
            if let Some(e) = self.entries.get(stripped) {
                return Some(e);
            }
        }
        self.entries.get(&format!("tantra_{name}"))
    }

    /// Entries sorted by name.
    pub fn entries(&self) -> impl Iterator<Item = &CatalogEntry> {
        self.entries.values()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Case-insensitive substring match on name or description; `category` of
    /// `None` or `"all"` disables category filtering.
    pub fn search(&self, query: &str, category: Option<&str>) -> Vec<&CatalogEntry> {
        let q = query.to_lowercase();
        self.entries()
            .filter(|e| {
                let hit = q.is_empty()
                    || e.spec.name.to_lowercase().contains(&q)
                    || e.spec.description.to_lowercase().contains(&q);
                let cat_ok = category.is_none_or(|c| c == "all" || e.category == c);
                hit && cat_ok
            })
            .collect()
    }

    /// Sorted, unique category names.
    pub fn categories(&self) -> Vec<String> {
        let mut cats: Vec<String> = self.entries().map(|e| e.category.clone()).collect();
        cats.sort();
        cats.dedup();
        cats
    }
}
