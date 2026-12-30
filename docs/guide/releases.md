# Releases (for maintainers)

MagpieBox is released on GitHub only. Hubs check
[this repository's releases](https://github.com/3rfanabedi/MagpieBox/releases)
once a day; `install.sh` and `sudo mbctl upgrade` download from there and
nowhere else; agents upgrade from their hub. Every download is checked
against the release signature before it is used.

## The release key

Releases are signed with an SSH ed25519 key (namespace
`magpiebox-release`). The public key is
[`packaging/release-signing-key.pub`](../../packaging/release-signing-key.pub)
and is built into the hub, `mbctl`, the agents and `install.sh`.

- Create it once with `scripts/make-release-key.sh` and keep an offline
  copy of the private key.
- The private key is the secret `RELEASE_SIGNING_KEY` of the repository's
  **release** environment, which only the maintainer can approve. A
  release is never published unsigned.

## Which version

Every change is released, so every hub can upgrade to it: each one gets
the next small version (1.2.4 → 1.2.5 → 1.2.6) with its explanation in
the changelog. A new 1.x version (1.3.0, 1.4.0) is for a bigger step and
is the only kind that brings a new installer ISO; before tagging it,
point the README's *Download the installer ISO* link at it (CI checks).

## Making a release

1. Raise `version` in `Cargo.toml` (all crates follow it), run the checks
   in [CONTRIBUTING.md](../../CONTRIBUTING.md), and move the *Unreleased*
   section of [CHANGELOG.md](../../CHANGELOG.md) to `## [X.Y.Z] - date`.
   End it with an **Upgrading** part: whether agents and linked hubs on the
   previous release keep working, and what a rollback does to the database,
   and a **Help** part (`#### Help`) linking to the help section of each
   change (see [writing help](../help/writing-help.md)). Run
   `scripts/help-check.py`; remake changed screenshots with
   `scripts/help-shots.sh`.
2. Commit, push, then tag and push the tag:

   ```sh
   git tag -a vX.Y.Z -m "MagpieBox X.Y.Z" && git push origin vX.Y.Z
   ```

3. The **Release** workflow starts by itself. It refuses dependencies with
   known advisories, builds the Linux hub, `mbctl` and agents (amd64 and
   arm64), the Windows agent and, for an X.Y.0 version, the installer
   ISO, then waits for your
   approval of the **release** environment. Once approved it signs
   `SHA256SUMS` and publishes the GitHub release, with that version's
   section of the changelog as its notes.

"Run workflow" on `main` makes a draft release named `preview` instead,
for trying the files before a tag.

Marks in a release's notes, read by every hub:

- `Security: <what>` on a line of its own: the release fixes a security
  problem; hubs show the offer as a warning.
- `Withdrawn: <why>`: add it by editing the release's notes on GitHub.
  Nobody is offered that release any more, new installs get the one before
  it, and hubs running it warn.

## Changing the release key

Make the new key, then publish one **handover release**: run the Release
workflow by hand on the release's tag and give the new public key as
`next_key`. It is signed with the current key, so every installation
accepts it, but its hub, `mbctl` and agents trust only the new key from
then on. Afterwards commit the new public key as
`packaging/release-signing-key.pub` and put the new private key in the
**release** environment. A hub that is further behind upgrades to the
handover release first (`sudo mbctl upgrade --version <handover version>`).

## Rebuilding a release to check it

A release can be rebuilt byte for byte from its tag. The binaries depend
only on the source, `Cargo.lock`, the Rust version in `rust-toolchain.toml`
and, for a handover release, `MB_RELEASE_KEY`:

```sh
git checkout vX.Y.Z
cargo build --release --locked -p mb-hub -p mbctl -p mb-agent
sha256sum target/release/mb-hub target/release/mbctl target/release/mb-agent
```

The web UI is built in with fixed file times (rust-embed's
`deterministic-timestamps`), so the time a file was checked out does not
change the binary. Compare the results with the binaries in the release
tarball; restic is upstream's own release binary, checked against
restic's `SHA256SUMS`.

## Offline machines

Copy the release's tarball, `SHA256SUMS` and `SHA256SUMS.sig` from the
GitHub release to the machine and run
`sudo bash install.sh --tarball magpiebox-X.Y.Z-linux-amd64.tar.gz` (or
`sudo mbctl upgrade --tarball ...`). The signature is checked the same way.
The installer ISO installs from the copy on the ISO; only 1.x.0 releases
have one, so install from the last ISO and upgrade with the newer tarball.
