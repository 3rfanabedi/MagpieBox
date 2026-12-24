//! Differential test: `mb_planner::retention::mark` (without guards) must
//! keep exactly what `restic forget --dry-run` keeps for the same policy.
//! Needs a real restic (see `real.rs`); restic runs with `TZ=UTC` because
//! MagpieBox buckets in UTC.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::{path::PathBuf, process::Command};

use mb_planner::retention::{Guards, Policy, Snap, mark};
use time::{Duration, OffsetDateTime, format_description::well_known::Rfc3339, macros::datetime};

fn restic_binary() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("MB_TEST_RESTIC") {
        return Some(p.into());
    }
    let sys = PathBuf::from("/usr/bin/restic");
    sys.exists().then_some(sys)
}

#[test]
fn keep_rules_match_restic_forget() {
    let Some(bin) = restic_binary() else {
        assert!(
            std::env::var("MB_REQUIRE_RESTIC").is_err(),
            "restic required"
        );
        eprintln!("restic not found; skipping");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    let src = dir.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("f"), b"x").unwrap();
    let restic = |args: &[&str]| {
        let out = Command::new(&bin)
            .env_clear()
            .env("RESTIC_PASSWORD", "differential")
            .env("TZ", "UTC")
            .env("TMPDIR", dir.path())
            .env("RESTIC_CACHE_DIR", dir.path().join("cache"))
            .arg("--repo")
            .arg(&repo)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };
    restic(&["init", "-q"]);

    // Irregular times over ~2.5 years, including several per hour/day and
    // ISO-week edge cases around new year.
    let base = datetime!(2024-12-28 10:00 UTC);
    let offsets_h: [i64; 34] = [
        0, 1, 2, 30, 31, 55, 80, 81, 82, 200, 201, 400, 700, 701, 1000, 1500, 2200, 3000, 4000,
        5000, 6000, 7000, 8000, 8001, 8760, 9000, 10000, 12000, 15000, 18000, 20000, 21000, 21001,
        21002,
    ];
    for h in offsets_h {
        let t = (base + Duration::hours(h) + Duration::minutes(h % 37))
            .format(&time::macros::format_description!(
                "[year]-[month]-[day] [hour]:[minute]:[second]"
            ))
            .unwrap();
        restic(&[
            "backup",
            "-q",
            "--host",
            "h",
            "--time",
            &t,
            src.to_str().unwrap(),
        ]);
    }
    let snaps: Vec<serde_json::Value> =
        serde_json::from_str(&restic(&["snapshots", "--json"])).unwrap();
    let ours: Vec<Snap> = snaps
        .iter()
        .map(|s| Snap {
            id: s["id"].as_str().unwrap().into(),
            repo: "r".into(),
            time: OffsetDateTime::parse(s["time"].as_str().unwrap(), &Rfc3339).unwrap(),
            complete: true,
        })
        .collect();

    let policies = [
        Policy {
            keep_last: 3,
            ..Default::default()
        },
        Policy {
            keep_daily: 5,
            keep_weekly: 4,
            ..Default::default()
        },
        Policy {
            keep_hourly: 4,
            keep_monthly: 6,
            keep_yearly: 2,
            ..Default::default()
        },
        Policy {
            keep_last: 2,
            keep_hourly: 3,
            keep_daily: 4,
            keep_weekly: 3,
            keep_monthly: 5,
            keep_yearly: 3,
        },
    ];
    let no_guards = Guards {
        keep_newest: 0,
        min_age: Duration::ZERO,
    };
    for p in policies {
        let mut args = vec!["forget".to_string(), "--dry-run".into(), "--json".into()];
        for (flag, n) in [
            ("--keep-last", p.keep_last),
            ("--keep-hourly", p.keep_hourly),
            ("--keep-daily", p.keep_daily),
            ("--keep-weekly", p.keep_weekly),
            ("--keep-monthly", p.keep_monthly),
            ("--keep-yearly", p.keep_yearly),
        ] {
            if n > 0 {
                args.push(flag.into());
                args.push(n.to_string());
            }
        }
        let a: Vec<&str> = args.iter().map(String::as_str).collect();
        let groups: Vec<serde_json::Value> = serde_json::from_str(&restic(&a)).unwrap();
        let mut theirs: Vec<String> = groups
            .iter()
            .flat_map(|g| g["keep"].as_array().cloned().unwrap_or_default())
            .map(|s| s["id"].as_str().unwrap().to_string())
            .collect();
        theirs.sort();
        let now = base + Duration::days(5 * 365);
        let mut mine: Vec<String> = mark(&p, &no_guards, now, &ours)
            .into_iter()
            .filter(|d| d.keep)
            .map(|d| d.id)
            .collect();
        mine.sort();
        assert_eq!(mine, theirs, "policy {p:?}");
    }
}
