# MagpieBox web app

The hub serves this folder at `/ui/` and `index.html` at `/` (signed-in
users; others are sent to `/login`). Release builds embed it in the binary;
debug builds read it from disk, so edits show on reload.

The app is plain JavaScript on React 18 (no build step). It talks only to
`/api/v1` and the event stream `/api/v1/events/stream`; browser sessions
send the CSRF token from `/api/v1/me` as `X-CSRF-Token`. It is the only
interface: just first-run setup, sign-in, the two-factor step and the
printable disk label are server-rendered (`templates/`), in the same design.

| File | Contents |
| --- | --- |
| `app/lib.js` | API access, live events, formatting, state mapping, form building blocks |
| `app/main.js` | Routing (`#area/id`), app shell, health evaluation |
| `app/pages-operate.js` | Overview, disks and storage, jobs and sources, schedules and policies |
| `app/pages-system.js` | Verification, snapshots and restore, sites, activity, settings |
| `app/pages-manage.js` | Forms: storage, devices, sources, policies, schedules, notifications, account, tokens, users, vault |
| `app/pages-sources.js` | Sources and the backup-job wizard |
| `app/pages-plug.js` | Plug-in assistant |
| `app/pages-sites.js` | Sites: linked hubs, pairing, sharing, actions and approvals |
| `app/pages-assure.js` | Copies: copy rules and the 3-2-1 view, the "kept offsite" switch |

| Path | What | Source | Licence |
| --- | --- | --- | --- |
| `ds/` | MagpieBox design system: components (`bundle.js`, `bundle.css`), tokens, guidelines (`DESIGN.md`) | Owner's design system, imported with `scripts/sync-design.py` | Project (AGPL-3.0) |
| `ds/tokens.css` | CSS variables, generated from `ds/tokens.json` | `scripts/sync-design.py` | Project |
| `app/` | Routing, API access, pages | this repository | Project |
| `vendor/react*.production.min.js` | React 18.3.1 UMD | npm `react`, `react-dom` 18.3.1 (registry sha512 verified) | MIT (`vendor/LICENSE-react.txt`) |
| `fonts/*.woff2` | Geist, Geist Mono (variable) | npm `geist` 1.3.1 (registry sha512 verified) | SIL OFL 1.1 (`fonts/OFL-Geist.txt`) |
| `favicon.svg` | MagpieBox favicon | design system asset | Project |

SHA-256 of the vendored files:

```
35f4f974f4b2bcd44da73963347f8952e341f83909e4498227d4e26b98f66f0d  vendor/react-dom.production.min.js
d949f1c3687aedadcedac85261865f29b17cd273997e7f6b2bfc53b2f9d4c4dd  vendor/react.production.min.js
5bc6413e82be410dc057feccee55160495b999d0fe212b7b6c6499b29b8b1e4a  fonts/GeistMono-Variable.woff2
28258d0621216948416a859d32487ab6ad1c9effa0d08795698e70be3c917630  fonts/Geist-Variable.woff2
```

## Updating the design

Export or download the design system's files, then run
`scripts/sync-design.py <folder holding project/>` and review the diff.
The script drops the Google Fonts import (the hub serves the fonts itself).
