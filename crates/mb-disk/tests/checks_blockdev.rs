//! The disk checks on a real block device (a loop device, as root):
//!
//!   MB_TEST_BLOCKDEV=/dev/loop7 cargo test -p mb-disk --test checks_blockdev
//!
//! Skipped without it. The device is overwritten: never point it at a disk
//! that holds anything.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::Duration;

use mb_disk::{
    Filesystem,
    checks::{Check, CheckState, CheckStatus, FsTools, Runner},
};

fn wait(r: &Runner, dev: &str) -> CheckStatus {
    for _ in 0..3000 {
        let s = r.status(dev).unwrap();
        if s.state != CheckState::Running {
            return s;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("the check on {dev} did not end");
}

#[test]
fn scan_erase_and_filesystem_check_on_a_block_device() {
    let Ok(dev) = std::env::var("MB_TEST_BLOCKDEV") else {
        eprintln!("MB_TEST_BLOCKDEV not set; skipping");
        return;
    };
    let size = std::fs::read_to_string(format!(
        "/sys/class/block/{}/size",
        dev.trim_start_matches("/dev/")
    ))
    .unwrap()
    .trim()
    .parse::<u64>()
    .unwrap()
        * 512;
    let r = Runner::default();
    let tools = FsTools::default();

    // Some data, then a scan: everything readable, nothing changed.
    std::fs::write(&dev, vec![0xABu8; 1024 * 1024]).unwrap();
    r.start(&dev, size, 512, Check::SurfaceScan, &tools)
        .unwrap();
    let s = wait(&r, &dev);
    assert_eq!(s.state, CheckState::Passed, "{s:?}");
    assert_eq!(s.bytes_done, size);
    let head = std::fs::read(&dev).unwrap();
    assert!(
        head[..1024 * 1024].iter().all(|b| *b == 0xAB),
        "a scan writes nothing"
    );

    // The quick scan: a sample (all of a small device), nothing changed.
    r.start(&dev, size, 512, Check::QuickScan, &tools).unwrap();
    let s = wait(&r, &dev);
    assert_eq!(s.state, CheckState::Passed, "{s:?}");
    assert_eq!(s.bytes_done, s.total_bytes);
    assert!(s.total_bytes > 0 && s.total_bytes <= size);
    let head = std::fs::read(&dev).unwrap();
    assert!(
        head[..1024 * 1024].iter().all(|b| *b == 0xAB),
        "a quick scan writes nothing"
    );

    // The erase test: two passes, every byte zero afterwards.
    r.start(&dev, size, 512, Check::EraseTest, &tools).unwrap();
    let s = wait(&r, &dev);
    assert_eq!(s.state, CheckState::Passed, "{s:?}");
    assert_eq!((s.pass, s.passes), (2, 2));
    assert!(std::fs::read(&dev).unwrap().iter().all(|b| *b == 0));

    // A filesystem check of a fresh ext4 (on the whole device here).
    let mkfs = std::process::Command::new("/usr/sbin/mkfs.ext4")
        .args(["-q", "-F", &dev])
        .status()
        .unwrap();
    assert!(mkfs.success());
    let check = Check::Filesystem {
        part: dev.clone(),
        filesystem: Filesystem::Ext4,
        repair: false,
    };
    r.start(&dev, size, 512, check, &tools).unwrap();
    let s = wait(&r, &dev);
    assert_eq!(s.state, CheckState::Passed, "{s:?}");
    assert!(!s.output.is_empty(), "the tool's output is kept");
}
