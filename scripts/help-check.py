#!/usr/bin/env python3
"""Check that the help (docs/help) keeps up with the app.

    scripts/help-check.py [--diff <base>..<head>]

Fails (exit 1) when:
- a page of the web app has no entry in the help map
  (crates/mb-hub/ui/app/help.js), or an entry points to a help page or
  section that does not exist;
- a help page links to a file, section or image that does not exist, or an
  image in docs/help/img is used by no help page;
- the newest release in CHANGELOG.md (from 1.2.9 on) has no "#### Help"
  part, or that part links to no help section, or to one that does not
  exist;
- with --diff: the commits change what users see (the web app, the API,
  the configuration, the database) but no file under docs/help/, and no
  commit message in the range has a "Help: none (<why>)" line.

See docs/help/writing-help.md. Python 3 standard library only.
"""
import pathlib
import re
import subprocess
import sys
import unicodedata

ROOT = pathlib.Path(__file__).resolve().parent.parent
HELP = ROOT / "docs/help"
APP = ROOT / "crates/mb-hub/ui/app"
errors = []


def fail(msg):
    errors.append(msg)


# ---------------------------------------------------------------- anchors

def slug(heading):
    """GitHub's anchor for a Markdown heading."""
    s = re.sub(r"`|\*\*|__", "", heading.strip()).lower()
    s = re.sub(r"\[([^\]]*)\]\([^)]*\)", r"\1", s)
    out = []
    for ch in s:
        cat = unicodedata.category(ch)
        if ch in "-_" or cat[0] in "LN" or cat == "Mn":
            out.append(ch)
        elif ch == " ":
            out.append("-")
    return "".join(out)


_anchors = {}


def anchors(path):
    """Every anchor of a Markdown file (headings outside code blocks)."""
    if path not in _anchors:
        seen, found, fence = {}, set(), False
        for line in path.read_text(encoding="utf-8").splitlines():
            if line.lstrip().startswith("```"):
                fence = not fence
                continue
            m = None if fence else re.match(r"^#{1,6}\s+(.*?)\s*#*\s*$", line)
            if m:
                base = slug(m.group(1))
                n = seen.get(base, 0)
                seen[base] = n + 1
                found.add(base if n == 0 else f"{base}-{n}")
        _anchors[path] = found
    return _anchors[path]


def check_target(src, target, what):
    """A relative link from `src`: the file must exist, and so must the
    section when there is one."""
    file, _, frag = target.partition("#")
    dest = (src.parent / file).resolve() if file else src
    try:
        dest.relative_to(ROOT)
    except ValueError:
        fail(f"{what}: {target} points outside the repository")
        return
    if not dest.exists():
        fail(f"{what}: {target} does not exist")
    elif frag and dest.suffix == ".md" and frag not in anchors(dest):
        fail(f"{what}: {target}: no section #{frag} in {dest.relative_to(ROOT)}")


LINK = re.compile(r"!?\[(?:[^\]\[]|\[[^\]]*\])*\]\(\s*<?([^)\s>]+)>?(?:\s+\"[^\"]*\")?\s*\)")


def links(text):
    text = re.sub(r"```.*?```", "", text, flags=re.S)
    text = re.sub(r"`[^`\n]*`", "", text)
    return LINK.findall(text) + re.findall(r'<(?:img|a)\s[^>]*?(?:src|href)="([^"]+)"', text)


# ---------------------------------------------------------------- help pages

def check_pages():
    used = set()
    pages = sorted(HELP.glob("*.md"))
    if not (HELP / "README.md").exists():
        fail("docs/help/README.md (the help home) is missing")
    for page in pages:
        what = str(page.relative_to(ROOT))
        for target in links(page.read_text(encoding="utf-8")):
            if re.match(r"^[a-z][a-z0-9+.-]*:", target):
                continue  # https:, mailto:
            check_target(page, target, what)
            file = target.partition("#")[0]
            if file.startswith("img/"):
                used.add(file[4:])
        if page.name != "README.md" and f"({page.name}" not in (HELP / "README.md").read_text(encoding="utf-8"):
            fail(f"{what} is not linked from the help home (docs/help/README.md)")
    for img in sorted((HELP / "img").glob("*")):
        if img.name not in used:
            fail(f"docs/help/img/{img.name} is used by no help page (remove it, or show it)")


# ---------------------------------------------------------------- app pages

def check_map():
    main = (APP / "main.js").read_text(encoding="utf-8")
    keys = set()
    for name in ("AREA", "PAGE_TITLES", "TITLES"):
        m = re.search(r"var " + name + r" = \{(.*?)\};", main)
        if not m:
            fail(f"main.js: {name} not found (update scripts/help-check.py)")
            continue
        keys |= set(re.findall(r"'?([a-zA-Z][\w-]*)'?\s*:", m.group(1)))
    for js in APP.glob("*.js"):
        text = js.read_text(encoding="utf-8")
        keys |= set(re.findall(r"MBPages\.([a-zA-Z]\w*)\s*=", text))
        keys |= set(re.findall(r"MBPages\['([\w-]+)'\]\s*=", text))
    help_js = (APP / "help.js").read_text(encoding="utf-8")
    m = re.search(r"var MAP = \{(.*?)\};", help_js, re.S)
    if not m:
        fail("help.js: MAP not found")
        return
    entries = dict(re.findall(r"'?([\w/-]+)'?\s*:\s*'([^']+)'", m.group(1)))
    for key in sorted(keys):
        if key not in entries:
            fail(f"the app page '{key}' has no help: add it to the MAP in crates/mb-hub/ui/app/help.js")
    for key, target in sorted(entries.items()):
        check_target(HELP / "README.md", target, f"help.js '{key}'")


# ---------------------------------------------------------------- changelog

def version(v):
    return tuple(int(x) for x in v.split("."))


def check_changelog():
    text = (ROOT / "CHANGELOG.md").read_text(encoding="utf-8")
    m = re.search(r"^## \[?(\d+\.\d+\.\d+)\]?.*?$(.*?)(?=^## |\Z)", text, re.M | re.S)
    if not m:
        fail("CHANGELOG.md: no release section found")
        return
    ver, body = m.group(1), m.group(2)
    if version(ver) < (1, 2, 9):
        return
    part = re.search(r"^####\s+Help\s*$(.*?)(?=^#{2,4} |\Z)", body, re.M | re.S)
    if not part:
        fail(f"CHANGELOG.md {ver}: no '#### Help' part linking to the help of its changes")
        return
    targets = [t for t in links(part.group(1)) if t.startswith("docs/help/")]
    if not targets:
        fail(f"CHANGELOG.md {ver}: its '#### Help' part links to no docs/help page")
    for t in targets:
        check_target(ROOT / "CHANGELOG.md", t, f"CHANGELOG.md {ver}")


# ---------------------------------------------------------------- the change

USER_FACING = (
    re.compile(r"^crates/mb-hub/ui/(app|index\.html)"),
    re.compile(r"^crates/mb-hub/src/http/"),
    re.compile(r"^crates/mb-hub/migrations/"),
    re.compile(r"^crates/mb-hub/src/config\.rs$"),
    re.compile(r"^packaging/hub\.toml"),
)
NONE = re.compile(r"^Help: none \(.+\)\s*$", re.M)


def git(*args):
    return subprocess.run(["git", "-C", str(ROOT), *args], check=True,
                          capture_output=True, text=True).stdout


def check_diff(rng):
    try:
        files = git("diff", "--name-only", rng).split()
        messages = git("log", "--format=%B%x00", rng)
    except subprocess.CalledProcessError as e:
        fail(f"--diff {rng}: git failed: {e.stderr.strip()}")
        return
    facing = [f for f in files if any(p.search(f) for p in USER_FACING)]
    helped = any(f.startswith("docs/help/") for f in files)
    if facing and not helped and not NONE.search(messages):
        fail("this change touches what users see but no help:\n    "
             + "\n    ".join(facing[:12])
             + "\n  Add or update its section under docs/help/ (see docs/help/writing-help.md),"
             + "\n  or say why it needs none with a commit message line 'Help: none (<why>)'.")


def main():
    args = sys.argv[1:]
    check_pages()
    check_map()
    check_changelog()
    if args[:1] == ["--diff"] and len(args) == 2:
        check_diff(args[1])
    elif args:
        sys.exit(__doc__)
    for e in errors:
        print("help-check: " + e)
    if errors:
        print(f"help-check: {len(errors)} problem(s); see docs/help/writing-help.md")
        sys.exit(1)
    print("help-check: ok")


if __name__ == "__main__":
    main()
