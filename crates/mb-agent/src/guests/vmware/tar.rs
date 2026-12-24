//! The tar stream of a VMware backup: plain files in one folder, written
//! and read here because the files come from (and go back to) a datastore,
//! not a local disk. Sizes of 8 GiB and more use the GNU base-256 field,
//! which GNU tar, bsdtar and restic's own dump read.

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const BLOCK: usize = 512;

/// The 512-byte header of a regular file.
pub fn header(name: &str, size: u64, mtime: u64) -> Result<[u8; BLOCK], String> {
    let n = name.as_bytes();
    if n.is_empty() || n.len() > 100 {
        return Err(format!("{name}: file names in a backup are 1-100 bytes"));
    }
    let mut h = [0u8; BLOCK];
    h[..n.len()].copy_from_slice(n);
    octal(&mut h[100..108], 0o644);
    octal(&mut h[108..116], 0);
    octal(&mut h[116..124], 0);
    if size < 0o77_777_777_777 {
        octal(&mut h[124..136], size);
    } else {
        // Base-256: the top bit of the first byte marks it.
        h[124] = 0x80;
        h[128..136].copy_from_slice(&size.to_be_bytes());
    }
    octal(&mut h[136..148], mtime.min(0o77_777_777_777));
    h[156] = b'0';
    h[257..263].copy_from_slice(b"ustar\0");
    h[263..265].copy_from_slice(b"00");
    // The checksum is computed with its own field as spaces.
    h[148..156].fill(b' ');
    let sum: u32 = h.iter().map(|b| u32::from(*b)).sum();
    let s = format!("{sum:06o}\0 ");
    h[148..156].copy_from_slice(s.as_bytes());
    Ok(h)
}

/// A zero-padded octal number, NUL-terminated, filling `f`.
fn octal(f: &mut [u8], v: u64) {
    let s = format!("{v:0w$o}\0", w = f.len() - 1);
    f.copy_from_slice(s.as_bytes());
}

pub fn padding(size: u64) -> usize {
    let r = usize::try_from(size % BLOCK as u64).unwrap_or(0);
    if r == 0 { 0 } else { BLOCK - r }
}

/// One file into the stream: header, `size` bytes from `data`, padding.
/// Fails if `data` holds more or fewer bytes than announced (the file
/// changed while it was read).
pub async fn write_file<W, R>(
    out: &mut W,
    name: &str,
    size: u64,
    data: &mut R,
) -> Result<(), String>
where
    W: AsyncWrite + Unpin,
    R: AsyncRead + Unpin,
{
    let err = |e: std::io::Error| format!("writing the backup stream: {e}");
    out.write_all(&header(name, size, now())?)
        .await
        .map_err(err)?;
    let copied = tokio::io::copy(&mut data.take(size), out)
        .await
        .map_err(|e| format!("reading {name}: {e}"))?;
    if copied != size {
        return Err(format!(
            "{name} ended after {copied} of {size} bytes; it changed during the backup"
        ));
    }
    let mut extra = [0u8; 1];
    if data
        .read(&mut extra)
        .await
        .map_err(|e| format!("reading {name}: {e}"))?
        != 0
    {
        return Err(format!("{name} grew during the backup"));
    }
    out.write_all(&[0u8; BLOCK][..padding(size)])
        .await
        .map_err(err)
}

/// The two zero blocks that end an archive.
pub async fn finish<W: AsyncWrite + Unpin>(out: &mut W) -> Result<(), String> {
    out.write_all(&[0u8; 2 * BLOCK])
        .await
        .map_err(|e| format!("writing the backup stream: {e}"))?;
    out.flush()
        .await
        .map_err(|e| format!("writing the backup stream: {e}"))
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// A file header read back.
#[derive(Debug, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub size: u64,
    /// A regular file (directories and extended headers are skipped).
    pub file: bool,
}

/// The next header, or None at the end of the archive.
pub async fn next<R: AsyncRead + Unpin>(r: &mut R) -> Result<Option<Entry>, String> {
    let mut h = [0u8; BLOCK];
    match r.read_exact(&mut h).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(format!("reading the backup: {e}")),
    }
    if h.iter().all(|b| *b == 0) {
        return Ok(None);
    }
    let stored = parse_octal(&h[148..156]).ok_or("the backup is damaged (bad header)")?;
    let mut c = h;
    c[148..156].fill(b' ');
    let sum: u64 = c.iter().map(|b| u64::from(*b)).sum();
    if sum != stored {
        return Err("the backup is damaged (header checksum)".into());
    }
    let size = if h[124] & 0x80 != 0 {
        let mut b = [0u8; 8];
        b.copy_from_slice(&h[128..136]);
        u64::from_be_bytes(b)
    } else {
        parse_octal(&h[124..136]).ok_or("the backup is damaged (bad size)")?
    };
    let end = h[..100].iter().position(|b| *b == 0).unwrap_or(100);
    let mut name = String::from_utf8_lossy(&h[..end]).into_owned();
    // ustar's prefix field.
    if &h[257..262] == b"ustar" && h[345] != 0 {
        let pend = h[345..500].iter().position(|b| *b == 0).unwrap_or(155);
        name = format!("{}/{name}", String::from_utf8_lossy(&h[345..345 + pend]));
    }
    Ok(Some(Entry {
        name,
        size,
        file: matches!(h[156], b'0' | 0),
    }))
}

fn parse_octal(f: &[u8]) -> Option<u64> {
    let s = std::str::from_utf8(f).ok()?;
    let s = s.trim_matches(|c: char| c == '\0' || c == ' ');
    if s.is_empty() {
        return Some(0);
    }
    u64::from_str_radix(s, 8).ok()
}

/// Skip `n` bytes of the archive.
pub async fn skip<R: AsyncRead + Unpin>(r: &mut R, n: u64) -> Result<(), String> {
    let got = tokio::io::copy(&mut r.take(n), &mut tokio::io::sink())
        .await
        .map_err(|e| format!("reading the backup: {e}"))?;
    if got == n {
        Ok(())
    } else {
        Err("the backup ends too early".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn round_trip_and_gnu_tar_reads_it() {
        let mut out = Vec::new();
        write_file(&mut out, "a.vmx", 5, &mut &b"hello"[..])
            .await
            .unwrap();
        write_file(&mut out, "b-flat.vmdk", 1024, &mut &[7u8; 1024][..])
            .await
            .unwrap();
        finish(&mut out).await.unwrap();
        assert_eq!(out.len() % BLOCK, 0);

        let mut r = &out[..];
        let e = next(&mut r).await.unwrap().unwrap();
        assert_eq!((e.name.as_str(), e.size, e.file), ("a.vmx", 5, true));
        let mut buf = vec![0u8; 5];
        r.read_exact(&mut buf).await.unwrap();
        assert_eq!(buf, b"hello");
        skip(&mut r, padding(5) as u64).await.unwrap();
        let e = next(&mut r).await.unwrap().unwrap();
        assert_eq!(e.size, 1024);
        skip(&mut r, 1024).await.unwrap();
        assert!(next(&mut r).await.unwrap().is_none());

        let tar = std::path::Path::new("/usr/bin/tar");
        if tar.exists() {
            let d = tempfile::tempdir().unwrap();
            let f = d.path().join("x.tar");
            std::fs::write(&f, &out).unwrap();
            let o = std::process::Command::new(tar)
                .arg("-tvf")
                .arg(&f)
                .output()
                .unwrap();
            assert!(o.status.success());
            let list = String::from_utf8_lossy(&o.stdout);
            assert!(
                list.contains("a.vmx") && list.contains("b-flat.vmdk"),
                "{list}"
            );
        }
    }

    #[tokio::test]
    async fn short_and_long_files_fail() {
        let mut out = Vec::new();
        assert!(
            write_file(&mut out, "x", 10, &mut &b"short"[..])
                .await
                .unwrap_err()
                .contains("changed")
        );
        let mut out = Vec::new();
        assert!(
            write_file(&mut out, "x", 2, &mut &b"long"[..])
                .await
                .unwrap_err()
                .contains("grew")
        );
        assert!(header(&"n".repeat(101), 1, 0).is_err());
    }

    #[tokio::test]
    async fn big_sizes_use_base_256() {
        let size = 20u64 << 30;
        let h = header("disk-flat.vmdk", size, 0).unwrap();
        assert_eq!(h[124], 0x80);
        let e = next(&mut &h[..]).await.unwrap().unwrap();
        assert_eq!(e.size, size);
        // GNU tar reads the size back.
        let tar = std::path::Path::new("/usr/bin/tar");
        if tar.exists() {
            let d = tempfile::tempdir().unwrap();
            let f = d.path().join("h.tar");
            std::fs::write(&f, h).unwrap();
            let o = std::process::Command::new(tar)
                .arg("-tvf")
                .arg(&f)
                .output()
                .unwrap();
            let list = String::from_utf8_lossy(&o.stdout);
            assert!(list.contains("21474836480"), "{list}");
        }
    }
}
