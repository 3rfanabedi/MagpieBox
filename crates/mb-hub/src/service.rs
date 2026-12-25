//! Operations shared by the JSON API and the web UI. Each one checks
//! permissions, validates input, changes state, writes the audit entry and
//! emits events — so both front ends behave identically.

use std::sync::Arc;

use mb_core::{
    auth::{Permission, Role},
    events::EventType,
};
use mb_notify::email::SmtpSettings;
use serde::Serialize;

use crate::{
    audit::Actor,
    crypto,
    error::{HubError, HubResult},
    events::NewEvent,
    notify::{self, Channel, Recipient, Route, WebhookSettings},
    setup,
    state::AppState,
    totp,
    users::{self, ApiToken, User},
    util,
    vault::{Tier, VaultMode, VaultState},
};

/// The authenticated caller of an operation.
#[derive(Debug, Clone)]
pub struct Caller {
    pub user: User,
    /// Effective role (a token may have less than its user).
    pub role: Role,
    pub actor: Actor,
    pub ip: String,
}

impl Caller {
    pub fn require(&self, p: Permission) -> HubResult<()> {
        if self.role.allows(p) {
            Ok(())
        } else {
            Err(HubError::Forbidden)
        }
    }
}

// ------------------------------------------------------------- login

#[derive(Debug)]
pub enum LoginOutcome {
    /// Fully logged in.
    Session { cookie: String, csrf: String },
    /// Password ok; the session waits for a TOTP code.
    NeedsTotp { cookie: String },
}

/// Sign-in attempts are counted per address (the configured limit) and per
/// user name (five times that): an account under a spread-out guessing
/// attack is slowed down, but a few wrong passwords from one place do not
/// lock its owner out everywhere.
fn rate_ok(state: &AppState, username: &str, ip: &str) -> bool {
    state.login_limiter.allowed(&ip_key(ip)) && state.user_limiter.allowed(&user_key(username))
}

/// Count one attempt before any password is checked; a success clears the
/// count again ([`rate_reset`]). Counting only after the check let hundreds
/// of sign-ins sent at once all pass and run their 64 MiB hash (F-015).
fn rate_take(state: &AppState, username: &str, ip: &str) -> bool {
    state.login_limiter.try_take(&ip_key(ip)) && state.user_limiter.try_take(&user_key(username))
}

/// How many password hashes may run at once: one per CPU, at most four
/// (each takes 64 MiB).
pub(crate) fn hash_slot_count() -> usize {
    std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(1)
        .clamp(1, 4)
}

/// A turn to check a password. Move it into the blocking task so the slot
/// stays taken while the hash runs, even if the client goes away. Waiting
/// longer than ten seconds answers "too many requests".
pub(crate) async fn hash_slot(state: &AppState) -> HubResult<tokio::sync::OwnedSemaphorePermit> {
    match tokio::time::timeout(
        std::time::Duration::from_secs(10),
        state.hash_slots.clone().acquire_owned(),
    )
    .await
    {
        Ok(Ok(p)) => Ok(p),
        _ => Err(HubError::RateLimited),
    }
}

/// Usernames are at most 64 characters (`users::validate_username`), so a
/// longer one cannot sign in: what is counted and written to the audit log
/// is cut there, so a guessing attack cannot fill the log or the limiter
/// with huge names (DOS-04).
pub(crate) fn clip_username(u: &str) -> String {
    match u.char_indices().nth(64) {
        Some((i, _)) => format!("{}…", &u[..i]),
        None => u.to_string(),
    }
}

fn user_key(username: &str) -> String {
    format!("user:{}", clip_username(username).to_lowercase())
}

/// Failures are counted per IPv4 address, but per IPv6 /64: one machine
/// usually holds a whole /64 and could otherwise get fresh tries from each
/// of its addresses (DOS-04).
fn ip_key(ip: &str) -> String {
    match ip.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V6(v6)) => match v6.to_ipv4_mapped() {
            Some(v4) => format!("ip:{v4}"),
            None => {
                let s = v6.segments();
                format!("ip:{:x}:{:x}:{:x}:{:x}::/64", s[0], s[1], s[2], s[3])
            }
        },
        _ => format!("ip:{ip}"),
    }
}

pub(crate) fn rate_reset(state: &AppState, username: &str, ip: &str) {
    state.login_limiter.reset(&ip_key(ip));
    state.user_limiter.reset(&user_key(username));
}

/// Count this attempt, or refuse it when the address or the user name has
/// used up its attempts. Every password or code check goes through here.
pub(crate) async fn check_rate(state: &Arc<AppState>, username: &str, ip: &str) -> HubResult<()> {
    if rate_take(state, username, ip) {
        return Ok(());
    }
    // One audit entry per address and window: refused attempts need no
    // sign-in, so they must not be able to fill the log.
    let seen = ip_key(ip);
    if !state.refusal_log.allowed(&seen) {
        return Err(HubError::RateLimited);
    }
    state.refusal_log.record_failure(&seen);
    let (u, i) = (clip_username(username), ip.to_string());
    state
        .write(move |tx| {
            tx.audit(
                &Actor::Anonymous,
                "user.login_rate_limited",
                Some(&u),
                Some(&i),
                serde_json::json!({}),
            )?;
            Ok(())
        })
        .await?;
    Err(HubError::RateLimited)
}

pub(crate) async fn login_failed(
    state: &Arc<AppState>,
    username: &str,
    ip: &str,
    reason: &str,
) -> HubError {
    // The attempt was already counted by `check_rate`.
    let (u, i, r) = (clip_username(username), ip.to_string(), reason.to_string());
    let limited = !rate_ok(state, username, ip);
    let res = state
        .write(move |tx| {
            tx.audit(&Actor::Anonymous, "user.login_failed", Some(&u), Some(&i),
                     serde_json::json!({ "reason": r }))?;
            if limited {
                tx.emit(NewEvent::new(
                    EventType::UserLoginFailed,
                    "Repeated failed logins",
                    format!("Logins for {u:?} from {i} are temporarily blocked after repeated failures."),
                ).with_payload(serde_json::json!({ "username": u, "ip": i })))?;
            }
            Ok(())
        })
        .await;
    if let Err(e) = res {
        return e;
    }
    HubError::Unauthorized
}

/// Verify username + password; create a (possibly TOTP-pending) session.
pub async fn login(
    state: &Arc<AppState>,
    username: &str,
    password: &str,
    ip: &str,
    user_agent: Option<&str>,
) -> HubResult<LoginOutcome> {
    check_rate(state, username, ip).await?;
    let slot = hash_slot(state).await?;
    let (u, p) = (username.to_string(), password.to_string());
    let user = state
        .blocking(move |s| {
            let _slot = slot;
            let user = s.db.with_sync(|c| Ok(users::by_username(c, &u)?))?;
            // Always run a hash verification so timing does not reveal
            // whether the username exists.
            let hash = user
                .as_ref()
                .map(|u| u.password_hash.clone())
                .unwrap_or_else(|| dummy_hash(s.kdf));
            let ok = crypto::verify_password(&p, &hash);
            Ok(user.filter(|u| ok && !u.disabled))
        })
        .await?;
    let Some(user) = user else {
        return Err(login_failed(state, username, ip, "bad credentials").await);
    };
    let pending = user.totp_enabled;
    let (ip_s, ua) = (ip.to_string(), user_agent.map(str::to_string));
    let max_hours = state.cfg.security.session_max_hours;
    let (cookie, session) = state
        .write(move |tx| {
            let (cookie, s) = users::create_session(
                tx.conn,
                &user,
                pending,
                max_hours,
                Some(&ip_s),
                ua.as_deref(),
            )?;
            if !pending {
                tx.audit(
                    &Actor::User {
                        username: user.username.clone(),
                    },
                    "user.login",
                    None,
                    Some(&ip_s),
                    serde_json::json!({ "method": "password" }),
                )?;
            }
            Ok((cookie, s))
        })
        .await?;
    if pending {
        Ok(LoginOutcome::NeedsTotp { cookie })
    } else {
        rate_reset(state, username, ip);
        Ok(LoginOutcome::Session {
            cookie,
            csrf: session.csrf_token,
        })
    }
}

/// A real Argon2id hash (same parameters as user hashes) of a random string,
/// verified against when the username does not exist, so a failed login takes
/// the same time either way.
fn dummy_hash(kdf: crypto::KdfParams) -> String {
    static DUMMY: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    DUMMY
        .get_or_init(|| crypto::hash_password(&util::random_token::<32>(), kdf).unwrap_or_default())
        .clone()
}

pub(crate) fn verify_user_totp(
    state: &AppState,
    user: &User,
    code: &str,
) -> HubResult<Option<i64>> {
    let Some(sealed) = &user.totp_secret_enc else {
        return Ok(None);
    };
    let secret = state.vault.ops_open(&format!("totp:{}", user.id), sealed)?;
    let now = u64::try_from(util::now().unix_timestamp()).unwrap_or(0);
    let last = user.totp_last_step.and_then(|s| u64::try_from(s).ok());
    Ok(totp::verify(&secret, code, now, last).and_then(|s| i64::try_from(s).ok()))
}

/// Second login step for a TOTP-pending session. On success the pending
/// session is deleted and a new one is issued: the cookie value seen before
/// the code was typed never becomes a signed-in session (F-007). Returns the
/// new cookie value.
pub async fn login_totp(
    state: &Arc<AppState>,
    session_token_hash: Vec<u8>,
    user: User,
    code: &str,
    ip: &str,
    user_agent: Option<&str>,
) -> HubResult<String> {
    check_rate(state, &user.username, ip).await?;
    let (u, c) = (user.clone(), code.to_string());
    let step = state.blocking(move |s| verify_user_totp(s, &u, &c)).await?;
    let Some(step) = step else {
        return Err(login_failed(state, &user.username, ip, "bad TOTP code").await);
    };
    let (ip_s, ua) = (ip.to_string(), user_agent.map(str::to_string));
    let uname = user.username.clone();
    let max_hours = state.cfg.security.session_max_hours;
    let cookie = state
        .write(move |tx| {
            if !users::use_totp_step(tx.conn, &user.id, step)? {
                return Ok(None);
            }
            users::delete_session(tx.conn, &session_token_hash)?;
            let (cookie, _) = users::create_session(
                tx.conn,
                &user,
                false,
                max_hours,
                Some(&ip_s),
                ua.as_deref(),
            )?;
            tx.audit(
                &Actor::User {
                    username: user.username.clone(),
                },
                "user.login",
                None,
                Some(&ip_s),
                serde_json::json!({ "method": "password+totp" }),
            )?;
            Ok(Some(cookie))
        })
        .await?;
    let Some(cookie) = cookie else {
        return Err(login_failed(state, &uname, ip, "TOTP code already used").await);
    };
    rate_reset(state, &uname, ip);
    Ok(cookie)
}

pub async fn logout(state: &Arc<AppState>, caller: &Caller, token_hash: Vec<u8>) -> HubResult<()> {
    let (actor, ip) = (caller.actor.clone(), caller.ip.clone());
    state
        .write(move |tx| {
            users::delete_session(tx.conn, &token_hash)?;
            tx.audit(
                &actor,
                "user.logout",
                None,
                Some(&ip),
                serde_json::json!({}),
            )?;
            Ok(())
        })
        .await
}

/// Password (+ TOTP if enabled) → API token. Used by `mbctl login`.
pub async fn issue_token_with_password(
    state: &Arc<AppState>,
    username: &str,
    password: &str,
    totp_code: Option<&str>,
    token_name: &str,
    ip: &str,
) -> HubResult<(String, ApiToken)> {
    check_rate(state, username, ip).await?;
    let slot = hash_slot(state).await?;
    let (u, p, code) = (
        username.to_string(),
        password.to_string(),
        totp_code.map(str::to_string),
    );
    let verified = state
        .blocking(move |s| {
            let _slot = slot;
            let user = s.db.with_sync(|c| Ok(users::by_username(c, &u)?))?;
            let hash = user
                .as_ref()
                .map(|u| u.password_hash.clone())
                .unwrap_or_else(|| dummy_hash(s.kdf));
            if !crypto::verify_password(&p, &hash) {
                return Ok(None);
            }
            let Some(user) = user.filter(|u| !u.disabled) else {
                return Ok(None);
            };
            if user.totp_enabled {
                let step = match code {
                    Some(c) => verify_user_totp(s, &user, &c)?,
                    None => None,
                };
                return Ok(step.map(|st| (user, Some(st))));
            }
            Ok(Some((user, None)))
        })
        .await?;
    let Some((user, step)) = verified else {
        return Err(login_failed(state, username, ip, "bad credentials for token").await);
    };
    let (name, ip_s) = (token_name.to_string(), ip.to_string());
    let issued = state
        .write(move |tx| {
            if let Some(st) = step
                && !users::use_totp_step(tx.conn, &user.id, st)?
            {
                return Ok(None);
            }
            let (secret, t) = users::create_token(tx.conn, &user, &name, user.role, Some(90))?;
            tx.audit(&Actor::User { username: user.username.clone() }, "api_token.created",
                     Some(&t.name), Some(&ip_s),
                     serde_json::json!({ "role": t.role.as_str(), "via": "password", "expires_at": t.expires_at }))?;
            Ok(Some((secret, t)))
        })
        .await?;
    let Some(issued) = issued else {
        return Err(login_failed(state, username, ip, "TOTP code already used").await);
    };
    rate_reset(state, username, ip);
    Ok(issued)
}

// ------------------------------------------------------------- setup

#[derive(Debug)]
pub struct SetupInput {
    pub token: String,
    pub username: String,
    pub password: String,
    pub vault_passphrase: String,
    pub vault_mode: VaultMode,
    /// What to call the site; `None` keeps the current name.
    pub site_name: Option<String>,
}

/// First-run setup: creates the admin and initialises the vault.
pub async fn setup(state: &Arc<AppState>, input: SetupInput, ip: &str) -> HubResult<String> {
    users::validate_username(&input.username)?;
    users::validate_password(&input.password)?;
    let site_name = input
        .site_name
        .as_deref()
        .map(crate::site::clean)
        .transpose()?;
    if input.vault_passphrase == input.password {
        return Err(HubError::BadRequest(
            "use a different vault passphrase than the admin password".into(),
        ));
    }
    // Wrong setup tokens are counted under their own key (they do not lock
    // sign-ins out), and audited once per address and window, so they
    // cannot fill the audit log (DOS-04, observation O-1).
    let key = format!("setup:{}", ip_key(ip));
    if !state.login_limiter.allowed(&key) {
        return Err(HubError::RateLimited);
    }
    let token = input.token.clone();
    let valid = state
        .db
        .call(move |c| Ok(users::count(c)? == 0 && setup::token_valid(c, &token)?))
        .await?;
    if !valid {
        state.login_limiter.record_failure(&key);
        if state.refusal_log.allowed(&key) {
            state.refusal_log.record_failure(&key);
            let ip_s = ip.to_string();
            state
                .write(move |tx| {
                    tx.audit(
                        &Actor::Anonymous,
                        "setup.failed",
                        None,
                        Some(&ip_s),
                        serde_json::json!({ "reason": "bad token or already complete" }),
                    )?;
                    Ok(())
                })
                .await?;
        }
        return Err(HubError::BadRequest(
            "setup token is wrong or setup is already complete".into(),
        ));
    }
    let (pass, mode, pw, kdf) = (
        input.vault_passphrase.clone(),
        input.vault_mode,
        input.password.clone(),
        state.kdf,
    );
    let hash = state
        .blocking(move |s| {
            match s.vault.state()? {
                VaultState::Uninitialized => s.vault.initialize(&pass, mode)?,
                // A previous attempt initialised the vault but failed later:
                // the passphrase must match it.
                _ => s.vault.unlock_with_passphrase(&pass)?,
            }
            Ok(crypto::hash_password(&pw, kdf)?)
        })
        .await?;
    let (username, ip_s) = (input.username.clone(), ip.to_string());
    let max_hours = state.cfg.security.session_max_hours;
    let cookie = state
        .write(move |tx| {
            if users::count(tx.conn)? != 0 {
                return Err(HubError::Conflict("setup is already complete".into()));
            }
            let user = users::create(tx.conn, &username, &hash, Role::Admin)?;
            setup::consume(tx.conn)?;
            let actor = Actor::User {
                username: user.username.clone(),
            };
            tx.audit(
                &actor,
                "setup.completed",
                None,
                Some(&ip_s),
                serde_json::json!({ "vault_mode": mode.as_str() }),
            )?;
            tx.emit(NewEvent::new(
                EventType::VaultUnlocked,
                "Vault initialised",
                format!(
                    "The vault was initialised in {} mode during setup.",
                    mode.as_str()
                ),
            ))?;
            let (cookie, _) =
                users::create_session(tx.conn, &user, false, max_hours, Some(&ip_s), None)?;
            Ok(cookie)
        })
        .await?;
    let _ = std::fs::remove_file(state.cfg.storage.data_dir.join(setup::TOKEN_FILE));
    if let Some(name) = site_name {
        let old = state.site_name();
        if name != old {
            let actor = Actor::User {
                username: input.username.clone(),
            };
            crate::site::set(state, &actor, Some(ip), &old, &name).await?;
        }
    }
    Ok(cookie)
}

// ------------------------------------------------------------- vault

pub async fn vault_unlock(
    state: &Arc<AppState>,
    caller: &Caller,
    passphrase: &str,
) -> HubResult<()> {
    caller.require(Permission::ManageVault)?;
    let key = format!("ip:{}", caller.ip);
    if !state.unlock_limiter.allowed(&key) {
        return Err(HubError::RateLimited);
    }
    let p = passphrase.to_string();
    let res = state
        .blocking(move |s| s.vault.unlock_with_passphrase(&p))
        .await;
    let (actor, ip, ok) = (caller.actor.clone(), caller.ip.clone(), res.is_ok());
    if !ok {
        state.unlock_limiter.record_failure(&key);
    }
    state
        .write(move |tx| {
            if ok {
                tx.audit(
                    &actor,
                    "vault.unlocked",
                    Some("vault"),
                    Some(&ip),
                    serde_json::json!({}),
                )?;
                tx.emit(NewEvent::new(
                    EventType::VaultUnlocked,
                    "Vault unlocked",
                    format!("The vault was unlocked by {}.", actor.name()),
                ))?;
            } else {
                tx.audit(
                    &actor,
                    "vault.unlock_failed",
                    Some("vault"),
                    Some(&ip),
                    serde_json::json!({}),
                )?;
            }
            Ok(())
        })
        .await?;
    res
}

pub async fn vault_lock(state: &Arc<AppState>, caller: &Caller) -> HubResult<()> {
    caller.require(Permission::ManageVault)?;
    state.vault.lock()?;
    let (actor, ip) = (caller.actor.clone(), caller.ip.clone());
    state
        .write(move |tx| {
            tx.audit(
                &actor,
                "vault.locked",
                Some("vault"),
                Some(&ip),
                serde_json::json!({}),
            )?;
            tx.emit(NewEvent::new(
                EventType::VaultLocked,
                "Vault locked",
                format!(
                    "The vault was locked by {}. Jobs that need repository passwords will wait.",
                    actor.name()
                ),
            ))?;
            Ok(())
        })
        .await
}

pub async fn vault_set_mode(
    state: &Arc<AppState>,
    caller: &Caller,
    mode: VaultMode,
) -> HubResult<()> {
    caller.require(Permission::ManageVault)?;
    state.blocking(move |s| s.vault.set_mode(mode)).await?;
    let (actor, ip) = (caller.actor.clone(), caller.ip.clone());
    state
        .write(move |tx| {
            tx.audit(
                &actor,
                "vault.mode_changed",
                Some("vault"),
                Some(&ip),
                serde_json::json!({ "mode": mode.as_str() }),
            )?;
            Ok(())
        })
        .await
}

pub async fn vault_change_passphrase(
    state: &Arc<AppState>,
    caller: &Caller,
    current: &str,
    new: &str,
) -> HubResult<()> {
    caller.require(Permission::ManageVault)?;
    let (c, n) = (current.to_string(), new.to_string());
    state
        .blocking(move |s| s.vault.change_passphrase(&c, &n))
        .await?;
    let (actor, ip) = (caller.actor.clone(), caller.ip.clone());
    state
        .write(move |tx| {
            tx.audit(
                &actor,
                "vault.passphrase_changed",
                Some("vault"),
                Some(&ip),
                serde_json::json!({}),
            )?;
            Ok(())
        })
        .await
}

// ------------------------------------------------------------- events

pub async fn send_test_event(
    state: &Arc<AppState>,
    caller: &Caller,
    message: &str,
) -> HubResult<i64> {
    caller.require(Permission::Operate)?;
    let msg = message.trim();
    let msg = if msg.is_empty() {
        "This is a test notification from MagpieBox."
    } else {
        msg
    };
    if msg.len() > 500 {
        return Err(HubError::BadRequest("message is too long".into()));
    }
    let (actor, ip, msg) = (caller.actor.clone(), caller.ip.clone(), msg.to_string());
    let seq = state
        .write(move |tx| {
            tx.audit(
                &actor,
                "event.test_sent",
                None,
                Some(&ip),
                serde_json::json!({}),
            )?;
            tx.emit(
                NewEvent::new(EventType::SystemTest, "Test event", msg)
                    .with_payload(serde_json::json!({ "requested_by": actor.name() })),
            )?;
            Ok(crate::events::max_seq(tx.conn)?)
        })
        .await?;
    Ok(seq)
}

// ------------------------------------------------------------- notifications

#[derive(Debug, Clone, Serialize)]
pub struct CreatedChannel {
    pub channel: Channel,
    /// Shown once when the hub generated the webhook secret.
    pub generated_secret: Option<String>,
}

pub async fn create_email_channel(
    state: &Arc<AppState>,
    caller: &Caller,
    name: &str,
    settings: SmtpSettings,
    password: Option<String>,
) -> HubResult<CreatedChannel> {
    caller.require(Permission::ManageNotifications)?;
    let name = notify::validate_name(name)?;
    notify::validate_email_settings(&settings)?;
    let config = serde_json::to_value(&settings).map_err(anyhow::Error::from)?;
    let (actor, ip, n) = (caller.actor.clone(), caller.ip.clone(), name.clone());
    let channel = state
        .write(move |tx| {
            let ch = notify::insert_channel(tx.conn, &n, "email", &config)?;
            tx.audit(&actor, "notification.channel_created", Some(&n), Some(&ip),
                     serde_json::json!({ "kind": "email", "host": settings.host, "port": settings.port }))?;
            Ok(ch)
        })
        .await?;
    if let Some(pw) = password.filter(|p| !p.is_empty()) {
        let key = format!("notify/channel/{}", channel.id);
        state
            .blocking(move |s| s.vault.put_secret(Tier::Ops, &key, pw.as_bytes()))
            .await?;
    }
    Ok(CreatedChannel {
        channel,
        generated_secret: None,
    })
}

/// ntfy, Gotify, Telegram, WhatsApp (Phase 8): settings checked per kind,
/// the token in the vault (ops tier, so alerts work while it is locked).
pub async fn create_push_channel(
    state: &Arc<AppState>,
    caller: &Caller,
    name: &str,
    kind: &'static str,
    config: serde_json::Value,
    token: Option<String>,
) -> HubResult<CreatedChannel> {
    caller.require(Permission::ManageNotifications)?;
    let name = notify::validate_name(name)?;
    let token = token
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty());
    let config = notify::validate_push_settings(kind, config, token.is_some())?;
    let (actor, ip, n, shown) = (
        caller.actor.clone(),
        caller.ip.clone(),
        name.clone(),
        notify::push_target(kind, &config),
    );
    let c2 = config.clone();
    let channel = state
        .write(move |tx| {
            let ch = notify::insert_channel(tx.conn, &n, kind, &c2)?;
            tx.audit(
                &actor,
                "notification.channel_created",
                Some(&n),
                Some(&ip),
                serde_json::json!({ "kind": kind, "target": shown }),
            )?;
            Ok(ch)
        })
        .await?;
    if let Some(t) = token {
        let key = format!("notify/channel/{}", channel.id);
        state
            .blocking(move |s| s.vault.put_secret(Tier::Ops, &key, t.as_bytes()))
            .await?;
    }
    Ok(CreatedChannel {
        channel,
        generated_secret: None,
    })
}

pub async fn create_webhook_channel(
    state: &Arc<AppState>,
    caller: &Caller,
    name: &str,
    url: &str,
    secret: Option<String>,
) -> HubResult<CreatedChannel> {
    caller.require(Permission::ManageNotifications)?;
    let name = notify::validate_name(name)?;
    let settings = WebhookSettings {
        url: url.trim().to_string(),
    };
    notify::validate_webhook_settings(&settings)?;
    let (secret, generated) = match secret.filter(|s| !s.trim().is_empty()) {
        Some(s) if s.len() >= 16 => (s, None),
        Some(_) => {
            return Err(HubError::BadRequest(
                "webhook secret must be at least 16 characters".into(),
            ));
        }
        None => {
            let s = util::random_token::<32>();
            (s.clone(), Some(s))
        }
    };
    let config = serde_json::to_value(&settings).map_err(anyhow::Error::from)?;
    let (actor, ip, n, url_s) = (
        caller.actor.clone(),
        caller.ip.clone(),
        name.clone(),
        settings.url.clone(),
    );
    let channel = state
        .write(move |tx| {
            let ch = notify::insert_channel(tx.conn, &n, "webhook", &config)?;
            tx.audit(
                &actor,
                "notification.channel_created",
                Some(&n),
                Some(&ip),
                serde_json::json!({ "kind": "webhook", "url": url_s }),
            )?;
            Ok(ch)
        })
        .await?;
    let key = format!("notify/channel/{}", channel.id);
    state
        .blocking(move |s| s.vault.put_secret(Tier::Ops, &key, secret.as_bytes()))
        .await?;
    Ok(CreatedChannel {
        channel,
        generated_secret: generated,
    })
}

pub async fn delete_channel(state: &Arc<AppState>, caller: &Caller, id: &str) -> HubResult<()> {
    caller.require(Permission::ManageNotifications)?;
    let (actor, ip, id) = (caller.actor.clone(), caller.ip.clone(), id.to_string());
    state
        .write(move |tx| {
            let name = notify::delete_channel(tx.conn, &id)?;
            tx.audit(
                &actor,
                "notification.channel_deleted",
                Some(&name),
                Some(&ip),
                serde_json::json!({}),
            )?;
            Ok(())
        })
        .await
}

pub async fn create_recipient(
    state: &Arc<AppState>,
    caller: &Caller,
    name: &str,
    email: &str,
    role: Role,
) -> HubResult<Recipient> {
    caller.require(Permission::ManageNotifications)?;
    let (actor, ip, site) = (
        caller.actor.clone(),
        caller.ip.clone(),
        state.site_id.clone(),
    );
    let (name, email) = (name.to_string(), email.to_string());
    state
        .write(move |tx| {
            let r = notify::insert_recipient(tx.conn, &site, &name, &email, role)?;
            tx.audit(
                &actor,
                "notification.recipient_created",
                Some(&r.name),
                Some(&ip),
                serde_json::json!({ "email": r.email, "role": role.as_str() }),
            )?;
            Ok(r)
        })
        .await
}

pub async fn delete_recipient(state: &Arc<AppState>, caller: &Caller, id: &str) -> HubResult<()> {
    caller.require(Permission::ManageNotifications)?;
    let (actor, ip, id) = (caller.actor.clone(), caller.ip.clone(), id.to_string());
    state
        .write(move |tx| {
            let name = notify::delete_recipient(tx.conn, &id)?;
            tx.audit(
                &actor,
                "notification.recipient_deleted",
                Some(&name),
                Some(&ip),
                serde_json::json!({}),
            )?;
            Ok(())
        })
        .await
}

pub async fn create_route(
    state: &Arc<AppState>,
    caller: &Caller,
    pattern: &str,
    min_severity: &str,
    channel_id: &str,
    recipient_id: Option<&str>,
) -> HubResult<Route> {
    caller.require(Permission::ManageNotifications)?;
    let (actor, ip) = (caller.actor.clone(), caller.ip.clone());
    let (p, s, ch, r) = (
        pattern.to_string(),
        min_severity.to_string(),
        channel_id.to_string(),
        recipient_id.map(str::to_string),
    );
    state
        .write(move |tx| {
            let route = notify::insert_route(tx.conn, &p, &s, &ch, r.as_deref())?;
            tx.audit(&actor, "notification.route_created", Some(&route.event_pattern), Some(&ip),
                     serde_json::json!({ "channel": route.channel_name, "recipient": route.recipient_name,
                                         "min_severity": route.min_severity }))?;
            Ok(route)
        })
        .await
}

pub async fn delete_route(state: &Arc<AppState>, caller: &Caller, id: &str) -> HubResult<()> {
    caller.require(Permission::ManageNotifications)?;
    let (actor, ip, id) = (caller.actor.clone(), caller.ip.clone(), id.to_string());
    state
        .write(move |tx| {
            notify::delete_route(tx.conn, &id)?;
            tx.audit(
                &actor,
                "notification.route_deleted",
                Some(&id),
                Some(&ip),
                serde_json::json!({}),
            )?;
            Ok(())
        })
        .await
}

// ------------------------------------------------------------- account

/// Start TOTP enrolment: returns the secret and a sealed copy that the
/// confirm step sends back (no server-side state needed).
pub fn totp_begin(state: &AppState, user: &User) -> HubResult<(Vec<u8>, String)> {
    if user.totp_enabled {
        return Err(HubError::Conflict(
            "two-factor login is already enabled".into(),
        ));
    }
    let secret = totp::generate_secret();
    let sealed = state
        .vault
        .ops_seal(&format!("totp-enroll:{}", user.id), &secret)?;
    Ok((secret.to_vec(), hex::encode(sealed)))
}

pub async fn totp_confirm(
    state: &Arc<AppState>,
    caller: &Caller,
    sealed_hex: &str,
    code: &str,
) -> HubResult<()> {
    let user = caller.user.clone();
    let sealed = hex::decode(sealed_hex)
        .map_err(|_| HubError::BadRequest("enrolment expired; start again".into()))?;
    let secret = state
        .vault
        .ops_open(&format!("totp-enroll:{}", user.id), &sealed)
        .map_err(|_| HubError::BadRequest("enrolment expired; start again".into()))?;
    let now = u64::try_from(util::now().unix_timestamp()).unwrap_or(0);
    let step = totp::verify(&secret, code, now, None).ok_or_else(|| {
        HubError::BadRequest("that code is not valid; check the clock on your phone".into())
    })?;
    let stored = state
        .vault
        .ops_seal(&format!("totp:{}", user.id), &secret)?;
    let (actor, ip) = (caller.actor.clone(), caller.ip.clone());
    state
        .write(move |tx| {
            users::set_totp(tx.conn, &user.id, Some(&stored))?;
            users::set_totp_last_step(tx.conn, &user.id, i64::try_from(step).unwrap_or(0))?;
            tx.audit(
                &actor,
                "user.totp_enabled",
                Some(&user.username),
                Some(&ip),
                serde_json::json!({}),
            )?;
            Ok(())
        })
        .await
}

/// Turning two-factor off needs the password *and* a current code, and both
/// are counted like sign-in attempts (F-009): a stolen session alone cannot
/// remove the second factor or guess the password here without limit.
pub async fn totp_disable(
    state: &Arc<AppState>,
    caller: &Caller,
    password: &str,
    code: &str,
) -> HubResult<()> {
    let user = caller.user.clone();
    if !user.totp_enabled {
        return Err(HubError::Conflict(
            "two-factor sign-in is already off".into(),
        ));
    }
    check_rate(state, &user.username, &caller.ip).await?;
    let slot = hash_slot(state).await?;
    let (pw, c, u) = (password.to_string(), code.trim().to_string(), user.clone());
    let step = state
        .blocking(move |s| {
            let _slot = slot;
            if !crypto::verify_password(&pw, &u.password_hash) {
                return Ok(None);
            }
            verify_user_totp(s, &u, &c)
        })
        .await?;
    let wrong = || HubError::BadRequest("the password or the code is wrong".into());
    let Some(step) = step else {
        return Err(
            match login_failed(state, &user.username, &caller.ip, "two-factor off").await {
                HubError::RateLimited => HubError::RateLimited,
                _ => wrong(),
            },
        );
    };
    let (actor, ip, u) = (caller.actor.clone(), caller.ip.clone(), user.clone());
    let done = state
        .write(move |tx| {
            if !users::use_totp_step(tx.conn, &u.id, step)? {
                return Ok(false);
            }
            users::set_totp(tx.conn, &u.id, None)?;
            tx.audit(
                &actor,
                "user.totp_disabled",
                Some(&u.username),
                Some(&ip),
                serde_json::json!({}),
            )?;
            Ok(true)
        })
        .await?;
    if !done {
        return Err(wrong());
    }
    rate_reset(state, &user.username, &caller.ip);
    Ok(())
}

pub async fn change_password(
    state: &Arc<AppState>,
    caller: &Caller,
    current: &str,
    new: &str,
) -> HubResult<()> {
    users::validate_password(new)?;
    // The current password is checked like a sign-in (F-009).
    check_rate(state, &caller.user.username, &caller.ip).await?;
    let slot = hash_slot(state).await?;
    let (cur, new_s, hash, kdf) = (
        current.to_string(),
        new.to_string(),
        caller.user.password_hash.clone(),
        state.kdf,
    );
    let new_hash = state
        .blocking(move |_| {
            let _slot = slot;
            if !crypto::verify_password(&cur, &hash) {
                return Ok(None);
            }
            Ok(Some(crypto::hash_password(&new_s, kdf)?))
        })
        .await?;
    let Some(new_hash) = new_hash else {
        return Err(
            match login_failed(state, &caller.user.username, &caller.ip, "password change").await {
                HubError::RateLimited => HubError::RateLimited,
                _ => HubError::BadRequest("current password is wrong".into()),
            },
        );
    };
    rate_reset(state, &caller.user.username, &caller.ip);
    let (actor, ip, user) = (caller.actor.clone(), caller.ip.clone(), caller.user.clone());
    state
        .write(move |tx| {
            tx.conn.execute(
                "UPDATE users SET password_hash = ?2, updated_at = ?3 WHERE id = ?1",
                rusqlite::params![user.id, new_hash, util::now_str()],
            )?;
            // Log out every other session of this user.
            users::delete_user_sessions(tx.conn, &user.id)?;
            tx.audit(
                &actor,
                "user.password_changed",
                Some(&user.username),
                Some(&ip),
                serde_json::json!({}),
            )?;
            Ok(())
        })
        .await
}

pub async fn create_api_token(
    state: &Arc<AppState>,
    caller: &Caller,
    name: &str,
    role: Role,
    expires_days: Option<u32>,
) -> HubResult<(String, ApiToken)> {
    if role > caller.role {
        return Err(HubError::Forbidden);
    }
    let (actor, ip, user, name) = (
        caller.actor.clone(),
        caller.ip.clone(),
        caller.user.clone(),
        name.to_string(),
    );
    state
        .write(move |tx| {
            let (secret, t) = users::create_token(tx.conn, &user, &name, role, expires_days)?;
            tx.audit(
                &actor,
                "api_token.created",
                Some(&t.name),
                Some(&ip),
                serde_json::json!({ "role": role.as_str(), "expires_at": t.expires_at }),
            )?;
            Ok((secret, t))
        })
        .await
}

pub async fn revoke_api_token(state: &Arc<AppState>, caller: &Caller, id: &str) -> HubResult<()> {
    let (actor, ip, user, id) = (
        caller.actor.clone(),
        caller.ip.clone(),
        caller.user.clone(),
        id.to_string(),
    );
    state
        .write(move |tx| {
            let name = users::revoke_token(tx.conn, &user.id, &id)?;
            tx.audit(
                &actor,
                "api_token.revoked",
                Some(&name),
                Some(&ip),
                serde_json::json!({}),
            )?;
            Ok(())
        })
        .await
}

// ------------------------------------------------------------- users

pub async fn list_users(state: &Arc<AppState>, caller: &Caller) -> HubResult<Vec<User>> {
    caller.require(Permission::ManageUsers)?;
    state.db.call(|c| Ok(users::list(c)?)).await
}

pub async fn create_user(
    state: &Arc<AppState>,
    caller: &Caller,
    username: &str,
    password: &str,
    role: Role,
) -> HubResult<User> {
    caller.require(Permission::ManageUsers)?;
    users::validate_username(username)?;
    users::validate_password(password)?;
    let (pw, kdf) = (password.to_string(), state.kdf);
    let hash = state
        .blocking(move |_| Ok(crypto::hash_password(&pw, kdf)?))
        .await?;
    let (actor, ip, name) = (
        caller.actor.clone(),
        caller.ip.clone(),
        username.to_string(),
    );
    state
        .write(move |tx| {
            let u = users::create(tx.conn, &name, &hash, role)?;
            tx.audit(
                &actor,
                "user.created",
                Some(&u.username),
                Some(&ip),
                serde_json::json!({ "role": role.as_str() }),
            )?;
            Ok(u)
        })
        .await
}

pub async fn set_user_disabled(
    state: &Arc<AppState>,
    caller: &Caller,
    user_id: &str,
    disabled: bool,
) -> HubResult<()> {
    caller.require(Permission::ManageUsers)?;
    if disabled && user_id == caller.user.id {
        return Err(HubError::BadRequest(
            "you cannot disable your own account".into(),
        ));
    }
    let (actor, ip, id) = (caller.actor.clone(), caller.ip.clone(), user_id.to_string());
    state
        .write(move |tx| {
            let target = users::by_id(tx.conn, &id)?.ok_or(HubError::NotFound)?;
            if disabled
                && target.role == Role::Admin
                && !target.disabled
                && users::active_admins(tx.conn)? <= 1
            {
                return Err(HubError::BadRequest(
                    "the last active admin cannot be disabled".into(),
                ));
            }
            users::set_disabled(tx.conn, &id, disabled)?;
            let action = if disabled {
                "user.disabled"
            } else {
                "user.enabled"
            };
            tx.audit(
                &actor,
                action,
                Some(&target.username),
                Some(&ip),
                serde_json::json!({}),
            )?;
            Ok(())
        })
        .await
}

#[cfg(test)]
mod limit_tests {
    use super::*;

    #[test]
    fn failed_sign_ins_are_bounded() {
        assert_eq!(clip_username("admin"), "admin");
        let long = "x".repeat(2_000_000);
        let c = clip_username(&long);
        assert_eq!(c.chars().count(), 65, "64 characters and an ellipsis");
        assert_eq!(clip_username(&"é".repeat(70)).chars().count(), 65);
        // IPv6 counts per /64; IPv4 (also as mapped IPv6) per address.
        assert_eq!(
            ip_key("2001:db8:1:2:aaaa::1"),
            ip_key("2001:db8:1:2:ffff:ffff:ffff:ffff")
        );
        assert_ne!(ip_key("2001:db8:1:2::1"), ip_key("2001:db8:1:3::1"));
        assert_eq!(ip_key("::ffff:10.0.0.7"), ip_key("10.0.0.7"));
        assert_ne!(ip_key("10.0.0.7"), ip_key("10.0.0.8"));
        assert_eq!(ip_key("unknown"), "ip:unknown");
    }
}
