# F-012 Known-vulnerable dependencies and an old bundled restic

**Status: fixed in 1.2.1, not yet re-tested on a live hub.** `cargo update` (lettre 0.11.26, serde_json 1.0.157, cookie 0.18.4, url 2.5.9, rustix 1.1.7) and ed25519-dalek 3.0 (curve25519-dalek 5.1); `cargo deny check` passes. Releases bundle restic 0.20.0 (Go 1.27.4), and the release build refuses to run while `cargo deny check advisories` fails (since 1.2.3 in the Release workflow). Found in the 1.2.0 re-test. These advisories were published after the 0.9.0 check.

- **Test:** SUP-01
- **Component:** C8 delivery, supply chain (Cargo.lock, bundled restic)
- **Position:** — (build)
- **Severity:** Medium. CVSS 3.1 AV:N/AC:H/PR:N/UI:N/S:U/C:L/I:L/A:N = 4.8, scored for the most relevant item (lettre STARTTLS response injection: an attacker on the path to the mail server).

## What
`cargo deny check advisories` on the v1.2.0 tag reports 18 RustSec advisories.
Each has a fixed version available through `cargo update`:

| Crate (in 1.2.0) | Advisories | Reachable in MagpieBox? |
|---|---|---|
| lettre 0.11.23 | 10, incl. STARTTLS response injection, SMTP command injection via bare CR/LF, unbounded reply buffering | yes: e-mail notifications |
| serde_json 1.0.154 | 3, incl. stack overflow on deeply nested input | tested live: a 1.8 MB nested body to unauthenticated endpoints got 422, the hub stayed up |
| cookie 0.18.2 | nonce reuse after fork | no: the hub does not fork after start |
| url 2.5.8 | blob: origin | no |
| curve25519-dalek | AVX-512 backend | not the default backend |
| rustix | xattr handling | not reachable |

`trivy` on the release tarball: the bundled restic 0.18.0 was built with Go 1.24.1,
which has 125 known Go CVEs, 2 of them critical (crypto/tls, grpc). restic 0.20.0 is current.

## Fix (suggested)
`cargo update` (lettre ≥ 0.11.26, serde_json ≥ 1.0.157, cookie ≥ 0.18.4, rustix ≥ 1.1.7),
bundle a current restic built with a current Go, and run `cargo deny check advisories`
plus `trivy` in the release workflow so a release cannot ship with a known advisory.
