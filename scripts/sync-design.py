#!/usr/bin/env python3
"""Import the MagpieBox design system (design tool export) into the hub UI.

    scripts/sync-design.py <folder holding project/>

Copies the component bundle, its stylesheet and tokens into
crates/mb-hub/ui/ds/, removes the Google Fonts import (the hub serves Geist
itself) and generates tokens.css from tokens.json. Re-run after the design
system changes; review the diff before committing.

Local additions to bundle.js that the export does not have yet; put them
back after a sync until the design system has them:
- the icons 'chevron-left' (calendar) and 'help-circle' (Help link);
- AppShell's `p.topExtra` (rendered after the page title in the top bar:
  the Help link).
"""
import json
import pathlib
import re
import shutil
import sys

src = pathlib.Path(sys.argv[1]) / "project"
dst = pathlib.Path(__file__).resolve().parent.parent / "crates/mb-hub/ui/ds"
dst.mkdir(parents=True, exist_ok=True)

shutil.copy(src / "components/bundle.js", dst / "bundle.js")
shutil.copy(src / "components/index.d.ts", dst / "index.d.ts")
shutil.copy(src / "tokens.json", dst / "tokens.json")
shutil.copy(src / "README.md", dst / "DESIGN.md")

css = (src / "components/bundle.css").read_text()
css, n = re.subn(r"@import url\('https://fonts\.googleapis\.com[^)]*\);\n?", "", css)
if n != 1:
    sys.exit("bundle.css: expected exactly one Google Fonts @import")
(dst / "bundle.css").write_text(css)

tokens = json.loads((src / "tokens.json").read_text())
themes = [t["id"] for t in tokens["color"]["themes"]]


def values(theme):
    out = []
    for fam, body in tokens.items():
        if fam in ("name", "version", "type") or not isinstance(body, dict):
            continue
        for t in body.get("tokens", []):
            v = t["value"]
            if isinstance(v, dict):
                v = v.get(theme, v.get(themes[0]))
            elif theme != themes[0]:
                continue
            v = re.sub(r"^\{(.+)\}$", r"var(--\1)", str(v))
            out.append(f"  --{t['name']}: {v};")
    return out


fam = tokens["type"]["families"]
lines = [f"/* {tokens['name']} — generated from tokens.json by scripts/sync-design.py */"]
lines.append(":root, :root[data-theme=\"%s\"] {" % themes[0])
lines += values(themes[0])
lines += [f"  --font-sans: {fam['sans']};", f"  --font-mono: {fam['mono']};", "  color-scheme: dark;", "}"]
for theme in themes[1:]:
    body = values(theme) + [f"  color-scheme: {theme};"]
    lines.append(f":root[data-theme=\"{theme}\"] {{")
    lines += body
    lines.append("}")
    lines.append(f"@media (prefers-color-scheme: {theme}) {{")
    lines.append("  :root:not([data-theme]) {")
    lines += ["  " + b for b in body]
    lines += ["  }", "}"]
(dst / "tokens.css").write_text("\n".join(lines) + "\n")
print(f"design system '{tokens['name']}' imported into {dst}")
