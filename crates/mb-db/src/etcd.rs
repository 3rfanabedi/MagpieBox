//! etcd: `etcdctl snapshot save` of the whole keyspace (one member's
//! backend holds all of it). It writes a file, not a stream, so the
//! snapshot is written into a private folder, saved and removed. Restored
//! to a folder as `snapshot.db`, checked with `etcdutl snapshot status`.

use std::{path::Path, time::Duration};

use mb_proto::db::{DbConn, DbInventory, DbItem, DbTarget, Engine, Method};
use zeroize::Zeroizing;

use crate::{Address, Cmd, Env, Load, address, run, tool, wrap};

const PACKAGE: &str = "etcd-client";
const QUICK: Duration = Duration::from_secs(60);
pub(crate) const FILE: &str = "snapshot.db";
/// Certificate options: files on the tools' machine.
const FILES: [&str; 3] = ["cacert", "cert", "key"];

pub(crate) fn check(conn: &DbConn) -> Result<(), String> {
    if !conn.os_user.is_empty() {
        return Err(
            "etcdctl runs as root (it reads the client certificate): leave the OS user empty"
                .into(),
        );
    }
    if let Address::Socket(_) = address(&conn.address)? {
        return Err("etcd is reached by host and port".into());
    }
    if !conn.username.is_empty() && conn.password.is_empty() {
        return Err("an etcd user needs its password".into());
    }
    for (k, v) in &conn.options {
        match k.as_str() {
            "tls" if v == "true" || v == "false" => {}
            f if FILES.contains(&f) => {
                if !v.starts_with('/') || v.split('/').any(|s| s == "..") || v.contains('\0') {
                    return Err(format!("{k}: an absolute path"));
                }
            }
            _ => {
                return Err(format!(
                    "etcd has no option {k}={v} (tls=true, cacert, cert, key)"
                ));
            }
        }
    }
    Ok(())
}

fn login(conn: &DbConn) -> Result<(Vec<String>, Env), String> {
    let tls = conn.options.get("tls").is_some_and(|v| v == "true")
        || FILES.iter().any(|f| conn.options.contains_key(*f));
    let scheme = if tls { "https" } else { "http" };
    let endpoint = match address(&conn.address)? {
        Address::Default => format!("{scheme}://127.0.0.1:2379"),
        Address::Tcp { host, port } => {
            let h = if host.contains(':') {
                format!("[{host}]")
            } else {
                host
            };
            format!("{scheme}://{h}:{}", port.unwrap_or(2379))
        }
        Address::Socket(_) => return Err("etcd is reached by host and port".into()),
    };
    let mut args = vec![format!("--endpoints={endpoint}")];
    for f in FILES {
        if let Some(p) = conn.options.get(f) {
            args.push(format!("--{f}={p}"));
        }
    }
    let mut env = Vec::new();
    if !conn.username.is_empty() {
        // etcdctl reads its flags from ETCDCTL_<FLAG> too.
        env.push((
            "ETCDCTL_USER".to_string(),
            Zeroizing::new(conn.username.clone()),
        ));
        env.push((
            "ETCDCTL_PASSWORD".to_string(),
            Zeroizing::new(conn.password.clone()),
        ));
    }
    Ok((args, env))
}

fn command(conn: &DbConn, extra: &[&str]) -> Result<Cmd, String> {
    let (mut args, env) = login(conn)?;
    let mut argv = vec![tool(conn, &["etcdctl"], PACKAGE)?];
    argv.append(&mut args);
    argv.extend(extra.iter().map(|s| (*s).to_string()));
    Ok(wrap(conn, argv, env))
}

pub(crate) async fn inventory(conn: &DbConn) -> Result<DbInventory, String> {
    let status = run(
        Engine::Etcd,
        &command(conn, &["endpoint", "status", "-w", "json"])?,
        QUICK,
    )
    .await?;
    let members = run(
        Engine::Etcd,
        &command(conn, &["member", "list", "-w", "json"])?,
        QUICK,
    )
    .await?;
    parse_inventory(&status, &members)
}

fn parse_inventory(status: &str, members: &str) -> Result<DbInventory, String> {
    let s: serde_json::Value =
        serde_json::from_str(status).map_err(|e| format!("etcdctl's answer: {e}"))?;
    let st = &s[0]["Status"];
    let version = st["version"].as_str().unwrap_or("");
    let size = st["dbSize"].as_u64();
    let m: serde_json::Value = serde_json::from_str(members).unwrap_or_default();
    let n = m["members"].as_array().map_or(1, Vec::len);
    let mut inv = DbInventory {
        server_version: format!("etcd {version}"),
        methods: vec![Method::Physical],
        ..DbInventory::default()
    };
    inv.notes.push(format!(
        "{n} member{}; one member's snapshot holds the whole keyspace{}",
        if n == 1 { "" } else { "s" },
        size.map_or(String::new(), |b| format!(
            " ({} MiB)",
            b.div_ceil(1024 * 1024)
        ))
    ));
    inv.notes
        .push("with authentication on, a snapshot needs a user with the root role".into());
    Ok(inv)
}

/// The snapshot into a new private folder `dir`; the file to save.
pub(crate) async fn stage(
    conn: &DbConn,
    item: &DbItem,
    method: Method,
    dir: &Path,
) -> Result<std::path::PathBuf, String> {
    if *item != DbItem::Server || method != Method::Physical {
        return Err("etcd is saved whole (a snapshot of its keyspace)".into());
    }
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
    let file = dir.join(FILE);
    let path = file.display().to_string();
    run(
        Engine::Etcd,
        &command(conn, &["snapshot", "save", &path])?,
        Duration::from_secs(3600),
    )
    .await?;
    Ok(file)
}

pub(crate) fn item_of(_filename: &str) -> DbItem {
    DbItem::Server
}

pub(crate) fn load(
    _conn: &DbConn,
    _item: &DbItem,
    _target: &DbTarget,
    _stamp: &str,
) -> Result<Load, String> {
    Err("an etcd snapshot is restored to a folder (then etcdutl snapshot restore)".into())
}

/// `etcdutl snapshot status` of a restored snapshot, as a sentence.
pub(crate) async fn checked(conn: &DbConn, file: &Path) -> Option<String> {
    let local = DbConn {
        container: None,
        ..conn.clone()
    };
    let argv = vec![
        tool(&local, &["etcdutl"], "etcd-server").ok()?,
        "snapshot".into(),
        "status".into(),
        file.display().to_string(),
        "-w".into(),
        "json".into(),
    ];
    let out = run(Engine::Etcd, &wrap(&local, argv, Vec::new()), QUICK)
        .await
        .ok()?;
    let v: serde_json::Value = serde_json::from_str(out.trim()).ok()?;
    Some(format!(
        "checked: revision {}, {} keys",
        v["revision"].as_u64()?,
        v["totalKey"].as_u64()?
    ))
}

/// What to do with a restored `snapshot.db`.
pub(crate) const NEXT: &str = "etcdutl snapshot restore snapshot.db --data-dir <new folder> \
     (with --name and --initial-cluster for each member of a cluster), then start etcd on it";

pub(crate) fn cause(low: &str) -> Option<&'static str> {
    Some(
        if low.contains("authentication failed") || low.contains("invalid user id or password") {
            "the server refused the login (user or password)"
        } else if low.contains("permission denied") {
            "the user lacks the root role (a snapshot needs it)"
        } else if low.contains("certificate") || low.contains("x509") || low.contains("tls:") {
            "the TLS settings do not match the server (cacert, cert, key)"
        } else if low.contains("context deadline exceeded") || low.contains("connection refused") {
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
    fn logins_and_tls() {
        let c = DbConn {
            address: "10.0.0.5".into(),
            username: "root".into(),
            password: "pw".into(),
            options: [("cacert".into(), "/etc/kubernetes/pki/etcd/ca.crt".into())].into(),
            ..DbConn::new(Engine::Etcd)
        };
        let (args, env) = login(&c).unwrap();
        assert_eq!(args[0], "--endpoints=https://10.0.0.5:2379");
        assert_eq!(args[1], "--cacert=/etc/kubernetes/pki/etcd/ca.crt");
        assert!(!args.iter().any(|a| a.contains("pw")));
        assert_eq!(env[1].0, "ETCDCTL_PASSWORD");
        assert!(check(&c).is_ok());
        let rel = DbConn {
            options: [("key".into(), "k.pem".into())].into(),
            ..c.clone()
        };
        assert!(check(&rel).is_err());
        let plain = DbConn::new(Engine::Etcd);
        assert_eq!(
            login(&plain).unwrap().0[0],
            "--endpoints=http://127.0.0.1:2379"
        );
    }

    #[test]
    fn inventory_answer() {
        let inv = parse_inventory(
            r#"[{"Endpoint":"127.0.0.1:2379","Status":{"version":"3.5.16","dbSize":2097152}}]"#,
            r#"{"members":[{"name":"a"},{"name":"b"},{"name":"c"}]}"#,
        )
        .unwrap();
        assert_eq!(inv.server_version, "etcd 3.5.16");
        assert_eq!(inv.methods, [Method::Physical]);
        assert!(inv.notes[0].starts_with("3 members") && inv.notes[0].contains("(2 MiB)"));
    }
}
