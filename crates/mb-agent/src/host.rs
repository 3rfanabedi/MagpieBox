//! What the agent tells the hub about this machine.

use std::path::Path;

use mb_proto::agent::HostInfo;

/// Programs whose presence means a platform is installed.
const PLATFORMS: &[(&str, &[&str])] = &[
    (
        "proxmox",
        &["/usr/bin/pveversion", "/usr/sbin/pct", "/usr/sbin/qm"],
    ),
    ("libvirt", &["/usr/bin/virsh"]),
    ("incus", &["/usr/bin/incus"]),
    ("lxd", &["/snap/bin/lxc", "/usr/bin/lxd"]),
    ("lxc", &["/usr/bin/lxc-ls"]),
    ("docker", &["/usr/bin/docker"]),
    ("podman", &["/usr/bin/podman"]),
    ("xcpng", &["/opt/xensource/bin/xe", "/usr/bin/xe"]),
    ("hyperv", &[r"C:\Windows\System32\vmms.exe"]),
    (
        "virtualbox",
        &["/usr/bin/VBoxManage", "/usr/local/bin/VBoxManage"],
    ),
];

#[cfg(unix)]
async fn system() -> (String, String) {
    let hostname = std::fs::read_to_string("/proc/sys/kernel/hostname")
        .map(|h| h.trim().to_string())
        .unwrap_or_default();
    let os_release = std::fs::read_to_string("/etc/os-release")
        .ok()
        .and_then(|s| {
            s.lines()
                .find_map(|l| l.strip_prefix("PRETTY_NAME="))
                .map(|v| v.trim_matches('"').to_string())
        })
        .unwrap_or_default();
    (hostname, os_release)
}

/// The computer name, and e.g. "Windows Server 2025 Standard Evaluation
/// 24H2 (26100)" from the registry.
#[cfg(windows)]
async fn system() -> (String, String) {
    let hostname = std::env::var("COMPUTERNAME").unwrap_or_default();
    let mut cmd = tokio::process::Command::new(r"C:\Windows\System32\reg.exe");
    cmd.args([
        "query",
        r"HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion",
    ])
    .stdin(std::process::Stdio::null())
    .kill_on_drop(true);
    crate::os::own_group(&mut cmd);
    let out = tokio::time::timeout(std::time::Duration::from_secs(10), cmd.output())
        .await
        .ok()
        .and_then(Result::ok)
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    let value = |name: &str| {
        out.lines().find_map(|l| {
            let mut f = l.split_whitespace();
            (f.next() == Some(name) && f.next() == Some("REG_SZ"))
                .then(|| f.collect::<Vec<_>>().join(" "))
        })
    };
    let os_release = match (
        value("ProductName"),
        value("DisplayVersion"),
        value("CurrentBuild"),
    ) {
        (Some(p), Some(v), Some(b)) => format!("{p} {v} ({b})"),
        (Some(p), _, Some(b)) => format!("{p} ({b})"),
        (Some(p), _, _) => p,
        _ => String::new(),
    };
    (hostname, os_release)
}

pub async fn info(restic: &Path) -> HostInfo {
    let (hostname, os_release) = system().await;
    let mut cmd = tokio::process::Command::new(restic);
    mb_restic::clean_env(&mut cmd)
        .arg("version")
        .kill_on_drop(true);
    let version = cmd.output();
    let restic_version = tokio::time::timeout(std::time::Duration::from_secs(10), version)
        .await
        .ok()
        .and_then(Result::ok)
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .and_then(|s| s.split_whitespace().nth(1).map(str::to_string));
    let platforms = PLATFORMS
        .iter()
        .filter(|(_, bins)| bins.iter().any(|b| Path::new(b).exists()))
        .map(|(p, _)| p.to_string())
        .collect();
    HostInfo {
        hostname,
        os: std::env::consts::OS.to_string(),
        arch: std::env::consts::ARCH.to_string(),
        os_release,
        agent_version: env!("CARGO_PKG_VERSION").to_string(),
        restic_version,
        platforms,
        protocol: mb_proto::agent::PROTOCOL,
        upgrade: None,
    }
}
