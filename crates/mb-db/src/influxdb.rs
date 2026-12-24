//! InfluxDB 2: `influx backup` of each bucket (or the whole server) into a
//! private folder, uncompressed so restic can deduplicate it, saved and
//! removed; restored with `influx restore --new-bucket` into a new bucket.
//! The token (an operator token: backups read the metadata) goes to the
//! CLI in `INFLUX_TOKEN`; the CLI's own saved configs are never used.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use mb_proto::db::{Database, DbConn, DbInventory, DbItem, DbRestore, DbTarget, Engine, Method};
use zeroize::Zeroizing;

use crate::{
    Address, Cmd, TempFile, address, file_name,
    restore::{RestoreCtx, check_folder, pipe, tar, time_stamp},
    run, tool, wrap,
};

const PACKAGE: &str = "influxdb2-cli";
const QUICK: Duration = Duration::from_secs(60);
/// The whole server (a user's bucket cannot start with `_`).
pub(crate) const SERVER_DIR: &str = "_server.influx";

pub(crate) fn check(conn: &DbConn) -> Result<(), String> {
    if conn.container.is_some() {
        return Err("reach InfluxDB in a container through its published port".into());
    }
    if !conn.os_user.is_empty() {
        return Err("influx reaches the server over HTTP: leave the OS user empty".into());
    }
    if let Address::Socket(_) = address(&conn.address)? {
        return Err("InfluxDB is reached by host and port".into());
    }
    if conn.password.is_empty() {
        return Err("InfluxDB needs an operator token (as the password)".into());
    }
    for (k, v) in &conn.options {
        match k.as_str() {
            "tls" if v == "true" || v == "false" => {}
            "org" if !v.is_empty() && v.len() <= 256 && !v.contains('\0') => {}
            _ => return Err(format!("InfluxDB has no option {k}={v} (org, tls=true)")),
        }
    }
    Ok(())
}

fn host(conn: &DbConn) -> Result<String, String> {
    let scheme = if conn.options.get("tls").is_some_and(|v| v == "true") {
        "https"
    } else {
        "http"
    };
    Ok(match address(&conn.address)? {
        Address::Default => format!("{scheme}://127.0.0.1:8086"),
        Address::Tcp { host, port } => {
            let h = if host.contains(':') {
                format!("[{host}]")
            } else {
                host
            };
            format!("{scheme}://{h}:{}", port.unwrap_or(8086))
        }
        Address::Socket(_) => return Err("InfluxDB is reached by host and port".into()),
    })
}

/// `influx` with the host, token and organization in its environment and
/// an empty configs folder (kept in `keep`), so a saved config never
/// points it elsewhere.
fn influx(
    conn: &DbConn,
    org: Option<&str>,
    args: Vec<String>,
    keep: &mut Vec<TempFile>,
) -> Result<Cmd, String> {
    let cfg = TempFile::dir()?;
    let mut env = vec![
        ("INFLUX_HOST".to_string(), Zeroizing::new(host(conn)?)),
        (
            "INFLUX_TOKEN".to_string(),
            Zeroizing::new(conn.password.clone()),
        ),
        (
            "INFLUX_CONFIGS_PATH".to_string(),
            Zeroizing::new(cfg.path().join("configs").display().to_string()),
        ),
    ];
    if let Some(o) = org {
        env.push(("INFLUX_ORG".to_string(), Zeroizing::new(o.to_string())));
    }
    keep.push(cfg);
    let mut argv = vec![tool(conn, &["influx"], PACKAGE)?];
    argv.extend(args);
    Ok(wrap(conn, argv, env))
}

async fn json(
    conn: &DbConn,
    org: Option<&str>,
    args: &[&str],
) -> Result<serde_json::Value, String> {
    let mut keep = Vec::new();
    let mut a: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
    a.push("--json".into());
    let out = run(Engine::Influxdb, &influx(conn, org, a, &mut keep)?, QUICK).await?;
    serde_json::from_str(&out).map_err(|e| format!("influx's answer: {e}"))
}

/// The organization: as set, or the server's only one.
async fn org(conn: &DbConn) -> Result<String, String> {
    if let Some(o) = conn.options.get("org") {
        return Ok(o.clone());
    }
    let orgs = json(conn, None, &["org", "list"]).await?;
    let names: Vec<&str> = orgs
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|o| o["name"].as_str())
        .collect();
    match names.as_slice() {
        [one] => Ok((*one).to_string()),
        [] => Err("the token sees no organization".into()),
        _ => Err(format!(
            "the server has several organizations ({}): name one in the connection",
            names.join(", ")
        )),
    }
}

pub(crate) async fn inventory(conn: &DbConn) -> Result<DbInventory, String> {
    let org = org(conn).await?;
    let buckets = json(conn, Some(&org), &["bucket", "list"]).await?;
    // Backups read the metadata (tokens too), which only an operator token
    // may: a backup of no bucket fetches it, then stops.
    let probe = TempFile::dir()?;
    let mut keep = Vec::new();
    let cmd = influx(
        conn,
        Some(&org),
        vec![
            "backup".into(),
            probe.path().join("probe").display().to_string(),
            "--bucket".into(),
            "_magpiebox_probe".into(),
        ],
        &mut keep,
    )?;
    if let Err(e) = run(Engine::Influxdb, &cmd, QUICK).await
        && e.contains("read:authorizations")
    {
        return Err(format!(
            "{e}: backups need an operator token (the one made at setup, or influx auth \
             create --operator)"
        ));
    }
    drop(probe);
    let mut inv = DbInventory {
        server_version: format!("InfluxDB 2 (organization {org})"),
        methods: vec![Method::Logical, Method::Physical],
        ..DbInventory::default()
    };
    for b in buckets.as_array().into_iter().flatten() {
        let Some(name) = b["name"].as_str() else {
            continue;
        };
        inv.databases.push(Database {
            name: name.to_string(),
            bytes: None,
            system: name.starts_with('_'),
        });
    }
    inv.tools_version = tool(conn, &["influx"], PACKAGE)?;
    Ok(inv)
}

/// `influx backup` of `item` into a new private folder below `dir`; the
/// folder to save.
pub(crate) async fn stage(
    conn: &DbConn,
    item: &DbItem,
    method: Method,
    dir: &Path,
) -> Result<PathBuf, String> {
    let org = org(conn).await?;
    let (sub, mut extra) = match (item, method) {
        (DbItem::Database { name }, Method::Logical) => (
            file_name(name, "influx"),
            vec!["--bucket".to_string(), name.clone()],
        ),
        (DbItem::Server, Method::Physical) => (SERVER_DIR.to_string(), Vec::new()),
        _ => return Err("InfluxDB backs up a bucket or the whole server".into()),
    };
    let e = |p: &Path, e: std::io::Error| format!("{}: {e}", p.display());
    let parent = dir.parent().ok_or("no parent folder")?;
    std::fs::create_dir_all(parent).map_err(|x| e(parent, x))?;
    let _ = std::fs::remove_dir_all(dir);
    // Only Unix sets a mode.
    #[allow(unused_mut)]
    let mut b = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        b.mode(0o700);
        std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o711))
            .map_err(|x| e(parent, x))?;
    }
    b.create(dir).map_err(|x| e(dir, x))?;
    let out = dir.join(sub);
    let mut args = vec![
        "backup".to_string(),
        out.display().to_string(),
        "--compression".into(),
        "none".into(),
    ];
    args.append(&mut extra);
    let mut keep = Vec::new();
    run(
        Engine::Influxdb,
        &influx(conn, Some(&org), args, &mut keep)?,
        Duration::from_secs(24 * 3600),
    )
    .await?;
    Ok(out)
}

pub(crate) fn item_of(name: &str) -> DbItem {
    if name == SERVER_DIR {
        return DbItem::Server;
    }
    DbItem::Database {
        name: name.strip_suffix(".influx").unwrap_or(name).to_string(),
    }
}

/// The backup folder of the snapshot into `into` (its files directly in it).
async fn fetch(ctx: &RestoreCtx<'_>, conn: &DbConn, file: &str, into: &Path) -> Result<(), String> {
    let depth = Path::new(file).components().count().saturating_sub(1);
    let untar = tar(
        conn,
        vec![
            "-x".into(),
            "-f".into(),
            "-".into(),
            "-C".into(),
            into.display().to_string(),
            format!("--strip-components={depth}"),
        ],
    )?;
    let dump = (ctx.dump)(ctx.snapshot_id, file)?;
    pipe(ctx, Engine::Influxdb, dump, "restic dump", &untar).await
}

/// Into a new bucket, or the backup's files into a folder.
pub(crate) async fn restore(
    ctx: &RestoreCtx<'_>,
    conn: &DbConn,
    r: &DbRestore,
    item: &DbItem,
) -> Result<String, String> {
    match (&r.target, item) {
        (DbTarget::Folder { path }, _) => {
            let dir = check_folder(path)?;
            (ctx.say)(format!("writing the backup's files to {}", dir.display()));
            fetch(ctx, conn, &r.file, &dir).await?;
            Ok(format!(
                "the backup's files are in {}: influx restore {} (--bucket and --new-bucket \
                 for one bucket; --full replaces the whole server)",
                dir.display(),
                dir.display()
            ))
        }
        (DbTarget::Database { .. }, DbItem::Server) => Err(
            "a whole-server backup is restored to a folder (influx restore --full replaces \
             everything on a server)"
                .into(),
        ),
        (
            DbTarget::Database {
                name,
                replace,
                tables,
                ..
            },
            DbItem::Database { name: orig },
        ) => {
            if *replace {
                return Err(
                    "a bucket is restored under a new name (InfluxDB cannot rename into a \
                     taken one): restore it, then point the writers at it"
                        .into(),
                );
            }
            if !tables.is_empty() {
                return Err("InfluxDB buckets are restored whole".into());
            }
            if name.is_empty() || name.starts_with('_') || name.len() > 255 {
                return Err(format!("{name}: a bucket name, not starting with _"));
            }
            let org = org(conn).await?;
            let work = ctx.work.join(format!("influx-{}", time_stamp()));
            std::fs::create_dir_all(&work).map_err(|e| format!("{}: {e}", work.display()))?;
            (ctx.say)(format!("fetching the backup of {orig}"));
            let out = async {
                fetch(ctx, conn, &r.file, &work).await?;
                (ctx.say)(format!("restoring {orig} as {name}"));
                let mut keep = Vec::new();
                // InfluxDB refuses a taken name, so nothing is overwritten.
                let cmd = influx(
                    conn,
                    Some(&org),
                    vec![
                        "restore".into(),
                        work.display().to_string(),
                        "--bucket".into(),
                        orig.clone(),
                        "--new-bucket".into(),
                        name.clone(),
                    ],
                    &mut keep,
                )?;
                run(Engine::Influxdb, &cmd, Duration::from_secs(24 * 3600)).await
            }
            .await;
            let _ = std::fs::remove_dir_all(&work);
            out?;
            Ok(format!("restored as bucket {name}"))
        }
        _ => Err("an InfluxDB backup is restored into a new bucket or a folder".into()),
    }
}

pub(crate) fn cause(low: &str) -> Option<&'static str> {
    Some(if low.contains("read:authorizations is unauthorized") {
        "the token is not an operator token (backups read the metadata)"
    } else if low.contains("401 unauthorized") || low.contains("unauthorized access") {
        "the server refused the token"
    } else if low.contains("already exists") {
        "it already exists"
    } else if low.contains("not found") {
        "the bucket or organization does not exist"
    } else if low.contains("connection refused") || low.contains("no such host") {
        "the server could not be reached"
    } else {
        return None;
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts_names_and_checks() {
        let c = DbConn {
            password: "token".into(),
            ..DbConn::new(Engine::Influxdb)
        };
        assert_eq!(host(&c).unwrap(), "http://127.0.0.1:8086");
        assert!(check(&c).is_ok());
        assert!(
            check(&DbConn {
                password: String::new(),
                ..c.clone()
            })
            .is_err()
        );
        assert_eq!(
            item_of("metrics.influx"),
            DbItem::Database {
                name: "metrics".into()
            }
        );
        assert_eq!(item_of(SERVER_DIR), DbItem::Server);
        let t = DbConn {
            address: "tsdb.lan:9999".into(),
            options: [("tls".into(), "true".into())].into(),
            ..c
        };
        assert_eq!(host(&t).unwrap(), "https://tsdb.lan:9999");
    }
}
