//! Property tests (Phase 9): restic's output parsers never panic, whatever
//! restic (or a broken pipe, or another version) prints.

use mb_restic::json;
use proptest::prelude::*;

/// Lines that look like restic's JSON, with random fields and values.
fn jsonish() -> impl Strategy<Value = String> {
    let key = prop::sample::select(vec![
        "message_type",
        "percent_done",
        "total_files",
        "files_done",
        "bytes_done",
        "snapshot_id",
        "error",
        "during",
        "item",
        "struct_type",
        "name",
        "path",
        "size",
        "type",
        "code",
        "message",
    ]);
    let val = prop_oneof![
        Just("null".to_string()),
        any::<i64>().prop_map(|n| n.to_string()),
        any::<f64>().prop_map(|f| if f.is_finite() {
            f.to_string()
        } else {
            "0".into()
        }),
        "[a-z/ ]{0,12}".prop_map(|s| format!("\"{s}\"")),
        prop::sample::select(vec![
            "\"status\"",
            "\"summary\"",
            "\"error\"",
            "\"node\"",
            "\"snapshot\"",
            "{}",
            "[]"
        ])
        .prop_map(str::to_string),
    ];
    prop::collection::vec((key, val), 0..8).prop_map(|kv| {
        let body: Vec<String> = kv.iter().map(|(k, v)| format!("\"{k}\":{v}")).collect();
        format!("{{{}}}", body.join(","))
    })
}

proptest! {
    #[test]
    fn arbitrary_lines_never_panic(line in ".{0,200}") {
        let _ = json::parse_stderr_line(&line);
        let _ = json::parse_backup_line(&line);
        let _ = mb_restic::run::retry_reason(&line);
        let _ = json::ls_nodes(&line, "/");
        let _ = json::file_size(&line, "/x");
        let _ = json::last_summary::<json::BackupSummary>(&line);
    }

    #[test]
    fn json_like_lines_never_panic(lines in prop::collection::vec(jsonish(), 0..20)) {
        let out = lines.join("\n");
        for l in &lines {
            let _ = json::parse_stderr_line(l);
            let _ = json::parse_backup_line(l);
        }
        let _ = json::ls_nodes(&out, "/a");
        let _ = json::file_size(&out, "/a/b");
        let _ = json::last_summary::<json::BackupSummary>(&out);
        let _ = json::last_summary::<json::RestoreSummary>(&out);
    }

    #[test]
    fn versions_never_panic(s in ".{0,80}") {
        let _ = mb_restic::Version::parse_output(&s);
    }
}
