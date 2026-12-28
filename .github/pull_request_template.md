## What and why

<!-- What does this change, and why? Link the issue: "Fixes #123". -->

## How it was tested

<!-- Commands run, new tests, manual checks. -->

## Checklist

- [ ] `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` pass
- [ ] `cargo deny check` passes (new dependencies use an allowed licence)
- [ ] A new program the hub runs is in `packaging/hub-tools.txt` (install.sh installs it on every hub; no manual install step for users)
- [ ] New behaviour has tests; anything destructive needs a typed confirmation and an audit entry
- [ ] Docs (`docs/guide/`) and `CHANGELOG.md` (*Unreleased*) are updated if users will notice
- [ ] No secrets, host names or addresses from a real setup
