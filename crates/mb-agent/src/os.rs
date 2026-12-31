//! What differs between Linux and Windows: private files and folders,
//! file systems and their free space, and ending a child with everything
//! it started.

use std::{fs::File, io, path::Path};

use mb_proto::guest::Mount;

/// A folder only the agent's user (Linux) or SYSTEM and Administrators
/// (Windows) can open.
#[cfg(unix)]
pub fn private_dir(dir: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(dir)?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
}

/// A folder only the agent's user (Linux) or SYSTEM and Administrators
/// (Windows) can open.
#[cfg(windows)]
pub fn private_dir(dir: &Path) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    // SIDs, not names: group names are translated on non-English Windows.
    let st = quiet(std::process::Command::new("icacls.exe"))
        .arg(dir)
        .args([
            "/inheritance:r",
            "/grant:r",
            "*S-1-5-18:(OI)(CI)F",
            "*S-1-5-32-544:(OI)(CI)F",
        ])
        .status()?;
    if st.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "icacls {} failed ({st})",
            dir.display()
        )))
    }
}

/// Create a new file only the agent can read (inside a [`private_dir`] on
/// Windows, whose permissions it inherits).
pub fn create_private(path: &Path) -> io::Result<File> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    o.open(path)
}

/// No console window for a child of the service.
#[cfg(windows)]
pub fn quiet(mut cmd: std::process::Command) -> std::process::Command {
    use std::os::windows::process::CommandExt;
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd
}

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Start `cmd` in its own process group (Linux), so [`kill_group`] ends
/// what it started too; no window on Windows.
pub fn own_group(cmd: &mut tokio::process::Command) {
    #[cfg(unix)]
    cmd.process_group(0);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
}

/// End the process `pid` and everything it started.
pub fn kill_group(pid: u32) {
    #[cfg(unix)]
    if let Ok(g) = i32::try_from(pid) {
        let _ = nix::sys::signal::killpg(
            nix::unistd::Pid::from_raw(g),
            nix::sys::signal::Signal::SIGKILL,
        );
    }
    #[cfg(windows)]
    mb_restic::kill_tree(pid);
}

/// Real file systems (no /proc, /sys, snaps, tmpfs).
// statvfs field types differ between 32- and 64-bit targets.
#[cfg(unix)]
#[allow(clippy::useless_conversion)]
pub fn mounts() -> Vec<Mount> {
    const REAL: &[&str] = &[
        "ext2", "ext3", "ext4", "xfs", "btrfs", "zfs", "vfat", "exfat", "ntfs", "ntfs3", "f2fs",
        "nfs", "nfs4", "cifs", "smb3", "fuseblk", "bcachefs",
    ];
    let Ok(text) = std::fs::read_to_string("/proc/self/mounts") else {
        return Vec::new();
    };
    let mut out: Vec<Mount> = Vec::new();
    for line in text.lines() {
        let f: Vec<&str> = line.split_whitespace().collect();
        let (Some(dev), Some(path), Some(fs)) = (f.first(), f.get(1), f.get(2)) else {
            continue;
        };
        let path = path.replace("\\040", " ");
        if !REAL.contains(fs)
            || ["/proc", "/sys", "/dev", "/run", "/snap", "/boot/efi"]
                .iter()
                .any(|p| path.starts_with(p) && path != "/")
            || out.iter().any(|m| m.path == path)
        {
            continue;
        }
        let Ok(st) = nix::sys::statvfs::statvfs(path.as_str()) else {
            continue;
        };
        let block = u64::from(st.fragment_size());
        let total = u64::from(st.blocks()) * block;
        let free = u64::from(st.blocks_free()) * block;
        out.push(Mount {
            path,
            fs_type: (*fs).to_string(),
            device: (*dev).to_string(),
            used_bytes: total.saturating_sub(free),
            total_bytes: total,
        });
    }
    out
}

/// Local and network drives (`C:\`, `D:\`, …) with a file system.
#[cfg(windows)]
pub fn mounts() -> Vec<Mount> {
    win::drives()
}

/// Bytes free for the agent on the file system holding `path`.
#[cfg(unix)]
#[allow(clippy::useless_conversion)]
pub fn free_bytes(path: &Path) -> Option<u64> {
    let st = nix::sys::statvfs::statvfs(path).ok()?;
    Some(u64::from(st.blocks_available()) * u64::from(st.fragment_size()))
}

/// Bytes free for the agent on the file system holding `path`.
#[cfg(windows)]
pub fn free_bytes(path: &Path) -> Option<u64> {
    win::space(path).map(|(free, _)| free)
}

/// Give the agent's systemd service its soft memory limit when it has none
/// yet (agents installed before 1.2.10: an upgrade replaces only the
/// program). `systemctl daemon-reload` applies it to the running service.
/// Only for the service the installer made; an existing drop-in, ours or
/// the admin's own, is left alone.
#[cfg(target_os = "linux")]
pub fn limit_memory() {
    use mb_proto::agent::{MEMORY_DROPIN, MEMORY_DROPIN_PATH};
    use std::os::unix::fs::PermissionsExt;
    let dropin = std::path::Path::new(MEMORY_DROPIN_PATH);
    let under_systemd = std::env::var_os("INVOCATION_ID").is_some()
        && std::path::Path::new("/run/systemd/system").exists()
        && std::path::Path::new("/etc/systemd/system/mb-agent.service").exists();
    if !under_systemd || dropin.exists() {
        return;
    }
    let wrote = (|| -> std::io::Result<()> {
        let dir = dropin.parent().unwrap_or(std::path::Path::new("/"));
        std::fs::create_dir_all(dir)?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o755))?;
        std::fs::write(dropin, MEMORY_DROPIN)?;
        std::fs::set_permissions(dropin, std::fs::Permissions::from_mode(0o644))
    })();
    if let Err(e) = wrote {
        tracing::warn!("could not set the agent's memory limit: {e}");
        return;
    }
    match std::process::Command::new("systemctl")
        .arg("daemon-reload")
        .status()
    {
        Ok(s) if s.success() => tracing::info!("memory limit set ({MEMORY_DROPIN_PATH})"),
        Ok(s) => tracing::warn!("systemctl daemon-reload: {s}"),
        Err(e) => tracing::warn!("systemctl daemon-reload: {e}"),
    }
}

/// Put the agent into a job object that ends every process it started
/// when the agent ends, crashed or not (Windows has no control group for
/// a service), and give way to the machine's real work: below-normal
/// priority, which restic and hooks inherit. Nothing to do on Linux: the
/// systemd unit does both (control group, `Nice=10`).
pub fn contain_children() {
    #[cfg(windows)]
    if let Err(e) = win::kill_children_with_me() {
        tracing::warn!("could not tie child processes to the agent: {e}");
    }
    #[cfg(windows)]
    win::lower_priority();
}

/// The only Windows API calls MagpieBox makes itself; everything else goes
/// through the standard library, tokio or a command.
#[cfg(windows)]
#[allow(unsafe_code)]
mod win {
    use std::{os::windows::ffi::OsStrExt, path::Path};

    use mb_proto::guest::Mount;
    use windows_sys::Win32::{
        Storage::FileSystem::{
            GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW,
        },
        System::{
            JobObjects::{
                AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_BREAKAWAY_OK,
                JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
                JobObjectExtendedLimitInformation, SetInformationJobObject,
            },
            Threading::{BELOW_NORMAL_PRIORITY_CLASS, GetCurrentProcess, SetPriorityClass},
        },
    };

    const DRIVE_REMOVABLE: u32 = 2;
    const DRIVE_FIXED: u32 = 3;
    const DRIVE_REMOTE: u32 = 4;

    fn wide(p: &Path) -> Vec<u16> {
        p.as_os_str().encode_wide().chain(Some(0)).collect()
    }

    pub fn kill_children_with_me() -> Result<(), String> {
        // SAFETY: plain Win32 calls with valid arguments. The job handle is
        // deliberately never closed: it lives as long as the process, and
        // closing it (at exit or crash) is what ends the children.
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() {
                return Err(std::io::Error::last_os_error().to_string());
            }
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            // BREAKAWAY_OK: only a child started with
            // CREATE_BREAKAWAY_FROM_JOB leaves (the upgrade guard, which must
            // outlive the agent it replaces); restic and hooks stay in.
            info.BasicLimitInformation.LimitFlags =
                JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_BREAKAWAY_OK;
            let size = u32::try_from(std::mem::size_of_val(&info)).unwrap_or(0);
            if SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                std::ptr::from_ref(&info).cast(),
                size,
            ) == 0
                || AssignProcessToJobObject(job, GetCurrentProcess()) == 0
            {
                return Err(std::io::Error::last_os_error().to_string());
            }
        }
        Ok(())
    }

    pub fn lower_priority() {
        // SAFETY: the pseudo handle of this process and a valid class.
        let _ = unsafe { SetPriorityClass(GetCurrentProcess(), BELOW_NORMAL_PRIORITY_CLASS) };
    }

    /// (free for the caller, total) bytes.
    pub fn space(path: &Path) -> Option<(u64, u64)> {
        let w = wide(path);
        let (mut free, mut total) = (0u64, 0u64);
        // SAFETY: `w` is NUL-terminated and outlives the call; the out
        // pointers are valid u64s.
        let ok =
            unsafe { GetDiskFreeSpaceExW(w.as_ptr(), &mut free, &mut total, std::ptr::null_mut()) };
        (ok != 0).then_some((free, total))
    }

    fn fs_name(root: &Path) -> Option<String> {
        let w = wide(root);
        let mut name = [0u16; 64];
        // SAFETY: `w` is NUL-terminated; `name` is a valid buffer of the
        // length given; the other out parameters are optional (null).
        let ok = unsafe {
            GetVolumeInformationW(
                w.as_ptr(),
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                name.as_mut_ptr(),
                u32::try_from(name.len()).unwrap_or(0),
            )
        };
        (ok != 0).then(|| {
            let n = name.iter().position(|c| *c == 0).unwrap_or(name.len());
            String::from_utf16_lossy(&name[..n])
        })
    }

    pub fn drives() -> Vec<Mount> {
        // SAFETY: no arguments.
        let mask = unsafe { GetLogicalDrives() };
        let mut out = Vec::new();
        for (i, letter) in ('A'..='Z').enumerate() {
            if mask & (1 << i) == 0 {
                continue;
            }
            let root = format!("{letter}:\\");
            let w = wide(Path::new(&root));
            // SAFETY: `w` is NUL-terminated and outlives the call.
            let kind = unsafe { GetDriveTypeW(w.as_ptr()) };
            if ![DRIVE_FIXED, DRIVE_REMOTE, DRIVE_REMOVABLE].contains(&kind) {
                continue;
            }
            let (Some(fs), Some((free, total))) =
                (fs_name(Path::new(&root)), space(Path::new(&root)))
            else {
                continue;
            };
            out.push(Mount {
                device: root.trim_end_matches('\\').to_string(),
                path: root,
                fs_type: fs.to_ascii_lowercase(),
                used_bytes: total.saturating_sub(free),
                total_bytes: total,
            });
        }
        out
    }
}
