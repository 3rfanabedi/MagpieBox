# ADR-002: Data-plane transport between agents and disk repositories

- Status: Accepted
- Date: 2026-10-25
- Decided by: project owner (2026-10-25)

## Context

Agents send backup data to a restic repository on a disk mounted on a hub
(plan B.3.2). Requirements: agents authenticate with their mTLS client
certificate, each job can only write to its own repository, repositories are
append-only from the agent side, and nothing else on the network can reach the
repository. Spike S3 showed rest-server cannot verify client certificates.

## Options considered

1. **rest-server alone, TLS + per-job htpasswd credentials + pinned server
   certificate.** Simple. No client-certificate check, so a leaked per-job
   credential is enough to write while the job runs. rest-server's TLS settings
   depend on the bundled version.
2. **mb-hub terminates mTLS and reverse-proxies to rest-server on a Unix
   socket.** Agents only ever talk to mb-hub (rustls, client cert verified
   against the hub CA). mb-hub maps the authenticated agent + active job to one
   repo path and forwards to a per-job rest-server listening on a Unix socket in
   a `0700` directory, started with `--append-only --private-repos` and
   per-job htpasswd credentials (defence in depth).
3. **SSH/SFTP backend.** restic supports it, but it needs per-agent SSH keys and
   accounts, has no append-only mode without extra tooling, and duplicates the
   mTLS identity system.

## Decision (proposed)

**Option 2.** Option 1 stays as a documented fallback if the proxy proves
impractical in S4.

## Evidence

`docs/spikes/S3-restic-data-plane.md`: no client-CA option in rest-server
0.13.0/0.14.0; `--listen unix:` works with append-only enforcement;
`--private-repos` confines a user to `/<user>/…`; untrusted server certs make
restic retry indefinitely.

`docs/spikes/S4-rust-feasibility.md`: restic init/backup/check through a
rustls mTLS proxy to rest-server on a `0700` Unix socket works with no
rest-server credentials on the agent; append-only still enforced; clients
without a cert or with a foreign-CA cert are rejected in the handshake;
512 MiB backup takes the same time through the proxy as direct (~130 MiB/s).

## Consequences

- Only one TLS stack to configure and audit (rustls in mb-hub). rest-server is
  never exposed to the network.
- mb-hub carries all backup bytes for the jobs it serves. S4 showed no
  measurable overhead on loopback; real numbers come from link-quality probes
  (B.7.6).
- restic processes get `TMPDIR` set to an on-disk directory (S4 finding 3).
- Agents need `RESTIC_CACERT` pinned to the hub CA, and every restic call needs
  a watchdog timeout.
- Cross-site jobs: the agent connects to the hub that **owns** the disk (B.3.2);
  the proxy runs there.
- Release tarballs bundle pinned upstream restic and rest-server 0.14.0 per
  architecture, checksum-verified at build time.
