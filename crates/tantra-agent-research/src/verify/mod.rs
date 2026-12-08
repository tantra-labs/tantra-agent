//! Static strategy verification backend (§2.3 of plan 0002, Gap 0018).
//!
//! `StrategyVerifier` performs a static source scan of a candidate strategy before any
//! backtest runs, rejecting strategies that exhibit lookahead bias, in-sample data
//! leakage, or NoFX safety violations (direct unsandboxed network/FS/process access).
//!
//! Comments (`//`, `/* ... */`, Python `#`) are stripped before token normalization so
//! whitespace/comment obfuscation (`std /* */ :: fs`, `use std::fs as f`, multi-line
//! imports) cannot bypass checks, while staying dependency-light for any profile (including WASM).

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// A strategy submitted for static verification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StrategyManifest {
    /// Strategy identifier.
    pub id: String,
    /// Strategy source code to scan.
    pub source_code: String,
    /// Instruments the strategy references.
    pub instruments: Vec<String>,
    /// Timeframe (e.g. "1min", "1day").
    pub timeframe: String,
    /// Whether the strategy uses machine learning.
    pub uses_ml: bool,
}

impl StrategyManifest {
    pub fn new(id: impl Into<String>, source_code: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            source_code: source_code.into(),
            instruments: Vec::new(),
            timeframe: "1day".to_string(),
            uses_ml: false,
        }
    }

    pub fn with_instruments(mut self, instruments: Vec<String>) -> Self {
        self.instruments = instruments;
        self
    }

    pub fn with_timeframe(mut self, timeframe: impl Into<String>) -> Self {
        self.timeframe = timeframe.into();
        self
    }

    pub fn with_ml(mut self, uses_ml: bool) -> Self {
        self.uses_ml = uses_ml;
        self
    }
}

/// A single static verification violation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Violation {
    /// Future information used while forming a signal (bar[i + k], k >= 0).
    LookaheadBias { detail: String, line: usize },
    /// A scaler / model fitted before the train/test split or on the full dataset.
    DataLeakage { detail: String, line: usize },
    /// Direct unsandboxed network / filesystem / process access.
    NoFXSafety { detail: String, line: usize },
}

/// Result of static verification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerificationReport {
    /// `true` when no violations were detected.
    pub clean: bool,
    /// All detected violations, in source order.
    pub violations: Vec<Violation>,
}

impl VerificationReport {
    /// A clean report with no violations.
    pub fn clean() -> Self {
        Self {
            clean: true,
            violations: Vec::new(),
        }
    }
}

/// Errors from static verification.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum VerificationError {
    /// One or more violations were found; see the attached report.
    #[error("verification failed: {} violation(s) found", .0.len())]
    ViolationsFound(Vec<Violation>),
    /// The manifest could not be parsed / normalized.
    #[error("parse error: {0}")]
    ParseError(String),
}

/// Static strategy verifier.
pub struct StrategyVerifier;

impl Default for StrategyVerifier {
    fn default() -> Self {
        Self
    }
}

/// Strip `/* ... */` block comments, `// ...` line comments, and Python `# ...`
/// line comments while preserving newlines so 1-indexed line numbers remain exact.
fn strip_comments_preserve_lines(src: &str) -> String {
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0usize;
    let mut in_block = false;
    let mut in_single = false;
    let mut in_double = false;

    while i < len {
        let b = bytes[i];
        if in_block {
            if b == b'*' && i + 1 < len && bytes[i + 1] == b'/' {
                in_block = false;
                out.push(' ');
                i += 2;
            } else {
                if b == b'\n' {
                    out.push('\n');
                }
                i += 1;
            }
            continue;
        }

        if in_single {
            out.push(b as char);
            if b == b'\\' && i + 1 < len {
                out.push(bytes[i + 1] as char);
                i += 2;
                continue;
            }
            if b == b'\'' || b == b'\n' {
                in_single = false;
            }
            i += 1;
            continue;
        }

        if in_double {
            out.push(b as char);
            if b == b'\\' && i + 1 < len {
                out.push(bytes[i + 1] as char);
                i += 2;
                continue;
            }
            if b == b'"' || b == b'\n' {
                in_double = false;
            }
            i += 1;
            continue;
        }

        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            in_block = true;
            out.push(' ');
            i += 2;
            continue;
        }
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'#' {
            // Preserve Rust attributes `#[...]` or `#![...]` while stripping Python `#` comments.
            let next = bytes.get(i + 1).copied();
            if next != Some(b'[') && next != Some(b'!') {
                while i < len && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
        }

        if b == b'\'' {
            // Skip Rust lifetime tokens like `'a` vs single-quoted literals.
            let is_char_or_py = bytes
                .get(i + 1)
                .is_some_and(|&c| c == b'\\' || bytes.get(i + 2) == Some(&b'\''))
                || src[i + 1..].contains('\'');
            if is_char_or_py
                && !bytes
                    .get(i + 1)
                    .is_some_and(|&c| c.is_ascii_alphabetic() && bytes.get(i + 2) != Some(&b'\''))
            {
                in_single = true;
            }
        } else if b == b'"' {
            in_double = true;
        }

        out.push(b as char);
        i += 1;
    }

    out
}

/// Remove all ASCII whitespace and lowercase so obfuscations like `std :: fs`
/// or `std::\nfs` normalize to `std::fs`. Returns `(compact, line_for_each_char)`.
fn compact_with_lines(stripped: &str) -> (String, Vec<usize>) {
    let mut compact = String::with_capacity(stripped.len());
    let mut lines = Vec::with_capacity(stripped.len());
    let mut lineno = 1usize;
    for ch in stripped.chars() {
        if ch == '\n' {
            lineno += 1;
            continue;
        }
        if ch.is_ascii_whitespace() {
            continue;
        }
        compact.push(ch.to_ascii_lowercase());
        lines.push(lineno);
    }
    (compact, lines)
}

impl StrategyVerifier {
    /// Statically verify a strategy manifest.
    ///
    /// Returns the clean `VerificationReport` when no violations are detected, or
    /// `VerificationError::ViolationsFound` otherwise.
    pub fn verify_manifest(
        &self,
        manifest: &StrategyManifest,
        _strict: bool,
    ) -> Result<VerificationReport, VerificationError> {
        let stripped = strip_comments_preserve_lines(&manifest.source_code);
        let mut violations: Vec<Violation> = Vec::new();
        for (i, raw_line) in stripped.lines().enumerate() {
            let line = raw_line.trim();
            if line.is_empty() {
                continue;
            }
            let lineno = i + 1;
            if let Some(detail) = scan_lookahead_bias(line) {
                violations.push(Violation::LookaheadBias {
                    detail,
                    line: lineno,
                });
            }
            if let Some(detail) = scan_data_leakage(line, manifest.uses_ml) {
                violations.push(Violation::DataLeakage {
                    detail,
                    line: lineno,
                });
            }
            if let Some(detail) = scan_nofx_safety(line) {
                violations.push(Violation::NoFXSafety {
                    detail,
                    line: lineno,
                });
            }
        }

        // Cross-line / token-split catch: scan compacted whole-source stream so
        // multi-line obfuscations like `std::\nfs` are also caught cleanly.
        let (compact, line_map) = compact_with_lines(&stripped);
        for (pattern, desc) in nofx_compact_patterns() {
            if let Some(byte_idx) = compact.find(pattern) {
                let char_idx = compact[..byte_idx].chars().count();
                let lineno = line_map.get(char_idx).copied().unwrap_or(1);
                if !violations
                    .iter()
                    .any(|v| matches!(v, Violation::NoFXSafety { line, .. } if *line == lineno))
                {
                    violations.push(Violation::NoFXSafety {
                        detail: format!("unsandboxed system access ({desc})"),
                        line: lineno,
                    });
                }
            }
        }

        let report = VerificationReport {
            clean: violations.is_empty(),
            violations,
        };
        if report.clean {
            Ok(report)
        } else {
            Err(VerificationError::ViolationsFound(
                report.violations.clone(),
            ))
        }
    }
}

fn compact_ascii(line: &str) -> String {
    line.chars()
        .filter(|c| !c.is_ascii_whitespace())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// Detect lookahead bias: accessing future bars relative to the current bar.
fn scan_lookahead_bias(line: &str) -> Option<String> {
    let l = line.to_ascii_lowercase();
    let c = compact_ascii(line);
    let raw_patterns = ["future", "tomorrow", "lookahead"];
    for p in &raw_patterns {
        if l.contains(p) {
            return Some(format!("possible future bar access: '{line}'"));
        }
    }
    let compact_patterns = ["[i+", "i+1", "i+2", "shift(-", ".shift(-"];
    for p in &compact_patterns {
        if c.contains(p) {
            return Some(format!("possible future bar access: '{line}'"));
        }
    }
    None
}

/// Detect data leakage: fitting on the full dataset before the train/test split.
fn scan_data_leakage(line: &str, uses_ml: bool) -> Option<String> {
    let c = compact_ascii(line);
    let always_leaky = ["train_test_split", "shuffle=true"];
    for p in &always_leaky {
        if c.contains(p) {
            return Some(format!("possible train/test leakage: '{line}'"));
        }
    }
    if uses_ml {
        let ml_fit = [".fit(", "fit_transform(", "standardscaler", "minmaxscaler"];
        for p in &ml_fit {
            if c.contains(p) {
                return Some(format!("possible ML fit-before-split leakage: '{line}'"));
            }
        }
    }
    None
}

fn nofx_compact_patterns() -> &'static [(&'static str, &'static str)] {
    &[
        ("std::fs", "std::fs filesystem access"),
        ("fs::read", "fs::read filesystem access"),
        ("fs::write", "fs::write filesystem access"),
        ("fs::open", "fs::open filesystem access"),
        ("fs::file", "fs::File filesystem access"),
        ("std::net", "std::net network access"),
        ("tcpstream", "TcpStream network access"),
        ("tcplistener", "TcpListener network access"),
        ("udpsocket", "UdpSocket network access"),
        ("reqwest", "reqwest HTTP client"),
        ("ureq", "ureq HTTP client"),
        ("hyper::", "hyper network client"),
        ("tokio::fs", "tokio::fs filesystem access"),
        ("tokio::net", "tokio::net network access"),
        ("tokio::process", "tokio::process execution"),
        ("async_std::fs", "async_std::fs filesystem access"),
        ("async_std::net", "async_std::net network access"),
        ("std::process", "std::process execution"),
        ("process::command", "process::Command execution"),
        ("command::new", "Command::new process spawn"),
        ("std::env", "std::env environment access"),
        ("std::command", "std::Command execution"),
        ("include_str!(", "include_str! compile-time file read"),
        ("include_bytes!(", "include_bytes! compile-time file read"),
        ("include!(", "include! compile-time file read"),
        ("env!(", "env! environment read"),
        ("option_env!(", "option_env! environment read"),
        ("libc::", "libc FFI access"),
        ("extern\"c\"", "extern \"C\" FFI declaration"),
        ("__import__(", "Python dynamic __import__"),
        ("importlib", "Python importlib dynamic import"),
        ("exec(", "Python dynamic exec()"),
        ("eval(", "Python dynamic eval()"),
        ("subprocess", "Python subprocess execution"),
        ("os.system", "Python os.system execution"),
        ("os.popen", "Python os.popen execution"),
        ("os.spawn", "Python os.spawn execution"),
        ("pathlib", "Python pathlib filesystem access"),
        ("urllib", "Python urllib network access"),
        ("requests.", "Python requests network access"),
        ("socket.", "Python socket network access"),
        ("ctypes", "Python ctypes FFI access"),
    ]
}

/// Detect NoFX safety violations: direct unsandboxed I/O or FFI/dynamic execution.
fn scan_nofx_safety(line: &str) -> Option<String> {
    let c = compact_ascii(line);
    for (p, _) in nofx_compact_patterns() {
        if c.contains(p) {
            return Some(format!("unsandboxed system access: '{line}'"));
        }
    }
    None
}
