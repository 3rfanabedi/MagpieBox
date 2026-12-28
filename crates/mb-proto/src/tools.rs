//! The programs a hub needs and where each comes from: the list in
//! `packaging/hub-tools.txt`, built into every program. install.sh
//! installs from the same file, the hub shows each one's state, and a test
//! refuses code that runs a program the list does not name.

/// The list, as shipped.
pub const LIST: &str = include_str!("../../../packaging/hub-tools.txt");

/// Where a program comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// Distribution packages; the first one the distribution has.
    Apt(Vec<&'static str>),
    /// A package from PostgreSQL's own repository.
    Pgdg(&'static str),
    /// A pinned upstream release that install.sh downloads.
    Download(&'static str),
    /// Shipped in the MagpieBox release.
    Release,
    /// Runs on the machine being backed up, never on the hub.
    Server,
    /// A library, not a program.
    Lib(&'static str),
}

impl Source {
    /// Installed on every hub (as opposed to the source machine's own).
    pub fn on_hub(&self) -> bool {
        !matches!(self, Source::Server)
    }

    /// What installs it, for people: "apt postgresql-client".
    pub fn describe(&self) -> String {
        match self {
            Source::Apt(p) => format!("package {}", p.join(" or ")),
            Source::Pgdg(p) => format!("package {p} (apt.postgresql.org)"),
            Source::Download(n) => format!("{n} (downloaded by install.sh)"),
            Source::Release => "the MagpieBox release".into(),
            Source::Server => "the machine being backed up".into(),
            Source::Lib(p) => format!("package {p}"),
        }
    }
}

/// One line of the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tool {
    /// The program's file name; "-" for a library.
    pub program: &'static str,
    pub source: Source,
    pub used_for: &'static str,
}

/// Every line of the list, in its order. A malformed line is an error
/// (the list is checked by a test, so this never fails in a release).
pub fn parse(list: &'static str) -> Result<Vec<Tool>, String> {
    let mut out = Vec::new();
    for (i, line) in list.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut words = line.split_whitespace();
        let program = words.next().unwrap_or_default();
        let source = words.next().unwrap_or_default();
        // The rest of the line, borrowed from `list`.
        let after_source = line[program.len()..].trim_start()[source.len()..].trim();
        let source = match source.split_once(':') {
            Some(("apt", p)) if !p.is_empty() => Source::Apt(p.split('|').collect()),
            Some(("pgdg", p)) if !p.is_empty() => Source::Pgdg(p),
            Some(("download", n)) if !n.is_empty() => Source::Download(n),
            Some(("lib", p)) if !p.is_empty() => Source::Lib(p),
            None if source == "release" => Source::Release,
            None if source == "server" => Source::Server,
            _ => return Err(format!("line {}: unknown source {source:?}", i + 1)),
        };
        if program.is_empty() || after_source.is_empty() {
            return Err(format!("line {}: needs program, source and use", i + 1));
        }
        if program == "-" && !matches!(source, Source::Lib(_)) {
            return Err(format!("line {}: \"-\" is for libraries only", i + 1));
        }
        out.push(Tool {
            program,
            source,
            used_for: after_source,
        });
    }
    Ok(out)
}

/// The shipped list.
pub fn all() -> Vec<Tool> {
    parse(LIST).unwrap_or_default()
}

/// Whether the list names `program` (any source).
pub fn known(program: &str) -> bool {
    all().iter().any(|t| t.program == program)
}

/// The list's line for `program`.
pub fn find(program: &str) -> Option<Tool> {
    all().into_iter().find(|t| t.program == program)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shipped_list_parses_without_duplicates() {
        let tools = parse(LIST).expect("packaging/hub-tools.txt");
        assert!(tools.len() > 50);
        let mut seen = std::collections::HashSet::new();
        for t in &tools {
            if t.program != "-" {
                assert!(seen.insert(t.program), "{} is listed twice", t.program);
            }
            assert!(!t.used_for.is_empty());
        }
        assert_eq!(
            find("pg_dump").unwrap().source,
            Source::Pgdg("postgresql-client")
        );
        assert_eq!(
            find("gbak").unwrap().source,
            Source::Apt(vec!["firebird4.0-utils", "firebird3.0-utils"])
        );
        assert!(!find("sqlcmd").unwrap().source.on_hub());
        assert!(known("mongosh") && !known("not-a-tool"));
    }

    #[test]
    fn malformed_lines_are_refused() {
        assert!(parse("x  nowhere:y  z").is_err());
        assert!(parse("x  apt:y").is_err());
        assert!(parse("-  apt:y  a library").is_err());
        assert_eq!(parse("# c\n\nx  release  the x").unwrap().len(), 1);
    }
}
