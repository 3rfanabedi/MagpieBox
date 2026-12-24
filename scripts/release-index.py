#!/usr/bin/env python3
"""Write the index of a private release server (ADR-013 E).

    scripts/release-index.py RELEASE_DIR BASE_URL

RELEASE_DIR holds one folder per release, v<version>/, as
scripts/local-release.sh publishes them (the release files, NOTES.md and
.published). This writes, next to them:

  releases.json  the list in GitHub's format (newest first), read by the
                 hub's daily update check and by `mbctl upgrade`
  latest         the newest release that is neither withdrawn nor a
                 pre-release, read by install.sh
  install.sh     that release's installer, for `curl -O BASE_URL/install.sh`

Each file is replaced in one step, so a reader never sees half of one.
Nothing here is trusted by the readers: every release must carry the
release signature (SHA256SUMS.sig), checked before anything is used.
"""

import json
import os
import re
import shutil
import sys


def version_key(v):
    """1.2.10 > 1.2.9; a pre-release (1.2.0-rc1) sorts before its release."""
    core, _, pre = v.partition("-")
    nums = [int(x) if x.isdigit() else 0 for x in core.split(".")]
    return (nums, 0 if pre else 1, pre)


def marks(notes, word):
    """The same rule as the hub's (mb_proto::release::marks)."""
    for line in notes.splitlines():
        line = line.strip().lstrip("-*#> ").replace("**", "")
        if line.lower().startswith(word.lower() + ":"):
            return line[len(word) + 1:].strip() or word
    return None


def replace(path, data):
    tmp = path + ".tmp"
    with open(tmp, "wb") as f:
        f.write(data)
        f.flush()
        os.fsync(f.fileno())
    os.chmod(tmp, 0o644)
    os.replace(tmp, path)


def main():
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    root, base = sys.argv[1], sys.argv[2].rstrip("/")
    if not re.match(r"^https?://", base):
        sys.exit("BASE_URL must start with http:// or https://")
    releases = []
    for d in os.listdir(root):
        m = re.match(r"^v(\d+\.\d+\.\d+(?:-[0-9A-Za-z.]+)?)$", d)
        folder = os.path.join(root, d)
        if not m or not os.path.isfile(os.path.join(folder, "SHA256SUMS")):
            continue
        version = m.group(1)
        notes = ""
        if os.path.isfile(os.path.join(folder, "NOTES.md")):
            with open(os.path.join(folder, "NOTES.md"), encoding="utf-8") as f:
                notes = f.read()
        published = None
        if os.path.isfile(os.path.join(folder, ".published")):
            with open(os.path.join(folder, ".published"), encoding="utf-8") as f:
                published = f.read().strip() or None
        assets = [
            {"name": n, "browser_download_url": f"{base}/{d}/{n}"}
            for n in sorted(os.listdir(folder))
            if not n.startswith(".") and n != "NOTES.md"
            and os.path.isfile(os.path.join(folder, n))
        ]
        releases.append({
            "tag_name": d,
            "name": f"MagpieBox {version}",
            "body": notes,
            "html_url": f"{base}/{d}/NOTES.md",
            "draft": False,
            "prerelease": "-" in version,
            "published_at": published,
            "assets": assets,
        })
    releases.sort(key=lambda r: version_key(r["tag_name"][1:]), reverse=True)
    replace(os.path.join(root, "releases.json"),
            (json.dumps(releases, indent=1) + "\n").encode())
    latest = next((r for r in releases
                   if not r["prerelease"] and not marks(r["body"], "Withdrawn")), None)
    if latest:
        replace(os.path.join(root, "latest"), (latest["tag_name"][1:] + "\n").encode())
        src = os.path.join(root, latest["tag_name"], "install.sh")
        if os.path.isfile(src):
            tmp = os.path.join(root, "install.sh.tmp")
            shutil.copyfile(src, tmp)
            os.chmod(tmp, 0o644)
            os.replace(tmp, os.path.join(root, "install.sh"))
    else:
        for n in ("latest", "install.sh"):
            if os.path.exists(os.path.join(root, n)):
                os.remove(os.path.join(root, n))
    for r in releases:
        flag = " (withdrawn)" if marks(r["body"], "Withdrawn") else ""
        flag += " (security fix)" if marks(r["body"], "Security") else ""
        print(f"  {r['tag_name']}{flag}")
    print(f"latest: {latest['tag_name'] if latest else 'none'}")


if __name__ == "__main__":
    main()
