# Contributing to MagpieBox

Thank you for helping. Bug reports, ideas, documentation fixes and code
are all welcome.

- **A security problem?** Do not open an issue: follow
  [SECURITY.md](SECURITY.md).
- **A bug or an idea?** Open an
  [issue](https://github.com/3rfanabedi/MagpieBox/issues/new/choose) using
  one of the forms.
- **A change you want to make?** For anything larger than a small fix,
  open an issue first so we can agree on the approach before you spend
  time on it.

By taking part you agree to the [code of conduct](CODE_OF_CONDUCT.md).

## Ground rules

These come from what MagpieBox is for: keeping backups safe on small and
low-spec machines.

- **Safety over cleverness.** Anything that can destroy data (formatting,
  pruning, deleting snapshots, overwriting on restore) needs explicit state
  checks, a typed confirmation and an audit-log entry.
- **restic does the backups.** MagpieBox orchestrates restic; it does not
  reimplement encryption, deduplication or the repository format.
- **Light and leak-free.** The hub and agent must stay light on low-spec
  machines. Every child process (restic, rclone, ssh, hooks) is
  `kill_on_drop`, and no busy loops or polling where an event will do.
- **Pure logic stays pure.** Planning, retention and state machines live
  in `mb-core` / `mb-planner` without I/O, so they can be tested directly.
- **A hub is complete after the installer.** Every program the hub runs
  is listed in [`packaging/hub-tools.txt`](packaging/hub-tools.txt) with
  where it comes from, and `install.sh` installs that list on every
  install and upgrade. A feature that runs a new program adds its line in
  the same change (a pinned download also gets a `download_<name>`
  function in `install.sh`, with its checksums). The test
  `every_program_the_code_runs_is_in_the_list` (in `mb-proto`) fails until
  it is there, and CI installs the whole list on Debian 13 and Ubuntu
  24.04. Users never install anything by hand.
- **The UI uses the API.** The web app talks only to `/api/v1` and the
  event stream, so everything it does can also be scripted.
- **No secrets** (passwords, repository passwords, tokens, private keys)
  in code, tests, fixtures, logs or docs. Use `<REDACTED:description>` in
  examples. CI runs a gitleaks scan.
- **No hard-coded environments.** No host names, addresses, disk sizes or
  paths from a particular setup; use `example.lan`, `192.0.2.x` and the like.
- **Dependencies:** only licences on the allow-list in
  [`deny.toml`](deny.toml) (MIT, Apache-2.0, BSD, MPL-2.0, ISC, Unicode-3.0,
  Zlib, 0BSD). Ask in an issue before adding anything else.

## Development setup

You need `rustup`; the toolchain is pinned in
[`rust-toolchain.toml`](rust-toolchain.toml) and installs itself. For the
backup tests, install restic 0.18.0 or newer.

Before you open a pull request, run:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo deny check        # licences, RustSec advisories, sources
scripts/help-check.py   # the help keeps up with the app (docs/help)
```

Tests that touch files should also pass as an unprivileged user, because
root ignores file modes:

```sh
cargo test -p <crate> --no-run
cd /tmp && runuser -u nobody -- env HOME=/tmp <path to the test binary> <filter>
```

Where things are: see *Repository layout* in the [README](README.md). The
web app has its own notes in
[`crates/mb-hub/ui/README.md`](crates/mb-hub/ui/README.md). Design
decisions are recorded in [`docs/adr/`](docs/adr/).

## Pull requests

- Keep each pull request to one topic, with tests for new behaviour and
  updated docs (`docs/guide/`) when users will notice the change.
- **Every change users can see brings its help**: a section in
  [`docs/help/`](docs/help/README.md) that says how to use it, with a
  screenshot when a screen changed, and an entry in the app's help map for a
  new page or tab. The CI job *Help* (`scripts/help-check.py`) checks this;
  a change with nothing to explain says why in its commit message with a
  line `Help: none (<why>)`. See [writing help](docs/help/writing-help.md).
- Write commit messages in plain English: a short first line saying what
  changes, then why, if it is not obvious.
- Add a line to the *Unreleased* section of [CHANGELOG.md](CHANGELOG.md)
  for anything users will notice.
- CI runs the same checks on every pull request (for first-time
  contributors, after a maintainer approves the run).

## Licence

MagpieBox is licensed under the [GNU AGPL-3.0](LICENSE). By contributing you
agree that your contribution is licensed under the same terms.
