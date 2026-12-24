//! MongoDB: `mongodump --archive` per database (or the whole server with
//! `--oplog`), loaded back with `mongorestore --nsFrom/--nsTo` into a new
//! database; `mongosh` lists the server. Point in time saves the oplog
//! since the last run; a restore replays the original database's entries,
//! cut at the moment and renamed to the new one, so the original is never
//! touched (`mongorestore` would replay every database under its own name).

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use mb_proto::db::{Database, DbConn, DbInventory, DbItem, DbTarget, Engine, Method};
use zeroize::Zeroizing;

use crate::{Address, Cmd, Dump, Load, TempFile, address, bson, file_name, run, tool, wrap};

const TOOLS: &str = "mongodb-database-tools";
const SHELL: &str = "mongodb-mongosh";
const QUICK: Duration = Duration::from_secs(60);
/// The engine's own: kept unless a source asks for them.
const SYSTEM: [&str; 1] = ["admin"];
/// Never listed: the oplog and replication state, the cluster's metadata.
const HIDDEN: [&str; 2] = ["local", "config"];
/// The whole server's archive (a database name cannot hold a dot).
pub(crate) const SERVER_FILE: &str = "server.oplog.archive";

pub(crate) fn check(conn: &DbConn) -> Result<(), String> {
    if conn.container.is_some() {
        return Err("MongoDB in a container is not available yet".into());
    }
    if !conn.os_user.is_empty() {
        return Err(
            "MongoDB logs in over the network or its socket: leave the OS user empty".into(),
        );
    }
    if !conn.username.is_empty() && conn.password.is_empty() {
        return Err("a MongoDB login needs its password".into());
    }
    for (k, v) in &conn.options {
        match k.as_str() {
            "tls" if v == "true" || v == "false" => {}
            "auth_database" => check_name(v)?,
            _ => {
                return Err(format!(
                    "MongoDB has no option {k}={v} (tls=true, auth_database=admin)"
                ));
            }
        }
    }
    Ok(())
}

/// A database name as the server and the tools' patterns take it.
fn check_name(db: &str) -> Result<(), String> {
    if db.is_empty()
        || db.len() > 63
        || db.starts_with('-')
        || db
            .chars()
            .any(|c| c.is_control() || "/\\. \"$*<>:|?".contains(c))
    {
        return Err(format!(
            "{db}: a MongoDB database name has 1-63 characters, none of / \\ . space \" $ * < > : | ?"
        ));
    }
    Ok(())
}

/// Percent-encoding for a URI part.
fn enc(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

/// The server's URI, with the user name when `user` (never the password).
fn uri(conn: &DbConn, user: bool) -> Result<String, String> {
    let host = match address(&conn.address)? {
        Address::Default => "127.0.0.1:27017".to_string(),
        Address::Socket(p) => enc(&p.display().to_string()),
        Address::Tcp { host, port } => {
            let h = if host.contains(':') {
                format!("[{host}]")
            } else {
                host
            };
            format!("{h}:{}", port.unwrap_or(27017))
        }
    };
    let mut u = String::from("mongodb://");
    if user && !conn.username.is_empty() {
        u.push_str(&enc(&conn.username));
        u.push('@');
    }
    u.push_str(&host);
    u.push_str("/?directConnection=true&readPreference=primaryPreferred");
    if !conn.username.is_empty() {
        u.push_str("&authSource=");
        u.push_str(&enc(auth_db(conn)));
    }
    if conn.options.get("tls").is_some_and(|v| v == "true") {
        u.push_str("&tls=true");
    }
    Ok(u)
}

fn auth_db(conn: &DbConn) -> &str {
    conn.options
        .get("auth_database")
        .map_or("admin", String::as_str)
}

/// A database tool with the login; its password file is kept in `keep`
/// while the command runs.
fn tool_cmd(
    conn: &DbConn,
    prog: &str,
    extra: Vec<String>,
    keep: &mut Vec<TempFile>,
) -> Result<Cmd, String> {
    let mut argv = vec![
        tool(conn, &[prog], TOOLS)?,
        format!("--uri={}", uri(conn, true)?),
    ];
    if !conn.password.is_empty() {
        // The tools read a password only from their arguments, a prompt
        // or this file.
        let yaml = format!(
            "password: \"{}\"\n",
            conn.password.replace('\\', "\\\\").replace('"', "\\\"")
        );
        let f = TempFile::file(&Zeroizing::new(yaml))?;
        argv.push(format!("--config={}", f.path().display()));
        keep.push(f);
    }
    argv.extend(extra);
    Ok(wrap(conn, argv, Vec::new()))
}

/// `mongosh` running `script` after logging in (`c` is the connection,
/// `admin` its admin database), with `vars` in its environment. Its own
/// home folder (telemetry off, logs removed with it) is kept in `keep`.
fn shell(
    conn: &DbConn,
    script: &str,
    vars: &[(&str, &str)],
    keep: &mut Vec<TempFile>,
) -> Result<Cmd, String> {
    let home = TempFile::dir()?;
    let cfg = home.path().join(".mongodb/mongosh");
    std::fs::create_dir_all(&cfg).map_err(|e| format!("{}: {e}", cfg.display()))?;
    std::fs::write(cfg.join("config"), "{\"enableTelemetry\":false}")
        .map_err(|e| format!("mongosh settings: {e}"))?;
    let prelude = "const e = process.env; const c = new Mongo(e.MB_URI); \
         if (e.MB_USER) c.getDB(e.MB_AUTHDB).auth(e.MB_USER, e.MB_PASS); \
         const admin = c.getDB('admin'); \
         const ts = x => x ? [x.t ?? x.getHighBits(), x.i ?? x.getLowBits()] : null; ";
    let argv = vec![
        tool(conn, &["mongosh"], SHELL)?,
        "--nodb".into(),
        "--quiet".into(),
        "--norc".into(),
        "--eval".into(),
        format!("{prelude}{script}"),
    ];
    let mut env = vec![
        (
            "HOME".to_string(),
            Zeroizing::new(home.path().display().to_string()),
        ),
        ("MB_URI".into(), Zeroizing::new(uri(conn, false)?)),
        ("MB_USER".into(), Zeroizing::new(conn.username.clone())),
        ("MB_PASS".into(), Zeroizing::new(conn.password.clone())),
        (
            "MB_AUTHDB".into(),
            Zeroizing::new(auth_db(conn).to_string()),
        ),
    ];
    for (k, v) in vars {
        env.push(((*k).to_string(), Zeroizing::new((*v).to_string())));
    }
    keep.push(home);
    Ok(wrap(conn, argv, env))
}

const STATE: &str = "const h = admin.runCommand({hello: 1}); \
     const o = h.setName ? c.getDB('local').oplog.rs : null; \
     const end = d => o ? o.find({}, {ts: 1}).sort({$natural: d}).limit(1).toArray()[0] : null; \
     const f = end(1), l = end(-1); ";

/// The server's version, replica set and oplog ends.
#[derive(Debug, Default, PartialEq)]
struct State {
    version: String,
    set: Option<String>,
    mongos: bool,
    dbs: Vec<(String, Option<u64>)>,
    first: Option<(u32, u32)>,
    last: Option<(u32, u32)>,
}

fn parse_state(out: &str) -> Result<State, String> {
    let line = out
        .lines()
        .rev()
        .find(|l| l.starts_with('{'))
        .ok_or("mongosh gave no answer")?;
    let v: serde_json::Value =
        serde_json::from_str(line).map_err(|e| format!("mongosh's answer: {e}"))?;
    let ts = |k: &str| {
        let a = v.get(k)?.as_array()?;
        Some((
            u32::try_from(a.first()?.as_u64()?).ok()?,
            u32::try_from(a.get(1)?.as_u64()?).ok()?,
        ))
    };
    Ok(State {
        version: v["v"].as_str().unwrap_or("").to_string(),
        set: v["set"].as_str().map(String::from),
        mongos: v["mongos"].as_bool().unwrap_or(false),
        dbs: v["dbs"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|d| Some((d.get(0)?.as_str()?.to_string(), d.get(1)?.as_u64())))
                    .collect()
            })
            .unwrap_or_default(),
        first: ts("first"),
        last: ts("last"),
    })
}

async fn state(conn: &DbConn) -> Result<State, String> {
    let mut keep = Vec::new();
    let cmd = shell(
        conn,
        &format!(
            "{STATE} print(JSON.stringify({{v: admin.version(), set: h.setName || null, \
             mongos: h.msg === 'isdbgrid', \
             dbs: admin.adminCommand({{listDatabases: 1}}).databases.map(d => [d.name, Number(d.sizeOnDisk)]), \
             first: f ? ts(f.ts) : null, last: l ? ts(l.ts) : null}}))"
        ),
        &[],
        &mut keep,
    )?;
    parse_state(&run(Engine::Mongodb, &cmd, QUICK).await?)
}

pub(crate) async fn inventory(conn: &DbConn) -> Result<DbInventory, String> {
    let tools = run(
        Engine::Mongodb,
        &wrap(
            conn,
            vec![tool(conn, &["mongodump"], TOOLS)?, "--version".into()],
            Vec::new(),
        ),
        QUICK,
    )
    .await?;
    let s = state(conn).await?;
    let mut inv = to_inventory(&s)?;
    inv.tools_version = tools.lines().next().unwrap_or("").trim().to_string();
    Ok(inv)
}

fn to_inventory(s: &State) -> Result<DbInventory, String> {
    if s.mongos {
        return Err(
            "this is a mongos router: back up the config servers and each shard instead \
             (not available yet)"
                .into(),
        );
    }
    let mut inv = DbInventory {
        server_version: format!("MongoDB {}", s.version),
        methods: vec![Method::Logical],
        ..DbInventory::default()
    };
    for (name, bytes) in &s.dbs {
        if HIDDEN.contains(&name.as_str()) {
            continue;
        }
        inv.databases.push(Database {
            name: name.clone(),
            bytes: *bytes,
            system: SYSTEM.contains(&name.as_str()),
        });
    }
    match (&s.set, s.first, s.last) {
        (Some(set), Some(f), Some(l)) => {
            inv.logs = true;
            inv.methods.push(Method::Physical);
            let mins = l.0.saturating_sub(f.0) / 60;
            let span = if mins < 120 {
                format!("{mins} min")
            } else {
                format!("{} h", mins / 60)
            };
            inv.notes.push(format!(
                "replica set {set}: the oplog now reaches back {span} (it grows up to its size \
                 limit); a point-in-time source must run more often than that"
            ));
        }
        _ => inv.notes.push(
            "point in time and whole-server backups need a replica set (its oplog): a single \
             server can run as a one-member replica set"
                .into(),
        ),
    }
    inv.notes.push(
        "a database is dumped collection by collection; point in time makes the restore \
         consistent (it replays the oplog from the dump's start)"
            .into(),
    );
    Ok(inv)
}

pub(crate) fn dump(conn: &DbConn, item: &DbItem, method: Method) -> Result<Dump, String> {
    let mut keep = Vec::new();
    let (filename, extra) = match (item, method) {
        (DbItem::Database { name }, Method::Logical) => {
            check_name(name)?;
            (
                file_name(name, "archive"),
                vec!["--archive".into(), format!("--db={name}")],
            )
        }
        (DbItem::Server, Method::Physical) => (
            SERVER_FILE.to_string(),
            vec!["--archive".into(), "--oplog".into()],
        ),
        _ => return Err("MongoDB backs up a database or the whole server".into()),
    };
    let cmd = tool_cmd(conn, "mongodump", extra, &mut keep)?;
    Ok(Dump {
        filename,
        cmd,
        keep,
    })
}

pub(crate) fn item_of(filename: &str) -> DbItem {
    if filename == SERVER_FILE {
        return DbItem::Server;
    }
    DbItem::Database {
        name: filename
            .strip_suffix(".archive")
            .unwrap_or(filename)
            .to_string(),
    }
}

const NO_DB: &str = "if (admin.adminCommand({listDatabases: 1, nameOnly: true, \
     filter: {name: e.MB_DB}}).databases.length) throw new Error('database ' + e.MB_DB + ' exists')";
/// The restore role may not drop a database, but may drop its collections
/// (which removes it).
const DROP_DB: &str = "const d = c.getDB(e.MB_DB); \
     try { d.dropDatabase(); } catch (x) { d.getCollectionNames().forEach(n => d.getCollection(n).drop()); }";

pub(crate) fn load(
    conn: &DbConn,
    item: &DbItem,
    target: &DbTarget,
    _stamp: &str,
) -> Result<Load, String> {
    let DbItem::Database { name: orig } = item else {
        return Err(
            "a whole-server archive is restored to a folder (then mongorestore --archive \
             --oplogReplay onto a spare server)"
                .into(),
        );
    };
    let DbTarget::Database {
        name,
        replace,
        tables,
        ..
    } = target
    else {
        return Err("a MongoDB dump is restored into a database or a folder".into());
    };
    if orig == "admin" {
        return Err("users and roles (admin) are restored to a folder".into());
    }
    check_name(orig)?;
    check_name(name)?;
    if *replace {
        return Err(
            "MongoDB cannot rename a database: restore under a new name, then switch the \
             application over"
                .into(),
        );
    }
    let mut keep = Vec::new();
    let mut extra: Vec<String> = vec!["--archive".into(), "--stopOnError".into()];
    if tables.is_empty() {
        extra.push(format!("--nsInclude={orig}.*"));
    }
    for t in tables {
        if t.is_empty() || t.contains(['*', '$', '\0']) {
            return Err(format!("{t}: a collection name without * or $"));
        }
        extra.push(format!("--nsInclude={orig}.{t}"));
    }
    extra.extend([format!("--nsFrom={orig}.*"), format!("--nsTo={name}.*")]);
    let load = tool_cmd(conn, "mongorestore", extra, &mut keep)?;
    let vars = [("MB_DB", name.as_str())];
    Ok(Load {
        before: vec![shell(conn, NO_DB, &vars, &mut keep)?],
        load,
        undo: vec![shell(conn, DROP_DB, &vars, &mut keep)?],
        message: if tables.is_empty() {
            format!("restored as database {name}")
        } else {
            format!("collections {} restored into {name}", tables.join(", "))
        },
        keep,
        ..Load::default()
    })
}

/// One run's saved oplog: entries after `after` up to `last`. `fresh`:
/// the first run (or the state was lost), so nothing before it can follow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Slice {
    pub after: (u32, u32),
    pub last: (u32, u32),
    pub fresh: bool,
}

impl Slice {
    fn to_json(self) -> String {
        serde_json::json!({
            "after": [self.after.0, self.after.1],
            "last": [self.last.0, self.last.1],
            "fresh": self.fresh,
        })
        .to_string()
    }

    fn from_json(s: &str) -> Option<Slice> {
        let v: serde_json::Value = serde_json::from_str(s).ok()?;
        let ts = |k: &str| {
            let a = v.get(k)?.as_array()?;
            Some((
                u32::try_from(a.first()?.as_u64()?).ok()?,
                u32::try_from(a.get(1)?.as_u64()?).ok()?,
            ))
        };
        Some(Slice {
            after: ts("after")?,
            last: ts("last")?,
            fresh: v.get("fresh")?.as_bool()?,
        })
    }
}

/// The oplog since the last run into `dir` (`oplog-<last>.bson` and its
/// `.json`); where the last run ended is kept next to `dir`.
pub(crate) async fn logs(conn: &DbConn, dir: &Path) -> Result<usize, String> {
    let state_file = dir.with_extension("oplog-state");
    let saved = std::fs::read_to_string(&state_file)
        .ok()
        .and_then(|s| Slice::from_json(&s));
    let s = state(conn).await?;
    let (Some(_), Some(first), Some(last)) = (&s.set, s.first, s.last) else {
        return Err("point in time needs a replica set (its oplog)".into());
    };
    let slice = match saved {
        None => Slice {
            after: last,
            last,
            fresh: true,
        },
        Some(p) => Slice {
            after: p.last,
            last: last.max(p.last),
            fresh: false,
        },
    };
    let name = format!("oplog-{:010}-{:010}", slice.last.0, slice.last.1);
    let rolled = !slice.fresh && first > slice.after;
    let mut n = 0;
    if slice.last > slice.after {
        let tmp = dir.join("dump");
        let q = format!(
            "{{\"ts\": {{\"$gt\": {{\"$timestamp\": {{\"t\": {}, \"i\": {}}}}}, \
             \"$lte\": {{\"$timestamp\": {{\"t\": {}, \"i\": {}}}}}}}}}",
            slice.after.0, slice.after.1, slice.last.0, slice.last.1
        );
        let mut keep = Vec::new();
        let cmd = tool_cmd(
            conn,
            "mongodump",
            vec![
                "--db=local".into(),
                "--collection=oplog.rs".into(),
                format!("--query={q}"),
                format!("--out={}", tmp.display()),
            ],
            &mut keep,
        )?;
        run(Engine::Mongodb, &cmd, Duration::from_secs(3600)).await?;
        let got = tmp.join("local/oplog.rs.bson");
        std::fs::rename(&got, dir.join(format!("{name}.bson")))
            .map_err(|e| format!("{}: {e}", got.display()))?;
        let _ = std::fs::remove_dir_all(&tmp);
        n = 1;
    }
    std::fs::write(dir.join(format!("{name}.json")), slice.to_json())
        .map_err(|e| format!("{name}.json: {e}"))?;
    std::fs::write(&state_file, slice.to_json())
        .map_err(|e| format!("{}: {e}", state_file.display()))?;
    if rolled {
        return Err(
            "the oplog no longer holds the changes since the last run (it rolled over): \
             enlarge it or run the source more often; restores reach only up to the last run \
             until the next full backup"
                .into(),
        );
    }
    Ok(n)
}

/// The saved slices to replay after a full backup, in order, checked for
/// gaps.
pub(crate) fn chain(mut slices: Vec<(Slice, PathBuf)>) -> Result<Vec<PathBuf>, String> {
    slices.sort_by_key(|(s, _)| (s.after, s.last));
    let mut out = Vec::new();
    let mut at: Option<(u32, u32)> = None;
    for (s, p) in slices {
        if s.fresh {
            return Err(
                "the saved oplog starts over after the full backup (its state was lost): \
                 restore from a newer full backup"
                    .into(),
            );
        }
        if let Some(a) = at
            && s.after != a
        {
            return Err(
                "a saved oplog run is missing (or the oplog rolled over): restore to an \
                 earlier moment or from a newer full backup"
                    .into(),
            );
        }
        at = Some(s.last);
        out.push(p);
    }
    Ok(out)
}

/// One oplog entry for the new database: only `orig`'s, renamed to `new`,
/// without collection UUIDs (they would point at the original). `None`
/// when it does not concern `orig`.
pub(crate) fn rewrite(doc: &[u8], orig: &str, new: &str) -> Result<Option<Vec<u8>>, String> {
    let mut e = bson::parse(doc)?;
    let op = bson::get(&e, "op")
        .and_then(bson::as_str)
        .unwrap_or("")
        .to_string();
    let ns = bson::get(&e, "ns")
        .and_then(bson::as_str)
        .unwrap_or("")
        .to_string();
    let prefix = format!("{orig}.");
    let rename = |s: &str| s.strip_prefix(&prefix).map(|rest| format!("{new}.{rest}"));
    e.retain(|x| x.name != "ui");
    if op == "n" {
        return Ok(None);
    }
    if let Some(to) = rename(&ns) {
        set_str(&mut e, "ns", &to);
        return Ok(Some(bson::write(&e)));
    }
    if op != "c" || ns != "admin.$cmd" {
        return Ok(None);
    }
    let Some(o) = e
        .iter_mut()
        .find(|x| x.name == "o" && x.kind == bson::DOCUMENT)
    else {
        return Ok(None);
    };
    let mut oe = bson::parse(&o.raw)?;
    if let Some(ops) = oe
        .iter_mut()
        .find(|x| x.name == "applyOps" && x.kind == bson::ARRAY)
    {
        // A transaction: keep its operations on `orig`.
        let mut kept = Vec::new();
        for op in bson::parse(&ops.raw)? {
            if op.kind != bson::DOCUMENT {
                continue;
            }
            if let Some(d) = rewrite(&op.raw, orig, new)? {
                kept.push(bson::Elem {
                    kind: bson::DOCUMENT,
                    name: kept.len().to_string(),
                    raw: d,
                });
            }
        }
        if kept.is_empty() {
            return Ok(None);
        }
        ops.raw = bson::write(&kept);
    } else if let (Some(from), Some(to)) = (
        bson::get(&oe, "renameCollection")
            .and_then(bson::as_str)
            .and_then(rename),
        bson::get(&oe, "to").and_then(bson::as_str).and_then(rename),
    ) {
        set_str(&mut oe, "renameCollection", &from);
        set_str(&mut oe, "to", &to);
    } else {
        return Ok(None);
    }
    o.raw = bson::write(&oe);
    Ok(Some(bson::write(&e)))
}

fn set_str(e: &mut [bson::Elem], name: &str, value: &str) {
    if let Some(x) = e.iter_mut().find(|x| x.name == name) {
        *x = bson::string(name, value);
    }
}

/// The entries of `files` (in order) for `new`, before `until` (seconds
/// since 1970), into `out`; how many.
pub(crate) fn cut(
    files: &[PathBuf],
    orig: &str,
    new: &str,
    until: u32,
    out: &Path,
) -> Result<usize, String> {
    use std::io::Write;
    let mut w = std::io::BufWriter::new(
        std::fs::File::create(out).map_err(|e| format!("{}: {e}", out.display()))?,
    );
    let mut n = 0;
    let mut seen: Option<(u32, u32)> = None;
    for f in files {
        let b = std::fs::read(f).map_err(|e| format!("{}: {e}", f.display()))?;
        for d in bson::documents(&b)? {
            let e = bson::parse(d)?;
            let Some(ts) = bson::get(&e, "ts").and_then(bson::as_ts) else {
                continue;
            };
            if ts.0 >= until {
                break;
            }
            // Slices follow each other; never apply an entry twice.
            if seen.is_some_and(|s| ts <= s) {
                continue;
            }
            seen = Some(ts);
            if let Some(x) = rewrite(d, orig, new)? {
                w.write_all(&x).map_err(|e| e.to_string())?;
                n += 1;
            }
        }
    }
    w.flush().map_err(|e| e.to_string())?;
    Ok(n)
}

/// The saved slices in `dir` with their metadata.
pub(crate) fn slices(dir: &Path) -> Result<Vec<(Slice, PathBuf)>, String> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))? {
        let p = e.map_err(|e| e.to_string())?.path();
        if p.extension().is_none_or(|x| x != "json") {
            continue;
        }
        let s = std::fs::read_to_string(&p)
            .ok()
            .and_then(|s| Slice::from_json(&s))
            .ok_or_else(|| format!("{}: not a saved oplog run", p.display()))?;
        out.push((s, p.with_extension("bson")));
    }
    Ok(out)
}

/// `mongorestore` replaying the `oplog.bson` in `dir`.
pub(crate) fn replay(conn: &DbConn, dir: &Path, keep: &mut Vec<TempFile>) -> Result<Cmd, String> {
    tool_cmd(
        conn,
        "mongorestore",
        vec![
            "--oplogReplay".into(),
            "--stopOnError".into(),
            format!("--dir={}", dir.display()),
        ],
        keep,
    )
}

/// Seconds since 1970 of an RFC 3339 UTC time.
pub(crate) fn epoch(until: &str) -> Result<u32, String> {
    let t = crate::check_utc(until)?;
    let n = |r: std::ops::Range<usize>| t[r].parse::<i64>().unwrap_or(0);
    let (y, m, d) = (n(0..4), n(5..7), n(8..10));
    // Days from civil (Howard Hinnant's algorithm).
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let secs = days * 86_400 + n(11..13) * 3600 + n(14..16) * 60 + n(17..19);
    u32::try_from(secs).map_err(|_| format!("{until}: out of range"))
}

pub(crate) fn cause(low: &str) -> Option<&'static str> {
    Some(
        if low.contains("applyops")
            && (low.contains("not authorized") || low.contains("unauthorized"))
        {
            "replaying the oplog runs applyOps, which MongoDB allows only to a role with anyAction \
         on anyResource (e.g. root): use such a login for point-in-time restores"
        } else if low.contains("authentication failed") {
            "the server refused the login (user or password)"
        } else if low.contains("not authorized") || low.contains("unauthorized") {
            "the login lacks a role (backups: backup; restores: restore)"
        } else if low.contains("exists") && low.contains("database ") {
            "it already exists"
        } else if low.contains("server selection error")
            || low.contains("connection refused")
            || low.contains("no reachable servers")
            || low.contains("econnrefused")
        {
            "the server could not be reached"
        } else {
            return None;
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bson::{Elem, tests::entry};

    fn conn() -> DbConn {
        DbConn {
            username: "mb ack".into(),
            password: "p\"w".into(),
            ..DbConn::new(Engine::Mongodb)
        }
    }

    #[test]
    fn the_password_stays_in_a_file() {
        let mut keep = Vec::new();
        let c = conn();
        let Ok(cmd) = tool_cmd(&c, "mongodump", vec![], &mut keep) else {
            // mongodump is not installed here: the URI is still checked.
            assert_eq!(
                uri(&c, true).unwrap(),
                "mongodb://mb%20ack@127.0.0.1:27017/?directConnection=true&readPreference=primaryPreferred&authSource=admin"
            );
            return;
        };
        assert!(!cmd.argv.iter().any(|a| a.contains("p\"w")));
        let f = keep[0].path().to_path_buf();
        assert_eq!(
            std::fs::read_to_string(&f).unwrap(),
            "password: \"p\\\"w\"\n"
        );
        drop(keep);
        assert!(!f.exists(), "removed with the command");
    }

    #[test]
    fn uris_and_names() {
        let sock = DbConn {
            address: "/tmp/mongodb-27017.sock".into(),
            username: String::new(),
            options: [("tls".into(), "true".into())].into(),
            ..conn()
        };
        assert_eq!(
            uri(&sock, true).unwrap(),
            "mongodb://%2Ftmp%2Fmongodb-27017.sock/?directConnection=true&readPreference=primaryPreferred&tls=true"
        );
        assert!(check_name("shop").is_ok());
        for bad in ["a.b", "a b", "a$", "", "-x"] {
            assert!(check_name(bad).is_err(), "{bad}");
        }
        assert_eq!(
            item_of("shop.archive"),
            DbItem::Database {
                name: "shop".into()
            }
        );
        assert_eq!(item_of(SERVER_FILE), DbItem::Server);
        assert!(
            check(&DbConn {
                password: String::new(),
                ..conn()
            })
            .is_err()
        );
    }

    #[test]
    fn inventory_answer() {
        let s = parse_state(
            "noise\n{\"v\":\"7.0.45\",\"set\":\"rs0\",\"mongos\":false,\"dbs\":[[\"admin\",176128],\
             [\"config\",1],[\"local\",2],[\"shop\",6680576]],\"first\":[1793430000,1],\"last\":[1793440819,1]}",
        )
        .unwrap();
        let inv = to_inventory(&s).unwrap();
        assert_eq!(inv.server_version, "MongoDB 7.0.45");
        assert_eq!(inv.databases.len(), 2);
        assert!(inv.databases[0].system);
        assert!(inv.logs && inv.methods.contains(&Method::Physical));
        assert!(inv.notes[0].contains("back 3 h"), "{}", inv.notes[0]);
        let alone = to_inventory(&State {
            version: "7.0".into(),
            ..State::default()
        })
        .unwrap();
        assert!(!alone.logs && alone.methods == [Method::Logical]);
    }

    #[test]
    fn oplog_entries_are_cut_and_renamed() {
        let x = || Elem {
            kind: 0x10,
            name: "x".into(),
            raw: 1i32.to_le_bytes().to_vec(),
        };
        let mine = entry(10, 1, "i", "shop.orders", vec![x()]);
        let d = crate::bson::parse(&rewrite(&mine, "shop", "shop_pitr").unwrap().unwrap()).unwrap();
        assert_eq!(
            crate::bson::get(&d, "ns").and_then(crate::bson::as_str),
            Some("shop_pitr.orders")
        );
        assert!(crate::bson::get(&d, "ui").is_none(), "no collection UUID");
        for other in [
            entry(10, 2, "i", "shopx.orders", vec![x()]),
            entry(10, 3, "n", "shop.orders", vec![]),
            entry(10, 4, "i", "crm.people", vec![x()]),
        ] {
            assert_eq!(rewrite(&other, "shop", "shop_pitr").unwrap(), None);
        }
        // A transaction over two databases keeps shop's part.
        let ops = crate::bson::write(&[
            Elem {
                kind: crate::bson::DOCUMENT,
                name: "0".into(),
                raw: entry(0, 0, "i", "crm.people", vec![x()]),
            },
            Elem {
                kind: crate::bson::DOCUMENT,
                name: "1".into(),
                raw: entry(0, 0, "u", "shop.orders", vec![x()]),
            },
        ]);
        let txn = entry(
            11,
            1,
            "c",
            "admin.$cmd",
            vec![Elem {
                kind: crate::bson::ARRAY,
                name: "applyOps".into(),
                raw: ops,
            }],
        );
        let t = crate::bson::parse(&rewrite(&txn, "shop", "new").unwrap().unwrap()).unwrap();
        let o = crate::bson::parse(&crate::bson::get(&t, "o").unwrap().raw).unwrap();
        let kept = crate::bson::parse(&o[0].raw).unwrap();
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].name, "0");
        let inner = crate::bson::parse(&kept[0].raw).unwrap();
        assert_eq!(
            crate::bson::get(&inner, "ns").and_then(crate::bson::as_str),
            Some("new.orders")
        );
        // A rename inside shop is renamed; one out of it is left out.
        let rn = |to: &str| {
            entry(
                12,
                1,
                "c",
                "admin.$cmd",
                vec![
                    crate::bson::string("renameCollection", "shop.a"),
                    crate::bson::string("to", to),
                ],
            )
        };
        assert!(rewrite(&rn("shop.b"), "shop", "new").unwrap().is_some());
        assert!(rewrite(&rn("crm.b"), "shop", "new").unwrap().is_none());
    }

    #[test]
    fn slices_chain_and_cut() {
        let s = |a: u32, l: u32, fresh| Slice {
            after: (a, 0),
            last: (l, 0),
            fresh,
        };
        let p = |n: &str| PathBuf::from(n);
        assert_eq!(
            chain(vec![(s(20, 30, false), p("b")), (s(10, 20, false), p("a"))]).unwrap(),
            [p("a"), p("b")]
        );
        assert!(chain(vec![(s(10, 20, false), p("a")), (s(25, 30, false), p("b"))]).is_err());
        assert!(chain(vec![(s(10, 10, true), p("a"))]).is_err());
        assert_eq!(
            Slice::from_json(&s(1, 2, false).to_json()),
            Some(s(1, 2, false))
        );

        let dir = std::env::temp_dir().join(format!("mb-cut-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let x = || Elem {
            kind: 0x10,
            name: "x".into(),
            raw: 1i32.to_le_bytes().to_vec(),
        };
        let a = [
            entry(100, 1, "i", "shop.o", vec![x()]),
            entry(101, 1, "i", "crm.o", vec![x()]),
        ]
        .concat();
        let b = [
            entry(101, 1, "i", "crm.o", vec![x()]),
            entry(102, 1, "i", "shop.o", vec![x()]),
            entry(105, 1, "i", "shop.o", vec![x()]),
        ]
        .concat();
        std::fs::write(dir.join("a.bson"), a).unwrap();
        std::fs::write(dir.join("b.bson"), b).unwrap();
        let out = dir.join("oplog.bson");
        let files = [dir.join("a.bson"), dir.join("b.bson")];
        assert_eq!(cut(&files, "shop", "new", 105, &out).unwrap(), 2);
        assert_eq!(cut(&files, "shop", "new", 106, &out).unwrap(), 3);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(epoch("2026-10-31T10:00:24Z").unwrap(), 1_793_440_824);
        assert_eq!(epoch("1970-01-01T00:00:00Z").unwrap(), 0);
    }
}
