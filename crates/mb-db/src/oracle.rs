//! Oracle Database: Data Pump (`expdp`/`impdp`) per schema, or the whole
//! database (`FULL=Y`). Data Pump writes on the server, into the folder of
//! a directory object (`MAGPIEBOX`, made once by the DBA), so the tools run
//! on the server's machine or in its container with that folder mounted at
//! the same path. The login goes in a private parameter file there, never
//! on a command line; `sqlplus` gets it on its standard input.

use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use mb_proto::db::{Database, DbConn, DbInventory, DbItem, DbRestore, DbTarget, Engine, Method};
use tokio::io::AsyncReadExt;
use zeroize::Zeroizing;

use crate::{
    Address, Cmd, address,
    restore::{RestoreCtx, dump_to_file, time_stamp},
    run_sql, tool, wrap,
};

const PACKAGE: &str = "the Oracle client tools (expdp, impdp, sqlplus)";
const QUICK: Duration = Duration::from_secs(120);
const LONG: Duration = Duration::from_secs(24 * 3600);
const DIRECTORY: &str = "MAGPIEBOX";
const FOLDER: &str = "/var/lib/magpiebox-oracle";
/// Warnings Data Pump reports as errors that leave the import whole: code
/// compiled with warnings (it may name the original schema).
const HARMLESS: [&str; 1] = ["ORA-39082"];

pub(crate) fn check(conn: &DbConn) -> Result<(), String> {
    if let Address::Socket(_) = address(&conn.address)? {
        return Err("Oracle is reached by host and port".into());
    }
    if conn.username.is_empty() || conn.password.is_empty() {
        return Err("Oracle needs a login (user and password)".into());
    }
    if conn.password.contains(['"', '\n', '\r']) || conn.username.contains(['"', '/', '@']) {
        return Err("the user name and password cannot hold \" (nor the name / or @)".into());
    }
    if !conn.options.contains_key("service") {
        return Err("name the database service (e.g. FREEPDB1 or ORCLPDB1)".into());
    }
    for (k, v) in &conn.options {
        let path_ok = v.starts_with('/') && !v.split('/').any(|s| s == "..") && !v.contains('\0');
        match k.as_str() {
            "service" | "directory"
                if !v.is_empty()
                    && v.len() <= 128
                    && v.chars()
                        .all(|c| c.is_ascii_alphanumeric() || "_.$#-".contains(c)) => {}
            "folder" | "oracle_home" if path_ok => {}
            _ => {
                return Err(format!(
                    "Oracle has no option {k}={v} (service, directory, folder, oracle_home)"
                ));
            }
        }
    }
    Ok(())
}

/// An unquoted Oracle name, upper-cased.
fn schema(s: &str) -> Result<String, String> {
    let u = s.trim().to_ascii_uppercase();
    let ok = !u.is_empty()
        && u.len() <= 128
        && u.starts_with(|c: char| c.is_ascii_alphabetic())
        && u.chars()
            .all(|c| c.is_ascii_alphanumeric() || "_$#".contains(c));
    if !ok {
        return Err(format!(
            "{s}: a schema name of letters, digits, _ $ #, starting with a letter"
        ));
    }
    Ok(u)
}

fn opt<'a>(conn: &'a DbConn, k: &str, default: &'a str) -> &'a str {
    conn.options.get(k).map_or(default, String::as_str)
}

/// `//host:port/service` (EZConnect).
fn connect(conn: &DbConn) -> Result<String, String> {
    let svc = opt(conn, "service", "");
    Ok(match address(&conn.address)? {
        Address::Tcp { host, port } => format!("//{host}:{}/{svc}", port.unwrap_or(1521)),
        _ => format!("//localhost:1521/{svc}"),
    })
}

fn program(conn: &DbConn, name: &str) -> Result<(String, crate::Env), String> {
    match conn.options.get("oracle_home") {
        Some(h) if conn.container.is_none() => {
            let p = Path::new(h).join("bin").join(name);
            if !p.is_file() {
                return Err(format!("{} is not there", p.display()));
            }
            Ok((
                p.display().to_string(),
                vec![("ORACLE_HOME".to_string(), Zeroizing::new(h.clone()))],
            ))
        }
        _ => Ok((tool(conn, &[name], PACKAGE)?, Vec::new())),
    }
}

/// `sqlplus -S /nolog` reading `CONNECT …` and `sql` on standard input.
async fn sqlplus(conn: &DbConn, sql: &str) -> Result<String, String> {
    let (prog, env) = program(conn, "sqlplus")?;
    let cmd = wrap(
        conn,
        vec![prog, "-S".into(), "-L".into(), "/nolog".into()],
        env,
    );
    let input = Zeroizing::new(format!(
        "WHENEVER SQLERROR EXIT FAILURE\nCONNECT {}/\"{}\"@{}\n\
         SET HEADING OFF FEEDBACK OFF PAGESIZE 0 LINESIZE 32767 TRIMSPOOL ON TAB OFF\n{sql}\nEXIT\n",
        conn.username,
        conn.password,
        connect(conn)?
    ));
    let out = run_sql(Engine::Oracle, &cmd, &input, QUICK)
        .await
        .map_err(|e| e.replace(&conn.password, "<password>"))?;
    if let Some(l) = out
        .lines()
        .find(|l| l.starts_with("ORA-") || l.starts_with("SP2-"))
    {
        return Err(crate::explain(Engine::Oracle, l));
    }
    Ok(out)
}

fn folder(conn: &DbConn) -> &str {
    opt(conn, "folder", FOLDER)
}

pub(crate) async fn inventory(conn: &DbConn) -> Result<DbInventory, String> {
    let dir = opt(conn, "directory", DIRECTORY).to_ascii_uppercase();
    let out = sqlplus(
        conn,
        &format!(
            "SELECT 'v|' || banner_full FROM v$version WHERE ROWNUM = 1;\n\
             SELECT 'p|' || directory_path FROM all_directories WHERE directory_name = '{dir}';\n\
             SELECT 'u|' || u.username || '|' || u.oracle_maintained || '|' || \
             (SELECT SUM(bytes) FROM dba_segments s WHERE s.owner = u.username) \
             FROM dba_users u ORDER BY u.username;"
        ),
    )
    .await?;
    let mut inv = parse_inventory(&out);
    let path = out
        .lines()
        .find_map(|l| l.strip_prefix("p|"))
        .map(str::trim)
        .ok_or_else(|| {
            format!(
                "the directory object {dir} is missing or not granted: as a DBA, CREATE \
                 DIRECTORY {dir} AS '{}' and GRANT READ, WRITE ON DIRECTORY {dir} TO {}",
                folder(conn),
                conn.username
            )
        })?;
    if path.trim_end_matches('/') != folder(conn).trim_end_matches('/') {
        return Err(format!(
            "the directory object {dir} points at {path}, not {}: set the connection's folder \
             to it",
            folder(conn)
        ));
    }
    if !Path::new(folder(conn)).is_dir() {
        return Err(format!(
            "{} is not on this machine: Data Pump writes there on the server, so back Oracle \
             up with an agent on its machine (in a container: that folder mounted at the same \
             path)",
            folder(conn)
        ));
    }
    let (prog, _) = program(conn, "expdp")?;
    inv.tools_version = prog;
    Ok(inv)
}

fn parse_inventory(out: &str) -> DbInventory {
    let mut inv = DbInventory {
        methods: vec![Method::Logical, Method::Physical],
        ..DbInventory::default()
    };
    for l in out.lines().map(str::trim) {
        if let Some(v) = l.strip_prefix("v|") {
            inv.server_version = v.trim().to_string();
        } else if let Some(u) = l.strip_prefix("u|") {
            let f: Vec<&str> = u.split('|').collect();
            if let [name, maintained, bytes] = f.as_slice() {
                inv.databases.push(Database {
                    name: (*name).to_string(),
                    bytes: bytes.trim().parse().ok(),
                    system: *maintained == "Y",
                });
            }
        }
    }
    inv.notes.push(
        "the login needs DATAPUMP_EXP_FULL_DATABASE, DATAPUMP_IMP_FULL_DATABASE, \
         SELECT_CATALOG_ROLE, READ and WRITE on the directory and a quota for Data Pump's \
         job table"
            .into(),
    );
    inv
}

/// The folder's owner (the server's OS user), who must read our files.
#[cfg(unix)]
fn owner(conn: &DbConn) -> Result<(u32, u32), String> {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::metadata(folder(conn)).map_err(|e| format!("{}: {e}", folder(conn)))?;
    Ok((m.uid(), m.gid()))
}

/// A private file in the directory's folder, for the server's user,
/// removed when dropped.
struct ParFile(PathBuf);

impl ParFile {
    fn new(conn: &DbConn, name: &str, body: &str) -> Result<ParFile, String> {
        use std::io::Write;
        let p = Path::new(folder(conn)).join(name);
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            o.mode(0o600);
        }
        let f = ParFile(p);
        let mut h = o
            .open(&f.0)
            .map_err(|e| format!("{}: {e}", f.0.display()))?;
        h.write_all(body.as_bytes()).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            let (u, g) = owner(conn)?;
            std::os::unix::fs::chown(&f.0, Some(u), Some(g)).map_err(|e| e.to_string())?;
        }
        Ok(f)
    }
}

impl Drop for ParFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn par(conn: &DbConn, lines: &[String]) -> Result<Zeroizing<String>, String> {
    let mut s = format!(
        "userid='{}/\"{}\"@{}'\ndirectory={}\nnologfile=yes\n",
        conn.username,
        conn.password,
        connect(conn)?,
        opt(conn, "directory", DIRECTORY)
    );
    for l in lines {
        s.push_str(l);
        s.push('\n');
    }
    Ok(Zeroizing::new(s))
}

/// Run `expdp`/`impdp` with a parameter file; Ok with the warnings when it
/// "completed with errors" that are all harmless.
async fn pump(conn: &DbConn, prog: &str, parfile: &Path) -> Result<Vec<String>, String> {
    let (p, env) = program(conn, prog)?;
    let cmd: Cmd = wrap(conn, vec![p, format!("parfile={}", parfile.display())], env);
    let (exe, args) = cmd.argv.split_first().ok_or("empty command")?;
    let mut c = tokio::process::Command::new(exe);
    c.args(args)
        .env_clear()
        .envs(cmd.env.iter().map(|(k, v)| (k, v.as_str())))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = c
        .spawn()
        .map_err(|e| format!("could not start {prog}: {e}"))?;
    let (mut o, mut e) = (child.stdout.take(), child.stderr.take());
    let read = async {
        let (mut a, mut b) = (Vec::new(), Vec::new());
        let ra = async {
            if let Some(s) = o.as_mut() {
                let _ = s.take(4 << 20).read_to_end(&mut a).await;
            }
        };
        let rb = async {
            if let Some(s) = e.as_mut() {
                let _ = s.take(4 << 20).read_to_end(&mut b).await;
            }
        };
        tokio::join!(ra, rb);
        (child.wait().await, a, b)
    };
    let (st, a, b) = tokio::time::timeout(LONG, read)
        .await
        .map_err(|_| format!("{prog} did not finish within {} s", LONG.as_secs()))?;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&a),
        String::from_utf8_lossy(&b)
    );
    let errors: Vec<String> = text
        .lines()
        .filter(|l| l.starts_with("ORA-") || l.starts_with("UDE-") || l.starts_with("LRM-"))
        .map(String::from)
        .collect();
    let st = st.map_err(|e| e.to_string())?;
    if st.success() {
        return Ok(Vec::new());
    }
    // Exit 5: completed, with errors.
    if st.code() == Some(5)
        && !errors.is_empty()
        && errors
            .iter()
            .all(|l| HARMLESS.iter().any(|h| l.starts_with(h)))
    {
        return Ok(errors);
    }
    let shown: Vec<&str> = errors.iter().map(String::as_str).take(4).collect();
    Err(crate::explain(Engine::Oracle, &shown.join("\n")))
}

pub(crate) fn stage_dir(conn: &DbConn, key: &str) -> PathBuf {
    Path::new(folder(conn)).join(key)
}

/// Export `item` into the directory's folder, then move the file into the
/// source's own folder `dir`; the file to save.
pub(crate) async fn stage(
    conn: &DbConn,
    item: &DbItem,
    method: Method,
    dir: &Path,
) -> Result<PathBuf, String> {
    let key = dir
        .file_name()
        .map(|f| f.to_string_lossy().into_owned())
        .unwrap_or_default();
    let (base, mode) = match (item, method) {
        (DbItem::Database { name }, Method::Logical) => {
            let s = schema(name)?;
            (s.clone(), format!("schemas={s}"))
        }
        (DbItem::Server, Method::Physical) => ("_FULL".to_string(), "full=y".to_string()),
        _ => return Err("Oracle backs up a schema or the whole database".into()),
    };
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| e.to_string())?;
    }
    let file = format!("{key}-{base}.dmp");
    let p = ParFile::new(
        conn,
        &format!("{key}-{}.par", time_stamp()),
        &par(
            conn,
            &[
                format!("dumpfile={file}"),
                mode,
                // One consistent moment for every table.
                "flashback_time=systimestamp".into(),
                "reuse_dumpfiles=yes".into(),
            ],
        )?,
    )?;
    let made = Path::new(folder(conn)).join(&file);
    let r = pump(conn, "expdp", &p.0).await;
    drop(p);
    if let Err(e) = r {
        let _ = std::fs::remove_file(&made);
        return Err(e);
    }
    let out = dir.join(format!("{base}.oracle.dmp"));
    std::fs::rename(&made, &out).map_err(|e| format!("{}: {e}", made.display()))?;
    Ok(out)
}

pub(crate) fn item_of(name: &str) -> DbItem {
    match name.strip_suffix(".oracle.dmp").unwrap_or(name) {
        "_FULL" => DbItem::Server,
        s => DbItem::Database {
            name: s.to_string(),
        },
    }
}

async fn user_exists(conn: &DbConn, name: &str) -> Result<bool, String> {
    let out = sqlplus(
        conn,
        &format!("SELECT 'n|' || COUNT(*) FROM dba_users WHERE username = '{name}';"),
    )
    .await?;
    Ok(out
        .lines()
        .find_map(|l| l.trim().strip_prefix("n|"))
        .is_some_and(|n| n.trim() != "0"))
}

/// A schema's export into a new schema (`REMAP_SCHEMA`); its views and
/// code keep the text they had (they may name the original schema).
pub(crate) async fn restore(
    ctx: &RestoreCtx<'_>,
    conn: &DbConn,
    r: &DbRestore,
    item: &DbItem,
) -> Result<String, String> {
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
            "a whole-database export is restored to a folder (impdp FULL=Y onto another \
             database)"
                .into(),
        );
    };
    if *replace {
        return Err("a schema is restored under a new name: then switch the application".into());
    }
    if !tables.is_empty() {
        return Err("a schema is restored whole".into());
    }
    let (orig, new) = (schema(orig)?, schema(name)?);
    if user_exists(conn, &new).await? {
        return Err(format!("schema {new} exists: restore under a new name"));
    }
    let stamp = time_stamp();
    let dump = Path::new(folder(conn)).join(format!("restore-{stamp}.dmp"));
    (ctx.say)(format!("writing the export of {orig} for Data Pump"));
    let out = async {
        dump_to_file(ctx, &r.file, &dump).await?;
        #[cfg(unix)]
        {
            let (u, g) = owner(conn)?;
            std::os::unix::fs::chown(&dump, Some(u), Some(g)).map_err(|e| e.to_string())?;
        }
        let p = ParFile::new(
            conn,
            &format!("restore-{stamp}.par"),
            &par(
                conn,
                &[
                    format!("dumpfile=restore-{stamp}.dmp"),
                    format!("schemas={orig}"),
                    format!("remap_schema={orig}:{new}"),
                ],
            )?,
        )?;
        (ctx.say)(format!("importing {orig} as {new}"));
        pump(conn, "impdp", &p.0).await
    }
    .await;
    let _ = std::fs::remove_file(&dump);
    match out {
        Ok(w) if w.is_empty() => Ok(format!("restored as schema {new}")),
        Ok(w) => Ok(format!(
            "restored as schema {new}; {} object(s) compiled with warnings (views or code \
             that name {orig} still point at it): {}",
            w.len(),
            w.join(" / ")
        )),
        Err(e) => {
            if user_exists(conn, &new).await.unwrap_or(false) {
                let _ = sqlplus(conn, &format!("DROP USER {new} CASCADE;")).await;
            }
            Err(e)
        }
    }
}

pub(crate) fn cause(low: &str) -> Option<&'static str> {
    Some(if low.contains("ora-01017") {
        "the server refused the login (user or password)"
    } else if low.contains("ora-01950") {
        "the login has no quota for Data Pump's job table: ALTER USER … QUOTA 100M ON its tablespace"
    } else if low.contains("ora-31631") || low.contains("ora-01031") || low.contains("ora-39181") {
        "the login lacks a privilege (DATAPUMP_EXP_FULL_DATABASE, DATAPUMP_IMP_FULL_DATABASE)"
    } else if low.contains("ora-39087") || low.contains("ora-29283") || low.contains("ora-39070") {
        "the directory object is missing, not granted or its folder is not writable by the server"
    } else if low.contains("ora-12541") || low.contains("ora-12514") || low.contains("ora-12154") {
        "the server or its service could not be reached (check the service name)"
    } else {
        return None;
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_connects_and_parfiles() {
        assert_eq!(schema("shop").unwrap(), "SHOP");
        assert!(schema("1x").is_err() && schema("a b").is_err());
        let c = DbConn {
            username: "mbbackup".into(),
            password: "pw".into(),
            options: [("service".into(), "FREEPDB1".into())].into(),
            ..DbConn::new(Engine::Oracle)
        };
        assert!(check(&c).is_ok());
        assert_eq!(connect(&c).unwrap(), "//localhost:1521/FREEPDB1");
        let p = par(&c, &["schemas=SHOP".into()]).unwrap();
        assert!(p.starts_with(
            "userid='mbbackup/\"pw\"@//localhost:1521/FREEPDB1'\ndirectory=MAGPIEBOX\n"
        ));
        assert!(
            check(&DbConn {
                password: "a\"b".into(),
                ..c.clone()
            })
            .is_err()
        );
        assert_eq!(
            item_of("SHOP.oracle.dmp"),
            DbItem::Database {
                name: "SHOP".into()
            }
        );
        assert_eq!(item_of("_FULL.oracle.dmp"), DbItem::Server);
        let inv = parse_inventory(
            "v|Oracle AI Database 26ai Free Release 23.26.0.0.0\np|/var/lib/magpiebox-oracle\n\
             u|SHOP|N|7340032\nu|SYS|Y|\n",
        );
        assert_eq!(inv.databases.len(), 2);
        assert!(inv.databases[1].system && inv.databases[0].bytes == Some(7_340_032));
    }
}
