//! The link test: latency, upload and download to the hub, and optionally
//! the size of a source's paths. Short and on demand only: nothing runs in
//! the background.

use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

use mb_proto::agent::{JobResult, LinkReport, PathsSize, ProbeTask};

use crate::Agent;

const CHUNK: usize = 64 * 1024;
/// The upper limit for one direction, however fast the link.
const MAX_BYTES: u64 = 1 << 30;
const MAX_SECONDS: u32 = 30;
const SIZE_BUDGET: Duration = Duration::from_secs(60);

pub async fn run(agent: &Agent, t: ProbeTask) -> JobResult {
    let seconds = Duration::from_secs(u64::from(t.seconds.clamp(1, MAX_SECONDS)));
    match measure(agent, seconds).await {
        Ok(mut r) => {
            if !t.paths.is_empty() {
                let paths: Vec<PathBuf> = t.paths.iter().map(PathBuf::from).collect();
                r.size = tokio::task::spawn_blocking(move || tree_size(&paths, SIZE_BUDGET))
                    .await
                    .ok();
            }
            JobResult::Probe(r)
        }
        Err(e) => JobResult::Failed {
            message: format!("link test: {e:#}"),
            reason: "unreachable".into(),
        },
    }
}

async fn measure(agent: &Agent, seconds: Duration) -> anyhow::Result<LinkReport> {
    let client = agent.client();
    let ping = agent.url("/probe/ping");
    // The first request may set up the connection; it does not count.
    client.get(&ping).send().await?.error_for_status()?;
    let mut rtts = Vec::new();
    for _ in 0..5 {
        let t = Instant::now();
        client.get(&ping).send().await?.error_for_status()?;
        rtts.push(t.elapsed().as_secs_f64() * 1000.0);
    }
    rtts.sort_by(f64::total_cmp);

    // Upload: send zeros (TLS does not compress) until the time is up.
    let start = Instant::now();
    let body = futures_util::stream::unfold(0u64, move |sent| async move {
        if start.elapsed() >= seconds || sent >= MAX_BYTES {
            return None;
        }
        Some((Ok::<_, std::io::Error>(bytes_chunk()), sent + CHUNK as u64))
    });
    let resp = client
        .post(agent.url("/probe/sink"))
        .body(reqwest::Body::wrap_stream(body))
        .send()
        .await?
        .error_for_status()?;
    let received: u64 = resp.text().await?.trim().parse().unwrap_or(0);
    let up = received as f64 / start.elapsed().as_secs_f64().max(0.001);

    // Download: read until the time is up, then hang up.
    let start = Instant::now();
    let mut resp = client
        .get(agent.url(&format!("/probe/source?bytes={MAX_BYTES}")))
        .send()
        .await?
        .error_for_status()?;
    let mut got = 0u64;
    while start.elapsed() < seconds {
        match resp.chunk().await? {
            Some(c) => got += c.len() as u64,
            None => break,
        }
    }
    let down = got as f64 / start.elapsed().as_secs_f64().max(0.001);
    drop(resp);
    Ok(LinkReport {
        rtt_ms: rtts[rtts.len() / 2],
        up_bytes_per_s: up,
        down_bytes_per_s: down,
        size: None,
    })
}

fn bytes_chunk() -> Vec<u8> {
    vec![0u8; CHUNK]
}

/// Bytes and count of regular files under `paths` (symlinks not
/// followed), stopping after `budget`.
fn tree_size(paths: &[PathBuf], budget: Duration) -> PathsSize {
    let start = Instant::now();
    let mut out = PathsSize {
        complete: true,
        ..PathsSize::default()
    };
    let mut stack: Vec<PathBuf> = paths.to_vec();
    while let Some(p) = stack.pop() {
        if start.elapsed() > budget {
            out.complete = false;
            break;
        }
        let Ok(md) = std::fs::symlink_metadata(&p) else {
            continue;
        };
        if md.is_file() {
            out.bytes = out.bytes.saturating_add(md.len());
            out.files += 1;
        } else if md.is_dir()
            && let Ok(rd) = std::fs::read_dir(&p)
        {
            stack.extend(rd.filter_map(Result::ok).map(|e| e.path()));
        }
    }
    out
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn sizes_count_files_and_skip_symlinks() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir(d.path().join("sub")).unwrap();
        std::fs::write(d.path().join("a"), vec![0u8; 1000]).unwrap();
        std::fs::write(d.path().join("sub/b"), vec![0u8; 24]).unwrap();
        std::os::unix::fs::symlink("/usr", d.path().join("link")).unwrap();
        let s = tree_size(&[d.path().to_path_buf()], Duration::from_secs(10));
        assert_eq!((s.bytes, s.files, s.complete), (1024, 2, true));
        let s = tree_size(&[d.path().to_path_buf()], Duration::ZERO);
        assert!(!s.complete);
    }
}
