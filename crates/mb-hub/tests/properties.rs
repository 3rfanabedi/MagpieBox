//! Property tests (Phase 9): the hub's parsers and its own backup format.
//! Every input is either accepted or refused with an error; none panics,
//! and a damaged hub backup file is never unpacked as if it were fine.

#![allow(clippy::unwrap_used)]

use mb_hub::selfbackup::{bundle, code};
use proptest::prelude::*;

fn key(b: u8) -> mb_hub::crypto::Key {
    zeroize::Zeroizing::new([b; 32])
}

/// A small folder: (relative path, contents).
fn files() -> impl Strategy<Value = Vec<(String, Vec<u8>)>> {
    prop::collection::btree_map(
        "[a-z]{1,6}(/[a-z]{1,6}){0,2}",
        prop::collection::vec(any::<u8>(), 0..3000),
        1..6,
    )
    .prop_map(|m| {
        // A path may not be both a file and a folder.
        let names: Vec<String> = m.keys().cloned().collect();
        m.into_iter()
            .filter(|(k, _)| {
                !names
                    .iter()
                    .any(|o| o != k && o.starts_with(&format!("{k}/")))
            })
            .collect()
    })
}

fn write_tree(dir: &std::path::Path, fs: &[(String, Vec<u8>)]) {
    for (p, data) in fs {
        let f = dir.join(p);
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(f, data).unwrap();
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn hub_backup_files_round_trip(fs in files()) {
        let t = tempfile::tempdir().unwrap();
        write_tree(&t.path().join("a"), &fs);
        let file = bundle::write(&t.path().join("a"), b"{}", key(1), Vec::new()).unwrap();
        let out = t.path().join("b");
        std::fs::create_dir(&out).unwrap();
        bundle::unpack(file.as_slice(), key(1), &out).unwrap();
        for (p, data) in &fs {
            prop_assert_eq!(&std::fs::read(out.join(p)).unwrap(), data);
        }
    }

    #[test]
    fn any_damage_or_cut_is_refused(fs in files(), at in any::<prop::sample::Index>(), bit in 0u8..8, cut in any::<bool>()) {
        let t = tempfile::tempdir().unwrap();
        write_tree(&t.path().join("a"), &fs);
        let mut file = bundle::write(&t.path().join("a"), b"{}", key(1), Vec::new()).unwrap();
        let i = at.index(file.len());
        if cut {
            file.truncate(i);
        } else {
            file[i] ^= 1 << bit;
        }
        let out = t.path().join("b");
        std::fs::create_dir(&out).unwrap();
        prop_assert!(bundle::unpack(file.as_slice(), key(1), &out).is_err());
    }

    #[test]
    fn random_bytes_are_never_a_hub_backup(data in prop::collection::vec(any::<u8>(), 0..4000)) {
        let t = tempfile::tempdir().unwrap();
        let mut with_magic = bundle::MAGIC.to_vec();
        with_magic.extend_from_slice(&data);
        for d in [&data, &with_magic] {
            let out = t.path().join(format!("o{}", d.len()));
            std::fs::create_dir(&out).unwrap();
            prop_assert!(bundle::unpack(d.as_slice(), key(1), &out).is_err());
        }
    }

    #[test]
    fn recovery_codes_are_read_however_typed(lower in any::<bool>(), spaces in any::<bool>()) {
        let c = code::generate();
        let mut typed = c.to_string();
        if lower { typed = typed.to_lowercase(); }
        if spaces { typed = typed.replace('-', " "); }
        let n = code::normalize(&typed).unwrap();
        let plain = c.replace('-', "");
        prop_assert_eq!(n.as_str(), plain.as_str());
        prop_assert_eq!(code::file_key(&n), code::file_key(&code::normalize(&c).unwrap()));
    }

    #[test]
    fn other_text_is_not_a_recovery_code(s in ".{0,80}") {
        if let Some(n) = code::normalize(&s) {
            // Only something that decodes to exactly 32 bytes is accepted.
            prop_assert_eq!(data_encoding::BASE32_NOPAD.decode(n.as_bytes()).unwrap().len(), 32);
        }
    }

    #[test]
    fn snapshot_paths_never_escape(p in "(/|[a-z.]{0,3}|\\.\\.|\\x00){0,12}") {
        if let Ok(c) = mb_hub::backup::browse::clean(&p) {
            prop_assert!(c.starts_with('/'));
            prop_assert!(!c.split('/').any(|x| x == ".." || x == "."));
            prop_assert!(!c.contains('\0'));
        }
    }

    #[test]
    fn rclone_sections_are_parsed_or_refused(s in "(\\[[a-z ]{0,6}\\]|[a-z_]{1,8} ?= ?[a-z0-9]{0,8}|#.*|\n){0,10}") {
        let _ = mb_hub::storage::parse_rclone_section(&s);
    }
}
