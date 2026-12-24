//! The hub vault (plan B.2, B.10) and the two secret tiers.
//!
//! * **Data tier** — repo passwords, disk-signing key. Encrypted with the
//!   vault *master key*, which exists only in memory while the vault is
//!   unlocked. The master key is stored wrapped by one or two key slots:
//!   - `passphrase`: Argon2id(passphrase) — always present (recovery).
//!   - `keyfile`: a random key in `<data_dir>/keys/vault.key` — only in
//!     auto-unlock mode, so scheduled backups survive a reboot.
//! * **Ops tier** — SMTP password, webhook secrets, TOTP seeds. Encrypted with
//!   `<data_dir>/keys/ops.key`, which is always available, so the hub can log
//!   people in and notify them even while the vault is locked.
//!
//! See `docs/security/vault-threat-model.md`.

use std::{
    path::{Path, PathBuf},
    sync::RwLock,
};

use anyhow::{Context, Result, anyhow};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::{
    crypto::{self, KdfParams, Key},
    db::{self, Db},
    error::{HubError, HubResult},
    util,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VaultState {
    Uninitialized,
    Locked,
    Unlocked,
}

impl VaultState {
    pub fn as_str(self) -> &'static str {
        match self {
            VaultState::Uninitialized => "uninitialized",
            VaultState::Locked => "locked",
            VaultState::Unlocked => "unlocked",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VaultMode {
    AutoUnlock,
    PassphraseOnly,
}

impl VaultMode {
    pub fn as_str(self) -> &'static str {
        match self {
            VaultMode::AutoUnlock => "auto_unlock",
            VaultMode::PassphraseOnly => "passphrase_only",
        }
    }

    pub fn parse(s: &str) -> Option<VaultMode> {
        match s {
            "auto_unlock" => Some(VaultMode::AutoUnlock),
            "passphrase_only" => Some(VaultMode::PassphraseOnly),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tier {
    Data,
    Ops,
}

impl Tier {
    fn as_str(self) -> &'static str {
        match self {
            Tier::Data => "data",
            Tier::Ops => "ops",
        }
    }
}

pub const MIN_PASSPHRASE_LEN: usize = 12;

const SLOT_PASSPHRASE: &str = "passphrase";
const SLOT_KEYFILE: &str = "keyfile";

/// Associated data binds each ciphertext to its purpose. `vk` = vault key;
/// these labels are part of every stored secret and never change.
fn slot_aad(kind: &str) -> Vec<u8> {
    format!("vk:vault-slot:{kind}").into_bytes()
}

fn secret_aad(tier: Tier, name: &str) -> Vec<u8> {
    format!("vk:secret:{}:{name}", tier.as_str()).into_bytes()
}

pub struct Vault {
    db: Db,
    keys_dir: PathBuf,
    kdf: KdfParams,
    ops_key: Key,
    master: RwLock<Option<Key>>,
}

impl std::fmt::Debug for Vault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let unlocked = self.master.read().map(|m| m.is_some()).unwrap_or(false);
        f.debug_struct("Vault")
            .field("keys_dir", &self.keys_dir)
            .field("kdf", &self.kdf)
            .field("ops_key", &"<redacted>")
            .field("master", &if unlocked { "<redacted>" } else { "<none>" })
            .finish()
    }
}

impl Vault {
    /// Open the vault, creating the ops key on first start. Does not unlock.
    pub fn open(db: Db, keys_dir: &Path, kdf: KdfParams) -> Result<Vault> {
        util::create_private_dir(keys_dir)?;
        let ops_key = load_or_create_key(&keys_dir.join("ops.key"))?;
        Ok(Vault {
            db,
            keys_dir: keys_dir.to_path_buf(),
            kdf,
            ops_key,
            master: RwLock::new(None),
        })
    }

    fn vault_keyfile(&self) -> PathBuf {
        self.keys_dir.join("vault.key")
    }

    pub fn state(&self) -> Result<VaultState> {
        if self.master_read()?.is_some() {
            return Ok(VaultState::Unlocked);
        }
        let initialized = self.db.with_sync(|c| {
            Ok(c.query_row(
                "SELECT COUNT(*) FROM vault_keyslots WHERE kind = ?1",
                [SLOT_PASSPHRASE],
                |r| r.get::<_, i64>(0),
            )? > 0)
        })?;
        Ok(if initialized {
            VaultState::Locked
        } else {
            VaultState::Uninitialized
        })
    }

    pub fn mode(&self) -> Result<Option<VaultMode>> {
        self.db.with_sync(|c| {
            Ok(db::get_setting(c, "vault_mode")?
                .as_deref()
                .and_then(VaultMode::parse))
        })
    }

    /// Create the master key and its key slots. Leaves the vault unlocked.
    pub fn initialize(&self, passphrase: &str, mode: VaultMode) -> HubResult<()> {
        check_passphrase(passphrase)?;
        if self.state()? != VaultState::Uninitialized {
            return Err(HubError::Conflict(
                "the vault is already initialised".into(),
            ));
        }
        let master = crypto::random_key();
        let pass_slot = self.passphrase_slot(passphrase, &master)?;
        let keyfile_slot = match mode {
            VaultMode::AutoUnlock => Some(self.create_keyfile_slot(&master)?),
            VaultMode::PassphraseOnly => None,
        };
        let res = self.db.with_sync(|c| {
            let tx = c.transaction()?;
            insert_slot(&tx, SLOT_PASSPHRASE, &pass_slot)?;
            if let Some(s) = &keyfile_slot {
                insert_slot(&tx, SLOT_KEYFILE, s)?;
            }
            db::set_setting(&tx, "vault_mode", mode.as_str())?;
            tx.commit()?;
            Ok(())
        });
        if let Err(e) = res {
            if keyfile_slot.is_some() {
                let _ = std::fs::remove_file(self.vault_keyfile());
            }
            return Err(e.into());
        }
        *self.master_write()? = Some(master);
        Ok(())
    }

    pub fn unlock_with_passphrase(&self, passphrase: &str) -> HubResult<()> {
        let slot = self
            .load_slot(SLOT_PASSPHRASE)?
            .ok_or_else(|| HubError::Conflict("the vault is not initialised".into()))?;
        let params: KdfParams = serde_json::from_str(slot.kdf_params.as_deref().unwrap_or(""))
            .map_err(|e| anyhow!("stored KDF parameters: {e}"))?;
        let kek = crypto::derive_key(
            passphrase.as_bytes(),
            slot.salt.as_deref().unwrap_or(&[]),
            params,
        )?;
        let master = unwrap_master(&kek, SLOT_PASSPHRASE, &slot)
            .map_err(|_| HubError::BadRequest("wrong vault passphrase".into()))?;
        *self.master_write()? = Some(master);
        Ok(())
    }

    /// Used at start-up in auto-unlock mode. Returns whether it unlocked.
    pub fn try_auto_unlock(&self) -> Result<bool> {
        let Some(slot) = self.load_slot(SLOT_KEYFILE)? else {
            return Ok(false);
        };
        let path = self.vault_keyfile();
        let bytes = std::fs::read(&path)
            .with_context(|| format!("auto-unlock key file {} is missing", path.display()))?;
        let kek: [u8; 32] = bytes
            .as_slice()
            .try_into()
            .map_err(|_| anyhow!("auto-unlock key file {} is corrupt", path.display()))?;
        let master = unwrap_master(&Zeroizing::new(kek), SLOT_KEYFILE, &slot)
            .context("auto-unlock key file does not match this vault")?;
        *self.master_write()? = Some(master);
        Ok(true)
    }

    pub fn lock(&self) -> Result<()> {
        *self.master_write()? = None;
        Ok(())
    }

    /// Switch between auto-unlock and passphrase-only. Requires unlocked.
    pub fn set_mode(&self, mode: VaultMode) -> HubResult<()> {
        let master = self.master_copy()?;
        match mode {
            VaultMode::AutoUnlock => {
                let _ = std::fs::remove_file(self.vault_keyfile());
                let slot = self.create_keyfile_slot(&master)?;
                self.db.with_sync(|c| {
                    let tx = c.transaction()?;
                    tx.execute("DELETE FROM vault_keyslots WHERE kind = ?1", [SLOT_KEYFILE])?;
                    insert_slot(&tx, SLOT_KEYFILE, &slot)?;
                    db::set_setting(&tx, "vault_mode", mode.as_str())?;
                    tx.commit()?;
                    Ok(())
                })?;
            }
            VaultMode::PassphraseOnly => {
                self.db.with_sync(|c| {
                    let tx = c.transaction()?;
                    tx.execute("DELETE FROM vault_keyslots WHERE kind = ?1", [SLOT_KEYFILE])?;
                    db::set_setting(&tx, "vault_mode", mode.as_str())?;
                    tx.commit()?;
                    Ok(())
                })?;
                shred_file(&self.vault_keyfile())?;
            }
        }
        Ok(())
    }

    pub fn change_passphrase(&self, current: &str, new: &str) -> HubResult<()> {
        check_passphrase(new)?;
        // Proves knowledge of the current passphrase and yields the master key.
        let slot = self
            .load_slot(SLOT_PASSPHRASE)?
            .ok_or_else(|| HubError::Conflict("the vault is not initialised".into()))?;
        let params: KdfParams = serde_json::from_str(slot.kdf_params.as_deref().unwrap_or(""))
            .map_err(|e| anyhow!("stored KDF parameters: {e}"))?;
        let kek = crypto::derive_key(
            current.as_bytes(),
            slot.salt.as_deref().unwrap_or(&[]),
            params,
        )?;
        let master = unwrap_master(&kek, SLOT_PASSPHRASE, &slot)
            .map_err(|_| HubError::BadRequest("current vault passphrase is wrong".into()))?;
        let new_slot = self.passphrase_slot(new, &master)?;
        self.db.with_sync(|c| {
            let tx = c.transaction()?;
            tx.execute(
                "DELETE FROM vault_keyslots WHERE kind = ?1",
                [SLOT_PASSPHRASE],
            )?;
            insert_slot(&tx, SLOT_PASSPHRASE, &new_slot)?;
            tx.commit()?;
            Ok(())
        })?;
        Ok(())
    }

    pub fn put_secret(&self, tier: Tier, name: &str, plaintext: &[u8]) -> HubResult<()> {
        let key = self.tier_key(tier)?;
        let (nonce, ct) = crypto::seal(&key, &secret_aad(tier, name), plaintext)?;
        self.db.with_sync(|c| {
            c.execute(
                "INSERT INTO secrets (name, tier, nonce, ciphertext, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(name) DO UPDATE SET tier = excluded.tier, nonce = excluded.nonce,
                   ciphertext = excluded.ciphertext, updated_at = excluded.updated_at",
                params![name, tier.as_str(), nonce.as_slice(), ct, util::now_str()],
            )?;
            Ok(())
        })?;
        Ok(())
    }

    pub fn get_secret(&self, tier: Tier, name: &str) -> HubResult<Option<Zeroizing<Vec<u8>>>> {
        let row = self.db.with_sync(|c| {
            Ok(c.query_row(
                "SELECT nonce, ciphertext FROM secrets WHERE name = ?1 AND tier = ?2",
                params![name, tier.as_str()],
                |r| Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, Vec<u8>>(1)?)),
            )
            .optional()?)
        })?;
        let Some((nonce, ct)) = row else {
            return Ok(None);
        };
        let key = self.tier_key(tier)?;
        Ok(Some(crypto::open(
            &key,
            &nonce,
            &secret_aad(tier, name),
            &ct,
        )?))
    }

    pub fn delete_secret(&self, name: &str) -> Result<()> {
        self.db.with_sync(|c| {
            c.execute("DELETE FROM secrets WHERE name = ?1", [name])?;
            Ok(())
        })
    }

    /// Encrypt a small value with the ops key without storing it (TOTP seeds
    /// live in the `users` row).
    pub fn ops_seal(&self, aad: &str, plaintext: &[u8]) -> Result<Vec<u8>> {
        let (nonce, ct) = crypto::seal(&self.ops_key, aad.as_bytes(), plaintext)?;
        Ok([nonce.as_slice(), &ct].concat())
    }

    pub fn ops_open(&self, aad: &str, sealed: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
        if sealed.len() < 24 {
            return Err(anyhow!("sealed value too short"));
        }
        let (nonce, ct) = sealed.split_at(24);
        crypto::open(&self.ops_key, nonce, aad.as_bytes(), ct)
    }

    fn tier_key(&self, tier: Tier) -> HubResult<Key> {
        match tier {
            Tier::Ops => Ok(self.ops_key.clone()),
            Tier::Data => self.master_copy(),
        }
    }

    fn master_copy(&self) -> HubResult<Key> {
        self.master_read()?.clone().ok_or(HubError::VaultLocked)
    }

    fn master_read(&self) -> Result<std::sync::RwLockReadGuard<'_, Option<Key>>> {
        self.master
            .read()
            .map_err(|_| anyhow!("vault lock poisoned"))
    }

    fn master_write(&self) -> Result<std::sync::RwLockWriteGuard<'_, Option<Key>>> {
        self.master
            .write()
            .map_err(|_| anyhow!("vault lock poisoned"))
    }

    fn passphrase_slot(&self, passphrase: &str, master: &Key) -> Result<Slot> {
        let salt = util::random_bytes::<16>();
        let kek = crypto::derive_key(passphrase.as_bytes(), &salt, self.kdf)?;
        let (nonce, wrapped) = crypto::seal(&kek, &slot_aad(SLOT_PASSPHRASE), master.as_ref())?;
        Ok(Slot {
            kdf_params: Some(serde_json::to_string(&self.kdf)?),
            salt: Some(salt.to_vec()),
            nonce: nonce.to_vec(),
            wrapped,
        })
    }

    fn create_keyfile_slot(&self, master: &Key) -> Result<Slot> {
        let kek = crypto::random_key();
        util::write_private_new(&self.vault_keyfile(), kek.as_ref())?;
        let (nonce, wrapped) = crypto::seal(&kek, &slot_aad(SLOT_KEYFILE), master.as_ref())?;
        Ok(Slot {
            kdf_params: None,
            salt: None,
            nonce: nonce.to_vec(),
            wrapped,
        })
    }

    fn load_slot(&self, kind: &'static str) -> Result<Option<Slot>> {
        self.db.with_sync(|c| {
            Ok(c.query_row(
                "SELECT kdf_params, salt, nonce, wrapped_key FROM vault_keyslots WHERE kind = ?1",
                [kind],
                |r| {
                    Ok(Slot {
                        kdf_params: r.get(0)?,
                        salt: r.get(1)?,
                        nonce: r.get(2)?,
                        wrapped: r.get(3)?,
                    })
                },
            )
            .optional()?)
        })
    }
}

const RECOVERY_AAD: &[u8] = b"mb:hub-backup:recovery-slot";

impl Vault {
    /// The master key wrapped with `kek`: the recovery slot of a hub
    /// backup (ADR-011), so the recovery code alone unlocks a restored
    /// vault. Returns (nonce, wrapped). Needs the vault unlocked.
    pub fn wrap_master(&self, kek: &Key) -> HubResult<(Vec<u8>, Vec<u8>)> {
        let m = self.master_copy()?;
        let (n, w) = crypto::seal(kek, RECOVERY_AAD, m.as_ref())?;
        Ok((n.to_vec(), w))
    }
}

/// The master key from a hub backup's recovery slot.
pub fn unwrap_recovery(kek: &Key, nonce: &[u8], wrapped: &[u8]) -> Result<Key> {
    let plain = crypto::open(kek, nonce, RECOVERY_AAD, wrapped)
        .map_err(|_| anyhow!("wrong recovery code for this hub backup"))?;
    let arr: [u8; 32] = plain
        .as_slice()
        .try_into()
        .map_err(|_| anyhow!("the recovery slot holds a key of the wrong length"))?;
    Ok(Zeroizing::new(arr))
}

/// Does `master` open the data-tier secrets of this database? (`None`:
/// there are none to try.)
pub fn master_opens(c: &rusqlite::Connection, master: &Key) -> Result<Option<bool>> {
    let row: Option<(String, Vec<u8>, Vec<u8>)> = c
        .query_row(
            "SELECT name, nonce, ciphertext FROM secrets WHERE tier = 'data' LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    Ok(row.map(|(name, nonce, ct)| {
        crypto::open(master, &nonce, &secret_aad(Tier::Data, &name), &ct).is_ok()
    }))
}

/// After a hub restore (ADR-011): key slots for `master` in the restored
/// database. The old auto-unlock key file did not come along, so its slot
/// is replaced by a new key file in `keys_dir` when the vault was in
/// auto-unlock mode; with `new_passphrase` the passphrase slot is replaced
/// too (the old passphrase stops working).
pub fn reslot_restored(
    c: &mut rusqlite::Connection,
    keys_dir: &Path,
    master: &Key,
    kdf: KdfParams,
    new_passphrase: Option<&str>,
) -> HubResult<()> {
    if let Some(p) = new_passphrase {
        check_passphrase(p)?;
    }
    let mode = db::get_setting(c, "vault_mode")?
        .as_deref()
        .and_then(VaultMode::parse);
    let keyfile = keys_dir.join("vault.key");
    let keyfile_slot = match mode {
        Some(VaultMode::AutoUnlock) => {
            let _ = std::fs::remove_file(&keyfile);
            let kek = crypto::random_key();
            util::write_private_new(&keyfile, kek.as_ref())?;
            let (nonce, wrapped) = crypto::seal(&kek, &slot_aad(SLOT_KEYFILE), master.as_ref())?;
            Some(Slot {
                kdf_params: None,
                salt: None,
                nonce: nonce.to_vec(),
                wrapped,
            })
        }
        _ => None,
    };
    let pass_slot = match new_passphrase {
        Some(p) => {
            let salt = util::random_bytes::<16>();
            let kek = crypto::derive_key(p.as_bytes(), &salt, kdf)?;
            let (nonce, wrapped) = crypto::seal(&kek, &slot_aad(SLOT_PASSPHRASE), master.as_ref())?;
            Some(Slot {
                kdf_params: Some(serde_json::to_string(&kdf).map_err(anyhow::Error::from)?),
                salt: Some(salt.to_vec()),
                nonce: nonce.to_vec(),
                wrapped,
            })
        }
        None => None,
    };
    let tx = c.transaction().map_err(anyhow::Error::from)?;
    tx.execute("DELETE FROM vault_keyslots WHERE kind = ?1", [SLOT_KEYFILE])
        .map_err(anyhow::Error::from)?;
    if let Some(s) = &keyfile_slot {
        insert_slot(&tx, SLOT_KEYFILE, s).map_err(anyhow::Error::from)?;
    }
    if let Some(s) = &pass_slot {
        tx.execute(
            "DELETE FROM vault_keyslots WHERE kind = ?1",
            [SLOT_PASSPHRASE],
        )
        .map_err(anyhow::Error::from)?;
        insert_slot(&tx, SLOT_PASSPHRASE, s).map_err(anyhow::Error::from)?;
    }
    tx.commit().map_err(anyhow::Error::from)?;
    Ok(())
}

#[derive(Debug)]
struct Slot {
    kdf_params: Option<String>,
    salt: Option<Vec<u8>>,
    nonce: Vec<u8>,
    wrapped: Vec<u8>,
}

fn insert_slot(c: &rusqlite::Connection, kind: &str, s: &Slot) -> rusqlite::Result<()> {
    c.execute(
        "INSERT INTO vault_keyslots (kind, kdf_params, salt, nonce, wrapped_key, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            kind,
            s.kdf_params,
            s.salt,
            s.nonce,
            s.wrapped,
            util::now_str()
        ],
    )?;
    Ok(())
}

fn unwrap_master(kek: &Key, kind: &str, slot: &Slot) -> Result<Key> {
    let plain = crypto::open(kek, &slot.nonce, &slot_aad(kind), &slot.wrapped)?;
    let arr: [u8; 32] = plain
        .as_slice()
        .try_into()
        .map_err(|_| anyhow!("wrapped master key has wrong length"))?;
    Ok(Zeroizing::new(arr))
}

fn check_passphrase(p: &str) -> HubResult<()> {
    if p.chars().count() < MIN_PASSPHRASE_LEN {
        return Err(HubError::BadRequest(format!(
            "the vault passphrase must be at least {MIN_PASSPHRASE_LEN} characters"
        )));
    }
    if p.len() > 1024 {
        return Err(HubError::BadRequest(
            "the vault passphrase is too long".into(),
        ));
    }
    Ok(())
}

fn load_or_create_key(path: &Path) -> Result<Key> {
    match std::fs::read(path) {
        Ok(bytes) => {
            let arr: [u8; 32] = bytes
                .as_slice()
                .try_into()
                .map_err(|_| anyhow!("key file {} is corrupt", path.display()))?;
            Ok(Zeroizing::new(arr))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let key = crypto::random_key();
            util::write_private_new(path, key.as_ref())?;
            tracing::info!(path = %path.display(), "created operational key");
            Ok(key)
        }
        Err(e) => Err(e).with_context(|| format!("read {}", path.display())),
    }
}

/// Overwrite then delete a small key file. Best effort on SSDs/CoW
/// filesystems; the threat model documents that limit.
fn shred_file(path: &Path) -> Result<()> {
    use std::io::Write;
    match std::fs::OpenOptions::new().write(true).open(path) {
        Ok(mut f) => {
            f.write_all(&[0u8; 32])?;
            f.sync_all()?;
            std::fs::remove_file(path)?;
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e).with_context(|| format!("remove {}", path.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PASS: &str = "correct horse battery staple";

    fn vault(dir: &Path) -> Vault {
        let db = Db::open(&dir.join("hub.db")).unwrap();
        Vault::open(db, &dir.join("keys"), KdfParams::INSECURE_TEST).unwrap()
    }

    #[test]
    fn lifecycle_passphrase_only() {
        let dir = tempfile::tempdir().unwrap();
        let v = vault(dir.path());
        assert_eq!(v.state().unwrap(), VaultState::Uninitialized);
        assert!(matches!(
            v.put_secret(Tier::Data, "x", b"y"),
            Err(HubError::VaultLocked)
        ));
        v.initialize(PASS, VaultMode::PassphraseOnly).unwrap();
        assert_eq!(v.state().unwrap(), VaultState::Unlocked);
        assert!(!dir.path().join("keys/vault.key").exists());
        v.put_secret(Tier::Data, "repo/a", b"s3cret").unwrap();
        v.lock().unwrap();
        assert_eq!(v.state().unwrap(), VaultState::Locked);
        assert!(matches!(
            v.get_secret(Tier::Data, "repo/a"),
            Err(HubError::VaultLocked)
        ));

        // A restart (new Vault over the same files) stays locked.
        let v2 = vault(dir.path());
        assert!(!v2.try_auto_unlock().unwrap());
        assert_eq!(v2.state().unwrap(), VaultState::Locked);
        assert!(matches!(
            v2.unlock_with_passphrase("wrong passphrase!"),
            Err(HubError::BadRequest(_))
        ));
        v2.unlock_with_passphrase(PASS).unwrap();
        assert_eq!(
            v2.get_secret(Tier::Data, "repo/a")
                .unwrap()
                .unwrap()
                .as_slice(),
            b"s3cret"
        );
    }

    #[test]
    fn auto_unlock_survives_restart_and_can_be_disabled() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let v = vault(dir.path());
        v.initialize(PASS, VaultMode::AutoUnlock).unwrap();
        v.put_secret(Tier::Data, "k", b"v").unwrap();
        let kf = dir.path().join("keys/vault.key");
        assert_eq!(
            std::fs::metadata(&kf).unwrap().permissions().mode() & 0o777,
            0o600
        );

        let v2 = vault(dir.path());
        assert!(v2.try_auto_unlock().unwrap());
        assert_eq!(
            v2.get_secret(Tier::Data, "k").unwrap().unwrap().as_slice(),
            b"v"
        );

        v2.set_mode(VaultMode::PassphraseOnly).unwrap();
        assert!(!kf.exists());
        let v3 = vault(dir.path());
        assert!(!v3.try_auto_unlock().unwrap());
        v3.unlock_with_passphrase(PASS).unwrap();
        v3.set_mode(VaultMode::AutoUnlock).unwrap();
        let v4 = vault(dir.path());
        assert!(v4.try_auto_unlock().unwrap());
    }

    #[test]
    fn ops_tier_works_while_locked() {
        let dir = tempfile::tempdir().unwrap();
        let v = vault(dir.path());
        v.initialize(PASS, VaultMode::PassphraseOnly).unwrap();
        v.lock().unwrap();
        v.put_secret(Tier::Ops, "smtp/main", b"pw").unwrap();
        assert_eq!(
            v.get_secret(Tier::Ops, "smtp/main")
                .unwrap()
                .unwrap()
                .as_slice(),
            b"pw"
        );
        // A name stored in one tier is not visible in the other.
        v.unlock_with_passphrase(PASS).unwrap();
        assert!(v.get_secret(Tier::Data, "smtp/main").unwrap().is_none());
    }

    #[test]
    fn secret_rows_cannot_be_swapped() {
        let dir = tempfile::tempdir().unwrap();
        let v = vault(dir.path());
        v.put_secret(Tier::Ops, "a", b"alpha").unwrap();
        v.put_secret(Tier::Ops, "b", b"beta").unwrap();
        v.db.with_sync(|c| {
            c.execute(
                "UPDATE secrets SET nonce = (SELECT nonce FROM secrets WHERE name='a'),
                   ciphertext = (SELECT ciphertext FROM secrets WHERE name='a') WHERE name='b'",
                [],
            )?;
            Ok(())
        })
        .unwrap();
        assert!(v.get_secret(Tier::Ops, "b").is_err());
    }

    #[test]
    fn change_passphrase() {
        let dir = tempfile::tempdir().unwrap();
        let v = vault(dir.path());
        v.initialize(PASS, VaultMode::PassphraseOnly).unwrap();
        v.put_secret(Tier::Data, "k", b"v").unwrap();
        assert!(
            v.change_passphrase("not the passphrase", "new passphrase 123")
                .is_err()
        );
        v.change_passphrase(PASS, "new passphrase 123").unwrap();
        let v2 = vault(dir.path());
        assert!(v2.unlock_with_passphrase(PASS).is_err());
        v2.unlock_with_passphrase("new passphrase 123").unwrap();
        assert_eq!(
            v2.get_secret(Tier::Data, "k").unwrap().unwrap().as_slice(),
            b"v"
        );
    }

    #[test]
    fn short_passphrase_and_double_init_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let v = vault(dir.path());
        assert!(v.initialize("short", VaultMode::PassphraseOnly).is_err());
        v.initialize(PASS, VaultMode::PassphraseOnly).unwrap();
        assert!(matches!(
            v.initialize(PASS, VaultMode::PassphraseOnly),
            Err(HubError::Conflict(_))
        ));
    }

    #[test]
    fn ops_seal_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let v = vault(dir.path());
        let sealed = v.ops_seal("totp:u1", b"seed").unwrap();
        assert_eq!(v.ops_open("totp:u1", &sealed).unwrap().as_slice(), b"seed");
        assert!(v.ops_open("totp:u2", &sealed).is_err());
    }

    #[test]
    fn secrets_never_appear_in_debug_output() {
        let dir = tempfile::tempdir().unwrap();
        let v = vault(dir.path());
        v.initialize(PASS, VaultMode::PassphraseOnly).unwrap();
        let dbg = format!("{v:?}");
        let master = v.master_copy().unwrap();
        for key in [master.as_ref(), v.ops_key.as_ref()] {
            assert!(!dbg.contains(&hex::encode(key)));
            assert!(!dbg.contains(&format!("{key:?}")), "raw key bytes in {dbg}");
        }
        assert!(!dbg.contains(PASS));
        assert!(dbg.contains("<redacted>"));
    }
}
