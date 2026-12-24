//! The `.mbhub` file: one hub backup folder as a single encrypted file,
//! for the places restic does not reach (linked hubs, the local folder;
//! ADR-011).
//!
//! ```text
//! "MBHUB1\n"
//! u32 BE length, header (JSON: the manifest, readable without the code)
//! chunks: u32 BE length, 24-byte nonce, XChaCha20-Poly1305 ciphertext
//! ```
//!
//! Each chunk holds up to 1 MiB of the archive; its associated data binds
//! it to the header (SHA-256), its position and whether it is the last
//! one, so chunks cannot be reordered, dropped, swapped between files, and
//! a cut-off file is noticed. The archive is a list of records
//! `u16 path length, path, u32 mode, u64 size, contents`, ended by a zero
//! path length. Paths are relative, with no `..` and no absolute parts.

use std::{
    io::{Read, Write},
    path::{Component, Path, PathBuf},
};

use anyhow::{Context, Result, anyhow, bail, ensure};

use crate::crypto::{self, Key};

pub const MAGIC: &[u8] = b"MBHUB1\n";
const CHUNK: usize = 1 << 20;
const MAX_HEADER: u32 = 64 * 1024;

fn aad(header_hash: &[u8], index: u64, last: bool) -> Vec<u8> {
    let mut a = b"mbhub1:".to_vec();
    a.extend_from_slice(header_hash);
    a.extend_from_slice(&index.to_be_bytes());
    a.push(u8::from(last));
    a
}

/// Seals what is written into chunks.
struct Sealer<W: Write> {
    out: W,
    key: Key,
    header_hash: Vec<u8>,
    buf: Vec<u8>,
    index: u64,
}

impl<W: Write> Sealer<W> {
    fn flush_chunk(&mut self, last: bool) -> Result<()> {
        let (nonce, ct) = crypto::seal(
            &self.key,
            &aad(&self.header_hash, self.index, last),
            &self.buf,
        )?;
        let len = u32::try_from(ct.len()).context("chunk too large")?;
        self.out.write_all(&len.to_be_bytes())?;
        self.out.write_all(&nonce)?;
        self.out.write_all(&ct)?;
        self.buf.clear();
        self.index += 1;
        Ok(())
    }

    fn put(&mut self, mut data: &[u8]) -> Result<()> {
        while !data.is_empty() {
            let n = (CHUNK - self.buf.len()).min(data.len());
            self.buf.extend_from_slice(&data[..n]);
            data = &data[n..];
            if self.buf.len() == CHUNK {
                self.flush_chunk(false)?;
            }
        }
        Ok(())
    }

    fn finish(mut self) -> Result<W> {
        self.flush_chunk(true)?;
        self.out.flush()?;
        Ok(self.out)
    }
}

/// Opens chunks in order and hands out the archive.
struct Opener<R: Read> {
    inp: R,
    key: Key,
    header_hash: Vec<u8>,
    buf: Vec<u8>,
    pos: usize,
    index: u64,
    done: bool,
}

impl<R: Read> Opener<R> {
    fn next_chunk(&mut self) -> Result<()> {
        let mut len = [0u8; 4];
        self.inp
            .read_exact(&mut len)
            .map_err(|_| anyhow!("the file is cut off (its end is missing)"))?;
        let len = u32::from_be_bytes(len) as usize;
        ensure!(
            len <= CHUNK + 64,
            "the file is damaged (a chunk is too large)"
        );
        let mut nonce = [0u8; 24];
        self.inp.read_exact(&mut nonce)?;
        let mut ct = vec![0u8; len];
        self.inp
            .read_exact(&mut ct)
            .map_err(|_| anyhow!("the file is cut off"))?;
        // Try "not last" first: all chunks but one are.
        for last in [false, true] {
            if let Ok(p) = crypto::open(
                &self.key,
                &nonce,
                &aad(&self.header_hash, self.index, last),
                &ct,
            ) {
                self.buf = p.to_vec();
                self.pos = 0;
                self.index += 1;
                self.done = last;
                return Ok(());
            }
        }
        if self.index == 0 {
            bail!("wrong recovery code, or not this hub's backup");
        }
        bail!(
            "the file is damaged (chunk {} does not decrypt)",
            self.index
        )
    }

    fn take(&mut self, out: &mut [u8]) -> Result<()> {
        let mut filled = 0;
        while filled < out.len() {
            if self.pos == self.buf.len() {
                ensure!(
                    !self.done,
                    "the file is damaged (the archive ends too early)"
                );
                self.next_chunk()?;
                continue;
            }
            let n = (self.buf.len() - self.pos).min(out.len() - filled);
            out[filled..filled + n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
            self.pos += n;
            filled += n;
        }
        Ok(())
    }
}

fn files_below(root: &Path) -> Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    let mut todo = vec![root.to_path_buf()];
    while let Some(d) = todo.pop() {
        for e in std::fs::read_dir(&d).with_context(|| format!("read {}", d.display()))? {
            let e = e?;
            let t = e.file_type()?;
            if t.is_dir() {
                todo.push(e.path());
            } else if t.is_file() {
                out.push(e.path());
            }
        }
    }
    out.sort();
    Ok(out)
}

/// Write folder `dir` as an `.mbhub` file to `out`.
pub fn write<W: Write>(dir: &Path, header: &[u8], key: Key, mut out: W) -> Result<W> {
    use std::os::unix::fs::PermissionsExt;
    let hlen = u32::try_from(header.len())
        .ok()
        .filter(|l| *l <= MAX_HEADER)
        .context("header too large")?;
    out.write_all(MAGIC)?;
    out.write_all(&hlen.to_be_bytes())?;
    out.write_all(header)?;
    let mut s = Sealer {
        out,
        key,
        header_hash: crate::util::sha256(header),
        buf: Vec::with_capacity(CHUNK),
        index: 0,
    };
    for f in files_below(dir)? {
        let rel = f
            .strip_prefix(dir)?
            .to_str()
            .context("file name is not UTF-8")?
            .to_string();
        let meta = std::fs::metadata(&f)?;
        let plen = u16::try_from(rel.len()).context("path too long")?;
        s.put(&plen.to_be_bytes())?;
        s.put(rel.as_bytes())?;
        s.put(&(meta.permissions().mode() & 0o777).to_be_bytes())?;
        s.put(&meta.len().to_be_bytes())?;
        let mut file = std::fs::File::open(&f)?;
        let mut left = meta.len();
        let mut buf = vec![0u8; 64 * 1024];
        while left > 0 {
            let n = file.read(&mut buf)?;
            ensure!(n > 0, "{} shrank while it was read", f.display());
            let n = (n as u64).min(left) as usize;
            s.put(&buf[..n])?;
            left -= n as u64;
        }
    }
    s.put(&0u16.to_be_bytes())?;
    s.finish()
}

/// The header of an `.mbhub` file (no key needed).
pub fn read_header<R: Read>(inp: &mut R) -> Result<Vec<u8>> {
    let mut magic = [0u8; 7];
    inp.read_exact(&mut magic)
        .map_err(|_| anyhow!("not a MagpieBox hub backup file"))?;
    ensure!(magic == MAGIC, "not a MagpieBox hub backup file");
    let mut len = [0u8; 4];
    inp.read_exact(&mut len)?;
    let len = u32::from_be_bytes(len);
    ensure!(len <= MAX_HEADER, "the file is damaged (header too large)");
    let mut h = vec![0u8; len as usize];
    inp.read_exact(&mut h)?;
    Ok(h)
}

fn safe_rel(p: &str) -> Result<PathBuf> {
    let path = Path::new(p);
    ensure!(
        !p.is_empty() && path.components().all(|c| matches!(c, Component::Normal(_))),
        "the file holds a bad path {p:?}"
    );
    Ok(path.to_path_buf())
}

/// Unpack an `.mbhub` file into the new, empty folder `dir`. Returns the
/// header. Fails on a wrong key, any damage, or a cut-off file.
pub fn unpack<R: Read>(mut inp: R, key: Key, dir: &Path) -> Result<Vec<u8>> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let header = read_header(&mut inp)?;
    let mut o = Opener {
        inp,
        key,
        header_hash: crate::util::sha256(&header),
        buf: Vec::new(),
        pos: 0,
        index: 0,
        done: false,
    };
    o.next_chunk()?;
    loop {
        let mut plen = [0u8; 2];
        o.take(&mut plen)?;
        let plen = u16::from_be_bytes(plen) as usize;
        if plen == 0 {
            break;
        }
        let mut p = vec![0u8; plen];
        o.take(&mut p)?;
        let rel = safe_rel(std::str::from_utf8(&p).context("bad path")?)?;
        let mut mode = [0u8; 4];
        o.take(&mut mode)?;
        let mode = u32::from_be_bytes(mode) & 0o700;
        let mut size = [0u8; 8];
        o.take(&mut size)?;
        let mut left = u64::from_be_bytes(size);
        let target = dir.join(&rel);
        if let Some(parent) = target.parent() {
            crate::util::create_private_dir(parent)?;
        }
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&target)
            .with_context(|| format!("create {}", target.display()))?;
        let mut buf = vec![0u8; 64 * 1024];
        while left > 0 {
            let n = (buf.len() as u64).min(left) as usize;
            o.take(&mut buf[..n])?;
            f.write_all(&buf[..n])?;
            left -= n as u64;
        }
        f.sync_all()?;
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(mode.max(0o600)))?;
    }
    // An archive that ends right at a chunk boundary is followed by an
    // empty last chunk.
    if !o.done && o.pos == o.buf.len() {
        o.next_chunk()?;
    }
    ensure!(
        o.done && o.pos == o.buf.len(),
        "the file is damaged (data after the end of the archive)"
    );
    let mut rest = [0u8; 1];
    ensure!(
        matches!(o.inp.read(&mut rest), Ok(0)),
        "the file is damaged (data after its end)"
    );
    Ok(header)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(b: u8) -> Key {
        zeroize::Zeroizing::new([b; 32])
    }

    fn sample(dir: &Path) {
        std::fs::create_dir_all(dir.join("files/keys")).unwrap();
        std::fs::write(dir.join("manifest.json"), b"{}").unwrap();
        std::fs::write(dir.join("files/keys/ops.key"), [7u8; 32]).unwrap();
        // Larger than a chunk, so several chunks are used.
        let big: Vec<u8> = (0..(CHUNK * 2 + 123)).map(|i| (i % 251) as u8).collect();
        std::fs::write(dir.join("catalog.db"), &big).unwrap();
    }

    fn pack(dir: &Path) -> Vec<u8> {
        write(dir, br#"{"site":"x"}"#, key(1), Vec::new()).unwrap()
    }

    #[test]
    fn round_trip() {
        let t = tempfile::tempdir().unwrap();
        sample(&t.path().join("a"));
        let file = pack(&t.path().join("a"));
        assert_eq!(
            read_header(&mut file.as_slice()).unwrap(),
            br#"{"site":"x"}"#
        );
        let out = t.path().join("b");
        std::fs::create_dir(&out).unwrap();
        unpack(file.as_slice(), key(1), &out).unwrap();
        for f in ["manifest.json", "files/keys/ops.key", "catalog.db"] {
            assert_eq!(
                std::fs::read(out.join(f)).unwrap(),
                std::fs::read(t.path().join("a").join(f)).unwrap(),
                "{f}"
            );
        }
    }

    #[test]
    fn wrong_key_damage_and_cut_off_are_refused() {
        let t = tempfile::tempdir().unwrap();
        sample(&t.path().join("a"));
        let file = pack(&t.path().join("a"));
        let fresh = |n: &str| {
            let d = t.path().join(n);
            std::fs::create_dir(&d).unwrap();
            d
        };
        let e = unpack(file.as_slice(), key(2), &fresh("k")).unwrap_err();
        assert!(e.to_string().contains("wrong recovery code"), "{e}");

        let mut bad = file.clone();
        let n = bad.len();
        bad[n / 2] ^= 1;
        assert!(unpack(bad.as_slice(), key(1), &fresh("d")).is_err());

        let cut = &file[..file.len() - 100];
        assert!(unpack(cut, key(1), &fresh("c")).is_err());

        // Dropping the last chunk entirely is noticed too.
        let mut header_changed = file.clone();
        header_changed[MAGIC.len() + 5] = b'S';
        assert!(unpack(header_changed.as_slice(), key(1), &fresh("h")).is_err());

        let mut extra = file.clone();
        extra.push(0);
        assert!(unpack(extra.as_slice(), key(1), &fresh("e")).is_err());
    }

    #[test]
    fn paths_must_stay_inside() {
        assert!(safe_rel("../x").is_err());
        assert!(safe_rel("/etc/passwd").is_err());
        assert!(safe_rel("a/../../b").is_err());
        assert!(safe_rel("files/keys/ops.key").is_ok());
    }
}
