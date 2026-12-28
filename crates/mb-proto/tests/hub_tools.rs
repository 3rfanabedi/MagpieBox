//! Every program the code runs is in packaging/hub-tools.txt, so that
//! install.sh installs it on every hub (and the hub can show it). A new
//! feature that runs a new program fails here until its line is added.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use mb_proto::tools::{self, Source};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '+' | '-')
}

/// The leading program name of `s` (up to the closing quote).
fn literal(s: &str) -> Option<&str> {
    let end = s.find('"')?;
    let n = &s[..end];
    (!n.is_empty() && n.chars().all(name_char)).then_some(n)
}

/// The code of a file without its trailing test module.
fn code(text: &str) -> &str {
    let mut from = 0;
    while let Some(i) = text[from..].find("#[cfg(test)]") {
        let at = from + i;
        let next = text[at + 12..].trim_start();
        if next.starts_with("mod ") {
            return &text[..at];
        }
        from = at + 12;
    }
    text
}

/// The names in `const NAME: [&str; N] = ["a", "b"];` of the same file.
fn const_names<'a>(text: &'a str, name: &str) -> Vec<&'a str> {
    let key = format!("const {name}: [&str;");
    let Some(i) = text.find(&key) else {
        return Vec::new();
    };
    let rest = &text[i..];
    let (Some(a), Some(b)) = (rest.find("= ["), rest.find("];")) else {
        return Vec::new();
    };
    rest[a + 3..b]
        .split(',')
        .filter_map(|p| literal(p.trim().trim_start_matches('"')))
        .collect()
}

/// Programs a file runs: absolute paths, `Command::new("x")`, and in the
/// database crate the names given to `tool`, `command` and `tool_cmd`.
fn programs(file: &Path, text: &str, db: bool, out: &mut BTreeMap<String, String>) {
    let text = code(text);
    let mut add = |n: &str| {
        out.entry(n.to_string())
            .or_insert_with(|| file.display().to_string());
    };
    for prefix in [
        "\"/usr/local/sbin/",
        "\"/usr/local/bin/",
        "\"/usr/sbin/",
        "\"/usr/bin/",
        "\"/sbin/",
        "\"/bin/",
    ] {
        let mut rest = text;
        while let Some(i) = rest.find(prefix) {
            rest = &rest[i + prefix.len()..];
            if let Some(n) = literal(rest) {
                add(n);
            }
        }
    }
    let mut rest = text;
    while let Some(i) = rest.find("Command::new(\"") {
        rest = &rest[i + 14..];
        if let Some(n) = literal(rest) {
            add(n);
        }
    }
    if !db {
        return;
    }
    for f in ["tool(", "command(", "tool_cmd("] {
        // A file's own helper counts only when its second parameter names
        // programs (`prog`, `progs`), not arguments.
        if f != "tool("
            && let Some(i) = text.find(&format!("fn {f}"))
        {
            let second = text[i..].split(',').nth(1).unwrap_or_default().trim();
            if !second.starts_with("prog") {
                continue;
            }
        }
        let mut rest = text;
        while let Some(i) = rest.find(f) {
            let before = rest[..i].chars().next_back();
            rest = &rest[i + f.len()..];
            if before.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_') {
                continue; // nodetool(, fn command( ...
            }
            let Some(comma) = rest.find(',') else { break };
            let arg = rest[comma + 1..].trim_start();
            if let Some(s) = arg.strip_prefix('"') {
                if let Some(n) = literal(s) {
                    add(n);
                }
            } else if let Some(s) = arg.strip_prefix("&[") {
                let end = s.find(']').unwrap_or(0);
                for p in s[..end].split(',') {
                    if let Some(n) = p.trim().strip_prefix('"').and_then(literal) {
                        add(n);
                    }
                }
            } else if let Some(s) = arg.strip_prefix('&') {
                let id: String = s
                    .chars()
                    .take_while(|c| c.is_ascii_uppercase() || *c == '_')
                    .collect();
                if !id.is_empty() {
                    for n in const_names(text, &id) {
                        add(n);
                    }
                }
            }
        }
    }
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            rust_files(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

#[test]
fn every_program_the_code_runs_is_in_the_list() {
    let mut found = BTreeMap::new();
    for krate in std::fs::read_dir(root().join("crates")).unwrap().flatten() {
        let src = krate.path().join("src");
        if !src.is_dir() {
            continue;
        }
        let db = krate.file_name() == "mb-db";
        let mut files = Vec::new();
        rust_files(&src, &mut files);
        for f in files {
            let text = std::fs::read_to_string(&f).unwrap();
            programs(&f, &text, db, &mut found);
        }
    }
    // The scan itself works: these are run today.
    for n in [
        "pg_dump",
        "mariadb-dump",
        "mongodump",
        "smartctl",
        "restic",
        "snmptrap",
    ] {
        assert!(found.contains_key(n), "the scan missed {n}");
    }
    let missing: Vec<String> = found
        .iter()
        .filter(|(n, _)| !tools::known(n))
        .map(|(n, f)| format!("{n} (run in {f})"))
        .collect();
    assert!(
        missing.is_empty(),
        "add these programs to packaging/hub-tools.txt, with where they come from, \
         so that install.sh installs them on every hub: {missing:?}"
    );
}

#[test]
fn install_sh_installs_the_list() {
    let script = std::fs::read_to_string(root().join("packaging/install.sh")).unwrap();
    assert!(
        script.contains("hub-tools.txt"),
        "install.sh must read the list"
    );
    for t in tools::all() {
        if let Source::Download(n) = t.source {
            let f = format!("download_{}()", n.replace('-', "_"));
            assert!(
                script.contains(&f),
                "install.sh has no {f} for {}",
                t.program
            );
        }
    }
    let build = std::fs::read_to_string(root().join("scripts/build-release.sh")).unwrap();
    assert!(
        build.contains("hub-tools.txt"),
        "build-release.sh must ship the list"
    );
}
