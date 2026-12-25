//! How a backup disk is mounted, on a real block device (a loop device, as
//! root):
//!
//!   MB_TEST_BLOCKDEV=/dev/loop7 cargo test -p mb-disk --test mount_blockdev
//!
//! Skipped without it. The device is overwritten: never point it at a disk
//! that holds anything.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::{os::unix::fs::symlink, process::Command};

use mb_disk::{Filesystem, real::RealOps};

/// A disk taken away and changed can hold symlinks where the hub writes
/// (`magpiebox/`, `magpiebox-hub/`, files inside a repository). Mounted by
/// MagpieBox, none of them is followed: every write stays on the disk.
#[tokio::test]
async fn a_symlink_planted_on_a_disk_is_never_followed() {
    let Ok(dev) = std::env::var("MB_TEST_BLOCKDEV") else {
        eprintln!("MB_TEST_BLOCKDEV not set; skipping");
        return;
    };
    let ok = Command::new("/usr/sbin/mkfs.ext4")
        .args(["-q", "-F", &dev])
        .status()
        .unwrap();
    assert!(ok.success());
    let outside = tempfile::tempdir().unwrap();
    let mnt = tempfile::tempdir().unwrap();
    let ops = RealOps::default();

    // The attacker's view: the disk mounted anywhere else, links planted.
    ops.mount(&dev, mnt.path(), Filesystem::Ext4, false)
        .await
        .unwrap();
    symlink(outside.path(), mnt.path().join("magpiebox")).unwrap();
    symlink(outside.path().join("f"), mnt.path().join("mb-catalog.json")).unwrap();
    std::fs::create_dir(mnt.path().join("real")).unwrap();
    ops.unmount(mnt.path()).await.unwrap();

    // Plugged in again and mounted for writing, as for a backup.
    ops.mount(&dev, mnt.path(), Filesystem::Ext4, false)
        .await
        .unwrap();
    let opts = std::fs::read_to_string("/proc/self/mountinfo")
        .unwrap()
        .lines()
        .find(|l| l.split_whitespace().nth(4) == mnt.path().to_str())
        .map(str::to_string)
        .unwrap();
    for o in ["nosuid", "nodev", "noexec", "nosymfollow"] {
        assert!(opts.contains(o), "{o} missing: {opts}");
    }
    let through_dir = std::fs::create_dir_all(mnt.path().join("magpiebox/repos/x"));
    let through_file = std::fs::write(mnt.path().join("mb-catalog.json"), b"{}");
    // Plain folders and files still work, and a link can still be read.
    std::fs::write(mnt.path().join("real/file"), b"data").unwrap();
    let target = std::fs::read_link(mnt.path().join("magpiebox")).unwrap();
    ops.unmount(mnt.path()).await.unwrap();

    assert!(through_dir.is_err(), "a write went through magpiebox/");
    assert!(
        through_file.is_err(),
        "a write went through mb-catalog.json"
    );
    assert_eq!(target, outside.path());
    assert_eq!(
        std::fs::read_dir(outside.path()).unwrap().count(),
        0,
        "nothing may appear outside the disk"
    );
}
