//! Users, sessions and API tokens (plan B.5 `users`, `sessions`, `api_tokens`).
//!
//! Session and API-token secrets are never stored: only their SHA-256.

use mb_core::auth::Role;
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use time::Duration;

use crate::{
    error::{HubError, HubResult},
    util,
};

pub const MIN_PASSWORD_LEN: usize = 12;
pub const SESSION_COOKIE: &str = "mb_session";
pub const API_TOKEN_PREFIX: &str = "mbt_";
/// Tokens created before 1.2.3 carry this prefix; they keep working.
const LEGACY_API_TOKEN_PREFIX: &str = "vkt_";

#[derive(Debug, Clone, Serialize)]
pub struct User {
    pub id: String,
    pub username: String,
    pub role: Role,
    #[serde(skip)]
    pub password_hash: String,
    #[serde(skip)]
    pub totp_secret_enc: Option<Vec<u8>>,
    #[serde(skip)]
    pub totp_last_step: Option<i64>,
    pub totp_enabled: bool,
    pub disabled: bool,
    pub created_at: String,
}

pub fn validate_username(u: &str) -> HubResult<()> {
    let ok = (3..=64).contains(&u.len())
        && u.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '@'));
    if ok {
        Ok(())
    } else {
        Err(HubError::BadRequest(
            "usernames are 3-64 characters: letters, digits, '.', '_', '-', '@'".into(),
        ))
    }
}

pub fn validate_password(p: &str) -> HubResult<()> {
    if p.chars().count() < MIN_PASSWORD_LEN {
        return Err(HubError::BadRequest(format!(
            "passwords must be at least {MIN_PASSWORD_LEN} characters"
        )));
    }
    if p.len() > 1024 {
        return Err(HubError::BadRequest("password is too long".into()));
    }
    Ok(())
}

fn row_to_user(r: &rusqlite::Row<'_>) -> rusqlite::Result<User> {
    let role: String = r.get(2)?;
    let totp: Option<Vec<u8>> = r.get(4)?;
    Ok(User {
        id: r.get(0)?,
        username: r.get(1)?,
        role: Role::parse(&role).unwrap_or(Role::Viewer),
        password_hash: r.get(3)?,
        totp_enabled: totp.is_some(),
        totp_secret_enc: totp,
        totp_last_step: r.get(5)?,
        disabled: r.get::<_, i64>(6)? != 0,
        created_at: r.get(7)?,
    })
}

const USER_COLS: &str =
    "id, username, role, password_hash, totp_secret_enc, totp_last_step, disabled, created_at";

pub fn count(c: &Connection) -> rusqlite::Result<i64> {
    c.query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0))
}

pub fn create(c: &Connection, username: &str, password_hash: &str, role: Role) -> HubResult<User> {
    validate_username(username)?;
    let id = util::new_id();
    let now = util::now_str();
    let res = c.execute(
        "INSERT INTO users (id, username, password_hash, role, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
        params![id, username, password_hash, role.as_str(), now],
    );
    match res {
        Ok(_) => {}
        Err(rusqlite::Error::SqliteFailure(e, _))
            if e.code == rusqlite::ErrorCode::ConstraintViolation =>
        {
            return Err(HubError::Conflict(format!(
                "user {username:?} already exists"
            )));
        }
        Err(e) => return Err(e.into()),
    }
    by_id(c, &id)?.ok_or(HubError::NotFound)
}

pub fn by_id(c: &Connection, id: &str) -> rusqlite::Result<Option<User>> {
    c.query_row(
        &format!("SELECT {USER_COLS} FROM users WHERE id = ?1"),
        [id],
        row_to_user,
    )
    .optional()
}

pub fn by_username(c: &Connection, username: &str) -> rusqlite::Result<Option<User>> {
    c.query_row(
        &format!("SELECT {USER_COLS} FROM users WHERE username = ?1"),
        [username],
        row_to_user,
    )
    .optional()
}

pub fn set_totp(c: &Connection, user_id: &str, sealed: Option<&[u8]>) -> rusqlite::Result<()> {
    c.execute(
        "UPDATE users SET totp_secret_enc = ?2, totp_last_step = NULL, updated_at = ?3 WHERE id = ?1",
        params![user_id, sealed, util::now_str()],
    )?;
    Ok(())
}

pub fn set_totp_last_step(c: &Connection, user_id: &str, step: i64) -> rusqlite::Result<()> {
    c.execute(
        "UPDATE users SET totp_last_step = ?2 WHERE id = ?1",
        params![user_id, step],
    )?;
    Ok(())
}

/// Use up a two-factor time step: true only for the first caller to use
/// `step` (or a later one). The check and the write are one statement, so
/// one code sent to several sign-ins at the same moment works once (F-016).
pub fn use_totp_step(c: &Connection, user_id: &str, step: i64) -> rusqlite::Result<bool> {
    let n = c.execute(
        "UPDATE users SET totp_last_step = ?2
         WHERE id = ?1 AND (totp_last_step IS NULL OR totp_last_step < ?2)",
        params![user_id, step],
    )?;
    Ok(n == 1)
}

pub fn list(c: &Connection) -> rusqlite::Result<Vec<User>> {
    let mut stmt = c.prepare(&format!("SELECT {USER_COLS} FROM users ORDER BY username"))?;
    let rows = stmt.query_map([], row_to_user)?;
    rows.collect()
}

pub fn active_admins(c: &Connection) -> rusqlite::Result<i64> {
    c.query_row(
        "SELECT COUNT(*) FROM users WHERE role = 'admin' AND disabled = 0",
        [],
        |r| r.get(0),
    )
}

/// Disable or enable a user. Disabling also ends their sessions; their API
/// tokens stop working because lookups reject disabled users.
pub fn set_disabled(c: &Connection, user_id: &str, disabled: bool) -> rusqlite::Result<usize> {
    let n = c.execute(
        "UPDATE users SET disabled = ?2, updated_at = ?3 WHERE id = ?1",
        params![user_id, disabled as i64, util::now_str()],
    )?;
    if disabled {
        delete_user_sessions(c, user_id)?;
    }
    Ok(n)
}

// ---------------------------------------------------------------- sessions

#[derive(Debug, Clone)]
pub struct Session {
    pub token_hash: Vec<u8>,
    pub user: User,
    pub csrf_token: String,
    pub totp_pending: bool,
}

/// Create a session; returns the cookie value (shown once) and the session.
pub fn create_session(
    c: &Connection,
    user: &User,
    totp_pending: bool,
    max_hours: u32,
    ip: Option<&str>,
    user_agent: Option<&str>,
) -> rusqlite::Result<(String, Session)> {
    let token = util::random_token::<32>();
    let hash = util::sha256(token.as_bytes());
    let csrf = util::random_token::<24>();
    let now = util::now();
    let expires = now + Duration::hours(i64::from(max_hours));
    c.execute(
        "INSERT INTO sessions (token_hash, user_id, csrf_token, totp_pending, created_at,
                               last_seen_at, expires_at, ip, user_agent)
         VALUES (?1, ?2, ?3, ?4, ?5, ?5, ?6, ?7, ?8)",
        params![
            hash,
            user.id,
            csrf,
            totp_pending as i64,
            util::rfc3339(now),
            util::rfc3339(expires),
            ip,
            user_agent.map(|u| u.chars().take(200).collect::<String>())
        ],
    )?;
    Ok((
        token,
        Session {
            token_hash: hash,
            user: user.clone(),
            csrf_token: csrf,
            totp_pending,
        },
    ))
}

/// Look up a session by cookie value, enforcing idle and absolute expiry and
/// refreshing `last_seen_at`.
pub fn lookup_session(
    c: &Connection,
    token: &str,
    idle_minutes: u32,
) -> rusqlite::Result<Option<Session>> {
    let hash = util::sha256(token.as_bytes());
    let row = c
        .query_row(
            "SELECT user_id, csrf_token, totp_pending, last_seen_at, expires_at
             FROM sessions WHERE token_hash = ?1",
            [&hash],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)? != 0,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                ))
            },
        )
        .optional()?;
    let Some((user_id, csrf, pending, last_seen, expires)) = row else {
        return Ok(None);
    };
    let now = util::now();
    let idle_ok = util::parse_rfc3339(&last_seen)
        .is_some_and(|t| now - t <= Duration::minutes(i64::from(idle_minutes)));
    let abs_ok = util::parse_rfc3339(&expires).is_some_and(|t| now < t);
    let user = by_id(c, &user_id)?;
    match user {
        Some(user) if idle_ok && abs_ok && !user.disabled => {
            if util::parse_rfc3339(&last_seen).is_none_or(|t| now - t > Duration::seconds(60)) {
                c.execute(
                    "UPDATE sessions SET last_seen_at = ?2 WHERE token_hash = ?1",
                    params![hash, util::rfc3339(now)],
                )?;
            }
            Ok(Some(Session {
                token_hash: hash,
                user,
                csrf_token: csrf,
                totp_pending: pending,
            }))
        }
        _ => {
            c.execute("DELETE FROM sessions WHERE token_hash = ?1", [&hash])?;
            Ok(None)
        }
    }
}

pub fn complete_totp(c: &Connection, token_hash: &[u8]) -> rusqlite::Result<()> {
    c.execute(
        "UPDATE sessions SET totp_pending = 0 WHERE token_hash = ?1",
        [token_hash],
    )?;
    Ok(())
}

pub fn delete_session(c: &Connection, token_hash: &[u8]) -> rusqlite::Result<()> {
    c.execute("DELETE FROM sessions WHERE token_hash = ?1", [token_hash])?;
    Ok(())
}

pub fn delete_user_sessions(c: &Connection, user_id: &str) -> rusqlite::Result<()> {
    c.execute("DELETE FROM sessions WHERE user_id = ?1", [user_id])?;
    Ok(())
}

// --------------------------------------------------------------- API tokens

#[derive(Debug, Clone, Serialize)]
pub struct ApiToken {
    pub id: String,
    pub name: String,
    pub role: Role,
    pub created_at: String,
    pub last_used_at: Option<String>,
    pub expires_at: Option<String>,
}

/// Create a token for `user`; its role may not exceed the user's.
/// Returns the secret (shown once) and the stored record.
pub fn create_token(
    c: &Connection,
    user: &User,
    name: &str,
    role: Role,
    expires_days: Option<u32>,
) -> HubResult<(String, ApiToken)> {
    if role > user.role {
        return Err(HubError::Forbidden);
    }
    let name = name.trim();
    if name.is_empty() || name.len() > 64 {
        return Err(HubError::BadRequest(
            "token name must be 1-64 characters".into(),
        ));
    }
    let secret = format!(
        "{API_TOKEN_PREFIX}{}",
        data_encoding::BASE32_NOPAD
            .encode(&util::random_bytes::<20>())
            .to_lowercase()
    );
    let id = util::new_id();
    let now = util::now();
    let expires = expires_days.map(|d| util::rfc3339(now + Duration::days(i64::from(d))));
    c.execute(
        "INSERT INTO api_tokens (id, token_hash, user_id, name, role, created_at, expires_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            id,
            util::sha256(secret.as_bytes()),
            user.id,
            name,
            role.as_str(),
            util::rfc3339(now),
            expires
        ],
    )?;
    Ok((
        secret,
        ApiToken {
            id,
            name: name.to_string(),
            role,
            created_at: util::rfc3339(now),
            last_used_at: None,
            expires_at: expires,
        },
    ))
}

/// Resolve a bearer token to (token, owning user). Revoked, expired and
/// disabled-user tokens resolve to `None`.
pub fn lookup_token(c: &Connection, secret: &str) -> rusqlite::Result<Option<(ApiToken, User)>> {
    if !secret.starts_with(API_TOKEN_PREFIX) && !secret.starts_with(LEGACY_API_TOKEN_PREFIX) {
        return Ok(None);
    }
    let hash = util::sha256(secret.as_bytes());
    let row = c
        .query_row(
            "SELECT id, user_id, name, role, created_at, last_used_at, expires_at, revoked_at
             FROM api_tokens WHERE token_hash = ?1",
            [&hash],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, Option<String>>(5)?,
                    r.get::<_, Option<String>>(6)?,
                    r.get::<_, Option<String>>(7)?,
                ))
            },
        )
        .optional()?;
    let Some((id, user_id, name, role, created_at, last_used, expires, revoked)) = row else {
        return Ok(None);
    };
    let now = util::now();
    if revoked.is_some()
        || expires
            .as_deref()
            .and_then(util::parse_rfc3339)
            .is_some_and(|t| now >= t)
    {
        return Ok(None);
    }
    let Some(user) = by_id(c, &user_id)? else {
        return Ok(None);
    };
    if user.disabled {
        return Ok(None);
    }
    c.execute(
        "UPDATE api_tokens SET last_used_at = ?2 WHERE id = ?1",
        params![id, util::rfc3339(now)],
    )?;
    // A token never has more rights than its user has now.
    let role = Role::parse(&role).unwrap_or(Role::Viewer).min(user.role);
    Ok(Some((
        ApiToken {
            id,
            name,
            role,
            created_at,
            last_used_at: last_used,
            expires_at: expires,
        },
        user,
    )))
}

pub fn list_tokens(c: &Connection, user_id: &str) -> rusqlite::Result<Vec<ApiToken>> {
    let mut stmt = c.prepare(
        "SELECT id, name, role, created_at, last_used_at, expires_at FROM api_tokens
         WHERE user_id = ?1 AND revoked_at IS NULL ORDER BY created_at DESC",
    )?;
    let rows = stmt.query_map([user_id], |r| {
        let role: String = r.get(2)?;
        Ok(ApiToken {
            id: r.get(0)?,
            name: r.get(1)?,
            role: Role::parse(&role).unwrap_or(Role::Viewer),
            created_at: r.get(3)?,
            last_used_at: r.get(4)?,
            expires_at: r.get(5)?,
        })
    })?;
    rows.collect()
}

pub fn revoke_token(c: &Connection, user_id: &str, token_id: &str) -> HubResult<String> {
    let name: Option<String> = c
        .query_row(
            "SELECT name FROM api_tokens WHERE id = ?1 AND user_id = ?2 AND revoked_at IS NULL",
            params![token_id, user_id],
            |r| r.get(0),
        )
        .optional()?;
    let name = name.ok_or(HubError::NotFound)?;
    c.execute(
        "UPDATE api_tokens SET revoked_at = ?2 WHERE id = ?1",
        params![token_id, util::now_str()],
    )?;
    Ok(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Db;

    fn user(c: &Connection, name: &str, role: Role) -> User {
        create(c, name, "$argon2id$dummy", role).unwrap()
    }

    #[test]
    fn create_user_and_duplicate_is_conflict() {
        let db = Db::open_in_memory().unwrap();
        db.with_sync(|c| {
            let u = user(c, "alice", Role::Admin);
            assert_eq!(
                by_username(c, "ALICE")?.unwrap().id,
                u.id,
                "case-insensitive"
            );
            assert!(matches!(
                create(c, "Alice", "$x", Role::Viewer),
                Err(HubError::Conflict(_))
            ));
            assert!(matches!(
                create(c, "a b", "$x", Role::Viewer),
                Err(HubError::BadRequest(_))
            ));
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn session_lifecycle_and_expiry() {
        let db = Db::open_in_memory().unwrap();
        db.with_sync(|c| {
            let u = user(c, "alice", Role::Admin);
            let (cookie, s) = create_session(c, &u, false, 24, Some("1.2.3.4"), None)?;
            assert!(lookup_session(c, &cookie, 60)?.is_some());
            assert!(lookup_session(c, "wrong", 60)?.is_none());
            // Simulate idleness beyond the limit.
            c.execute(
                "UPDATE sessions SET last_seen_at = '2000-01-01T00:00:00Z' WHERE token_hash = ?1",
                [&s.token_hash],
            )?;
            assert!(lookup_session(c, &cookie, 60)?.is_none());
            // Expired sessions are removed.
            let n: i64 = c.query_row("SELECT COUNT(*) FROM sessions", [], |r| r.get(0))?;
            assert_eq!(n, 0);
            Ok(())
        })
        .unwrap();
    }

    /// Tokens issued before the prefix changed keep working; a token with
    /// any other prefix is refused before the database is asked.
    #[test]
    fn tokens_with_the_earlier_prefix_still_work() {
        let db = Db::open_in_memory().unwrap();
        db.with_sync(|c| {
            let op = user(c, "operator1", Role::Operator);
            let (secret, t) = create_token(c, &op, "ci", Role::Operator, None).unwrap();
            assert!(secret.starts_with("mbt_"));
            let old = format!(
                "{LEGACY_API_TOKEN_PREFIX}{}",
                &secret[API_TOKEN_PREFIX.len()..]
            );
            c.execute(
                "UPDATE api_tokens SET token_hash = ?1 WHERE id = ?2",
                params![util::sha256(old.as_bytes()), t.id],
            )?;
            assert_eq!(lookup_token(c, &old)?.unwrap().0.id, t.id);
            let other = format!("xxx_{}", &secret[API_TOKEN_PREFIX.len()..]);
            c.execute(
                "UPDATE api_tokens SET token_hash = ?1 WHERE id = ?2",
                params![util::sha256(other.as_bytes()), t.id],
            )?;
            assert!(lookup_token(c, &other)?.is_none());
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn tokens_hashed_role_capped_revocable() {
        let db = Db::open_in_memory().unwrap();
        db.with_sync(|c| {
            let op = user(c, "operator1", Role::Operator);
            assert!(matches!(
                create_token(c, &op, "t", Role::Admin, None),
                Err(HubError::Forbidden)
            ));
            let (secret, t) = create_token(c, &op, "ci", Role::Operator, None).unwrap();
            assert!(secret.starts_with(API_TOKEN_PREFIX));
            let stored: Vec<u8> = c.query_row(
                "SELECT token_hash FROM api_tokens WHERE id = ?1",
                [&t.id],
                |r| r.get(0),
            )?;
            assert_ne!(stored, secret.as_bytes(), "secret must not be stored");
            assert_eq!(lookup_token(c, &secret)?.unwrap().0.role, Role::Operator);

            // Demoting the user caps the token.
            c.execute("UPDATE users SET role = 'viewer' WHERE id = ?1", [&op.id])?;
            assert_eq!(lookup_token(c, &secret)?.unwrap().0.role, Role::Viewer);

            revoke_token(c, &op.id, &t.id).unwrap();
            assert!(lookup_token(c, &secret)?.is_none());
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn expired_token_rejected() {
        let db = Db::open_in_memory().unwrap();
        db.with_sync(|c| {
            let u = user(c, "viewer1", Role::Viewer);
            let (secret, t) = create_token(c, &u, "x", Role::Viewer, Some(1)).unwrap();
            c.execute(
                "UPDATE api_tokens SET expires_at = '2000-01-01T00:00:00Z' WHERE id = ?1",
                [&t.id],
            )?;
            assert!(lookup_token(c, &secret)?.is_none());
            Ok(())
        })
        .unwrap();
    }
}
