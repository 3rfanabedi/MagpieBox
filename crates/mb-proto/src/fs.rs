//! One folder's listing, for choosing what to back up: what the machine
//! (or a storage connection mounted read-only) shows to the account
//! MagpieBox runs as. Links are listed, never followed.

use std::path::Path;

use serde::{Deserialize, Serialize};

/// At most this many entries per folder; the rest is counted.
pub const LIMIT: usize = 2000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub name: String,
    #[serde(default)]
    pub dir: bool,
    #[serde(default)]
    pub link: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Listing {
    /// The folder listed, as the machine names it.
    pub path: String,
    pub entries: Vec<Entry>,
    /// Entries left out past [`LIMIT`].
    #[serde(default)]
    pub more: usize,
    /// Why the folder could not be read (missing, permission denied).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// The folders to start from: `/` on Unix, the drives on Windows.
pub fn roots() -> Listing {
    if cfg!(windows) {
        let entries = (b'A'..=b'Z')
            .map(|d| format!("{}:\\", d as char))
            .filter(|d| Path::new(d).is_dir())
            .map(|name| Entry {
                name,
                dir: true,
                link: false,
                size: None,
            })
            .collect();
        return Listing {
            path: String::new(),
            entries,
            ..Listing::default()
        };
    }
    list(Path::new("/"))
}

/// Folders first, then files, each by name.
pub fn list(dir: &Path) -> Listing {
    let mut out = Listing {
        path: dir.display().to_string(),
        ..Listing::default()
    };
    let rd = match std::fs::read_dir(dir) {
        Ok(r) => r,
        Err(e) => {
            out.error = Some(match e.kind() {
                std::io::ErrorKind::NotFound => "it does not exist".into(),
                std::io::ErrorKind::PermissionDenied => {
                    "permission denied for the account MagpieBox runs as".into()
                }
                _ => e.to_string(),
            });
            return out;
        }
    };
    let mut all = Vec::new();
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let Ok(ft) = e.file_type() else { continue };
        let link = ft.is_symlink();
        let size = if ft.is_file() {
            e.metadata().ok().map(|m| m.len())
        } else {
            None
        };
        all.push(Entry {
            name,
            dir: ft.is_dir(),
            link,
            size,
        });
    }
    all.sort_by(|a, b| b.dir.cmp(&a.dir).then_with(|| a.name.cmp(&b.name)));
    out.more = all.len().saturating_sub(LIMIT);
    all.truncate(LIMIT);
    out.entries = all;
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_come_first_and_links_are_not_followed() {
        let d = std::env::temp_dir().join(format!("mb-fs-{}", std::process::id()));
        std::fs::create_dir_all(d.join("sub")).unwrap();
        std::fs::write(d.join("a.txt"), "hello").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("/", d.join("root-link")).unwrap();
        let l = list(&d);
        assert_eq!(l.entries[0].name, "sub");
        assert!(l.entries[0].dir);
        let a = l.entries.iter().find(|e| e.name == "a.txt").unwrap();
        assert_eq!(a.size, Some(5));
        #[cfg(unix)]
        {
            let r = l.entries.iter().find(|e| e.name == "root-link").unwrap();
            assert!(r.link && !r.dir);
        }
        assert!(list(&d.join("missing")).error.is_some());
        std::fs::remove_dir_all(&d).unwrap();
    }
}
