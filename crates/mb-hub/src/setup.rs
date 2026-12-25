//! First-run setup token (decision 2026-10-25: a one-time token written to
//! `<data_dir>/setup-token` (0600) protects the setup wizard from whoever
//! reaches the web UI first). It is never logged; the log names the file.

use std::path::Path;

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};

use crate::{db::Db, users, util};

pub const TOKEN_FILE: &str = "setup-token";

/// If no user exists yet, issue a fresh setup token (rotated on every start
/// until setup completes) and return it. Otherwise remove any leftovers.
pub fn prepare(db: &Db, data_dir: &Path) -> Result<Option<String>> {
    let file = data_dir.join(TOKEN_FILE);
    let needs_setup = db.with_sync(|c| Ok(users::count(c)? == 0))?;
    if !needs_setup {
        db.with_sync(|c| {
            c.execute("DELETE FROM setup_token", [])?;
            Ok(())
        })?;
        let _ = std::fs::remove_file(&file);
        return Ok(None);
    }
    let token = format!("mbs_{}", util::random_token::<24>());
    db.with_sync(|c| {
        c.execute(
            "INSERT INTO setup_token (id, token_hash, created_at) VALUES (1, ?1, ?2)
             ON CONFLICT(id) DO UPDATE SET token_hash = excluded.token_hash,
                                           created_at = excluded.created_at",
            params![util::sha256(token.as_bytes()), util::now_str()],
        )?;
        Ok(())
    })?;
    let _ = std::fs::remove_file(&file);
    util::write_private_new(&file, format!("{token}\n").as_bytes())?;
    Ok(Some(token))
}

pub fn token_valid(c: &Connection, token: &str) -> rusqlite::Result<bool> {
    let stored: Option<Vec<u8>> = c
        .query_row("SELECT token_hash FROM setup_token WHERE id = 1", [], |r| {
            r.get(0)
        })
        .optional()?;
    Ok(stored.is_some_and(|h| util::constant_time_eq(&h, &util::sha256(token.trim().as_bytes()))))
}

pub fn consume(c: &Connection) -> rusqlite::Result<()> {
    c.execute("DELETE FROM setup_token", [])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use mb_core::auth::Role;

    #[test]
    fn token_issued_only_before_first_user_and_rotates() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("hub.db")).unwrap();
        let t1 = prepare(&db, dir.path()).unwrap().unwrap();
        let t2 = prepare(&db, dir.path()).unwrap().unwrap();
        assert_ne!(t1, t2);
        let on_disk = std::fs::read_to_string(dir.path().join(TOKEN_FILE)).unwrap();
        assert_eq!(on_disk.trim(), t2);
        db.with_sync(|c| {
            assert!(!token_valid(c, &t1)?, "old token must be invalid");
            assert!(token_valid(c, &t2)?);
            users::create(c, "admin", "$x", Role::Admin).unwrap();
            Ok(())
        })
        .unwrap();
        assert!(prepare(&db, dir.path()).unwrap().is_none());
        assert!(!dir.path().join(TOKEN_FILE).exists());
        db.with_sync(|c| {
            assert!(!token_valid(c, &t2)?);
            Ok(())
        })
        .unwrap();
    }
}
