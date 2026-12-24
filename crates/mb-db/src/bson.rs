//! Just enough BSON to cut and rename a MongoDB oplog: a document as its
//! top-level elements (type, name, raw value), read and written back
//! byte for byte; only the elements MagpieBox changes are decoded.

/// One element: its type byte, name, and value bytes as stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Elem {
    pub kind: u8,
    pub name: String,
    pub raw: Vec<u8>,
}

pub(crate) const STRING: u8 = 0x02;
pub(crate) const DOCUMENT: u8 = 0x03;
pub(crate) const ARRAY: u8 = 0x04;
pub(crate) const TIMESTAMP: u8 = 0x11;

fn i32_at(b: &[u8], at: usize) -> Option<usize> {
    let v = i32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?);
    usize::try_from(v).ok()
}

fn cstring_end(b: &[u8], at: usize) -> Option<usize> {
    b.get(at..)?.iter().position(|c| *c == 0).map(|p| at + p)
}

/// The length of a value of type `kind` starting at `at`.
fn value_len(kind: u8, b: &[u8], at: usize) -> Option<usize> {
    Some(match kind {
        0x01 | 0x09 | 0x11 | 0x12 => 8,
        0x02 | 0x0D | 0x0E => 4 + i32_at(b, at)?,
        0x03 | 0x04 | 0x0F => i32_at(b, at)?,
        0x05 => 5 + i32_at(b, at)?,
        0x06 | 0x0A | 0x7F | 0xFF => 0,
        0x07 => 12,
        0x08 => 1,
        0x0B => {
            let a = cstring_end(b, at)?;
            cstring_end(b, a + 1)? + 1 - at
        }
        0x0C => 4 + i32_at(b, at)? + 12,
        0x10 => 4,
        0x13 => 16,
        _ => return None,
    })
}

/// The elements of one document (`doc` is exactly its bytes).
pub(crate) fn parse(doc: &[u8]) -> Result<Vec<Elem>, String> {
    let bad = || "a damaged BSON document".to_string();
    let total = i32_at(doc, 0).ok_or_else(bad)?;
    if total != doc.len() || total < 5 || doc[total - 1] != 0 {
        return Err(bad());
    }
    let mut out = Vec::new();
    let mut at = 4;
    while at < total - 1 {
        let kind = doc[at];
        let end = cstring_end(doc, at + 1).ok_or_else(bad)?;
        let name = String::from_utf8_lossy(&doc[at + 1..end]).into_owned();
        let len = value_len(kind, doc, end + 1).ok_or_else(bad)?;
        let raw = doc.get(end + 1..end + 1 + len).ok_or_else(bad)?.to_vec();
        out.push(Elem { kind, name, raw });
        at = end + 1 + len;
    }
    if at != total - 1 {
        return Err(bad());
    }
    Ok(out)
}

pub(crate) fn write(elems: &[Elem]) -> Vec<u8> {
    let mut out = vec![0; 4];
    for e in elems {
        out.push(e.kind);
        out.extend_from_slice(e.name.as_bytes());
        out.push(0);
        out.extend_from_slice(&e.raw);
    }
    out.push(0);
    let n = (out.len() as i32).to_le_bytes();
    out[..4].copy_from_slice(&n);
    out
}

pub(crate) fn get<'a>(elems: &'a [Elem], name: &str) -> Option<&'a Elem> {
    elems.iter().find(|e| e.name == name)
}

pub(crate) fn as_str(e: &Elem) -> Option<&str> {
    if e.kind != STRING || e.raw.len() < 5 {
        return None;
    }
    std::str::from_utf8(&e.raw[4..e.raw.len() - 1]).ok()
}

pub(crate) fn string(name: &str, s: &str) -> Elem {
    let mut raw = ((s.len() + 1) as i32).to_le_bytes().to_vec();
    raw.extend_from_slice(s.as_bytes());
    raw.push(0);
    Elem {
        kind: STRING,
        name: name.to_string(),
        raw,
    }
}

/// A BSON timestamp as (seconds, increment), which orders like the oplog.
pub(crate) fn as_ts(e: &Elem) -> Option<(u32, u32)> {
    if e.kind != TIMESTAMP {
        return None;
    }
    let v = u64::from_le_bytes(e.raw.as_slice().try_into().ok()?);
    Some(((v >> 32) as u32, v as u32))
}

/// The documents of a `.bson` file (documents one after another).
pub(crate) fn documents(b: &[u8]) -> Result<Vec<&[u8]>, String> {
    let mut out = Vec::new();
    let mut at = 0;
    while at < b.len() {
        let n = i32_at(b, at)
            .filter(|n| *n >= 5 && at + n <= b.len())
            .ok_or("a damaged BSON file")?;
        out.push(&b[at..at + n]);
        at += n;
    }
    Ok(out)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// `{ts: Timestamp(t, i), op, ns, ui: <bin>, o: {x: 1}}`
    pub(crate) fn entry(t: u32, i: u32, op: &str, ns: &str, o: Vec<Elem>) -> Vec<u8> {
        let ts = ((u64::from(t) << 32) | u64::from(i)).to_le_bytes().to_vec();
        write(&[
            string("op", op),
            string("ns", ns),
            Elem {
                kind: 0x05,
                name: "ui".into(),
                raw: [&16i32.to_le_bytes()[..], &[4], &[7u8; 16]].concat(),
            },
            Elem {
                kind: DOCUMENT,
                name: "o".into(),
                raw: write(&o),
            },
            Elem {
                kind: TIMESTAMP,
                name: "ts".into(),
                raw: ts,
            },
        ])
    }

    #[test]
    fn round_trip() {
        let x = Elem {
            kind: 0x10,
            name: "x".into(),
            raw: 1i32.to_le_bytes().to_vec(),
        };
        let re = Elem {
            kind: 0x0B,
            name: "re".into(),
            raw: b"a.*\0i\0".to_vec(),
        };
        let doc = entry(5, 2, "i", "shop.orders", vec![x, re]);
        let e = parse(&doc).unwrap();
        assert_eq!(write(&e), doc);
        assert_eq!(as_str(get(&e, "ns").unwrap()), Some("shop.orders"));
        assert_eq!(as_ts(get(&e, "ts").unwrap()), Some((5, 2)));
        let o = parse(&get(&e, "o").unwrap().raw).unwrap();
        assert_eq!(o[1].raw, b"a.*\0i\0");
        let two = [doc.clone(), doc.clone()].concat();
        assert_eq!(documents(&two).unwrap().len(), 2);
        assert!(documents(&two[..two.len() - 1]).is_err());
        assert!(parse(&doc[..doc.len() - 1]).is_err());
    }
}
