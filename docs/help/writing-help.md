# Writing help

Every change a user can see ships with its help. This page says what that
means, and how the CI job **Help** checks it.

[Help home](README.md)

## The rule

1. **Every page of the web interface has a help page here**, and the
   page's **Help** link (top right) opens it. A new page, tab or wizard gets
   its section in the same change.
2. **Every new feature or changed behaviour gets a section that says how to
   use it**, step by step, in the help page of the part of the app it
   belongs to: what it is for, where it is, what each field means, what
   happens afterwards, and its limits. Use the words on the screen,
   **in bold**.
3. **Pictures**: a screen that changed gets its screenshot made again
   (`scripts/help-shots.sh`); a new screen gets a new one.
4. **The changelog says where the help is.** Each release section of
   `CHANGELOG.md` ends with a `#### Help` part that links to the help
   sections of its changes.

## How the check works

`scripts/help-check.py` runs on every push and pull request (CI job
**Help**). It fails when:

- a page of the web interface has no entry in the help map
  (`crates/mb-hub/ui/app/help.js`), or the entry points to a help page or
  section that does not exist;
- a help page links to a page, section or image that does not exist, or an
  image in `docs/help/img` is used by no page;
- the newest release in `CHANGELOG.md` has no `#### Help` part, or it links
  to a help section that does not exist;
- **the change touches what users see** (the web interface, the API, the
  configuration, the database) **but no file under `docs/help/`**.

A change that really has nothing to explain (an internal fix, a test, a
refactor) says so in its commit message with a line

    Help: none (why)

and the last check lets it through. The other checks always run.

## Making the screenshots

    scripts/help-shots.sh

starts a demo hub in headless Chromium (the `help_screenshots` UI test in
`crates/mb-hub/tests/ui.rs`), opens every page and wizard, and writes
`docs/help/img/*.webp`. Add a step there for a new screen:

```rust
json!({ "go": "my-page", "wait": 3 }),
json!({ "shot": "my-page", "exact": true, "tall": 1200 }),
```

`tall` is how far down the page to take (pixels), `el` takes one element (a
dialog: `".mb-dialog"`). Look at every new image before you commit it.

The screenshots are public. The script refuses a shot that shows the
machine's own host name or addresses; the demo data uses example names
only (`home-office`, `office-nas`, `*.example`). Never put real host names,
addresses, serial numbers or secrets in the help.

## Style

- Short sentences, plain words, written for someone who has never seen
  MagpieBox. Say what to do, then why.
- One help page per area of the menu, sections in the order of the screen.
  Each page starts with what the area is for and ends with the links to the
  previous and next page.
- Tables for fields and options; numbered lists for steps.
- Link to the [runbooks](../guide/runbooks.md) for alerts and to the
  [guides](../guide/README.md) for installing and recovering instead of
  repeating them.
