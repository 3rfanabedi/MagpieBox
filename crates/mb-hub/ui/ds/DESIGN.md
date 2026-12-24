MagpieBox is a self-hosted control plane for backups to offline external HDDs, online storage and linked sites. Its readers are system administrators, DevOps engineers and infrastructure architects. The interface should feel like a premium observability console: precise, calm, information-dense and trustworthy. It must never feel like a generic admin template. Tagline: **Your data. Safely tucked away.**

## Principles

1. **State before decoration.** Every pixel either reports operational state or helps someone act on it. Never add a chart just to fill a gap.
2. **Hierarchy through the grid.** Card size shows importance: Infrastructure health and Backup operations are large, Storage and Disk inventory medium, Verification, Schedule, Catalogue and Sites small.
3. **Never overstate certainty.** Label what is live and what is last known. An offline disk is never shown as accessible. A cached remote site is shown as stale. Sample data is labelled as sample data.
4. **Backup is not verification.** A job that succeeded (green check) is a different fact from data that was read back and verified (cyan shield). The two never share a colour or an icon.
5. **Explain failures and offer the fix.** Each failure gives the cause in plain words, the exit code or log line, and an action button.

## Voice and content

- Use sentence case for labels and buttons: "Run backup", "Open job", "Prune 9 snapshots". Never write "Run Backup".
- Keep sentences short and declarative: "MBX-03 must be connected before 16:00Z." Don't write "Oops", don't use exclamation marks, don't use emoji.
- Name the object: the disk ID, repository path, job ID or site. Write "Backup failed: pg-prod → MBX-02", not "A job failed".
- Use UTC timestamps with a trailing `Z` in mono (`14:32:07Z`). Pair them with a relative time where it helps: "in 1 h 28 m", "seen 9 d ago".
- Use decimal units: `19.0 TB`, `212 GB`, `118 MB/s`. Mark last-known values with `*` and explain it in a note.

## Brand

- The **mark** is a geometric magpie perched on a shelf inside a rounded box (see `assets/Logos`). The magpie collects valuable things; the box keeps them put away. Use `magpiebox-mark.svg` on dark UI, `magpiebox-mark-teal.svg` on light UI, `magpiebox-mark-mono.svg` for print, and `favicon.svg` for the browser tab.
- The **wordmark** is "Magpie**Box**" in Geist 600 with tight tracking; "Box" is set in `text-2`. In React, use `MB.Logo`.
- The mark appears in three places only: the sidebar header, the login screen and the favicon. Don't use mascots, illustrations or the bird as decoration.

## Colour

- The UI is dark-first (`dark` is the first theme), and `light` is a complete second theme.
- Layer surfaces from back to front: `bg`, then `surface` (cards), then `surface-2` (hover, menus), then `surface-3` (selected). Use `sunken` for inputs, chart tracks and logs. Use `border` for card edges and `border-control` for the edges of controls.
- Text uses `text`, then `text-2` for secondary text. Use `text-3` only for timestamps and units on `surface`.
- `accent` (cyan) marks the active nav item, primary buttons, selection and the Verified state. Use it sparingly; at most one accent-filled button per view. Text on an accent fill is `on-accent`.
- State colours have fixed jobs:
  - `good`: healthy, succeeded, connected.
  - `warning`: attention, partial, overdue, stale.
  - `danger`: failed, quarantined, integrity failed, lost.
  - `info`: running, scheduled.
  - `accent-text` on `accent-soft`: verified.
  - `text-2` with a dashed outline: offline and intentionally disconnected.
- Chart series use `data-1` to `data-5`, never the state colours.
- Gradients appear in one place only: the faint state-tinted wash at the top of a `hero` card. Don't use glassmorphism or glow.
- Focus is a 2px `focus` ring with a 2px offset, on everything.

## State language

Every state is a **colour, an icon and a word**, through `MB.Badge`. Never use colour on its own.

| Kind | States |
| --- | --- |
| Disk | Connected · Offline · available (dashed, neutral) · Scheduled · Writing · Needs attention · Failed · Quarantined · New · Retired |
| Job | Running · Queued · Waiting for disk · Succeeded · Partial · Failed · Missed · Cancelled |
| Verification | Verified (cyan shield) · Not verified yet · Check overdue · Integrity failed · Verifying |
| Site | Local hub · Connected · Stale · Lost |
| Health | Healthy · Degraded · Down · Unknown |

**Offline is not failed.** An offline disk has a dashed outline, a drive icon and a neutral colour, and it carries "seen 7 d ago" and last-known capacity. A failed disk has a red octagon and the reason.

## Typography

- **Geist** is the interface face and **Geist Mono** the technical face. Both load from Google Fonts in `components/bundle.css`.
- Use mono for disk IDs (`disk-id`, 600), serials, paths, mount points, job IDs, timestamps, versions and figures in tables. Use sans for everything else.
- Keep the scale compact:
  - `verdict` 24: once per page, the health verdict.
  - `page-title` 16.
  - `card-title` 13/600.
  - `body` 13.
  - `small` 12.
  - `eyebrow` 11 uppercase: labels only.
  - `metric` 28 with tabular figures.

## Layout: the bento grid

- `MB.BentoGrid` is a 12-column CSS grid with a 12px (`space-3`) gap, inside a container query. Cards use either a named area (`layout="overview"`) or `span` and `rows`.
- **Overview composition (desktop):**
  - Health takes 7 columns and 2 rows.
  - Storage (5) sits above Upcoming (5).
  - Backup operations (8) sits next to Disk inventory (4).
  - Verification (4), Catalogue (4) and Recent events (4, 2 rows) share a row.
  - Sites (8) sits under Verification and Catalogue.
- **Tablet (under 1000px of grid):** 6 columns. Health goes full width, then Backup operations, then Upcoming and Storage next to Disk inventory.
- **Phone (under 700px):** one column, ordered Health, Backup operations, Upcoming, Disk inventory, Storage, Verification, Sites, Catalogue, Events. Tables turn into stacked rows, and the sidebar becomes a bottom bar with Overview, Disks, Jobs, Activity and More.
- Card anatomy:
  - A 44px header: icon, title, mono meta, actions on the right.
  - The body, with 16px padding, or `flush` for tables and lists.
  - An optional footer link ("Disk inventory →").
- Corners: cards `radius-lg` (8px), controls `radius-md` (6px), badges `radius-sm` (4px). Cards have no shadow; only menus and dialogs use `shadow-pop`.

## Card states

Every card supports `state`, so no card is ever blank or misleading:

- `loading`: shimmer skeleton (stops under reduced motion).
- `empty`: what is missing, plus the action that fills it.
- `error`: the failed call and its status, plus Retry.
- `disconnected`: when the event stream was lost, with "nothing on screen is current".
- `stale`: a remote or cached source, with an amber bar and the cache time, content dimmed.

## Operational safety

- Destructive actions (prune, delete snapshots, remove storage, retire a disk) use `MB.ConfirmDialog`. The dialog names:
  - the disk with its serial and state,
  - the repository path, the policy and the snapshot range,
  - what is reclaimed and where other copies remain,
  - the irreversible impact.
- The person types an exact phrase (`prune MBX-02`) before the danger button enables. The dialog notes that the action is written to the audit log.
- Controls that can't run explain why, for example a disabled "Start now" with the title "Connect MBX-03 first".
- Every schedule entry that depends on an offline disk says so: "Requires **MBX-03** · on shelf".

## Data visualisation

Use charts only where they answer an operational question:

- the 30-day run outcomes (`OutcomeStrip`),
- capacity by dataset class with a free hatch (`StorageOverview`),
- per-disk usage, hatched when last-known,
- the 24 h execution timeline with a "now" line and dashed planned runs (`ExecutionTimeline`),
- verification history squares per repository and a read-back coverage ring (`VerificationSummary`),
- the site topology with link state and latency (`SiteTopology`).

Every chart has a text equivalent (`aria-label`) and a legend.

## Motion

Keep motion restrained: 120–200ms colour and border transitions, progress bars easing over 0.5s, a shimmer on running progress, a moving stripe on running timeline runs, and a brief tint on new events. Everything stops under `prefers-reduced-motion`.

## Iconography

- Use MagpieBox's own line set (`MB.Icon`): a 24px grid, 1.6 stroke, round caps, drawn with `currentColor`, in the style of Lucide. Use Lucide (ISC) for anything missing.
- Sizes: 12px in badges, 14–16px in rows and buttons, 16px in navigation.
- Status icons always come with a word.

## Data and integration

- Components are presentational: they take plain props and never fetch.
- `pages/overview.js` composes the Overview from one `data` object.
- `sample/overview.js` (`window.MB_SAMPLE`) is **sample data only**. Pages show a "Sample data" chip while it is in use. In the product, the same shapes come from `/api/v1` and the SSE event stream.
