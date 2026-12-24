//! The disk helper's protocol and the hub's client (ADR-012).
//!
//! The hub runs without mount rights. For the few operations that need
//! them it sends one JSON line to `mb-diskd` over a root-only Unix socket
//! and reads one JSON line back. The server, which checks every request
//! itself, is [`crate::diskd`].

use std::{
    io::{BufRead, Write},
    path::{Path, PathBuf},
    time::Duration,
};

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};

use crate::{DiskError, Filesystem, FormatOptions, smart::SmartReport};

/// Where `mb-diskd.service` listens.
pub const DEFAULT_SOCKET: &str = "/run/magpiebox-diskd/diskd.sock";

/// Longest request or reply line (an rclone config travels in a reply).
pub const MAX_LINE: usize = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    Ping,
    /// Ask udev to look at the USB disks again (a disk that was read
    /// before it was ready, or a probe that failed).
    Reprobe,
    Format {
        disk: String,
        filesystem: Filesystem,
        label: String,
        fs_uuid: String,
    },
    Mount {
        part: String,
        dir: PathBuf,
        filesystem: Filesystem,
        read_only: bool,
    },
    Remount {
        dir: PathBuf,
        read_only: bool,
    },
    Unmount {
        dir: PathBuf,
        lazy: bool,
    },
    PowerOff {
        disk: String,
    },
    Smart {
        disk: String,
        preferred: Option<String>,
    },
    MountShare {
        kind: ShareKind,
        what: String,
        dir: PathBuf,
        options: String,
    },
    RcloneMount {
        remote: String,
        config: PathBuf,
        dir: PathBuf,
    },
    /// The drive's own SMART self-test.
    SelfTest {
        disk: String,
        preferred: Option<String>,
        long: bool,
    },
    /// Disk checks (crate::checks): start, read the status, stop.
    CheckStart {
        disk: String,
        check: crate::checks::Check,
    },
    CheckStatus {
        disk: String,
    },
    CheckStop {
        disk: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShareKind {
    Nfs,
    Cifs,
}

impl ShareKind {
    pub fn fstype(self) -> &'static str {
        match self {
            ShareKind::Nfs => "nfs",
            ShareKind::Cifs => "cifs",
        }
    }
}

/// One reply. `kind` keeps the hub's error handling the same as with the
/// in-process backend (`still_mounted`, `tool`, ...).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Reply {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<serde_json::Value>,
}

impl Reply {
    pub fn ok(value: Option<serde_json::Value>) -> Reply {
        Reply {
            ok: true,
            value,
            ..Reply::default()
        }
    }

    pub fn err(e: &DiskError) -> Reply {
        let (kind, tool) = match e {
            DiskError::Tool { tool, .. } => ("tool", Some(tool.clone())),
            DiskError::Io(_) => ("io", None),
            DiskError::StillMounted(_) => ("still_mounted", None),
            DiskError::Smart(_) => ("smart", None),
            DiskError::Invalid(_) => ("invalid", None),
        };
        let message = match e {
            DiskError::Tool { message, .. } => message.clone(),
            DiskError::Io(m)
            | DiskError::StillMounted(m)
            | DiskError::Smart(m)
            | DiskError::Invalid(m) => m.clone(),
        };
        Reply {
            ok: false,
            kind: Some(kind.into()),
            tool,
            error: Some(message),
            value: None,
        }
    }

    fn into_result(self) -> Result<Option<serde_json::Value>, DiskError> {
        if self.ok {
            return Ok(self.value);
        }
        let m = self
            .error
            .unwrap_or_else(|| "the disk helper refused".into());
        Err(match self.kind.as_deref() {
            Some("tool") => DiskError::Tool {
                tool: self.tool.unwrap_or_default(),
                message: m,
            },
            Some("io") => DiskError::Io(m),
            Some("still_mounted") => DiskError::StillMounted(m),
            Some("smart") => DiskError::Smart(m),
            _ => DiskError::Invalid(m),
        })
    }
}

/// How long the hub waits for one operation.
fn timeout(req: &Request) -> Duration {
    match req {
        Request::Format { .. } => Duration::from_secs(35 * 60),
        Request::Ping => Duration::from_secs(5),
        Request::Reprobe => Duration::from_secs(90),
        _ => Duration::from_secs(6 * 60),
    }
}

/// The hub's side: one connection per request.
#[derive(Debug, Clone)]
pub struct Client {
    socket: PathBuf,
}

impl Client {
    pub fn new(socket: impl Into<PathBuf>) -> Client {
        Client {
            socket: socket.into(),
        }
    }

    pub fn socket(&self) -> &Path {
        &self.socket
    }

    /// The helper is installed and listening (checked at start-up).
    pub fn present(&self) -> bool {
        self.socket.exists()
    }

    pub async fn call(&self, req: &Request) -> Result<Option<serde_json::Value>, DiskError> {
        let line = encode(req)?;
        let unreachable =
            |e: std::io::Error| DiskError::Io(format!("the disk helper (mb-diskd): {e}"));
        let exchange = async {
            let s = tokio::net::UnixStream::connect(&self.socket)
                .await
                .map_err(unreachable)?;
            let (r, mut w) = s.into_split();
            w.write_all(&line).await.map_err(unreachable)?;
            w.shutdown().await.map_err(unreachable)?;
            let mut r = tokio::io::BufReader::new(r).take(MAX_LINE as u64);
            let mut buf = String::new();
            r.read_line(&mut buf).await.map_err(unreachable)?;
            decode(&buf)
        };
        tokio::time::timeout(timeout(req), exchange)
            .await
            .map_err(|_| {
                DiskError::Io("the disk helper (mb-diskd) did not answer in time".into())
            })?
    }

    /// For `Drop` handlers that cannot await (a lazy unmount).
    pub fn call_blocking(&self, req: &Request) -> Result<Option<serde_json::Value>, DiskError> {
        let line = encode(req)?;
        let io = |e: std::io::Error| DiskError::Io(format!("the disk helper (mb-diskd): {e}"));
        let mut s = std::os::unix::net::UnixStream::connect(&self.socket).map_err(io)?;
        s.set_read_timeout(Some(timeout(req))).map_err(io)?;
        s.set_write_timeout(Some(Duration::from_secs(10)))
            .map_err(io)?;
        s.write_all(&line).map_err(io)?;
        s.shutdown(std::net::Shutdown::Write).map_err(io)?;
        let mut buf = String::new();
        std::io::BufReader::new(std::io::Read::take(s, MAX_LINE as u64))
            .read_line(&mut buf)
            .map_err(io)?;
        decode(&buf)
    }

    pub async fn format(&self, disk: &str, opts: &FormatOptions) -> Result<String, DiskError> {
        let v = self
            .call(&Request::Format {
                disk: disk.into(),
                filesystem: opts.filesystem,
                label: opts.label.clone(),
                fs_uuid: opts.fs_uuid.clone(),
            })
            .await?;
        v.and_then(|v| v.as_str().map(str::to_string))
            .ok_or_else(|| DiskError::Invalid("the disk helper did not name the partition".into()))
    }

    pub async fn smart(
        &self,
        disk: &str,
        preferred: Option<&str>,
    ) -> Result<SmartReport, DiskError> {
        let v = self
            .call(&Request::Smart {
                disk: disk.into(),
                preferred: preferred.map(str::to_string),
            })
            .await?
            .ok_or_else(|| DiskError::Smart("no report".into()))?;
        serde_json::from_value(v).map_err(|e| DiskError::Smart(e.to_string()))
    }
}

fn encode(req: &Request) -> Result<Vec<u8>, DiskError> {
    let mut line = serde_json::to_vec(req).map_err(|e| DiskError::Invalid(e.to_string()))?;
    line.push(b'\n');
    Ok(line)
}

fn decode(line: &str) -> Result<Option<serde_json::Value>, DiskError> {
    if line.is_empty() {
        return Err(DiskError::Io(
            "the disk helper (mb-diskd) closed the connection".into(),
        ));
    }
    serde_json::from_str::<Reply>(line)
        .map_err(|e| DiskError::Io(format!("the disk helper's reply: {e}")))?
        .into_result()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_and_errors_round_trip() {
        let r = Request::Mount {
            part: "/dev/sdb1".into(),
            dir: "/run/magpiebox/mnt/x".into(),
            filesystem: Filesystem::Ext4,
            read_only: true,
        };
        let s = serde_json::to_string(&r).unwrap();
        assert!(s.contains(r#""op":"mount""#), "{s}");
        assert_eq!(serde_json::from_str::<Request>(&s).unwrap(), r);
        // Unknown fields are refused: the helper reads exactly this shape.
        assert!(
            serde_json::from_str::<Request>(r#"{"op":"unmount","dir":"/x","lazy":true,"x":1}"#)
                .is_err()
        );
        for e in [
            DiskError::StillMounted("/x".into()),
            DiskError::Tool {
                tool: "mount".into(),
                message: "busy".into(),
            },
        ] {
            let back = Reply::err(&e).into_result().unwrap_err();
            assert_eq!(back.to_string(), e.to_string());
        }
    }
}
