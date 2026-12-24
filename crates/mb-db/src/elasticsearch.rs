//! Elasticsearch and OpenSearch: a snapshot of each index (or the whole
//! cluster) into a shared-file-system repository below the cluster's
//! `path.repo`, saved by restic and removed (Lucene's segment files
//! deduplicate well); restored under a new index name from that snapshot,
//! registered again from the restored files. The HTTP API through `curl`,
//! the login in a private config file.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use mb_proto::db::{Database, DbConn, DbInventory, DbItem, DbRestore, DbTarget, Engine, Method};
use zeroize::Zeroizing;

use crate::{
    Address, Cmd, TempFile, address, file_name,
    restore::{RestoreCtx, check_folder, pipe, tar, time_stamp},
    run, run_sql, tool, wrap,
};

const QUICK: Duration = Duration::from_secs(60);
const LONG: Duration = Duration::from_secs(24 * 3600);
/// The default repository folder: the admin lists it in `path.repo`.
const FOLDER: &str = "/var/lib/magpiebox-es";
/// The CA a package install makes (Elasticsearch 8+), used on its machine.
const LOCAL_CA: &str = "/etc/elasticsearch/certs/http_ca.crt";
/// The snapshot's name in each repository.
const SNAPSHOT: &str = "magpiebox";
pub(crate) const SERVER_DIR: &str = "_cluster.es";

pub(crate) fn check(conn: &DbConn) -> Result<(), String> {
    if conn.container.is_some() {
        return Err("reach the cluster in a container through its published port".into());
    }
    if !conn.os_user.is_empty() {
        return Err("the cluster is reached over HTTP: leave the OS user empty".into());
    }
    if let Address::Socket(_) = address(&conn.address)? {
        return Err("the cluster is reached by host and port".into());
    }
    if !conn.username.is_empty() && conn.password.is_empty() {
        return Err("a user needs its password".into());
    }
    for (k, v) in &conn.options {
        match k.as_str() {
            "tls" if ["true", "false", "trust"].contains(&v.as_str()) => {}
            "cacert" | "folder" => {
                if !v.starts_with('/')
                    || v.split('/').any(|s| s == "..")
                    || !v
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || "/._-".contains(c))
                {
                    return Err(format!(
                        "{k} {v}: an absolute path of letters, digits and / . _ -"
                    ));
                }
            }
            _ => {
                return Err(format!(
                    "Elasticsearch has no option {k}={v} (tls=true|false|trust, cacert, folder)"
                ));
            }
        }
    }
    Ok(())
}

fn check_index(i: &str) -> Result<(), String> {
    let ok = !i.is_empty()
        && i.len() <= 255
        && !i.starts_with(['-', '_', '+'])
        && i != "."
        && i != ".."
        && i.chars()
            .all(|c| !c.is_ascii_uppercase() && !c.is_control() && !"\\/*?\"<>| ,#:".contains(c));
    if !ok {
        return Err(format!(
            "{i}: an index name is lowercase, without \\ / * ? \" < > | space , # :"
        ));
    }
    Ok(())
}

fn tls(conn: &DbConn) -> &str {
    conn.options.get("tls").map_or("true", String::as_str)
}

fn base(conn: &DbConn) -> Result<String, String> {
    let scheme = if tls(conn) == "false" {
        "http"
    } else {
        "https"
    };
    Ok(match address(&conn.address)? {
        Address::Default => format!("{scheme}://127.0.0.1:9200"),
        Address::Tcp { host, port } => {
            let h = if host.contains(':') {
                format!("[{host}]")
            } else {
                host
            };
            format!("{scheme}://{h}:{}", port.unwrap_or(9200))
        }
        Address::Socket(_) => return Err("the cluster is reached by host and port".into()),
    })
}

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
    match (tls(conn), conn.options.get("cacert")) {
        ("trust", _) => argv.push("-k".into()),
        (_, Some(ca)) => argv.extend(["--cacert".into(), ca.clone()]),
        // On the cluster's own machine, the CA its package made.
        ("true", None)
            if matches!(address(&conn.address), Ok(Address::Default))
                && Path::new(LOCAL_CA).is_file() =>
        {
            argv.extend(["--cacert".into(), LOCAL_CA.into()]);
        }
        _ => {}
    }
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

async fn call(
    conn: &DbConn,
    method: &str,
    path: &str,
    body: Option<serde_json::Value>,
    limit: Duration,
) -> Result<serde_json::Value, String> {
    let mut keep = Vec::new();
    let cmd = curl(conn, method, path, body.is_some(), &mut keep)?;
    let out = match body {
        Some(b) => run_sql(Engine::Elasticsearch, &cmd, &b.to_string(), limit).await?,
        None => run(Engine::Elasticsearch, &cmd, limit).await?,
    };
    if out.trim().is_empty() {
        return Ok(serde_json::Value::Null);
    }
    serde_json::from_str(&out).map_err(|e| format!("the cluster's answer: {e}"))
}

fn folder(conn: &DbConn) -> &str {
    conn.options.get("folder").map_or(FOLDER, String::as_str)
}

pub(crate) async fn inventory(conn: &DbConn) -> Result<DbInventory, String> {
    let root = call(conn, "GET", "/", None, QUICK).await?;
    let v = &root["version"];
    let product = if v["distribution"].as_str() == Some("opensearch") {
        "OpenSearch"
    } else {
        "Elasticsearch"
    };
    let mut inv = DbInventory {
        server_version: format!("{product} {}", v["number"].as_str().unwrap_or("")),
        methods: vec![Method::Logical, Method::Physical],
        ..DbInventory::default()
    };
    let idx = call(
        conn,
        "GET",
        "/_cat/indices?format=json&h=index,store.size,status&bytes=b&expand_wildcards=all",
        None,
        QUICK,
    )
    .await?;
    for i in idx.as_array().into_iter().flatten() {
        let Some(name) = i["index"].as_str() else {
            continue;
        };
        inv.databases.push(Database {
            name: name.to_string(),
            bytes: i["store.size"].as_str().and_then(|b| b.parse().ok()),
            system: name.starts_with('.'),
        });
    }
    inv.databases.sort_by(|a, b| a.name.cmp(&b.name));
    // The repository folder must be in every node's path.repo, and on
    // this machine (the cluster writes it).
    let nodes = call(
        conn,
        "GET",
        "/_nodes/settings?filter_path=nodes.*.settings.path.repo",
        None,
        QUICK,
    )
    .await?;
    let f = folder(conn);
    let allowed = nodes["nodes"].as_object().is_some_and(|n| {
        !n.is_empty()
            && n.values().all(|node| {
                let r = &node["settings"]["path"]["repo"];
                let list: Vec<&str> = match r {
                    serde_json::Value::Array(a) => a.iter().filter_map(|x| x.as_str()).collect(),
                    serde_json::Value::String(s) => vec![s.as_str()],
                    _ => Vec::new(),
                };
                list.iter()
                    .any(|p| Path::new(f).starts_with(p.trim_end_matches('/')))
            })
    });
    if !allowed {
        return Err(format!(
            "{f} is not in the cluster's path.repo: add path.repo: [\"{f}\"] to \
             elasticsearch.yml (opensearch.yml) on every node and restart it"
        ));
    }
    if !Path::new(f).is_dir() {
        return Err(format!(
            "{f} is not on this machine: the cluster writes its snapshots there, so back it up \
             with an agent on a node (a cluster of several nodes needs it on a shared file \
             system mounted on each)"
        ));
    }
    let n = nodes["nodes"].as_object().map_or(1, serde_json::Map::len);
    if n > 1 {
        inv.notes.push(format!(
            "{n} nodes: {f} must be the same shared file system on each"
        ));
    }
    inv.notes.push(
        "the login needs the cluster privilege manage (repositories and snapshots) and \
         monitor, read, view_index_metadata on the indices"
            .into(),
    );
    inv.tools_version = tool(conn, &["curl"], "curl")?;
    Ok(inv)
}

/// `dir` new and empty, owned like the repository folder (by the
/// cluster's OS user, who writes it).
fn prepare(dir: &Path, root: &Path) -> Result<(), String> {
    let e = |p: &Path, e: std::io::Error| format!("{}: {e}", p.display());
    let _ = std::fs::remove_dir_all(dir);
    let mut made = Vec::new();
    let mut p = dir.to_path_buf();
    while !p.exists() {
        made.push(p.clone());
        if !p.pop() {
            break;
        }
    }
    std::fs::create_dir_all(dir).map_err(|x| e(dir, x))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let m = std::fs::metadata(root).map_err(|x| e(root, x))?;
        for p in &made {
            std::os::unix::fs::chown(p, Some(m.uid()), Some(m.gid())).map_err(|x| e(p, x))?;
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o750))
                .map_err(|x| e(p, x))?;
        }
    }
    #[cfg(not(unix))]
    let _ = (root, made);
    Ok(())
}

pub(crate) fn stage_dir(conn: &DbConn, key: &str) -> PathBuf {
    Path::new(folder(conn)).join(key)
}

/// One registration per folder (its source's and its own name).
fn repo_name(dir: &Path) -> String {
    let part = |p: Option<&std::ffi::OsStr>| -> String {
        p.map(|n| n.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default()
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
            .collect()
    };
    let parent = part(dir.parent().and_then(Path::file_name));
    format!("magpiebox-{parent}-{}", part(dir.file_name()))
}

async fn register(
    conn: &DbConn,
    name: &str,
    location: &Path,
    readonly: bool,
) -> Result<(), String> {
    call(
        conn,
        "PUT",
        &format!("/_snapshot/{name}?verify=false"),
        Some(serde_json::json!({
            "type": "fs",
            "settings": {
                "location": location.display().to_string(),
                "compress": false,
                "readonly": readonly,
            }
        })),
        QUICK,
    )
    .await
    .map(drop)
}

async fn unregister(conn: &DbConn, name: &str) {
    let _ = call(conn, "DELETE", &format!("/_snapshot/{name}"), None, QUICK).await;
}

pub(crate) async fn stage(
    conn: &DbConn,
    item: &DbItem,
    method: Method,
    dir: &Path,
) -> Result<PathBuf, String> {
    let (sub, body) = match (item, method) {
        (DbItem::Database { name }, Method::Logical) => {
            check_index(name)?;
            (
                file_name(name, "es"),
                serde_json::json!({
                    "indices": name,
                    "include_global_state": false,
                    "ignore_unavailable": false,
                }),
            )
        }
        (DbItem::Server, Method::Physical) => (
            SERVER_DIR.to_string(),
            serde_json::json!({ "indices": "*", "include_global_state": true }),
        ),
        _ => return Err("an index or the whole cluster".into()),
    };
    let root = PathBuf::from(folder(conn));
    let out = dir.join(sub);
    prepare(&out, &root)?;
    let repo = repo_name(&out);
    register(conn, &repo, &out, false).await?;
    let r = call(
        conn,
        "PUT",
        &format!("/_snapshot/{repo}/{SNAPSHOT}?wait_for_completion=true"),
        Some(body),
        LONG,
    )
    .await;
    // The files stay; only the registration goes.
    unregister(conn, &repo).await;
    let r = r?;
    let state = r["snapshot"]["state"].as_str().unwrap_or("");
    if state != "SUCCESS" {
        return Err(format!(
            "the snapshot ended {state}: {}",
            r["snapshot"]["failures"]
        ));
    }
    Ok(out)
}

pub(crate) fn item_of(name: &str) -> DbItem {
    if name == SERVER_DIR {
        return DbItem::Server;
    }
    DbItem::Database {
        name: name.strip_suffix(".es").unwrap_or(name).to_string(),
    }
}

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
    pipe(ctx, Engine::Elasticsearch, dump, "restic dump", &untar).await
}

#[cfg(unix)]
fn give_all(root: &Path, like: &Path) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::metadata(like).map_err(|e| e.to_string())?;
    let mut stack = vec![root.to_path_buf()];
    while let Some(p) = stack.pop() {
        std::os::unix::fs::lchown(&p, Some(m.uid()), Some(m.gid()))
            .map_err(|e| format!("{}: {e}", p.display()))?;
        if p.is_dir() && !p.is_symlink() {
            for e in std::fs::read_dir(&p).map_err(|e| e.to_string())?.flatten() {
                stack.push(e.path());
            }
        }
    }
    Ok(())
}

pub(crate) async fn restore(
    ctx: &RestoreCtx<'_>,
    conn: &DbConn,
    r: &DbRestore,
    item: &DbItem,
) -> Result<String, String> {
    if let DbTarget::Folder { path } = &r.target {
        let dir = check_folder(path)?;
        (ctx.say)(format!("writing the snapshot's files to {}", dir.display()));
        fetch(ctx, conn, &r.file, &dir).await?;
        return Ok(format!(
            "the snapshot repository is in {}: register it as an fs repository (inside \
             path.repo) and restore snapshot {SNAPSHOT} from it",
            dir.display()
        ));
    }
    let (
        DbItem::Database { name: orig },
        DbTarget::Database {
            name,
            replace,
            tables,
            ..
        },
    ) = (item, &r.target)
    else {
        return Err(
            "a whole-cluster snapshot is restored to a folder (restoring its global state \
             replaces the cluster's settings)"
                .into(),
        );
    };
    if *replace {
        return Err(
            "an index is restored under a new name: then point an alias or the application \
             at it"
                .into(),
        );
    }
    if !tables.is_empty() {
        return Err("an index is restored whole".into());
    }
    check_index(name)?;
    // A closed index of that name would be overwritten: refuse any.
    match call(
        conn,
        "GET",
        &format!("/{name}?filter_path=*.settings.index.uuid"),
        None,
        QUICK,
    )
    .await
    {
        Ok(_) => return Err(format!("index {name} exists: restore under a new name")),
        Err(e) if e.contains("error: 404") => {}
        Err(e) => return Err(e),
    }
    let stamp = time_stamp();
    let root = PathBuf::from(folder(conn));
    let dir = stage_dir(conn, &format!("restore_{stamp}"));
    prepare(&dir, &root)?;
    let repo = repo_name(&dir);
    let out = async {
        (ctx.say)(format!("fetching the snapshot of {orig}"));
        fetch(ctx, conn, &r.file, &dir).await?;
        #[cfg(unix)]
        give_all(&dir, &root)?;
        register(conn, &repo, &dir, true).await?;
        (ctx.say)(format!("restoring {orig} as {name}"));
        let res = call(
            conn,
            "POST",
            &format!("/_snapshot/{repo}/{SNAPSHOT}/_restore?wait_for_completion=true"),
            Some(serde_json::json!({
                "indices": orig,
                "rename_pattern": format!("^\\Q{orig}\\E$"),
                "rename_replacement": name,
                "include_aliases": false,
                "include_global_state": false,
            })),
            LONG,
        )
        .await?;
        let failed = res["snapshot"]["shards"]["failed"].as_u64().unwrap_or(0);
        if failed > 0 {
            return Err(format!("{failed} shard(s) failed to restore"));
        }
        Ok(())
    }
    .await;
    unregister(conn, &repo).await;
    let _ = std::fs::remove_dir_all(&dir);
    out?;
    Ok(format!("restored as index {name} (without its aliases)"))
}

pub(crate) fn cause(low: &str) -> Option<&'static str> {
    Some(
        if low.contains("security_exception") && low.contains("unable to authenticate") {
            "the cluster refused the login (user or password)"
        } else if low.contains("security_exception") || low.contains("unauthorized") {
            "the login lacks a privilege (cluster manage; monitor, read, view_index_metadata on \
             the indices)"
        } else if low.contains("path.repo") || low.contains("doesn't match any of the locations") {
            "the folder is not in the cluster's path.repo"
        } else if low.contains("ssl certificate") || low.contains("certificate") {
            "the cluster's certificate is not trusted: set cacert (or tls=trust)"
        } else if low.contains("already exists") || low.contains("same name already exists") {
            "it already exists"
        } else if low.contains("couldn't connect") || low.contains("failed to connect") {
            "the cluster could not be reached"
        } else {
            return None;
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_urls() {
        assert!(check_index("shop-orders").is_ok());
        for bad in ["Shop", "a b", "_x", "a/b", "a*"] {
            assert!(check_index(bad).is_err(), "{bad}");
        }
        assert_eq!(
            item_of("shop-orders.es"),
            DbItem::Database {
                name: "shop-orders".into()
            }
        );
        assert_eq!(item_of(SERVER_DIR), DbItem::Server);
        let c = DbConn::new(Engine::Elasticsearch);
        assert_eq!(base(&c).unwrap(), "https://127.0.0.1:9200");
        let plain = DbConn {
            address: "es.lan:9201".into(),
            options: [("tls".into(), "false".into())].into(),
            ..c
        };
        assert_eq!(base(&plain).unwrap(), "http://es.lan:9201");
        assert_eq!(
            repo_name(Path::new(
                "/var/lib/magpiebox-es/magpiebox_ab12/shop-orders.es"
            )),
            "magpiebox-magpiebox_ab12-shop-orderses"
        );
    }
}
