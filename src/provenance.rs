use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Component, Path, PathBuf},
};

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Confidence {
    Verified,
    Hypothesis,
    Superseded,
}

impl std::fmt::Display for Confidence {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Verified => "verified",
            Self::Hypothesis => "hypothesis",
            Self::Superseded => "superseded",
        })
    }
}

impl Confidence {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "verified" => Some(Self::Verified),
            "hypothesis" => Some(Self::Hypothesis),
            "superseded" => Some(Self::Superseded),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefKind {
    File,
    Commit,
    Issue,
    Url,
    Record,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct ProvenanceRef {
    pub source_ref: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_verified: Option<String>,
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ProvenanceError {
    #[error("invalid provenance reference: {0}")]
    InvalidSyntax(String),
    #[error("path traversal is not allowed: {0}")]
    Traversal(String),
    #[error("unsupported provenance scheme: {0}")]
    UnsupportedScheme(String),
    #[error("invalid RFC 3339 timestamp: {0}")]
    InvalidTimestamp(String),
    #[error("invalid or missing root: {0}")]
    InvalidRoot(PathBuf),
    #[error("provenance target does not exist: {0}")]
    MissingTarget(PathBuf),
    #[error("ambiguous record references: {0:?}")]
    AmbiguousRecord(Vec<String>),
    #[error(transparent)]
    Io(#[from] io::Error),
}

impl ProvenanceError {
    pub fn error_code(&self) -> crate::output::ErrorCode {
        use crate::output::ErrorCode;
        match self {
            Self::InvalidSyntax(_)
            | Self::Traversal(_)
            | Self::UnsupportedScheme(_)
            | Self::InvalidTimestamp(_) => ErrorCode::Usage,
            Self::InvalidRoot(_) | Self::MissingTarget(_) => ErrorCode::NotFound,
            Self::AmbiguousRecord(_) => ErrorCode::Conflict,
            Self::Io(_) => ErrorCode::General,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecordRefStatus {
    Found,
    Missing,
    Ambiguous(Vec<String>),
}

/// Parses and validates a provenance reference without accessing the filesystem.
pub fn parse_source_ref(raw: &str) -> Result<(RefKind, &str), ProvenanceError> {
    let (scheme, locator) = raw
        .split_once(':')
        .ok_or_else(|| ProvenanceError::InvalidSyntax(raw.into()))?;
    if locator.is_empty() {
        return Err(ProvenanceError::InvalidSyntax(raw.into()));
    }
    let kind = match scheme {
        "file" => {
            if locator.contains('%') {
                return Err(ProvenanceError::InvalidSyntax(raw.into()));
            }
            if Path::new(locator).is_absolute()
                || locator.starts_with('\\')
                || (locator.as_bytes().get(1) == Some(&b':')
                    && locator.as_bytes()[0].is_ascii_alphabetic())
            {
                return Err(ProvenanceError::Traversal(raw.into()));
            }
            if locator
                .split(['/', '\\'])
                .any(|component| component == "..")
            {
                return Err(ProvenanceError::Traversal(raw.into()));
            }
            RefKind::File
        }
        "commit" => RefKind::Commit,
        "issue" => RefKind::Issue,
        "url" => {
            if locator.chars().any(|c| c.is_whitespace() || c.is_control()) {
                return Err(ProvenanceError::InvalidSyntax(raw.into()));
            }
            let rest = locator
                .strip_prefix("https://")
                .or_else(|| locator.strip_prefix("http://"))
                .ok_or_else(|| ProvenanceError::UnsupportedScheme(raw.into()))?;
            let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
            let host_port = host.rsplit('@').next().unwrap_or_default();
            let host_name = if let Some(bracketed) = host_port.strip_prefix('[') {
                bracketed
                    .split_once(']')
                    .map(|(name, _)| name)
                    .unwrap_or_default()
            } else {
                host_port.split(':').next().unwrap_or_default()
            };
            if host_name.is_empty()
                || host
                    .bytes()
                    .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
            {
                return Err(ProvenanceError::InvalidSyntax(raw.into()));
            }
            RefKind::Url
        }
        "record" => {
            let (store, id) = locator
                .split_once(':')
                .ok_or_else(|| ProvenanceError::InvalidSyntax(raw.into()))?;
            const STORES: &[&str] = &[
                "mulch", "humus", "seeds", "espalier", "canopy", "scion", "truffle",
            ];
            if store.is_empty() || id.is_empty() || !STORES.contains(&store) {
                return Err(ProvenanceError::InvalidSyntax(raw.into()));
            }
            RefKind::Record
        }
        _ => return Err(ProvenanceError::UnsupportedScheme(scheme.into())),
    };
    Ok((kind, locator))
}

/// Validates a relative path under a root without following any path-component symlinks.
pub fn validate_path_in_root(root: &Path, rel: &Path) -> Result<PathBuf, ProvenanceError> {
    if rel.as_os_str().is_empty() || rel.is_absolute() {
        return Err(ProvenanceError::InvalidSyntax(rel.display().to_string()));
    }
    for component in rel.components() {
        match component {
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(ProvenanceError::Traversal(rel.display().to_string()));
            }
            _ => {}
        }
    }
    let root_canon =
        fs::canonicalize(root).map_err(|_| ProvenanceError::InvalidRoot(root.into()))?;
    if rel == Path::new(".") {
        return Ok(root_canon);
    }
    let mut current = root.to_path_buf();
    for component in rel.components() {
        if let Component::Normal(name) = component {
            current.push(name);
            match fs::symlink_metadata(&current) {
                Ok(meta) if meta.file_type().is_symlink() => {
                    return Err(ProvenanceError::Traversal(rel.display().to_string()));
                }
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => break,
                Err(error) if error.kind() == io::ErrorKind::NotADirectory => {
                    return Err(ProvenanceError::InvalidSyntax(rel.display().to_string()));
                }
                Err(error) => return Err(error.into()),
            }
        }
    }
    let target = root.join(rel);
    let mut ancestor = target.as_path();
    while !ancestor.exists() {
        ancestor = ancestor
            .parent()
            .ok_or_else(|| ProvenanceError::InvalidRoot(root.into()))?;
    }
    let ancestor_canon = fs::canonicalize(ancestor)?;
    if !ancestor_canon.starts_with(&root_canon) {
        return Err(ProvenanceError::Traversal(rel.display().to_string()));
    }
    Ok(target)
}

pub fn validate_file_ref_in_root(root: &Path, rel: &str) -> Result<PathBuf, ProvenanceError> {
    let path = validate_path_in_root(root, Path::new(rel))?;
    let metadata = fs::metadata(&path).map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            ProvenanceError::MissingTarget(path.clone())
        } else {
            ProvenanceError::Io(error)
        }
    })?;
    if !metadata.is_file() {
        return Err(ProvenanceError::MissingTarget(path));
    }
    Ok(path)
}

/// Validates RFC 3339 date-time syntax and calendar ranges without a time dependency.
pub fn validate_rfc3339(ts: &str) -> Result<(), ProvenanceError> {
    let invalid = || ProvenanceError::InvalidTimestamp(ts.into());
    let b = ts.as_bytes();
    if b.len() < 20
        || b[4] != b'-'
        || b[7] != b'-'
        || !matches!(b[10], b'T' | b't')
        || b[13] != b':'
        || b[16] != b':'
    {
        return Err(invalid());
    }
    fn digits(bytes: &[u8]) -> Option<u32> {
        bytes.iter().try_fold(0_u32, |n, b| {
            if b.is_ascii_digit() {
                Some(n * 10 + u32::from(*b - b'0'))
            } else {
                None
            }
        })
    }
    let year = digits(&b[0..4]).ok_or_else(invalid)?;
    let month = digits(&b[5..7]).ok_or_else(invalid)?;
    let day = digits(&b[8..10]).ok_or_else(invalid)?;
    let hour = digits(&b[11..13]).ok_or_else(invalid)?;
    let minute = digits(&b[14..16]).ok_or_else(invalid)?;
    let second = digits(&b[17..19]).ok_or_else(invalid)?;
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return Err(invalid()),
    };
    if day == 0 || day > days || hour > 23 || minute > 59 || second > 60 {
        return Err(invalid());
    }
    let mut cursor = 19;
    if b.get(cursor) == Some(&b'.') {
        cursor += 1;
        let start = cursor;
        while b.get(cursor).is_some_and(u8::is_ascii_digit) {
            cursor += 1;
        }
        if cursor == start {
            return Err(invalid());
        }
    }
    match b.get(cursor..) {
        Some([b'Z' | b'z']) => {}
        Some([sign @ (b'+' | b'-'), h1, h2, b':', m1, m2]) => {
            if digits(&[*h1, *h2]).is_none_or(|v| v > 23)
                || digits(&[*m1, *m2]).is_none_or(|v| v > 59)
                || !matches!(sign, b'+' | b'-')
            {
                return Err(invalid());
            }
        }
        _ => return Err(invalid()),
    }
    Ok(())
}

pub fn detect_supersession_cycles(edges: &[(String, Vec<String>)]) -> Vec<Vec<String>> {
    let graph: BTreeMap<_, _> = edges
        .iter()
        .map(|(id, targets)| (id.as_str(), targets))
        .collect();
    let mut cycles = BTreeSet::<Vec<String>>::new();
    for (start, _) in edges {
        let mut path = vec![start.as_str()];
        let mut active = BTreeSet::from([start.as_str()]);
        walk_cycles(start, start, &graph, &mut path, &mut active, &mut cycles);
    }
    cycles.into_iter().collect()
}

fn walk_cycles<'a>(
    start: &'a str,
    node: &'a str,
    graph: &BTreeMap<&'a str, &'a Vec<String>>,
    path: &mut Vec<&'a str>,
    active: &mut BTreeSet<&'a str>,
    cycles: &mut BTreeSet<Vec<String>>,
) {
    for next in graph
        .get(node)
        .copied()
        .into_iter()
        .flatten()
        .map(String::as_str)
    {
        if next == start {
            let members: Vec<String> = path.iter().map(|s| (*s).into()).collect();
            let pivot = members
                .iter()
                .enumerate()
                .min_by_key(|(_, value)| *value)
                .map(|(index, _)| index)
                .unwrap_or(0);
            let mut cycle = members[pivot..]
                .iter()
                .chain(members[..pivot].iter())
                .cloned()
                .collect::<Vec<_>>();
            if let Some(first) = cycle.first().cloned() {
                cycle.push(first);
            }
            cycles.insert(cycle);
        } else if active.insert(next) {
            path.push(next);
            walk_cycles(start, next, graph, path, active, cycles);
            path.pop();
            active.remove(next);
        }
    }
}

pub fn resolve_record_ref(
    repo_root: &Path,
    humus_root: &Path,
    store: &str,
    id: &str,
) -> Result<RecordRefStatus, ProvenanceError> {
    let (lookup_id, source_filter) = if store == "truffle" {
        id.rsplit_once('#')
            .map_or((id, None), |(source, id)| (id, Some(source)))
    } else {
        (id, None)
    };
    let base = if store == "humus" {
        humus_root
    } else {
        repo_root
    };
    let mut files = Vec::<PathBuf>::new();
    match store {
        "mulch" => {
            for area in ["expertise", "archive"] {
                let dir = base.join(".mulch").join(area);
                if dir.is_dir() {
                    files.extend(jsonl_files(&dir)?);
                }
            }
        }
        "humus" => {
            if base.is_dir() {
                files.extend(walk_extension(base, "md")?);
            }
        }
        "seeds" => files.push(base.join(".seeds/issues.jsonl")),
        "espalier" => files.extend([
            base.join(".espalier/specs.jsonl"),
            base.join(".espalier/plans.jsonl"),
        ]),
        "canopy" => files.push(base.join(".canopy/prompts.jsonl")),
        "scion" => files.extend([
            base.join(".scion/handoffs.jsonl"),
            base.join(".scion/todos.jsonl"),
        ]),
        "truffle" => files.push(base.join(".truffle/documents.jsonl")),
        _ => {
            return Err(ProvenanceError::InvalidSyntax(format!(
                "unknown store {store}"
            )));
        }
    }
    let mut match_count = 0;
    let mut locators = BTreeSet::new();
    for file in files {
        if !file.is_file() {
            continue;
        }
        if store == "humus" {
            let text = fs::read_to_string(&file)?;
            if frontmatter_id(&text).as_deref() == Some(lookup_id) {
                match_count += 1;
                locators.insert(
                    file.strip_prefix(base)
                        .unwrap_or(&file)
                        .display()
                        .to_string(),
                );
            }
            continue;
        }
        let text = fs::read_to_string(&file)?;
        for line in text.lines().filter(|line| !line.trim().is_empty()) {
            let value: serde_json::Value = serde_json::from_str(line)
                .map_err(|e| ProvenanceError::InvalidSyntax(e.to_string()))?;
            if value.get("id").and_then(serde_json::Value::as_str) == Some(lookup_id)
                && source_filter.is_none_or(|source| {
                    value.get("source").and_then(serde_json::Value::as_str) == Some(source)
                })
            {
                match_count += 1;
                locators.insert(
                    file.strip_prefix(base)
                        .unwrap_or(&file)
                        .display()
                        .to_string(),
                );
            }
        }
    }
    Ok(match match_count {
        0 => RecordRefStatus::Missing,
        1 => RecordRefStatus::Found,
        _ => RecordRefStatus::Ambiguous(locators.into_iter().collect()),
    })
}

fn jsonl_files(dir: &Path) -> Result<Vec<PathBuf>, ProvenanceError> {
    let mut files = Vec::new();
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.extension().is_some_and(|ext| ext == "jsonl") && path.is_file() {
            files.push(path);
        }
    }
    files.sort();
    Ok(files)
}

fn walk_extension(root: &Path, extension: &str) -> Result<Vec<PathBuf>, ProvenanceError> {
    let mut result = Vec::new();
    for entry in fs::read_dir(root)? {
        let path = entry?.path();
        let meta = fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            result.extend(walk_extension(&path, extension)?);
        } else if path.extension().is_some_and(|ext| ext == extension) {
            result.push(path);
        }
    }
    result.sort();
    Ok(result)
}

fn frontmatter_id(text: &str) -> Option<String> {
    let mut lines = text.lines();
    if lines.next()?.trim() != "---" {
        return None;
    }
    for line in lines {
        let line = line.trim();
        if line == "---" {
            break;
        }
        if let Some((key, value)) = line.split_once(':') {
            if key.trim() == "id" {
                return Some(value.trim().trim_matches(['\"', '\'']).to_owned());
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_refs_validate_per_scheme() {
        assert_eq!(
            parse_source_ref("file:notes/a.md").unwrap(),
            (RefKind::File, "notes/a.md")
        );
        assert_eq!(
            parse_source_ref("record:truffle:file:foo#1").unwrap(),
            (RefKind::Record, "truffle:file:foo#1")
        );
        assert!(parse_source_ref("file:../secret").is_err());
        assert!(parse_source_ref("file:/etc/passwd").is_err());
        assert!(parse_source_ref("file:a%20b").is_err());
        assert!(parse_source_ref("url:https://example.org/a%20b").is_ok());
        assert!(parse_source_ref("url:https://").is_err());
        assert!(parse_source_ref("url:https://:8080/path").is_err());
        assert!(parse_source_ref("record:unknown:id").is_err());
        assert!(parse_source_ref("wat:x").is_err());
    }

    #[test]
    fn timestamps_and_cycles_are_checked_deterministically() {
        for ts in ["2024-02-29T12:34:56Z", "2025-01-02T03:04:05.123+01:30"] {
            assert!(validate_rfc3339(ts).is_ok(), "{ts}");
        }
        for ts in [
            "2023-02-29T12:00:00Z",
            "2025-13-02T03:04:05Z",
            "2025-01-02 03:04:05Z",
            "2025-01-02T03:04:05",
            "20x5-01-02T03:04:05Z",
        ] {
            assert!(validate_rfc3339(ts).is_err(), "{ts}");
        }
        let edges = vec![
            ("a".into(), vec!["b".into()]),
            ("b".into(), vec!["a".into()]),
        ];
        assert_eq!(
            detect_supersession_cycles(&edges),
            vec![vec![
                String::from("a"),
                String::from("b"),
                String::from("a")
            ]]
        );
    }

    #[test]
    fn path_validation_rejects_escape_symlink_and_missing_file() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(
            validate_path_in_root(root.path(), Path::new(".")).unwrap(),
            fs::canonicalize(root.path()).unwrap()
        );
        assert_eq!(
            validate_path_in_root(root.path(), Path::new("./")).unwrap(),
            fs::canonicalize(root.path()).unwrap()
        );
        fs::write(root.path().join("ok"), "x").unwrap();
        assert_eq!(
            validate_file_ref_in_root(root.path(), "ok").unwrap(),
            root.path().join("ok")
        );
        assert!(matches!(
            validate_path_in_root(root.path(), Path::new("../escape")),
            Err(ProvenanceError::Traversal(_))
        ));
        assert!(matches!(
            validate_file_ref_in_root(root.path(), "missing"),
            Err(ProvenanceError::MissingTarget(_))
        ));
        assert!(validate_path_in_root(root.path(), Path::new("missing/nested/path")).is_ok());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("/etc/passwd", root.path().join("escape")).unwrap();
            assert!(validate_path_in_root(root.path(), Path::new("escape")).is_err());
            let link_root = root.path().join("root-link");
            std::os::unix::fs::symlink(root.path(), &link_root).unwrap();
            assert_eq!(
                validate_path_in_root(&link_root, Path::new(".")).unwrap(),
                fs::canonicalize(root.path()).unwrap()
            );
        }
    }

    #[test]
    fn confidence_serde_and_record_resolution_work() {
        assert_eq!(
            serde_json::to_string(&Confidence::Superseded).unwrap(),
            "\"superseded\""
        );
        assert_eq!(
            serde_json::from_str::<Confidence>("\"verified\"").unwrap(),
            Confidence::Verified
        );
        assert_eq!(Confidence::Hypothesis.to_string(), "hypothesis");
        assert_eq!(
            ProvenanceError::InvalidSyntax("x".into()).error_code(),
            crate::output::ErrorCode::Usage
        );
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join(".seeds/issues.jsonl");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, "{\"id\":\"one\"}\n").unwrap();
        assert_eq!(
            resolve_record_ref(root.path(), root.path(), "seeds", "one").unwrap(),
            RecordRefStatus::Found
        );
        let expertise = root.path().join(".mulch/expertise");
        let archive = root.path().join(".mulch/archive");
        fs::create_dir_all(&expertise).unwrap();
        fs::create_dir_all(&archive).unwrap();
        fs::write(expertise.join("a.jsonl"), "{\"id\":\"dup\"}\n").unwrap();
        fs::write(archive.join("z.jsonl"), "{\"id\":\"dup\"}\n").unwrap();
        assert_eq!(
            resolve_record_ref(root.path(), root.path(), "mulch", "dup").unwrap(),
            RecordRefStatus::Ambiguous(vec![
                ".mulch/archive/z.jsonl".into(),
                ".mulch/expertise/a.jsonl".into()
            ])
        );
        let truffle_dir = root.path().join(".truffle");
        fs::create_dir_all(&truffle_dir).unwrap();
        fs::write(
            truffle_dir.join("documents.jsonl"),
            "{\"id\":\"same\",\"source\":\"one.md\"}\n{\"id\":\"same\",\"source\":\"two.md\"}\n",
        )
        .unwrap();
        assert_eq!(
            resolve_record_ref(root.path(), root.path(), "truffle", "same").unwrap(),
            RecordRefStatus::Ambiguous(vec![".truffle/documents.jsonl".into()])
        );
        assert_eq!(
            resolve_record_ref(root.path(), root.path(), "truffle", "one.md#same").unwrap(),
            RecordRefStatus::Found
        );
    }
}
