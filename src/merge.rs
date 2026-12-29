//! Three-way merging for JSONL records with string IDs.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;
use thiserror::Error;

/// Errors that prevent a JSONL merge from producing an unambiguous result.
#[derive(Debug, Error)]
pub enum MergeError {
    #[error("{input} line {line}: invalid JSON: {source}")]
    InvalidJson {
        input: &'static str,
        line: usize,
        source: serde_json::Error,
    },
    #[error("{input} line {line}: expected an object with a string id")]
    InvalidId { input: &'static str, line: usize },
    #[error("{input} line {line}: duplicate id {id:?}")]
    DuplicateId {
        input: &'static str,
        line: usize,
        id: String,
    },
    #[error("conflicting changes to ids: {0:?}")]
    Conflicts(Vec<String>),
}

fn parse(input: &'static str, text: &str) -> Result<BTreeMap<String, Value>, MergeError> {
    let mut records = BTreeMap::new();
    for (index, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let line_number = index + 1;
        let value: Value =
            serde_json::from_str(line).map_err(|source| MergeError::InvalidJson {
                input,
                line: line_number,
                source,
            })?;
        let id = value
            .as_object()
            .and_then(|object| object.get("id"))
            .and_then(Value::as_str)
            .ok_or(MergeError::InvalidId {
                input,
                line: line_number,
            })?
            .to_owned();
        if records.insert(id.clone(), value).is_some() {
            return Err(MergeError::DuplicateId {
                input,
                line: line_number,
                id,
            });
        }
    }
    Ok(records)
}

/// Merge records by ID, including deletions. Output is sorted by ID and ends in a newline
/// when nonempty. Divergent changes, including delete versus edit, are conflicts.
pub fn merge_jsonl_3way(base: &str, ours: &str, theirs: &str) -> Result<String, MergeError> {
    let base = parse("base", base)?;
    let ours = parse("ours", ours)?;
    let theirs = parse("theirs", theirs)?;
    let ids: BTreeSet<_> = base
        .keys()
        .chain(ours.keys())
        .chain(theirs.keys())
        .collect();
    let mut merged = String::new();
    let mut conflicts = Vec::new();
    for id in ids {
        let (base, ours, theirs) = (base.get(id), ours.get(id), theirs.get(id));
        let selected = if ours == theirs {
            ours
        } else if ours == base {
            theirs
        } else if theirs == base {
            ours
        } else {
            conflicts.push(id.clone());
            continue;
        };
        if let Some(record) = selected {
            merged.push_str(&record.to_string());
            merged.push('\n');
        }
    }
    if conflicts.is_empty() {
        Ok(merged)
    } else {
        Err(MergeError::Conflicts(conflicts))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_additions_updates_and_deletions() {
        let base = "{\"id\":\"a\",\"v\":1}\n{\"id\":\"b\"}\n{\"id\":\"c\"}\n";
        let ours = "{\"id\":\"a\",\"v\":2}\n{\"id\":\"b\"}\n{\"id\":\"d\"}\n";
        let theirs = "{\"id\":\"a\",\"v\":1}\n{\"id\":\"b\"}\n{\"id\":\"c\"}\n{\"id\":\"e\"}\n";
        assert_eq!(
            merge_jsonl_3way(base, ours, theirs).unwrap(),
            "{\"id\":\"a\",\"v\":2}\n{\"id\":\"b\"}\n{\"id\":\"d\"}\n{\"id\":\"e\"}\n"
        );
        assert_eq!(merge_jsonl_3way(base, ours, ours).unwrap(), ours);
    }
    #[test]
    fn detects_conflicts_and_invalid_inputs() {
        let base = "{\"id\":\"a\",\"v\":1}";
        let ours = "{\"id\":\"a\",\"v\":2}";
        let theirs = "{\"id\":\"a\",\"v\":3}";
        assert!(
            matches!(merge_jsonl_3way(base, ours, theirs), Err(MergeError::Conflicts(ids)) if ids == ["a"])
        );
        assert!(matches!(
            merge_jsonl_3way(base, "", theirs),
            Err(MergeError::Conflicts(_))
        ));
        assert!(matches!(
            merge_jsonl_3way("", "{}", ""),
            Err(MergeError::InvalidId { .. })
        ));
        assert!(matches!(
            merge_jsonl_3way("", "{\"id\":\"x\"}\n{\"id\":\"x\"}", ""),
            Err(MergeError::DuplicateId { .. })
        ));
    }
}
