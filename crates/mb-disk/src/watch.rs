//! Change notifications for the real backend (ADR-003): kernel uevents on a
//! netlink socket trigger a rescan; if the socket is unavailable (some
//! containers), fall back to polling sysfs. The hub also rescans on a slow
//! timer, so a missed event only delays detection.

use std::{
    os::fd::{AsRawFd, OwnedFd},
    time::Duration,
};

use nix::sys::socket::{
    AddressFamily, MsgFlags, NetlinkAddr, SockFlag, SockProtocol, SockType, bind, recv, socket,
};
use tokio::sync::watch;

/// Kernel uevent multicast group.
const KERNEL_GROUP: u32 = 1;
/// Let partition and filesystem probing finish before rescanning.
const DEBOUNCE: Duration = Duration::from_millis(1500);
const POLL: Duration = Duration::from_secs(2);

/// Start the watcher; the counter increases whenever block devices may have
/// changed.
pub fn spawn(sys_class_block: std::path::PathBuf) -> watch::Receiver<u64> {
    let (tx, rx) = watch::channel(0u64);
    match open_socket() {
        Ok(fd) => {
            tracing::info!("listening for block-device uevents");
            // A plain thread with blocking reads: no unsafe fd registration
            // with the async runtime, and events are rare.
            let spawned = std::thread::Builder::new()
                .name("mb-uevents".into())
                .spawn(move || netlink_thread(&fd, &tx));
            if let Err(e) = spawned {
                tracing::error!(error = %e, "could not start uevent thread");
            }
        }
        Err(e) => {
            tracing::warn!(error = %e, "uevent socket unavailable; polling {} every {}s",
                           sys_class_block.display(), POLL.as_secs());
            tokio::spawn(async move { poll_loop(&tx, &sys_class_block).await });
        }
    }
    rx
}

fn is_block_event(msg: &[u8]) -> bool {
    msg.split(|b| *b == 0).any(|f| f == b"SUBSYSTEM=block")
}

fn open_socket() -> std::io::Result<OwnedFd> {
    let fd = socket(
        AddressFamily::Netlink,
        SockType::Datagram,
        SockFlag::SOCK_CLOEXEC,
        SockProtocol::NetlinkKObjectUEvent,
    )?;
    bind(fd.as_raw_fd(), &NetlinkAddr::new(0, KERNEL_GROUP))?;
    Ok(fd)
}

fn netlink_thread(fd: &OwnedFd, tx: &watch::Sender<u64>) {
    let mut buf = vec![0u8; 16 * 1024];
    loop {
        match recv(fd.as_raw_fd(), &mut buf, MsgFlags::empty()) {
            Ok(n) if is_block_event(&buf[..n]) => {
                // Collapse a burst (disk + partitions + change events).
                std::thread::sleep(DEBOUNCE);
                while recv(fd.as_raw_fd(), &mut buf, MsgFlags::MSG_DONTWAIT).is_ok() {}
                tx.send_modify(|v| *v += 1);
                if tx.is_closed() {
                    return;
                }
            }
            Ok(_) => {}
            Err(nix::errno::Errno::EINTR) => {}
            // ENOBUFS: the kernel dropped events; rescan to be safe.
            Err(nix::errno::Errno::ENOBUFS) => tx.send_modify(|v| *v += 1),
            Err(e) => {
                tracing::error!(error = %e, "uevent socket failed; relying on periodic rescans");
                return;
            }
        }
    }
}

async fn poll_loop(tx: &watch::Sender<u64>, dir: &std::path::Path) {
    let mut last = listing(dir);
    loop {
        tokio::time::sleep(POLL).await;
        let now = listing(dir);
        if now != last {
            last = now;
            tx.send_modify(|v| *v += 1);
        }
    }
}

fn listing(dir: &std::path::Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .map(|d| {
            d.flatten()
                .map(|e| {
                    let name = e.file_name().to_string_lossy().to_string();
                    let seq = std::fs::read_to_string(e.path().join("diskseq")).unwrap_or_default();
                    format!("{name}#{}", seq.trim())
                })
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognises_block_uevents() {
        let msg = b"add@/devices/.../block/sdb\0ACTION=add\0SUBSYSTEM=block\0DEVNAME=sdb\0";
        assert!(is_block_event(msg));
        let usb = b"add@/devices/.../3-1\0ACTION=add\0SUBSYSTEM=usb\0";
        assert!(!is_block_event(usb));
    }
}
