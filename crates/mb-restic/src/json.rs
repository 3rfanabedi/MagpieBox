//! restic's JSON output (restic 0.18.0, golden fixtures in
//! `tests/fixtures/restic-0.18.0/`). Unknown fields are ignored so newer
//! restic versions that add fields keep working.

use serde::{Deserialize, Serialize};

/// `backup --json` progress line (`message_type: status`).
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
pub struct Status {
    #[serde(default)]
    pub seconds_elapsed: u64,
    #[serde(default)]
    pub seconds_remaining: Option<u64>,
    #[serde(default)]
    pub percent_done: f64,
    #[serde(default)]
    pub total_files: u64,
    #[serde(default)]
    pub files_done: u64,
    #[serde(default)]
    pub total_bytes: u64,
    #[serde(default)]
    pub bytes_done: u64,
    #[serde(default)]
    pub error_count: u64,
    /// The files restic is reading right now (absent while it only counts).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub current_files: Vec<String>,
}

impl Status {
    /// restic is still counting what there is to back up: its total keeps
    /// growing, so its percentage means little yet. restic gives a time
    /// left only once counting has finished.
    pub fn counting(&self) -> bool {
        self.seconds_remaining.is_none() && self.percent_done < 0.99
    }
}

/// `backup --json` final line (`message_type: summary`).
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
pub struct BackupSummary {
    #[serde(default)]
    pub files_new: u64,
    #[serde(default)]
    pub files_changed: u64,
    #[serde(default)]
    pub files_unmodified: u64,
    #[serde(default)]
    pub dirs_new: u64,
    #[serde(default)]
    pub dirs_changed: u64,
    #[serde(default)]
    pub dirs_unmodified: u64,
    #[serde(default)]
    pub data_added: u64,
    #[serde(default)]
    pub data_added_packed: u64,
    #[serde(default)]
    pub total_files_processed: u64,
    #[serde(default)]
    pub total_bytes_processed: u64,
    #[serde(default)]
    pub total_duration: f64,
    #[serde(default)]
    pub snapshot_id: Option<String>,
}

/// Per-snapshot statistics stored in the snapshot itself (restic ≥ 0.17).
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
pub struct SnapshotSummary {
    #[serde(default)]
    pub backup_start: Option<String>,
    #[serde(default)]
    pub backup_end: Option<String>,
    #[serde(default)]
    pub files_new: u64,
    #[serde(default)]
    pub files_changed: u64,
    #[serde(default)]
    pub files_unmodified: u64,
    #[serde(default)]
    pub data_added: u64,
    #[serde(default)]
    pub data_added_packed: u64,
    #[serde(default)]
    pub total_files_processed: u64,
    #[serde(default)]
    pub total_bytes_processed: u64,
}

/// One element of `snapshots --json`.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct Snapshot {
    pub id: String,
    #[serde(default)]
    pub short_id: String,
    pub time: String,
    #[serde(default)]
    pub parent: Option<String>,
    /// Set by `restic copy`: the snapshot this one was copied from.
    #[serde(default)]
    pub original: Option<String>,
    #[serde(default)]
    pub tree: String,
    #[serde(default)]
    pub paths: Vec<String>,
    #[serde(default)]
    pub hostname: String,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub tags: Option<Vec<String>>,
    #[serde(default)]
    pub program_version: Option<String>,
    #[serde(default)]
    pub summary: Option<SnapshotSummary>,
}

impl Snapshot {
    pub fn tags(&self) -> &[String] {
        self.tags.as_deref().unwrap_or_default()
    }
}

/// `check --json` summary.
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
pub struct CheckSummary {
    #[serde(default)]
    pub num_errors: u64,
    #[serde(default)]
    pub broken_packs: Option<Vec<String>>,
    #[serde(default)]
    pub suggest_repair_index: bool,
    #[serde(default)]
    pub suggest_prune: bool,
}

/// `restore --json` summary.
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
pub struct RestoreSummary {
    #[serde(default)]
    pub total_files: u64,
    #[serde(default)]
    pub files_restored: u64,
    #[serde(default)]
    pub files_skipped: u64,
    #[serde(default)]
    pub total_bytes: u64,
    #[serde(default)]
    pub bytes_restored: u64,
    /// Files restored whose permissions could not be set (a sandbox that
    /// forbids setuid/setgid bits, or no right to change the mode). Their
    /// contents are restored; the caller should say so.
    #[serde(skip)]
    pub modes_not_kept: Vec<String>,
}

/// The size of a file in one `restic ls --json` line; 0 for anything else
/// (the snapshot line, folders, links).
pub fn ls_file_size(line: &str) -> u64 {
    #[derive(Deserialize)]
    struct Node {
        #[serde(rename = "type")]
        kind: Option<String>,
        #[serde(default)]
        size: u64,
    }
    match serde_json::from_str::<Node>(line) {
        Ok(Node {
            kind: Some(k),
            size,
        }) if k == "file" => size,
        _ => 0,
    }
}

/// A file restic could not read during `backup` (exit code 3).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ItemError {
    pub item: String,
    pub during: String,
    pub message: String,
}

/// What a stderr line with `--json` means.
#[derive(Debug, Clone, PartialEq)]
pub enum StderrLine {
    /// `{"message_type":"exit_error","code":N,"message":…}`
    ExitError { code: i32, message: String },
    /// `{"message_type":"error","error":{"message":…},"during":…,"item":…}`
    Item(ItemError),
    /// `{"message_type":"error","message":…}` and anything else.
    Message(String),
}

#[derive(Deserialize)]
struct Tagged {
    message_type: Option<String>,
}

#[derive(Deserialize)]
struct RawStderr {
    message_type: Option<String>,
    code: Option<i32>,
    message: Option<String>,
    error: Option<RawErr>,
    during: Option<String>,
    item: Option<String>,
}

#[derive(Deserialize)]
struct RawErr {
    message: Option<String>,
}

pub fn parse_stderr_line(line: &str) -> StderrLine {
    let Ok(r) = serde_json::from_str::<RawStderr>(line) else {
        return StderrLine::Message(line.trim().to_string());
    };
    match r.message_type.as_deref() {
        Some("exit_error") => StderrLine::ExitError {
            code: r.code.unwrap_or(1),
            message: r.message.unwrap_or_default(),
        },
        Some("error") if r.item.is_some() => StderrLine::Item(ItemError {
            item: r.item.unwrap_or_default(),
            during: r.during.unwrap_or_default(),
            message: r.error.and_then(|e| e.message).unwrap_or_default(),
        }),
        _ => StderrLine::Message(
            r.message
                .or_else(|| r.error.and_then(|e| e.message))
                .unwrap_or_else(|| line.trim().to_string())
                .trim()
                .to_string(),
        ),
    }
}

/// One stdout line of `backup --json`.
#[derive(Debug, Clone, PartialEq)]
pub enum BackupLine {
    Status(Status),
    Summary(BackupSummary),
    Other,
}

pub fn parse_backup_line(line: &str) -> BackupLine {
    match serde_json::from_str::<Tagged>(line)
        .ok()
        .and_then(|t| t.message_type)
        .as_deref()
    {
        Some("status") => serde_json::from_str(line)
            .map(BackupLine::Status)
            .unwrap_or(BackupLine::Other),
        Some("summary") => serde_json::from_str(line)
            .map(BackupLine::Summary)
            .unwrap_or(BackupLine::Other),
        _ => BackupLine::Other,
    }
}

/// A file, folder or link in a snapshot (`restic ls --json`, and the
/// matches of `restic find --json`, which carry no `name`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Node {
    #[serde(default)]
    pub name: String,
    /// `file`, `dir`, `symlink`, …
    #[serde(rename = "type")]
    pub kind: String,
    pub path: String,
    #[serde(default)]
    pub size: Option<u64>,
    #[serde(default)]
    pub mtime: Option<String>,
}

/// The entries of `dir` in `restic ls --json <snapshot> <dir>` output
/// (which also prints the snapshot and `dir` itself).
pub fn ls_nodes(stdout: &str, dir: &str) -> Vec<Node> {
    stdout
        .lines()
        .filter(|l| l.contains("\"struct_type\":\"node\""))
        .filter_map(|l| serde_json::from_str::<Node>(l).ok())
        .filter(|n| n.path != dir)
        .collect()
}

/// One snapshot's matches in `restic find --json` output.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FindHits {
    pub snapshot: String,
    #[serde(default)]
    pub matches: Vec<Node>,
}

/// The size of `path` in `restic ls --json` output (one node per line).
pub fn file_size(stdout: &str, path: &str) -> Option<u64> {
    stdout.lines().find_map(|l| {
        let v: serde_json::Value = serde_json::from_str(l).ok()?;
        (v.get("path")?.as_str()? == path && v.get("type")?.as_str()? == "file")
            .then(|| v.get("size")?.as_u64())
            .flatten()
    })
}

pub fn last_summary<T: serde::de::DeserializeOwned>(stdout: &str) -> Option<T> {
    stdout
        .lines()
        .rev()
        .filter(|l| {
            serde_json::from_str::<Tagged>(l)
                .ok()
                .and_then(|t| t.message_type)
                .as_deref()
                == Some("summary")
        })
        .find_map(|l| serde_json::from_str(l).ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIX: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/restic-0.18.0/");

    fn fixture(name: &str) -> String {
        std::fs::read_to_string(format!("{FIX}{name}")).unwrap()
    }

    #[test]
    fn ls_and_find() {
        let n = ls_nodes(&fixture("ls-dir.json"), "/docs");
        let names: Vec<_> = n
            .iter()
            .map(|x| (x.name.as_str(), x.kind.as_str()))
            .collect();
        assert_eq!(names, [("a.txt", "file"), ("sub", "dir")]);
        assert_eq!(n[0].size, Some(2));
        let f: Vec<FindHits> = serde_json::from_str(&fixture("find.json")).unwrap();
        assert_eq!(f.len(), 2);
        assert_eq!(f[0].matches[0].path, "/docs/sub/b.txt");
        assert_eq!(f[0].matches[0].size, Some(3));
    }

    #[test]
    fn partial_backup() {
        let out = fixture("backup-partial.stdout.jsonl");
        let lines: Vec<_> = out.lines().map(parse_backup_line).collect();
        assert!(matches!(lines[0], BackupLine::Status(ref s) if s.error_count == 1));
        let BackupLine::Summary(s) = lines.last().unwrap() else {
            panic!("no summary")
        };
        assert_eq!(s.files_unmodified, 3);
        assert!(s.snapshot_id.as_deref().is_some_and(|id| id.len() == 64));

        let err = fixture("backup-partial.stderr.jsonl");
        let parsed: Vec<_> = err.lines().map(parse_stderr_line).collect();
        assert!(matches!(&parsed[0], StderrLine::Item(e)
            if e.during == "archival" && e.item.ends_with("f2.bin") && e.message.contains("permission denied")));
        assert_eq!(
            parsed[1],
            StderrLine::ExitError {
                code: 3,
                message: "Warning: at least one source file could not be read".into()
            }
        );
    }

    #[test]
    fn snapshots_list() {
        let snaps: Vec<Snapshot> = serde_json::from_str(&fixture("snapshots.stdout.json")).unwrap();
        assert!(!snaps.is_empty());
        let s = &snaps[0];
        assert_eq!(s.id.len(), 64);
        assert_eq!(s.short_id.len(), 8);
        assert!(s.summary.is_some());
        assert_eq!(s.program_version.as_deref(), Some("restic 0.18.0"));
    }

    #[test]
    fn check_results() {
        let ok: CheckSummary = last_summary(&fixture("check-ok.stdout.json")).unwrap();
        assert_eq!(ok.num_errors, 0);
        assert!(ok.broken_packs.is_none());
        let bad: CheckSummary = last_summary(&fixture("check-damaged.stdout.json")).unwrap();
        assert_eq!(bad.num_errors, 1);
        assert_eq!(bad.broken_packs.unwrap().len(), 1);
        let err = fixture("check-damaged.stderr.jsonl");
        assert!(matches!(parse_stderr_line(err.lines().next().unwrap()),
            StderrLine::Message(m) if m.contains("contains 2 errors")));
    }

    #[test]
    fn fatal_errors() {
        for (f, code) in [
            ("repo-missing.stderr.jsonl", 10),
            ("wrong-password.stderr.jsonl", 12),
        ] {
            let line = fixture(f);
            assert!(
                matches!(parse_stderr_line(line.lines().last().unwrap()), StderrLine::ExitError { code: c, .. } if c == code)
            );
        }
    }

    #[test]
    fn garbage_is_a_message() {
        assert_eq!(
            parse_stderr_line("  plain text \n"),
            StderrLine::Message("plain text".into())
        );
        assert_eq!(parse_backup_line("not json"), BackupLine::Other);
        assert!(last_summary::<CheckSummary>("").is_none());
    }

    #[test]
    fn ls_file_size() {
        let out = r#"{"time":"2026-10-29T17:10:00Z","paths":["/x.xva"],"struct_type":"snapshot"}
{"name":"x.xva","type":"file","path":"/x.xva","size":67234304,"struct_type":"node"}"#;
        assert_eq!(file_size(out, "/x.xva"), Some(67_234_304));
        assert_eq!(file_size(out, "/y"), None);
    }
}
