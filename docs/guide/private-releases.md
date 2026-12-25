# Your own releases (private use)

MagpieBox can be built, released, installed and upgraded entirely from your
own machines: no GitHub Actions, no public download page. One machine (the
**build machine**, with this repository, Rust and the release signing key)
makes each release and serves it on your network as a **release server**.
Hubs install from it, check it once a day for updates and upgrade from it;
agents upgrade from their hub.

Everything a release server hands out is signed with your release key and
checked before use, by the installer, by `mbctl upgrade`, by the hubs and by
the agents. The server itself needs no secrets and can be plain HTTP.

## One-time setup (build machine)

1. Create the release key once, if you have none (`scripts/make-release-key.sh`),
   and keep an offline copy of the private key. The public key is
   `packaging/release-signing-key.pub`.
2. Write `release.local.conf` in the repository (it is git-ignored):

   ```sh
   MB_RELEASE_SERVER=http://<build machine address>:8480   # as your hubs reach it
   RELEASE_DIR=/srv/magpiebox-releases
   RELEASE_KEY_FILE=/root/magpiebox-release-key           # the private key
   # For the release test (optional):
   PVE_HOST=root@<proxmox host>
   PVE_SSH_KEY=/root/.ssh/<key>
   RT_STORAGE=local-lvm
   ```

3. Start the release server (a small read-only web server as a systemd
   service, run as a throwaway user that can read only `RELEASE_DIR`):

   ```sh
   sudo scripts/release-server.sh install 0.0.0.0:8480
   ```

   Hubs at other sites reach it over your site-to-site link; open the port
   only to your own networks.

## Making a release

1. Raise `version` in `Cargo.toml`, commit and push.
2. Run:

   ```sh
   scripts/local-release.sh                 # Linux hub + agents, Windows agent
   scripts/local-release.sh --notes NOTES.md --iso   # own notes, plus the installer ISO
   ```

   It builds from a clean, pushed `main`, signs the checksums, publishes
   `v<version>/` on the release server in one step, writes the index and
   pushes the tag `v<version>` (tags start no GitHub workflow).

The notes are your `--notes` file, else the commit subjects since the
previous release. Every release's notes end with an **Upgrading** section,
worked out from the code: whether agents and linked hubs on the previous
release keep working, and what a rollback does to the database.

Marks in the notes, read by every hub:

- `Security: <what>`: the release fixes a security problem; hubs show the
  offer as a warning.
- `Withdrawn: <why>`: added with `scripts/local-release.sh --withdraw X.Y.Z "why"`.
  Nobody is offered it any more, new installs get the release before it,
  and hubs running it warn.

## Testing a release before you announce it

```sh
scripts/release-test.sh <previous version> <new version>
```

On fresh Debian 13 and Ubuntu 24.04 containers on your Proxmox host, it
installs the previous release from the release server, backs up, lets the
hub find the new release, upgrades with `mbctl upgrade`, backs up, rolls
back, backs up again, and removes the containers. It prints PASS or FAIL for
each system (the logs are in `/var/tmp/release-test-*.log`).

## Installing a new hub

On the new machine (Debian 13 or Ubuntu 24.04):

```sh
curl -fsSLO http://<release server>:8480/install.sh
sudo bash install.sh
```

The installer published on the server already knows the server's address
and the release key. Without network access to the server, copy the
release's tarball, `SHA256SUMS` and `SHA256SUMS.sig` to the machine and run
`sudo bash install.sh --tarball magpiebox-X.Y.Z-linux-amd64.tar.gz`. The
installer ISO (`--iso`) installs from the copy on the ISO.

## Upgrading

- **Hubs** look at the release server once a day (Settings › Updates) and
  show a new release in the health list. Upgrade on the hub machine with
  `sudo mbctl upgrade` (`--check` first to see what it would do;
  `--rollback` to go back). See [Install › Upgrading](install.md).
- **Agents** are upgraded from the hub: Agents page, *Upgrade*.
- **Linked hubs**: upgrade one at a time; each version works with the one
  before it. If two linked hubs no longer fit, their link pauses until the
  older one is upgraded (`peer.paused`).

## Changing the release key

Make the new key, then publish one **handover release** with it named:

```sh
scripts/local-release.sh --next-key /path/to/new-key.pub
```

It is signed with the current key, so every installation accepts it, but
its hub, `mbctl` and agents trust only the new key from then on. Afterwards,
commit the new public key as `packaging/release-signing-key.pub`, point
`RELEASE_KEY_FILE` at the new private key, and make later releases as usual.
A hub that is further behind upgrades to the handover release first
(`sudo mbctl upgrade --version <handover version>`).

## Rebuilding a release to check it

A release can be rebuilt byte for byte from its tag. The binaries depend
only on the source, `Cargo.lock`, the Rust version in `rust-toolchain.toml`
and two build-time settings, so set those the same way:

```sh
git checkout v<version>
MB_RELEASE_SERVER=<the release server the release was built for> \
  cargo build --release --locked -p mb-hub -p mbctl -p mb-agent
sha256sum target/release/mb-hub target/release/mbctl target/release/mb-agent
```

- `MB_RELEASE_SERVER` is built into `install.sh`, `mbctl upgrade` and the
  hub's update check. It is in the release's `install.sh`
  (`RELEASE_SERVER=`).
- `MB_RELEASE_KEY` is set only for a handover release (`--next-key`).

The web UI is built in with fixed file times (rust-embed's
`deterministic-timestamps`), so the time a file was checked out does not
change the binary. Compare the results with the binaries in the release
tarball; restic is upstream's own release binary, checked against restic's
`SHA256SUMS`.

## GitHub Actions

The workflows in `.github/workflows` run only when started by hand
(Actions › Run workflow): the repository is private and its free minutes
are limited. Every change is tested on the build machine before it is
pushed.
