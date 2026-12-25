# Security policy

MagpieBox keeps other people's backups and the keys to them, so security
reports are welcome and handled before anything else.

## Supported versions

Security fixes go into the newest release only. Upgrade with
`sudo mbctl upgrade`.

| Version | Supported |
|---|---|
| 1.2.x (newest) | yes |
| older | no: upgrade first, then check the problem is still there |

## Reporting a vulnerability

Please do **not** open a public issue, discussion or pull request for a
security problem.

Report it privately on GitHub instead:
**[Security › Report a vulnerability](https://github.com/3rfanabedi/MagpieBox/security/advisories/new)**.
Only you and the maintainer can see the report.

A useful report says:

- the version (`mbctl --version`) and how MagpieBox was installed (install
  script, ISO or from source);
- what an attacker needs first (network access, a viewer account, an
  agent's certificate, physical access to a disk, ...);
- the steps to reproduce it, and what happens compared with what you
  expected;
- anything else that helps: logs with secrets removed, a proof of
  concept, a suggested fix.

## What happens next

1. You get an answer as soon as possible, and before anything is made
   public.
2. The problem is confirmed and rated (CVSS 3.1), and a fix is prepared in
   the private advisory. You are welcome to review it.
3. The fix ships in a new release. The advisory is then published, with
   credit to you if you want it.

## Scope

In scope: the hub (`mb-hub`, `mb-diskd`), the agents (Linux and Windows),
`mbctl`, `install.sh`, the installer ISO, the release signing and upgrade
path, and the documentation where it gives unsafe advice.

Already known and documented, so not a vulnerability by itself:

- the hub's web address uses a self-signed certificate until you trust its
  CA or install your own certificate;
- the hub service runs as root (to read and restore files of every owner),
  without mount rights or device access; disk work goes through `mb-diskd`;
- the Windows installer is not Authenticode-signed yet.

Problems in restic, rclone or other upstream tools belong to those
projects; please tell us as well if MagpieBox makes them worse or easier
to reach.

## Checking a release

Releases are signed. `install.sh` refuses any download whose `SHA256SUMS`
is not signed by the MagpieBox release key
(`SHA256:QMCjMP/c/hmlrCboJpLYy5cg/o7zzBnoJS1wRe4/wuE`, public key in
[`packaging/release-signing-key.pub`](packaging/release-signing-key.pub)).

The results of the latest security assessment are in
[`SECURITY-ASSURANCE.md`](SECURITY-ASSURANCE.md); method and findings are in
[`docs/security/assessment/`](docs/security/assessment/).
