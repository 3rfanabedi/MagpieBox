# restic 0.18.0 golden fixtures

Real output captured on 2026-10-25 (spike S3, `docs/spikes/S3-restic-data-plane.md`).
Each scenario has its stdout/stderr and an `.exit` file with the exit code.
Progress `status` lines in `backup-partial.stdout.jsonl` were trimmed to the first
and last. No secrets: repo passwords were passed via files.

| Scenario | Exit |
|---|---|
| `backup-partial` — one unreadable file | 3 |
| `snapshots` | 0 |
| `forget-prune` — `--keep-last 1 --prune` | 0 |
| `check-ok` | 0 |
| `check-damaged` — `--read-data` with a corrupted pack | 1 |
| `repo-missing` | 10 |
| `wrong-password` | 12 |
