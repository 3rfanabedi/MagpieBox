//! Redis and Valkey: the whole server as one RDB file, streamed by
//! `redis-cli --rdb -` / `valkey-cli` (the server forks and sends a
//! snapshot, as to a replica). Restored as a `dump.rdb` file the server
//! loads at its next start.

use mb_proto::db::{DbConn, DbInventory, DbItem, DbTarget, Engine, Method};
use zeroize::Zeroizing;

use crate::{Address, Cmd, Dump, Env, Load, address, run, tool, wrap};

const PACKAGE: &str = "redis-tools or valkey-tools";
const CLI: [&str; 2] = ["redis-cli", "valkey-cli"];
const QUICK: std::time::Duration = std::time::Duration::from_secs(60);
pub(crate) const FILE: &str = "dump.rdb";

pub(crate) fn check(conn: &DbConn) -> Result<(), String> {
    for (k, v) in &conn.options {
        match k.as_str() {
            "tls" if v == "true" || v == "false" => {}
            _ => return Err(format!("Redis has no option {k}={v} (tls=true)")),
        }
    }
    Ok(())
}

fn login(conn: &DbConn) -> Result<(Vec<String>, Env), String> {
    let mut args = Vec::new();
    match address(&conn.address)? {
        Address::Default => {}
        Address::Socket(p) => args.extend(["-s".into(), p.display().to_string()]),
        Address::Tcp { host, port } => {
            args.extend(["-h".into(), host]);
            if let Some(p) = port {
                args.extend(["-p".into(), p.to_string()]);
            }
        }
    }
    if conn.options.get("tls").is_some_and(|v| v == "true") {
        args.push("--tls".into());
    }
    if !conn.username.is_empty() {
        args.extend(["--user".into(), conn.username.clone()]);
    }
    let mut env = Vec::new();
    if !conn.password.is_empty() {
        // Read by redis-cli and by valkey-cli (8.1, which ignores
        // VALKEYCLI_AUTH).
        env.push((
            "REDISCLI_AUTH".to_string(),
            Zeroizing::new(conn.password.clone()),
        ));
    }
    args.push("--no-auth-warning".into());
    Ok((args, env))
}

fn command(conn: &DbConn, extra: &[&str]) -> Result<Cmd, String> {
    let (mut args, env) = login(conn)?;
    let mut argv = vec![tool(conn, &CLI, PACKAGE)?];
    argv.append(&mut args);
    argv.extend(extra.iter().map(|s| (*s).to_string()));
    Ok(wrap(conn, argv, env))
}

pub(crate) async fn inventory(conn: &DbConn) -> Result<DbInventory, String> {
    let tools = run(Engine::Redis, &command(conn, &["--version"])?, QUICK).await?;
    let out = run(Engine::Redis, &command(conn, &["INFO"])?, QUICK).await?;
    // A refused login is an error reply on standard output, exit code 0.
    if let Some(e) = out
        .lines()
        .find(|l| l.starts_with("NOAUTH") || l.starts_with("WRONGPASS") || l.starts_with("NOPERM"))
    {
        return Err(crate::explain(Engine::Redis, e));
    }
    let mut inv = parse_info(&out);
    inv.tools_version = tools.trim().to_string();
    Ok(inv)
}

fn parse_info(out: &str) -> DbInventory {
    let mut inv = DbInventory {
        methods: vec![Method::Physical],
        ..DbInventory::default()
    };
    let field = |k: &str| {
        out.lines()
            .find_map(|l| l.trim_end().strip_prefix(k)?.strip_prefix(':'))
    };
    inv.server_version = match (field("valkey_version"), field("redis_version")) {
        (Some(v), _) => format!("Valkey {v}"),
        (None, Some(v)) => format!("Redis {v}"),
        (None, None) => "Redis".into(),
    };
    let (mut dbs, mut keys) = (0u64, 0u64);
    for l in out.lines() {
        if let Some((db, rest)) = l.split_once(':')
            && db.starts_with("db")
            && db[2..].chars().all(|c| c.is_ascii_digit())
            && let Some(k) = rest
                .split(',')
                .find_map(|kv| kv.strip_prefix("keys="))
                .and_then(|n| n.trim().parse::<u64>().ok())
        {
            dbs += 1;
            keys += k;
        }
    }
    inv.notes.push(format!(
        "{keys} keys in {dbs} database{}; saved together as one RDB file",
        if dbs == 1 { "" } else { "s" }
    ));
    if field("redis_mode") == Some("cluster") || field("server_mode") == Some("cluster") {
        inv.notes
            .push("a cluster node: give each primary its own connection".into());
    }
    if field("aof_enabled") == Some("1") {
        inv.notes.push(
            "the append-only file is on: to restore, turn it off (appendonly no) for the \
             first start with the restored dump.rdb"
                .into(),
        );
    }
    if let Some(b) = field("used_memory").and_then(|u| u.trim().parse::<u64>().ok()) {
        inv.notes
            .push(format!("{} MiB in memory", b.div_ceil(1024 * 1024)));
    }
    inv
}

pub(crate) fn dump(conn: &DbConn, item: &DbItem, method: Method) -> Result<Dump, String> {
    if *item != DbItem::Server || method != Method::Physical {
        return Err("a Redis server is saved whole (its RDB file)".into());
    }
    Ok(Dump {
        filename: FILE.into(),
        cmd: command(conn, &["--rdb", "-"])?,
        keep: Vec::new(),
    })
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
    Err(
        "a Redis backup is restored to a folder as dump.rdb: the server loads it when it \
         starts"
            .into(),
    )
}

/// What to do with a restored `dump.rdb`.
pub(crate) const NEXT: &str = "stop the server, put dump.rdb in its folder (CONFIG GET dir) \
     owned by its user, and start it; with appendonly on, start it once with appendonly no";

pub(crate) fn cause(low: &str) -> Option<&'static str> {
    Some(
        if low.contains("noperm") || low.contains("no permissions") {
            "the login may not run SYNC/REPLCONF: allow +sync +replconf +info for its ACL user"
        } else if low.contains("wrongpass")
            || low.contains("noauth")
            || low.contains("invalid password")
        {
            "the server refused the login (user or password)"
        } else if low.contains("connection refused") || low.contains("could not connect") {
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
    fn info_output() {
        let out = "# Server\r\nredis_version:7.2.4\r\nserver_name:valkey\r\nvalkey_version:8.1.1\r\n\
                   redis_mode:standalone\r\n# Persistence\r\naof_enabled:1\r\n# Memory\r\n\
                   used_memory:1048577\r\n# Keyspace\r\n\
                   db0:keys=10,expires=0,avg_ttl=0\r\ndb3:keys=2,expires=1,avg_ttl=5\r\n";
        let inv = parse_info(out);
        assert_eq!(inv.server_version, "Valkey 8.1.1");
        assert_eq!(inv.methods, vec![Method::Physical]);
        assert!(inv.notes[0].starts_with("12 keys in 2 databases"));
        assert!(inv.notes.iter().any(|n| n.contains("appendonly")));
        assert!(inv.notes.iter().any(|n| n == "2 MiB in memory"));
        assert!(inv.databases.is_empty());
    }

    #[test]
    fn the_password_stays_in_the_environment() {
        let c = DbConn {
            address: "cache.lan:6380".into(),
            password: "pw".into(),
            ..DbConn::new(Engine::Redis)
        };
        let (args, env) = login(&c).unwrap();
        assert_eq!(args, ["-h", "cache.lan", "-p", "6380", "--no-auth-warning"]);
        assert_eq!(
            env.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(),
            ["REDISCLI_AUTH"]
        );
        assert!(dump(&c, &DbItem::Database { name: "x".into() }, Method::Physical).is_err());
        assert!(
            check(&DbConn {
                options: [("tls".into(), "yes".into())].into(),
                ..c
            })
            .is_err()
        );
    }
}
