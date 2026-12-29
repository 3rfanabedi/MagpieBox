//! Disk catalog rows (`disks`, `disk_events`, `allow_rules`).

use mb_core::{
    disk::{DiskEvent, DiskState, transition},
    eligibility::AllowRule,
};
use mb_disk::BlockDevice;
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;

use crate::{
    db,
    error::{HubError, HubResult},
    util,
};

#[derive(Debug, Clone, Serialize)]
pub struct Disk {
    pub id: String,
    pub seq_number: Option<i64>,
    pub name: Option<String>,
    pub serial: Option<String>,
    pub wwn: Option<String>,
    pub model: Option<String>,
    pub size_bytes: u64,
    pub filesystem: Option<String>,
    pub fs_uuid: Option<String>,
    pub fs_label: Option<String>,
    pub state: DiskState,
    pub health: String,
    pub health_detail: Option<String>,
    pub usb_vendor_id: Option<String>,
    pub usb_product_id: Option<String>,
    pub usb_driver: Option<String>,
    pub smart_device_type: Option<String>,
    pub unreliable_serial: bool,
    pub foreign_reason: Option<String>,
    pub first_seen_at: String,
    pub registered_at: Option<String>,
    pub last_seen_at: Option<String>,
    pub last_plugged_at: Option<String>,
    pub free_bytes_last: Option<u64>,
    pub total_bytes_last: Option<u64>,
    pub notes: Option<String>,
    pub retired_at: Option<String>,
    /// `removable` (USB disk) or `online` (ADR-005).
    pub class: String,
    pub kind: String,
    /// Online destinations: where the repositories live.
    pub location: Option<String>,
    pub enabled: bool,
    /// Online destinations: [`crate::storage::Spec`] as JSON (no secrets).
    #[serde(skip)]
    pub settings: Option<String>,
    /// Kept away from this site (copy rules count it as offsite).
    pub offsite: bool,
    /// Online: backup jobs may read from it (a location to back up).
    pub use_from: bool,
    /// Online: backups may be stored on it. USB disks always store.
    pub use_store: bool,
    /// SMART counts an admin accepted (warns only above them).
    pub smart_accepted: Option<mb_disk::smart::Accepted>,
    /// Taken out of the inventory (see [`crate::disks::remove`]).
    pub removed_at: Option<String>,
    /// A user's own disk: the folder MagpieBox uses on the partition with
    /// `fs_uuid` (it never formats, checks or repairs such a disk). None:
    /// MagpieBox formatted the whole disk.
    pub folder: Option<String>,
}

impl Disk {
    pub fn is_online(&self) -> bool {
        self.class == "online"
    }

    /// A folder on a user's own disk (not a disk MagpieBox formatted).
    pub fn is_folder_disk(&self) -> bool {
        !self.is_online() && self.folder.is_some()
    }

    /// Backups may be stored here (every USB disk; online as set).
    pub fn stores(&self) -> bool {
        !self.is_online() || self.use_store
    }

    /// Display name: `MBX-03`, or a short hardware description for
    /// disks that are not registered yet.
    pub fn display(&self) -> String {
        self.name.clone().unwrap_or_else(|| {
            format!(
                "{} {}",
                self.model.as_deref().unwrap_or("disk"),
                self.serial.as_deref().unwrap_or("(no serial)")
            )
        })
    }
}

const COLS: &str = "id, seq_number, name, serial, wwn, model, size_bytes, filesystem, fs_uuid, fs_label, \
                    state, health, health_detail, usb_vendor_id, usb_product_id, usb_driver, \
                    smart_device_type, unreliable_serial, foreign_reason, first_seen_at, registered_at, \
                    last_seen_at, last_plugged_at, free_bytes_last, total_bytes_last, notes, retired_at, \
                    class, kind, location, enabled, settings, offsite, use_from, use_store, smart_accepted, \
                    removed_at, folder";

fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Disk> {
    let state: String = r.get(10)?;
    let u = |i: usize| -> rusqlite::Result<Option<u64>> {
        Ok(r.get::<_, Option<i64>>(i)?
            .and_then(|v| u64::try_from(v).ok()))
    };
    Ok(Disk {
        id: r.get(0)?,
        seq_number: r.get(1)?,
        name: r.get(2)?,
        serial: r.get(3)?,
        wwn: r.get(4)?,
        model: r.get(5)?,
        size_bytes: u64::try_from(r.get::<_, i64>(6)?).unwrap_or(0),
        filesystem: r.get(7)?,
        fs_uuid: r.get(8)?,
        fs_label: r.get(9)?,
        state: DiskState::parse(&state).unwrap_or(DiskState::Quarantine),
        health: r.get(11)?,
        health_detail: r.get(12)?,
        usb_vendor_id: r.get(13)?,
        usb_product_id: r.get(14)?,
        usb_driver: r.get(15)?,
        smart_device_type: r.get(16)?,
        unreliable_serial: r.get::<_, i64>(17)? != 0,
        foreign_reason: r.get(18)?,
        first_seen_at: r.get(19)?,
        registered_at: r.get(20)?,
        last_seen_at: r.get(21)?,
        last_plugged_at: r.get(22)?,
        free_bytes_last: u(23)?,
        total_bytes_last: u(24)?,
        notes: r.get(25)?,
        retired_at: r.get(26)?,
        class: r.get(27)?,
        kind: r.get(28)?,
        location: r.get(29)?,
        enabled: r.get::<_, i64>(30)? != 0,
        settings: r.get(31)?,
        offsite: r.get::<_, i64>(32)? != 0,
        use_from: r.get::<_, i64>(33)? != 0,
        use_store: r.get::<_, i64>(34)? != 0,
        smart_accepted: r
            .get::<_, Option<String>>(35)?
            .and_then(|j| serde_json::from_str(&j).ok()),
        removed_at: r.get(36)?,
        folder: r.get(37)?,
    })
}

pub fn list(c: &Connection) -> rusqlite::Result<Vec<Disk>> {
    let mut stmt = c.prepare(&format!(
        "SELECT {COLS} FROM destinations WHERE class = 'removable' AND removed_at IS NULL \
         ORDER BY seq_number IS NULL, seq_number, first_seen_at"
    ))?;
    let rows = stmt.query_map([], row)?;
    rows.collect()
}

/// The online destinations (storage connections), by name.
pub fn list_online(c: &Connection) -> rusqlite::Result<Vec<Disk>> {
    let mut stmt = c.prepare(&format!(
        "SELECT {COLS} FROM destinations WHERE class = 'online' ORDER BY name"
    ))?;
    let rows = stmt.query_map([], row)?;
    rows.collect()
}

pub fn get(c: &Connection, id: &str) -> rusqlite::Result<Option<Disk>> {
    c.query_row(
        &format!("SELECT {COLS} FROM destinations WHERE id = ?1"),
        [id],
        row,
    )
    .optional()
}

/// A not-yet-registered row for the same hardware (so a re-plugged new or
/// foreign disk does not create duplicates).
pub fn find_candidate(c: &Connection, dev: &BlockDevice) -> rusqlite::Result<Option<Disk>> {
    Ok(list(c)?.into_iter().find(|d| {
        matches!(
            d.state,
            DiskState::New | DiskState::UnknownForeign | DiskState::Formatting
        ) && d.size_bytes == dev.size_bytes
            && match (&d.wwn, &dev.wwn) {
                (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
                _ => d.serial.is_some() && d.serial == dev.serial,
            }
    }))
}

/// Insert or refresh a candidate row for an unregistered disk.
pub fn upsert_candidate(
    c: &Connection,
    site_id: &str,
    dev: &BlockDevice,
    state: DiskState,
    foreign_reason: Option<&str>,
) -> rusqlite::Result<Disk> {
    let now = util::now_str();
    if let Some(d) = find_candidate(c, dev)? {
        c.execute(
            "UPDATE destinations SET state = ?2, foreign_reason = ?3, last_seen_at = ?4, model = ?5,
                              usb_vendor_id = ?6, usb_product_id = ?7, usb_driver = ?8
             WHERE id = ?1",
            params![
                d.id,
                state.as_str(),
                foreign_reason,
                now,
                dev.model,
                dev.usb_vendor_id,
                dev.usb_product_id,
                dev.usb_driver
            ],
        )?;
        return Ok(get(c, &d.id)?.unwrap_or(d));
    }
    let id = util::new_id();
    c.execute(
        "INSERT INTO destinations (id, serial, wwn, model, size_bytes, state, site_id, usb_vendor_id,
                            usb_product_id, usb_driver, foreign_reason, first_seen_at, last_seen_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?12)",
        params![
            id,
            dev.serial,
            dev.wwn,
            dev.model,
            i64::try_from(dev.size_bytes).unwrap_or(i64::MAX),
            state.as_str(),
            site_id,
            dev.usb_vendor_id,
            dev.usb_product_id,
            dev.usb_driver,
            foreign_reason,
            now
        ],
    )?;
    record(
        c,
        &id,
        "detected",
        serde_json::json!({ "state": state.as_str(), "devnode": dev.devnode }),
    )?;
    get(c, &id)?.ok_or(rusqlite::Error::QueryReturnedNoRows)
}

/// Apply a lifecycle event; illegal transitions are refused.
pub fn apply(c: &Connection, id: &str, event: DiskEvent) -> HubResult<DiskState> {
    let d = get(c, id)?.ok_or(HubError::NotFound)?;
    let to = transition(d.state, event).map_err(|e| HubError::Conflict(e.to_string()))?;
    if to != d.state {
        c.execute(
            "UPDATE destinations SET state = ?2 WHERE id = ?1",
            params![id, to.as_str()],
        )?;
        record(
            c,
            id,
            "state",
            serde_json::json!({ "from": d.state.as_str(), "to": to.as_str(), "event": format!("{event:?}") }),
        )?;
    }
    Ok(to)
}

/// After a restart: a destination left writing or verifying is idle again
/// (its jobs were failed by `fail_interrupted`). Returns how many.
pub fn end_interrupted(c: &Connection) -> HubResult<usize> {
    // Every class: online destinations go through the same states.
    let busy: Vec<String> = c
        .prepare("SELECT id FROM destinations WHERE state IN ('writing', 'verifying')")?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for id in &busy {
        apply(c, id, DiskEvent::Interrupted)?;
    }
    Ok(busy.len())
}

pub fn record(
    c: &Connection,
    id: &str,
    kind: &str,
    json: serde_json::Value,
) -> rusqlite::Result<()> {
    c.execute(
        "INSERT INTO disk_events (disk_id, at, kind, json) VALUES (?1, ?2, ?3, ?4)",
        params![id, util::now_str(), kind, json.to_string()],
    )?;
    Ok(())
}

#[derive(Debug, Clone, Serialize)]
pub struct DiskEventRow {
    pub at: String,
    pub kind: String,
    pub json: serde_json::Value,
}

pub fn history(c: &Connection, id: &str, limit: u32) -> rusqlite::Result<Vec<DiskEventRow>> {
    let mut stmt = c.prepare(
        "SELECT at, kind, json FROM disk_events WHERE disk_id = ?1 ORDER BY id DESC LIMIT ?2",
    )?;
    let rows = stmt.query_map(params![id, limit], |r| {
        let j: String = r.get(2)?;
        Ok(DiskEventRow {
            at: r.get(0)?,
            kind: r.get(1)?,
            json: serde_json::from_str(&j).unwrap_or(serde_json::Value::Null),
        })
    })?;
    rows.collect()
}

/// Allocate the next never-reused sequence number and name.
pub fn allocate_name(c: &Connection) -> rusqlite::Result<(i64, String)> {
    let next: i64 = db::get_setting(c, "disk_seq_next")?
        .and_then(|v| v.parse().ok())
        .unwrap_or(1);
    let max: i64 = c.query_row(
        "SELECT COALESCE(MAX(seq_number), 0) FROM destinations",
        [],
        |r| r.get(0),
    )?;
    let seq = next.max(max + 1);
    db::set_setting(c, "disk_seq_next", &(seq + 1).to_string())?;
    Ok((seq, format!("MBX-{seq:02}")))
}

#[derive(Debug)]
pub struct Registration<'a> {
    pub seq: i64,
    pub name: &'a str,
    pub filesystem: &'a str,
    pub fs_uuid: &'a str,
}

pub fn set_registration(c: &Connection, id: &str, r: &Registration<'_>) -> rusqlite::Result<()> {
    c.execute(
        "UPDATE destinations SET seq_number = ?2, name = ?3, filesystem = ?4, fs_uuid = ?5, fs_label = ?3,
                          foreign_reason = NULL WHERE id = ?1",
        params![id, r.seq, r.name, r.filesystem, r.fs_uuid],
    )?;
    Ok(())
}

/// Register a user's disk for one folder on it: its filesystem stays as it
/// is (type, UUID and label are the user's).
#[allow(clippy::too_many_arguments)]
pub fn set_folder_registration(
    c: &Connection,
    id: &str,
    seq: i64,
    name: &str,
    filesystem: &str,
    fs_uuid: &str,
    fs_label: Option<&str>,
    folder: &str,
) -> rusqlite::Result<()> {
    c.execute(
        "UPDATE destinations SET seq_number = ?2, name = ?3, filesystem = ?4, fs_uuid = ?5, folder = ?6,
                          fs_label = ?7, foreign_reason = NULL WHERE id = ?1",
        params![id, seq, name, filesystem, fs_uuid, folder, fs_label],
    )?;
    Ok(())
}

pub fn mark_registered(c: &Connection, id: &str) -> rusqlite::Result<()> {
    c.execute(
        "UPDATE destinations SET registered_at = ?2 WHERE id = ?1",
        params![id, util::now_str()],
    )?;
    Ok(())
}

pub fn touch_plugged(
    c: &Connection,
    id: &str,
    free: Option<u64>,
    total: Option<u64>,
) -> rusqlite::Result<()> {
    let now = util::now_str();
    c.execute(
        "UPDATE destinations SET last_seen_at = ?2, last_plugged_at = ?2,
                          free_bytes_last = COALESCE(?3, free_bytes_last),
                          total_bytes_last = COALESCE(?4, total_bytes_last) WHERE id = ?1",
        params![
            id,
            now,
            free.and_then(|v| i64::try_from(v).ok()),
            total.and_then(|v| i64::try_from(v).ok())
        ],
    )?;
    if let (Some(f), Some(t)) = (free, total) {
        space_sample(c, id, f, t)?;
    }
    Ok(())
}

/// History for the capacity forecast (Phase 8): at most one sample an
/// hour per destination, kept for a year.
pub fn space_sample(c: &Connection, id: &str, free: u64, total: u64) -> rusqlite::Result<()> {
    let now = util::now();
    c.execute(
        "INSERT INTO destination_space (destination_id, at, free_bytes, total_bytes)
         SELECT ?1, ?2, ?3, ?4 WHERE NOT EXISTS
           (SELECT 1 FROM destination_space WHERE destination_id = ?1 AND at > ?5)",
        params![
            id,
            util::rfc3339(now),
            i64::try_from(free).unwrap_or(i64::MAX),
            i64::try_from(total).unwrap_or(i64::MAX),
            util::rfc3339(now - time::Duration::hours(1))
        ],
    )?;
    c.execute(
        "DELETE FROM destination_space WHERE destination_id = ?1 AND at < ?2",
        params![id, util::rfc3339(now - time::Duration::days(366))],
    )?;
    Ok(())
}

pub fn set_health(
    c: &Connection,
    id: &str,
    health: &str,
    detail: Option<&str>,
    smart_device_type: Option<&str>,
) -> rusqlite::Result<()> {
    c.execute(
        "UPDATE destinations SET health = ?2, health_detail = ?3,
                          smart_device_type = COALESCE(?4, smart_device_type) WHERE id = ?1",
        params![id, health, detail, smart_device_type],
    )?;
    Ok(())
}

/// What an admin accepted of a disk's SMART counts (`None` clears it).
pub fn set_smart_accepted(
    c: &Connection,
    id: &str,
    accepted: Option<&mb_disk::smart::Accepted>,
) -> rusqlite::Result<()> {
    let json = accepted.map(|a| serde_json::to_string(a).unwrap_or_default());
    c.execute(
        "UPDATE destinations SET smart_accepted = ?2 WHERE id = ?1",
        params![id, json],
    )?;
    Ok(())
}

/// The disk's most recent SMART reading, if one was recorded.
pub fn latest_smart(
    c: &Connection,
    id: &str,
) -> rusqlite::Result<Option<mb_disk::smart::SmartReport>> {
    let j: Option<String> = c
        .query_row(
            "SELECT json FROM disk_events WHERE disk_id = ?1 AND kind = 'smart' ORDER BY id DESC LIMIT 1",
            [id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(j.and_then(|j| serde_json::from_str(&j).ok()))
}

pub fn set_hardware(c: &Connection, id: &str, dev: &BlockDevice) -> rusqlite::Result<()> {
    c.execute(
        "UPDATE destinations SET serial = ?2, wwn = ?3, model = ?4, usb_vendor_id = ?5,
                          usb_product_id = ?6, usb_driver = ?7 WHERE id = ?1",
        params![
            id,
            dev.serial,
            dev.wwn,
            dev.model,
            dev.usb_vendor_id,
            dev.usb_product_id,
            dev.usb_driver
        ],
    )?;
    Ok(())
}

pub fn set_retired(c: &Connection, id: &str) -> rusqlite::Result<()> {
    c.execute(
        "UPDATE destinations SET retired_at = ?2 WHERE id = ?1",
        params![id, util::now_str()],
    )?;
    Ok(())
}

// ---------------------------------------------------------------- rules

#[derive(Debug, Clone, Serialize)]
pub struct RuleRow {
    pub id: String,
    pub rule: AllowRule,
    pub created_at: String,
    pub created_by: String,
}

pub fn rules(c: &Connection) -> rusqlite::Result<Vec<RuleRow>> {
    let mut stmt =
        c.prepare("SELECT id, rule, created_at, created_by FROM allow_rules ORDER BY created_at")?;
    let rows = stmt.query_map([], |r| {
        let j: String = r.get(1)?;
        Ok((
            r.get::<_, String>(0)?,
            j,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
        ))
    })?;
    Ok(rows
        .filter_map(Result::ok)
        .filter_map(|(id, j, at, by)| {
            Some(RuleRow {
                id,
                rule: serde_json::from_str(&j).ok()?,
                created_at: at,
                created_by: by,
            })
        })
        .collect())
}

pub fn add_rule(c: &Connection, rule: &AllowRule, by: &str) -> HubResult<RuleRow> {
    let j = serde_json::to_string(rule).map_err(anyhow::Error::from)?;
    let id = util::new_id();
    let now = util::now_str();
    match c.execute(
        "INSERT INTO allow_rules (id, rule, created_at, created_by) VALUES (?1, ?2, ?3, ?4)",
        params![id, j, now, by],
    ) {
        Ok(_) => {}
        Err(rusqlite::Error::SqliteFailure(e, _))
            if e.code == rusqlite::ErrorCode::ConstraintViolation =>
        {
            return Err(HubError::Conflict("this rule already exists".into()));
        }
        Err(e) => return Err(e.into()),
    }
    Ok(RuleRow {
        id,
        rule: rule.clone(),
        created_at: now,
        created_by: by.into(),
    })
}

pub fn delete_rule(c: &Connection, id: &str) -> HubResult<AllowRule> {
    let j: Option<String> = c
        .query_row("SELECT rule FROM allow_rules WHERE id = ?1", [id], |r| {
            r.get(0)
        })
        .optional()?;
    let j = j.ok_or(HubError::NotFound)?;
    c.execute("DELETE FROM allow_rules WHERE id = ?1", [id])?;
    serde_json::from_str(&j).map_err(|e| HubError::Internal(e.into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Db;

    #[test]
    fn names_are_never_reused_and_history_is_append_only() {
        let db = Db::open_in_memory().unwrap();
        db.with_sync(|c| {
            assert_eq!(allocate_name(c)?, (1, "MBX-01".into()));
            assert_eq!(allocate_name(c)?, (2, "MBX-02".into()));
            let dev = mb_disk::fake::blank_usb_disk("sdx", "S1", 1000);
            let d = upsert_candidate(c, "site", &dev, DiskState::New, None)?;
            // Same hardware again → same row.
            assert_eq!(
                upsert_candidate(c, "site", &dev, DiskState::New, None)?.id,
                d.id
            );
            assert!(c.execute("DELETE FROM disk_events", []).is_err());
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn a_restart_ends_writes_on_every_kind_of_destination() {
        let db = Db::open_in_memory().unwrap();
        db.with_sync(|c| {
            let dev = mb_disk::fake::blank_usb_disk("sdx", "S1", 1000);
            let usb = upsert_candidate(c, "site", &dev, DiskState::Mounted, None)?;
            apply(c, &usb.id, DiskEvent::StartWrite)?;
            // An online destination stuck the same way (the hub stopped
            // during its check).
            let other = upsert_candidate(
                c,
                "site",
                &mb_disk::fake::blank_usb_disk("sdy", "S2", 1000),
                DiskState::Mounted,
                None,
            )?;
            c.execute(
                "UPDATE destinations SET class = 'online', state = 'verifying' WHERE id = ?1",
                [&other.id],
            )?;
            assert_eq!(end_interrupted(c)?, 2);
            for id in [&usb.id, &other.id] {
                assert_eq!(get(c, id)?.unwrap().state, DiskState::Mounted);
            }
            assert_eq!(end_interrupted(c)?, 0);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn illegal_transition_refused() {
        let db = Db::open_in_memory().unwrap();
        db.with_sync(|c| {
            let dev = mb_disk::fake::blank_usb_disk("sdx", "S1", 1000);
            let d = upsert_candidate(c, "site", &dev, DiskState::New, None)?;
            assert!(matches!(
                apply(c, &d.id, DiskEvent::StartWrite),
                Err(HubError::Conflict(_))
            ));
            assert_eq!(
                apply(c, &d.id, DiskEvent::ApproveFormat).unwrap(),
                DiskState::Formatting
            );
            Ok(())
        })
        .unwrap();
    }
}
