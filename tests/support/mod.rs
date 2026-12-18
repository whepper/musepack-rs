//! Shared helpers for the Musepack decoder integration tests.
//!
//! The committed oracle is a flat JSONL file; a tiny field extractor avoids
//! pulling a JSON parser into the test dependencies.
#![allow(dead_code)]

use sha2::{Digest, Sha256};

/// SHA-256 of `data`, lowercase hex.
pub fn sha256_hex(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

fn raw_field<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let needle = format!("\"{key}\":");
    let start = line.find(&needle)? + needle.len();
    let rest = line[start..].trim_start();
    if let Some(rest) = rest.strip_prefix('"') {
        let end = rest.find('"')?;
        Some(&rest[..end])
    } else {
        let end = rest.find([',', '}']).unwrap_or(rest.len());
        Some(rest[..end].trim())
    }
}

/// Extracts a string field from a flat JSON object line.
pub fn json_string(line: &str, key: &str) -> Option<String> {
    raw_field(line, key).map(str::to_string)
}

/// Extracts a numeric field from a flat JSON object line.
pub fn json_number(line: &str, key: &str) -> Option<f64> {
    raw_field(line, key).and_then(|value| value.parse().ok())
}
