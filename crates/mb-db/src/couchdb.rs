//! CouchDB: each database as its `_all_docs` with the documents and their
//! attachments (`curl`, one read of the database's snapshot), restored
//! into a new database through `_bulk_docs` with `new_edits: false`, so
//! the revisions are kept. The login is in a private `curl` config file.

use std::time::Duration;

use mb_proto::db::{Database, DbConn, DbInventory, DbItem, DbRestore, DbTarget, Engine, Method};
use tokio::io::{AsyncBufReadExt, BufReader};
use zeroize::Zeroizing;

use crate::{
    Address, Cmd, Dump, TempFile, address, file_name, restore::RestoreCtx, run, run_sql, tool, wrap,
};

const QUICK: Duration = Duration::from_secs(60);
/// Documents per `_bulk_docs` request, and its size limit.
const BATCH: usize = 500;
const BATCH_BYTES: usize = 8 << 20;

pub(crate) fn check(conn: &DbConn) -> Result<(), String> {
    if conn.container.is_some() {
        return Err("reach CouchDB in a container through its published port".into());
    }
    if !conn.os_user.is_empty() {
        return Err("CouchDB is reached over HTTP: leave the OS user empty".into());
    }
    if let Address::Socket(_) = address(&conn.address)? {
        return Err("CouchDB is reached by host and port".into());
    }
    if !conn.username.is_empty() && conn.password.is_empty() {
        return Err("a CouchDB user needs its password".into());
    }
    for (k, v) in &conn.options {
        match k.as_str() {
            "tls" if v == "true" || v == "false" => {}
            "databases" => {
                for d in v.lines().map(str::trim).filter(|d| !d.is_empty()) {
                    check_name(d)?;
                }
            }
            _ => return Err(format!("CouchDB has no option {k} (tls=true, databases)")),
        }
    }
    Ok(())
}

/// CouchDB's rule for database names.
fn check_name(db: &str) -> Result<(), String> {
    let ok = db.len() <= 238
        && (db.starts_with(|c: char| c.is_ascii_lowercase()) || db.starts_with('_'))
        && db
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "_$()+-/".contains(c));
    if !ok {
        return Err(format!(
            "{db}: a CouchDB database name starts with a lowercase letter and has only a-z, \
             0-9 and _ $ ( ) + - /"
        ));
    }
    Ok(())
}

fn enc(db: &str) -> String {
    db.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b == b'_' || b == b'-' {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

fn base(conn: &DbConn) -> Result<String, String> {
    let scheme = if conn.options.get("tls").is_some_and(|v| v == "true") {
        "https"
    } else {
        "http"
    };
    Ok(match address(&conn.address)? {
        Address::Default => format!("{scheme}://127.0.0.1:5984"),
        Address::Tcp { host, port } => {
            let h = if host.contains(':') {
                format!("[{host}]")
            } else {
                host
            };
            format!("{scheme}://{h}:{}", port.unwrap_or(5984))
        }
        Address::Socket(_) => return Err("CouchDB is reached by host and port".into()),
    })
}

/// `curl` for `path` on the server; the login file is kept in `keep`.
fn curl(
    conn: &DbConn,
    method: &str,
    path: &str,
    body: bool,
    keep: &mut Vec<TempFile>,
) -> Result<Cmd, String> {
    let mut argv = vec![
        tool(conn, &["curl"], "curl")?,
        "-sS".into(),
        "--fail-with-body".into(),
        "-X".into(),
        method.into(),
    ];
    if !conn.username.is_empty() {
        let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
        let f = TempFile::file(&Zeroizing::new(format!(
            "user = \"{}:{}\"\n",
            esc(&conn.username),
            esc(&conn.password)
        )))?;
        argv.extend(["-K".into(), f.path().display().to_string()]);
        keep.push(f);
    }
    if body {
        argv.extend([
            "-H".into(),
            "Content-Type: application/json".into(),
            "--data-binary".into(),
            "@-".into(),
        ]);
    }
    argv.push(format!("{}{path}", base(conn)?));
    Ok(wrap(conn, argv, Vec::new()))
}

async fn get(conn: &DbConn, path: &str) -> Result<serde_json::Value, String> {
    let mut keep = Vec::new();
    let out = run(
        Engine::Couchdb,
        &curl(conn, "GET", path, false, &mut keep)?,
        QUICK,
    )
    .await?;
    serde_json::from_str(&out).map_err(|e| format!("CouchDB's answer: {e}"))
}

pub(crate) async fn inventory(conn: &DbConn) -> Result<DbInventory, String> {
    let root = get(conn, "/").await?;
    let mut inv = DbInventory {
        server_version: format!("CouchDB {}", root["version"].as_str().unwrap_or("")),
        methods: vec![Method::Logical],
        ..DbInventory::default()
    };
    let mut names: Vec<String> = conn
        .options
        .get("databases")
        .map(|d| {
            d.lines()
                .map(str::trim)
                .filter(|d| !d.is_empty())
                .map(String::from)
                .collect()
        })
        .unwrap_or_default();
    match get(conn, "/_all_dbs").await {
        Ok(v) => names.extend(
            v.as_array()
                .into_iter()
                .flatten()
                .filter_map(|n| n.as_str().map(String::from)),
        ),
        Err(_) if !names.is_empty() => inv.notes.push(
            "the login is not a server admin: only the databases named in the connection are \
             listed, and restores need an admin"
                .into(),
        ),
        Err(e) => {
            return Err(format!(
                "{e}: listing the databases needs a server admin; or name them in the connection"
            ));
        }
    }
    names.sort();
    names.dedup();
    for n in names.into_iter().take(1000) {
        match get(conn, &format!("/{}", enc(&n))).await {
            Ok(d) => inv.databases.push(Database {
                bytes: d["sizes"]["file"].as_u64(),
                system: n.starts_with('_'),
                name: n,
            }),
            Err(e) => inv.notes.push(format!("{n}: {e}")),
        }
    }
    inv.notes.push(
        "a backup keeps each document's winning revision with its attachments; conflicting \
         revisions and the database's _security are not kept"
            .into(),
    );
    inv.tools_version = tool(conn, &["curl"], "curl")?;
    Ok(inv)
}

pub(crate) fn dump(conn: &DbConn, item: &DbItem, method: Method) -> Result<Dump, String> {
    let DbItem::Database { name } = item else {
        return Err("CouchDB backups are per database".into());
    };
    if method != Method::Logical {
        return Err("CouchDB backups are per database".into());
    }
    check_name(name)?;
    let mut keep = Vec::new();
    let cmd = curl(
        conn,
        "GET",
        &format!(
            "/{}/_all_docs?include_docs=true&attachments=true",
            enc(name)
        ),
        false,
        &mut keep,
    )?;
    Ok(Dump {
        filename: file_name(name, "json"),
        cmd,
        keep,
    })
}

pub(crate) fn item_of(filename: &str) -> DbItem {
    DbItem::Database {
        name: filename
            .strip_suffix(".json")
            .unwrap_or(filename)
            .to_string(),
    }
}

/// The document of one `_all_docs` row line (`{"id":…,"doc":{…}},`).
pub(crate) fn row_doc(line: &str) -> Result<Option<serde_json::Value>, String> {
    let l = line.trim().trim_end_matches(',');
    if !l.starts_with("{\"id\"") {
        return Ok(None);
    }
    let mut v: serde_json::Value =
        serde_json::from_str(l).map_err(|e| format!("a damaged row in the backup: {e}"))?;
    Ok(v.get_mut("doc").map(serde_json::Value::take))
}

async fn bulk(conn: &DbConn, db: &str, docs: &[serde_json::Value]) -> Result<(), String> {
    let body = serde_json::json!({ "docs": docs, "new_edits": false }).to_string();
    let mut keep = Vec::new();
    let cmd = curl(
        conn,
        "POST",
        &format!("/{}/_bulk_docs", enc(db)),
        true,
        &mut keep,
    )?;
    let out = run_sql(Engine::Couchdb, &cmd, &body, Duration::from_secs(600)).await?;
    let v: serde_json::Value = serde_json::from_str(&out).unwrap_or_default();
    if let Some(bad) = v
        .as_array()
        .into_iter()
        .flatten()
        .find(|r| r.get("error").is_some())
    {
        return Err(format!(
            "{}: {} {}",
            bad["id"].as_str().unwrap_or("?"),
            bad["error"].as_str().unwrap_or(""),
            bad["reason"].as_str().unwrap_or("")
        ));
    }
    Ok(())
}

/// Restore a database's backup into a new database.
pub(crate) async fn restore(
    ctx: &RestoreCtx<'_>,
    conn: &DbConn,
    r: &DbRestore,
) -> Result<String, String> {
    let DbTarget::Database {
        name,
        replace,
        tables,
        ..
    } = &r.target
    else {
        return Err("a CouchDB backup is restored into a new database or a folder".into());
    };
    if *replace {
        return Err(
            "CouchDB cannot rename a database: restore under a new name, then switch the \
             application over"
                .into(),
        );
    }
    if !tables.is_empty() {
        return Err("CouchDB backups are restored whole".into());
    }
    check_name(name)?;
    let mut keep = Vec::new();
    // Refused when it exists (412), so nothing is overwritten.
    run(
        Engine::Couchdb,
        &curl(conn, "PUT", &format!("/{}", enc(name)), false, &mut keep)?,
        QUICK,
    )
    .await?;
    let out = fill(ctx, conn, &r.file, name).await;
    if out.is_err() {
        let _ = run(
            Engine::Couchdb,
            &curl(conn, "DELETE", &format!("/{}", enc(name)), false, &mut keep)?,
            QUICK,
        )
        .await;
    }
    let n = out?;
    Ok(format!(
        "restored as database {name} ({n} documents); set its _security (members and admins) \
         again"
    ))
}

async fn fill(ctx: &RestoreCtx<'_>, conn: &DbConn, file: &str, db: &str) -> Result<usize, String> {
    let name = file.rsplit('/').next().unwrap_or(file);
    (ctx.say)(format!("loading {name}"));
    let mut child = (ctx.dump)(ctx.snapshot_id, file)?
        .spawn()
        .map_err(|e| format!("could not start restic: {e}"))?;
    let out = child.stdout.take().ok_or("no output to read")?;
    let mut lines = BufReader::new(out).lines();
    let (mut batch, mut bytes, mut n) = (Vec::new(), 0usize, 0usize);
    let mut cancel = ctx.cancel.clone();
    loop {
        let line = tokio::select! {
            l = lines.next_line() => l.map_err(|e| format!("reading the backup: {e}"))?,
            _ = crate::restore::cancelled(&mut cancel) => {
                let _ = child.kill().await;
                return Err("cancelled".into());
            }
        };
        let Some(line) = line else { break };
        if let Some(doc) = row_doc(&line)? {
            bytes += line.len();
            batch.push(doc);
        }
        if batch.len() >= BATCH || bytes >= BATCH_BYTES {
            bulk(conn, db, &batch).await?;
            n += batch.len();
            (batch, bytes) = (Vec::new(), 0);
        }
    }
    if !batch.is_empty() {
        bulk(conn, db, &batch).await?;
        n += batch.len();
    }
    let st = child.wait().await.map_err(|e| e.to_string())?;
    if !st.success() {
        return Err("restic dump failed".into());
    }
    Ok(n)
}

pub(crate) fn cause(low: &str) -> Option<&'static str> {
    Some(
        if low.contains("not a server admin") || low.contains("forbidden") {
            "the login lacks the right (listing and restoring need a server admin)"
        } else if low.contains("name or password is incorrect")
            || low.contains("returned error: 401")
        {
            "the server refused the login (user or password)"
        } else if low.contains("file_exists")
            || low.contains("already exists")
            || low.contains("returned error: 412")
        {
            "it already exists"
        } else if low.contains("not_found") {
            "the database does not exist"
        } else if low.contains("couldn't connect") || low.contains("failed to connect") {
            "the server could not be reached"
        } else {
            return None;
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_and_names() {
        assert_eq!(
            row_doc("{\"total_rows\":2,\"offset\":0,\"rows\":[\r").unwrap(),
            None
        );
        let d = row_doc(
            "{\"id\":\"a\",\"key\":\"a\",\"value\":{\"rev\":\"1-x\"},\"doc\":{\"_id\":\"a\",\"_rev\":\"1-x\",\"n\":1}},\r",
        )
        .unwrap()
        .unwrap();
        assert_eq!(d["_rev"], "1-x");
        assert_eq!(row_doc("]}").unwrap(), None);
        assert!(row_doc("{\"id\":\"a\",broken").is_err());
        assert!(check_name("shop").is_ok() && check_name("_users").is_ok());
        assert!(check_name("Shop").is_err() && check_name("1x").is_err());
        assert_eq!(enc("a/b+c"), "a%2Fb%2Bc");
        assert_eq!(
            item_of("shop.json"),
            DbItem::Database {
                name: "shop".into()
            }
        );
        let c = DbConn {
            address: "couch.lan".into(),
            options: [("tls".into(), "true".into())].into(),
            ..DbConn::new(Engine::Couchdb)
        };
        assert_eq!(base(&c).unwrap(), "https://couch.lan:5984");
    }
}
