//! Looking inside snapshots (Phase 6): one folder at a time, and a search
//! by file name across a repository's snapshots. Both read the repository
//! without a lock and change nothing; folder and file names can be
//! private, so both need the restore permission.

use std::sync::Arc;

use mb_proto::fs::{Entry, LIMIT, Listing};
use mb_restic::{Repo, ResticError};
use serde::Serialize;
use zeroize::Zeroizing;

use mb_core::auth::Permission;

use super::{password_secret, store};
use crate::destinations::{self, Located};
use crate::error::{HubError, HubResult};
use crate::service::Caller;
use crate::state::AppState;
use crate::vault::Tier;

/// At most this many matches are returned by a search.
pub const FIND_LIMIT: usize = 500;

/// One match of a search, with the snapshot it is in.
#[derive(Debug, Clone, Serialize)]
pub struct Found {
    pub snapshot_id: String,
    pub short_id: String,
    pub time: String,
    pub path: String,
    pub dir: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mtime: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct FindResult {
    pub matches: Vec<Found>,
    /// Matches left out past [`FIND_LIMIT`].
    pub more: usize,
}

/// The repository opened for reading: where it is and its restic handle.
async fn open(
    state: &Arc<AppState>,
    caller: &Caller,
    repo_id: &str,
) -> HubResult<(Located, Repo, store::RepoRow)> {
    caller.require(Permission::Restore)?;
    let rid = repo_id.to_string();
    let repo = state
        .db
        .call(move |c| store::repo(c, &rid)?.ok_or(HubError::NotFound))
        .await?;
    let name = password_secret(&repo.source_id);
    let pw = state
        .blocking(move |s| s.vault.get_secret(Tier::Data, &name))
        .await?
        .ok_or_else(|| {
            HubError::Conflict("the repository password is missing from the vault".into())
        })?;
    let pw = String::from_utf8(pw.to_vec())
        .map_err(|_| HubError::Conflict("the stored repository password is corrupt".into()))?;
    let at = destinations::locate(state, &repo.destination_id, false).await?;
    let restic_repo = at.repo(
        &Repo::new(Default::default(), Zeroizing::new(pw)),
        &repo.rel_path,
    );
    Ok((at, restic_repo, repo))
}

fn restic_error(e: ResticError) -> HubError {
    match e {
        ResticError::Unreachable(m) => HubError::Unreachable(m),
        ResticError::Invalid(m) => HubError::BadRequest(m),
        e => HubError::Conflict(e.to_string()),
    }
}

/// The entries of one folder of a snapshot, folders first.
pub async fn list(
    state: &Arc<AppState>,
    caller: &Caller,
    repo_id: &str,
    snapshot_id: &str,
    path: &str,
) -> HubResult<Listing> {
    let path = clean(path)?;
    let restic = state.backups.restic()?;
    let (rid, sid) = (repo_id.to_string(), snapshot_id.to_string());
    let s = state
        .db
        .call(move |c| store::snapshot(c, &rid, &sid)?.ok_or(HubError::NotFound))
        .await?;
    if s.status == "forgotten" {
        return Err(HubError::Conflict(
            "this snapshot was removed from the disk".into(),
        ));
    }
    let (at, repo, _) = open(state, caller, repo_id).await?;
    let r = restic.ls(&repo, &s.id, &path).await;
    at.close(state).await;
    let mut entries: Vec<Entry> = r
        .map_err(restic_error)?
        .into_iter()
        .map(|n| Entry {
            dir: n.kind == "dir",
            link: n.kind == "symlink",
            size: n.size.filter(|_| n.kind == "file"),
            name: n.name,
        })
        .collect();
    entries.sort_by(|a, b| b.dir.cmp(&a.dir).then_with(|| a.name.cmp(&b.name)));
    let more = entries.len().saturating_sub(LIMIT);
    entries.truncate(LIMIT);
    Ok(Listing {
        path,
        entries,
        more,
        error: None,
    })
}

/// Files and folders named like `pattern` in the repository's snapshots,
/// newest snapshot first. Without `*` or `?` the name may appear anywhere
/// in a file name.
pub async fn find(
    state: &Arc<AppState>,
    caller: &Caller,
    repo_id: &str,
    pattern: &str,
) -> HubResult<FindResult> {
    let p = pattern.trim();
    if p.is_empty() || p.len() > 200 || p.contains(['\0', '/']) {
        return Err(HubError::BadRequest(
            "search for a file or folder name (no /)".into(),
        ));
    }
    let p = if p.contains(['*', '?']) {
        p.to_string()
    } else {
        format!("*{p}*")
    };
    let restic = state.backups.restic()?;
    let (at, repo, row) = open(state, caller, repo_id).await?;
    let r = restic.find(&repo, &p, true).await;
    at.close(state).await;
    let hits = r.map_err(restic_error)?;
    // Times and short ids of the snapshots MagpieBox knows.
    let rid = row.id.clone();
    let known = state
        .db
        .call(move |c| {
            Ok(store::snapshots(
                c,
                &store::SnapshotFilter {
                    repo_id: Some(rid),
                    ..Default::default()
                },
            )?)
        })
        .await?;
    let mut all: Vec<Found> = Vec::new();
    for h in hits {
        let Some(s) = known.iter().find(|s| s.id == h.snapshot) else {
            continue;
        };
        if s.status == "forgotten" {
            continue;
        }
        all.extend(h.matches.into_iter().map(|m| Found {
            snapshot_id: s.id.clone(),
            short_id: s.short_id.clone(),
            time: s.time.clone(),
            dir: m.kind == "dir",
            size: m.size.filter(|_| m.kind == "file"),
            path: m.path,
            mtime: m.mtime,
        }));
    }
    all.sort_by(|a, b| b.time.cmp(&a.time).then_with(|| a.path.cmp(&b.path)));
    let more = all.len().saturating_sub(FIND_LIMIT);
    all.truncate(FIND_LIMIT);
    Ok(FindResult { matches: all, more })
}

/// An absolute path inside a snapshot, without `..` or empty parts.
pub fn clean(path: &str) -> HubResult<String> {
    let p = path.trim();
    let p = if p.is_empty() { "/" } else { p };
    if !p.starts_with('/') || p.contains('\0') {
        return Err(HubError::BadRequest(
            "a path inside a snapshot starts with /".into(),
        ));
    }
    let parts: Vec<&str> = p.split('/').filter(|x| !x.is_empty()).collect();
    if parts.iter().any(|x| *x == "." || *x == "..") {
        return Err(HubError::BadRequest(". and .. are not allowed".into()));
    }
    Ok(format!("/{}", parts.join("/")))
}

#[cfg(test)]
mod tests {
    use super::clean;

    #[test]
    fn paths_are_cleaned() {
        assert_eq!(clean("").unwrap(), "/");
        assert_eq!(clean("/srv//data/").unwrap(), "/srv/data");
        assert!(clean("srv").is_err());
        assert!(clean("/srv/../etc").is_err());
    }
}
