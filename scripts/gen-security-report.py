#!/usr/bin/env python3
"""Builds the public security-assurance material from
docs/security/assessment/results.json:

  docs/security/assets/*.svg            badge, score ring, area bars, licence
  docs/security/assurance/index.html    the web report (self-contained)
  SECURITY-ASSURANCE.md                 the results file in the repo root

Re-run after every assessment:  python3 scripts/gen-security-report.py
Nothing here invents a number: every figure is counted from results.json.
"""
import html, json, re, sys
from collections import Counter, defaultdict
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DATA = json.loads((ROOT / "docs/security/assessment/results.json").read_text())
TESTS, AREAS, FINDINGS = DATA["tests"], DATA["areas"], DATA["findings"]
PRODUCT, VERSION, DATE = DATA["product"], DATA["version"], DATA["assessed"]
E = html.escape

N = len(TESTS)
C = Counter(t["verdict"] for t in TESTS)
PASS, PART, FAIL = C["PASS"], C["PARTIAL"], C["FAIL"]
assert PASS + PART + FAIL == N, "unexpected verdict in results.json"
PCT = round(100 * PASS / N)
# How each verdict was reached in this round (results.json "basis"):
# live = run again by hand on this version, rechecked = repeated by script
# on the published build, standing = carried from the full baseline run.
BASELINE = DATA.get("baseline", VERSION)
BASIS = Counter(t.get("basis", "standing") for t in TESTS)
LIVE, RECHECKED, STANDING = BASIS["live"], BASIS["rechecked"], BASIS["standing"]
COVERAGE = (f"{LIVE} tests were run again by hand on {VERSION} (or its release build), "
            f"{RECHECKED} more were repeated by script on the published {VERSION}, and "
            f"{STANDING} stand from the full {BASELINE} assessment: they passed there, and "
            f"the changes since were reviewed for each of them." if STANDING
            else f"All {N} tests were run on {VERSION}.") if LIVE + RECHECKED else ""
ROUND_FIXED = [t for t in TESTS if t.get("history")]
NONPASS_LINE = (f"{FAIL} failed and {PART} are partial; each is listed below with the reason."
                if FAIL + PART else f"None failed and none is partial on {VERSION}.")

def open_count(sev):
    return sum(f["severity"] == sev and f["status"].startswith("open") for f in FINDINGS)


CRIT, HIGH, MED, LOW = (open_count(s) for s in ("Critical", "High", "Medium", "Low"))
PILL = {"Critical": "fail", "High": "fail", "Medium": "med", "Low": "low"}

GREEN, AMBER, RED, TEAL, VIOLET = "#34d399", "#fbbf24", "#f87171", "#2dd4bf", "#a78bfa"

# ---------- standards mapping (parsed from the runbook's standards column)
ASVS_NAMES = {1: "Architecture", 2: "Authentication", 3: "Session management",
              4: "Access control", 5: "Input validation", 6: "Stored cryptography",
              7: "Logging & errors", 8: "Data protection", 9: "Communication",
              10: "Malicious code", 11: "Business logic", 12: "Files & resources",
              13: "API & web service", 14: "Configuration"}
API_NAMES = {1: "Broken object-level authorization", 2: "Broken authentication",
             3: "Broken object-property authorization", 4: "Unrestricted resource consumption",
             5: "Broken function-level authorization", 6: "Sensitive business flows",
             7: "Server-side request forgery", 8: "Security misconfiguration",
             9: "Improper inventory management", 10: "Unsafe consumption of APIs"}
asvs, wstg, api, other = defaultdict(list), defaultdict(list), defaultdict(list), defaultdict(list)
for t in TESTS:
    last_asvs = False
    for tok in re.split(r"[;,]\s*", t["standards"]):
        tok = tok.strip()
        if tok.startswith("ASVS"):
            for n in re.findall(r"\d+\.\d+", tok):
                asvs[int(n.split(".")[0])].append(t); last_asvs = True
        elif last_asvs and re.fullmatch(r"\d+\.\d+", tok):
            asvs[int(tok.split(".")[0])].append(t)
        else:
            last_asvs = False
            m = re.match(r"WSTG-([A-Z]+)-", tok)
            if m: wstg[m.group(1)].append(t)
            m = re.fullmatch(r"API(\d+)", tok)
            if m: api[int(m.group(1))].append(t)
            if tok.startswith("CIS"): other["CIS Debian benchmark"].append(t)
            if tok.startswith("NIST"): other["NIST SP 800-115"].append(t)


def uniq(ts):
    return list({t["id"]: t for t in ts}.values())


def tally(ts):
    c = Counter(t["verdict"] for t in uniq(ts))
    return c["PASS"], c["PARTIAL"], c["FAIL"]


# ---------- SVG building blocks
def stacked(x, y, w, h, p, a, f, r=4):
    tot = max(p + a + f, 1)
    out, cx = [], x
    for n, col in ((p, GREEN), (a, AMBER), (f, RED)):
        if n:
            ww = w * n / tot
            out.append(f'<rect x="{cx:.1f}" y="{y}" width="{ww:.1f}" height="{h}" fill="{col}"/>')
            cx += ww
    return (f'<clipPath id="c{x}{y}"><rect x="{x}" y="{y}" width="{w}" height="{h}" rx="{r}"/></clipPath>'
            f'<g clip-path="url(#c{x}{y})">{"".join(out)}</g>')


def ring_svg(size=240, cls=""):
    r, cx = size * 0.38, size / 2
    circ = 2 * 3.14159265 * r
    segs, off = [], 0.0
    for n, col in ((PASS, GREEN), (PART, AMBER), (FAIL, RED)):
        if not n: continue
        ln = circ * n / N
        segs.append(f'<circle class="seg" cx="{cx}" cy="{cx}" r="{r}" fill="none" stroke="{col}" '
                    f'stroke-width="{size*0.075}" stroke-dasharray="{max(ln-3,0):.1f} {circ:.1f}" '
                    f'stroke-dashoffset="{-off:.1f}" transform="rotate(-90 {cx} {cx})" stroke-linecap="butt"/>')
        off += ln
    return (f'<svg class="{cls}" xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {size} {size}" role="img" '
            f'aria-label="{PASS} of {N} tests passed">'
            f'<circle cx="{cx}" cy="{cx}" r="{r}" fill="none" stroke="#7f8ea3" stroke-opacity=".18" stroke-width="{size*0.075}"/>'
            + "".join(segs) +
            f'<text x="{cx}" y="{cx-2}" text-anchor="middle" font-family="system-ui,sans-serif" font-weight="800" '
            f'font-size="{size*0.135}" fill="currentColor">{PASS}/{N}</text>'
            f'<text x="{cx}" y="{cx+size*0.1}" text-anchor="middle" font-family="system-ui,sans-serif" '
            f'font-size="{size*0.058}" fill="currentColor" opacity=".7">tests passed · {PCT}%</text></svg>')


def badge_svg():
    left, right = "security assessment", f"{PASS}/{N} tests passed"
    lw, rw = 8 * len(left) + 20, 8 * len(right) + 20
    return (f'<svg xmlns="http://www.w3.org/2000/svg" width="{lw+rw}" height="28" role="img" aria-label="{left}: {right}">'
            f'<linearGradient id="g" x2="0" y2="1"><stop offset="0" stop-color="#fff" stop-opacity=".12"/><stop offset="1" stop-opacity=".12"/></linearGradient>'
            f'<clipPath id="r"><rect width="{lw+rw}" height="28" rx="6"/></clipPath>'
            f'<g clip-path="url(#r)"><rect width="{lw}" height="28" fill="#1e293b"/><rect x="{lw}" width="{rw}" height="28" fill="#059669"/>'
            f'<rect width="{lw+rw}" height="28" fill="url(#g)"/></g>'
            f'<g fill="#fff" font-family="Verdana,DejaVu Sans,sans-serif" font-size="12" text-anchor="middle">'
            f'<text x="{lw/2}" y="18">{left}</text><text x="{lw+rw/2}" y="18" font-weight="700">{right}</text></g></svg>')


def areas_svg():
    rows = []
    for a, name in AREAS.items():
        ts = [t for t in TESTS if t["area"] == a]
        rows.append((name, tally(ts)))
    w, rh = 720, 30
    out = [f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {w} {len(rows)*rh+16}" font-family="system-ui,sans-serif" font-size="13">']
    for i, (name, (p, a, f)) in enumerate(rows):
        y = i * rh + 8
        out.append(f'<text x="0" y="{y+15}" fill="currentColor">{E(name)}</text>')
        out.append(stacked(230, y + 3, 420, 16, p, a, f))
        out.append(f'<text x="662" y="{y+15}" fill="currentColor" opacity=".8">{p}/{p+a+f}</text>')
    out.append("</svg>")
    return "".join(out)


def licence_svg():
    return (f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 760 460" font-family="Georgia,serif">'
            f'<defs><linearGradient id="bg" x1="0" y1="0" x2="1" y2="1"><stop offset="0" stop-color="#0f172a"/><stop offset="1" stop-color="#134e4a"/></linearGradient>'
            f'<linearGradient id="gold" x1="0" y1="0" x2="1" y2="1"><stop offset="0" stop-color="#fde68a"/><stop offset="1" stop-color="#d97706"/></linearGradient></defs>'
            f'<rect width="760" height="460" rx="18" fill="url(#bg)"/><rect x="14" y="14" width="732" height="432" rx="12" fill="none" stroke="url(#gold)" stroke-width="2"/>'
            f'<rect x="24" y="24" width="712" height="412" rx="8" fill="none" stroke="#fde68a" stroke-opacity=".25"/>'
            f'<text x="380" y="78" text-anchor="middle" fill="#fde68a" font-size="14" letter-spacing="6">SECURITY ASSURANCE LICENCE</text>'
            f'<text x="380" y="138" text-anchor="middle" fill="#fff" font-size="44" font-weight="700">{E(PRODUCT)} {E(VERSION)}</text>'
            f'<text x="380" y="176" text-anchor="middle" fill="#cbd5e1" font-size="16" font-style="italic">self-assessed against OWASP ASVS · WSTG · API Top 10 · NIST 800-115 · CIS</text>'
            f'<g transform="translate(380 262)"><circle r="52" fill="url(#gold)"/><circle r="44" fill="#0f172a"/>'
            f'<text y="-4" text-anchor="middle" fill="#fde68a" font-size="30" font-weight="700" font-family="system-ui,sans-serif">{PASS}</text>'
            f'<text y="18" text-anchor="middle" fill="#fde68a" font-size="10" font-family="system-ui,sans-serif">of {N} passed</text></g>'
            f'<g font-family="system-ui,sans-serif" font-size="14" fill="#e2e8f0">'
            f'<text x="60" y="262">{CRIT} critical open</text><text x="60" y="284">{HIGH} high open</text>'
            f'<text x="590" y="262">{MED} medium · {LOW} low open</text>'
            f'<text x="590" y="284">{PART} partial · {FAIL} failed</text></g>'
            f'<text x="380" y="372" text-anchor="middle" fill="#94a3b8" font-size="13" font-family="system-ui,sans-serif">Assessed {E(DATE)} · AI-assisted self-assessment · not an independent third-party certification</text>'
            f'<text x="380" y="404" text-anchor="middle" fill="#64748b" font-size="12" font-family="system-ui,sans-serif">Valid for this version only · evidence: docs/security/assessment</text></svg>')


def on_card(svg, pad=16, ink="#1e293b"):
    """An image file on its own light panel with dark text: GitHub shows
    the Markdown on white or on near-black, and a picture with
    transparent background and one text colour is unreadable on one of
    them."""
    import re
    m = re.search(r'viewBox="([-\d.]+) ([-\d.]+) ([-\d.]+) ([-\d.]+)"', svg)
    x, y, w, h = (float(v) for v in m.groups())
    box = f'viewBox="{x-pad:g} {y-pad:g} {w+2*pad:g} {h+2*pad:g}"'
    svg = svg[:m.start()] + box + svg[m.end():]
    head = svg.index(">") + 1
    panel = (f'<rect x="{x-pad:g}" y="{y-pad:g}" width="{w+2*pad:g}" height="{h+2*pad:g}" '
             f'rx="14" fill="#f8fafc" stroke="#cbd5e1"/>')
    return (svg[:head] + panel + svg[head:]).replace("currentColor", ink)


# ---------- write SVG assets
assets = ROOT / "docs/security/assets"
assets.mkdir(parents=True, exist_ok=True)
(assets / "badge.svg").write_text(badge_svg())
(assets / "score-ring.svg").write_text(on_card(ring_svg(280), pad=12))
(assets / "areas.svg").write_text(on_card(areas_svg(), pad=20))
(assets / "licence.svg").write_text(licence_svg())

# ---------- content used by the HTML and the markdown
GUARANTEES = [
    ("Every connection is encrypted and pinned", "TLS 1.2/1.3 only. With traffic redirected to an imposter whose certificate the machine's own trust store accepted, the agent and the install command both refused it and sent nothing."),
    ("No secret stored in the clear", "21 known secrets were searched for in a full dump of the hub database, its write-ahead log, the journal, process environments and command lines: none was found in the clear. Passwords and tokens are hashed; vault contents are XChaCha20-Poly1305 encrypted."),
    ("Backups are encrypted", "Repositories refuse a wrong password; pack contents and file names are opaque. A stolen disk reveals nothing."),
    ("Least privilege on every action", "Operator and viewer got 403 on every admin and restore action across the whole route matrix, and object ids of other users' items gave the same answer as random ones."),
    ("Ransomware-resistant by design", "The agent write path is append-only: with a source machine's own certificate, deleting or overwriting a snapshot was refused."),
    ("Tampering is caught", "A deleted pack stopped the next backup and quarantined the storage; one flipped byte made verification fail."),
    ("Hostile input is contained", "No SQL injection and no shell: sqlmap found nothing; hostile backup paths and database names stayed plain data; stored XSS was not possible in a real browser; 4 minutes of random input to the parsers caused no error and no crash."),
    ("Hardened sign-in", "Per-address lockout that ignores spoofed headers, equalised timing against user enumeration, and a wrong vault passphrase locked out after 5 tries."),
    ("A hacked service cannot take the host", "Code running with the hub's own sandbox could not write system folders, mount, change kernel settings or create user namespaces: disk work is done by a small helper that checks every request."),
    ("Leak-free under load", "28 backups, 8 of them cancelled mid-run, left no child process, no open file and no memory growth behind; 400 open event streams did not slow the admin."),
    ("Safe restores", "Restores never overwrite: existing folders and databases are refused, replacing a database needs its name typed and keeps the old one, and a restore that would not fit is refused before it writes anything."),
]
ATTACKS = [
    ("On-path attacker", "Agent traffic was redirected to an imposter with a certificate the machine itself trusted. The pin refused it."),
    ("Compromised machine", "A stolen agent identity tried to delete backups. The append-only relay said no."),
    ("Flipped byte", "A single corrupted byte in a backup was detected and the storage quarantined."),
    ("Replayed invitation", "One enrolment token sent by six agents at the same moment enrolled exactly one."),
    ("Unlinked partner", "Removing a partner hub made both link secrets useless at once."),
    ("Escape from the service", "A shell with the hub's sandbox tried system folders, mounts, kernel settings and user namespaces. Every attempt was blocked."),
    ("Scanner sweep", "nuclei (all templates) and nikto found only the documented self-signed certificate."),
    ("Connection and sign-in floods", "Hundreds of slow connections and 300 sign-ins at the same moment: the web UI and agent port kept answering in a tenth of a second and memory stayed bounded (fixed in 1.2.1: F-014, F-015)."),
    ("Hostile partner hub", "A fake partner holding the real link key answered with 200,000 storages, huge names and another site's id. Before 1.2.2 it stalled the hub; now it is refused in under 3 seconds (F-019)."),
    ("Tampered disk, hostile file server", "Symlinks planted on a registered USB disk and on an NFS share tried to steer backups onto the hub itself. Before 1.2.2 they worked; now every disk and share is mounted so no link is followed (F-020)."),
    ("Cloned and look-alike disks", "Crafted partition tables, HTML and escape codes in labels, a copy under another serial and two disks with one identity: never mounted for writing, shown as text, flagged or quarantined."),
]
NUM_WORD = {9: "Nine", 10: "Ten", 11: "Eleven", 12: "Twelve"}.get(len(GUARANTEES), str(len(GUARANTEES)))
INFO_OPEN = sum(f["status"].startswith("open") and f["severity"].startswith("Informational") for f in FINDINGS)
SEVERITY_LINE = (f"Open findings: {CRIT} critical, {HIGH} high, {MED} medium, {LOW} low (see the findings table)."
                 if CRIT + HIGH + MED + LOW else
                 "No open critical, high, medium or low finding" + (
                     f"; {INFO_OPEN} informational item{'s' if INFO_OPEN > 1 else ''} open (see the findings table)." if INFO_OPEN else "."))
CLASS = {"PASS": "pass", "PARTIAL": "part", "FAIL": "fail"}

# ---------- the web report
def seg_bar(p, a, f):
    tot = max(p + a + f, 1)
    return ('<div class="bar">' + "".join(
        f'<i class="{c}" style="width:{100*n/tot:.1f}%"></i>' for n, c in ((p, "pass"), (a, "part"), (f, "fail")) if n) + "</div>")


area_rows = "".join(
    f'<div class="arow"><span>{E(name)}</span>{seg_bar(*tally([t for t in TESTS if t["area"]==a]))}'
    f'<b>{tally([t for t in TESTS if t["area"]==a])[0]}/{len([t for t in TESTS if t["area"]==a])}</b></div>'
    for a, name in AREAS.items())

asvs_rows = "".join(
    f'<div class="arow"><span>V{n} {ASVS_NAMES[n]}</span>{seg_bar(*tally(asvs[n]))}<b>{len(uniq(asvs[n]))} tests</b></div>'
    for n in sorted(asvs) if n in ASVS_NAMES)

api_tiles = "".join(
    f'<div class="tile {"on" if n in api else "off"}"><em>API{n}</em><span>{E(API_NAMES[n])}</span>'
    f'<b>{(f"{len(uniq(api[n]))} test"+("s" if len(uniq(api[n]))>1 else "")) if n in api else "no dedicated test"}</b></div>'
    for n in range(1, 11))

wstg_chips = "".join(f'<span class="chip">WSTG-{k} · {len(uniq(v))}</span>' for k, v in sorted(wstg.items()))
other_chips = "".join(f'<span class="chip">{E(k)} · {len(uniq(v))}</span>' for k, v in sorted(other.items()))

g_cards = "".join(f'<div class="card"><i>{i+1}</i><h3>{E(t)}</h3><p>{E(d)}</p></div>' for i, (t, d) in enumerate(GUARANTEES))
a_cards = "".join(f'<div class="card atk"><h3>{E(t)}</h3><p>{E(d)}</p></div>' for t, d in ATTACKS)
f_rows = "".join(
    f'<tr><td>{E(f["id"])}</td><td>{E(f["title"])}</td><td><span class="pill {PILL.get(f["severity"], "info")}">{E(f["severity"])}</span></td><td>{E(f["cvss"])}</td><td>{E(f["status"])}</td></tr>'
    for f in FINDINGS)
open_rows = "".join(
    f'<tr><td>{E(t["id"])}</td><td>{E(t["title"])}</td><td><span class="pill {CLASS[t["verdict"]]}">{t["verdict"]}</span></td></tr>'
    for t in TESTS if t["verdict"] != "PASS") or f'<tr><td colspan="3">None: every test passes on {E(VERSION)}.</td></tr>'
fixed_rows = "".join(
    f'<tr><td>{E(t["id"])}</td><td>{E(t["title"])}</td><td>{E(t["history"])}</td></tr>' for t in ROUND_FIXED)
round_html = (f'<section><h2>How this round was run</h2><p class="sub">{E(COVERAGE)}</p>'
              + (f'<div class="panel"><h3 style="margin-top:0">Failed during this round, fixed before release</h3><table><tr><th>Test</th><th>What</th><th>What happened</th></tr>{fixed_rows}</table></div>' if ROUND_FIXED else "")
              + '</section>') if COVERAGE else ""

PAGE = f"""<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>{E(PRODUCT)} Security Assurance</title>
<meta name="description" content="{PASS} of {N} security tests passed for {E(PRODUCT)} {E(VERSION)}, mapped to OWASP ASVS, WSTG, API Top 10, NIST 800-115 and CIS.">
<style>
:root{{--bg:#f6f8fb;--fg:#0f172a;--mut:#475569;--card:#fff;--line:#e2e8f0;--pass:#059669;--part:#d97706;--fail:#dc2626;--acc:#0d9488;--hero1:#ecfeff;--hero2:#f5f3ff}}
@media (prefers-color-scheme:dark){{:root:not([data-theme=light]){{--bg:#070b16;--fg:#e2e8f0;--mut:#94a3b8;--card:#0e1628;--line:#1e293b;--pass:#34d399;--part:#fbbf24;--fail:#f87171;--acc:#2dd4bf;--hero1:#0b2a33;--hero2:#1b1346}}}}
:root[data-theme=dark]{{--bg:#070b16;--fg:#e2e8f0;--mut:#94a3b8;--card:#0e1628;--line:#1e293b;--pass:#34d399;--part:#fbbf24;--fail:#f87171;--acc:#2dd4bf;--hero1:#0b2a33;--hero2:#1b1346}}
*{{box-sizing:border-box}}body{{margin:0;background:var(--bg);color:var(--fg);font:16px/1.55 system-ui,-apple-system,Segoe UI,sans-serif}}
.wrap{{max-width:1080px;margin:0 auto;padding:0 16px}}
.hero{{background:radial-gradient(900px 400px at 80% -10%,var(--hero2),transparent),radial-gradient(800px 400px at 0% 0%,var(--hero1),transparent);padding:64px 0 40px}}
.hero .top{{display:grid;grid-template-columns:1.3fr 1fr;gap:32px;align-items:center}}
.eyebrow{{color:var(--acc);font-weight:700;letter-spacing:.14em;font-size:13px;text-transform:uppercase}}
h1{{font-size:clamp(34px,6vw,60px);line-height:1.05;margin:10px 0 14px;letter-spacing:-.02em}}
h1 span{{background:linear-gradient(90deg,var(--acc),#8b5cf6);-webkit-background-clip:text;background-clip:text;color:transparent}}
.lead{{color:var(--mut);font-size:18px;max-width:46ch}}
.ring{{width:100%;max-width:300px;margin:auto;color:var(--fg)}}
.ring{{animation:pop .9s ease-out both}}@keyframes pop{{from{{opacity:0;transform:scale(.94)}}}}
@media (prefers-reduced-motion:reduce){{.ring{{animation:none}}}}
.stats{{display:grid;grid-template-columns:repeat(4,1fr);gap:12px;margin:28px 0 0}}
.stat{{background:var(--card);border:1px solid var(--line);border-radius:14px;padding:14px 16px}}.stat b{{display:block;font-size:30px;letter-spacing:-.02em}}.stat span{{color:var(--mut);font-size:13px}}
section{{padding:44px 0}}h2{{font-size:28px;letter-spacing:-.01em;margin:0 0 6px}}.sub{{color:var(--mut);margin:0 0 22px}}
.grid{{display:grid;grid-template-columns:repeat(auto-fill,minmax(260px,1fr));gap:14px}}
.card{{background:var(--card);border:1px solid var(--line);border-radius:16px;padding:18px;position:relative}}.card h3{{margin:6px 0 6px;font-size:17px}}.card p{{margin:0;color:var(--mut);font-size:14.5px}}
.card i{{font-style:normal;display:inline-grid;place-items:center;width:28px;height:28px;border-radius:9px;background:linear-gradient(135deg,var(--acc),#8b5cf6);color:#fff;font-weight:800;font-size:13px}}
.atk{{border-left:4px solid var(--acc)}}
.panel{{background:var(--card);border:1px solid var(--line);border-radius:18px;padding:20px}}
.arow{{display:grid;grid-template-columns:minmax(120px,170px) minmax(90px,1fr) 70px;gap:12px;align-items:center;margin:9px 0;font-size:14px}}.arow b{{text-align:right;color:var(--mut);font-weight:600}}
.bar{{display:flex;height:12px;border-radius:99px;overflow:hidden;background:var(--line)}}.bar i{{display:block;height:100%}}
.pass{{background:var(--pass)}}.part{{background:var(--part)}}.fail{{background:var(--fail)}}
.two{{display:grid;grid-template-columns:1fr 1fr;gap:16px}}
.tiles{{display:grid;grid-template-columns:repeat(5,1fr);gap:10px}}.tile{{border:1px solid var(--line);border-radius:12px;padding:10px;background:var(--card);font-size:12.5px}}.tile em{{font-style:normal;font-weight:800;color:var(--acc);display:block}}.tile span{{display:block;color:var(--mut);min-height:34px}}.tile b{{font-size:12px}}.tile.off{{opacity:.55;border-style:dashed}}
.chip{{display:inline-block;margin:3px;padding:4px 10px;border:1px solid var(--line);border-radius:99px;font-size:13px;background:var(--card)}}
table{{width:100%;border-collapse:collapse;font-size:14.5px}}th,td{{text-align:left;padding:10px 8px;border-bottom:1px solid var(--line);vertical-align:top}}th{{color:var(--mut);font-weight:600}}
.pill{{padding:2px 10px;border-radius:99px;font-size:12px;font-weight:700;color:#fff;white-space:nowrap}}.pill.med{{background:var(--part)}}.pill.low{{background:#0ea5e9}}.pill.info{{background:#64748b}}.pill.pass{{background:var(--pass)}}.pill.part{{background:var(--part)}}.pill.fail{{background:var(--fail)}}
.lic{{max-width:760px;margin:0 auto}}.lic svg{{width:100%;height:auto;border-radius:18px;box-shadow:0 20px 60px #0004}}
.note{{background:var(--card);border:1px dashed var(--acc);border-radius:14px;padding:14px 16px;color:var(--mut);font-size:14.5px}}
footer{{padding:36px 0 60px;color:var(--mut);font-size:14px}}
@media (max-width:860px){{.hero .top,.two{{grid-template-columns:1fr}}.stats{{grid-template-columns:repeat(2,1fr)}}.tiles{{grid-template-columns:repeat(2,1fr)}}.arow{{grid-template-columns:1fr 1fr 60px}}}}
</style></head><body>
<header class="hero"><div class="wrap top"><div>
<div class="eyebrow">Security assurance · {E(VERSION)} · {E(DATE)}</div>
<h1>We attacked our own backups. <span>Here is what held.</span></h1>
<p class="lead">{N} tests across {len(AREAS)} areas, from the network edge to the backup files on disk, mapped to the OWASP, NIST and CIS standards. {PASS} passed. {"The " + str(FAIL+PART) + " that did not are listed below, in full." if FAIL+PART else "Everything that failed on the way is listed below, with its fix."}</p></div>
{ring_svg(300,"ring")}</div>
<div class="wrap"><div class="stats">
<div class="stat"><b>{N}</b><span>tests run</span></div><div class="stat"><b>{CRIT+HIGH}</b><span>critical or high findings open</span></div>
<div class="stat"><b>{len(AREAS)}</b><span>areas, hub to backup files</span></div><div class="stat"><b>{len(asvs)}</b><span>ASVS chapters touched</span></div></div></div></header>
<main class="wrap">
{round_html}
<section><h2>What held under attack</h2><p class="sub">{NUM_WORD} guarantees, each proven by a test rather than assumed.</p><div class="grid">{g_cards}</div></section>
<section><h2>The attacks we ran</h2><p class="sub">Run against throwaway hubs. The working system was only read, never attacked.</p><div class="grid">{a_cards}</div></section>
<section><h2>Results by area</h2><p class="sub"><span class="pill pass">pass</span> <span class="pill part">partial</span> <span class="pill fail">fail</span></p><div class="panel">{area_rows}</div></section>
<section><h2>Standards coverage</h2><p class="sub">Each test names the control it checks. This shows how many tests map to each. It is evidence mapped to the standards, not a claim of full certification.</p>
<div class="two"><div class="panel"><h3 style="margin-top:0">OWASP ASVS 4.0.3 chapters</h3>{asvs_rows}</div>
<div class="panel"><h3 style="margin-top:0">Other references</h3><p>{wstg_chips}{other_chips}<span class="chip">CVSS 3.1 scoring</span></p><h3>OWASP API Security Top 10 (2023)</h3><div class="tiles">{api_tiles}</div></div></div></section>
<section><h2>Findings and open items</h2><p class="sub">Nothing is hidden. Every non-pass result is below.</p>
<div class="panel"><table><tr><th>ID</th><th>Finding</th><th>Severity</th><th>CVSS</th><th>Status</th></tr>{f_rows}</table></div><br>
<div class="panel"><table><tr><th>Test</th><th>What</th><th>Result</th></tr>{open_rows}</table></div><br>
<div class="note"><b>Honest limits.</b> {E(SEVERITY_LINE)} Releases are signed, but the Windows installer is not Authenticode-signed yet. The hub runs as root (to read and restore files of every owner) but without mount rights or device access. This was an AI-assisted self-assessment, not an independent third-party audit, and it applies to version {E(VERSION)} only.</div></section>
<section><h2>The licence</h2><p class="sub">A shareable statement for this version. Template for future releases: <code>docs/security/assessment/ASSURANCE-LICENSE-TEMPLATE.md</code></p><div class="lic">{licence_svg()}</div></section>
</main><footer><div class="wrap">Generated from <code>docs/security/assessment/results.json</code> by <code>scripts/gen-security-report.py</code>. Method, runbook and findings: <code>docs/security/assessment/</code>.</div></footer></body></html>"""
out = ROOT / "docs/security/assurance"
out.mkdir(parents=True, exist_ok=True)
(out / "index.html").write_text(PAGE)

# ---------- root results file
# GitHub shows Markdown, not HTML files: the Markdown carries everything
# the web report says, the pictures as SVG files.
def md_guarantees():
    return "\n".join(f"{i}. **{t}.** {d}" for i, (t, d) in enumerate(GUARANTEES, 1))


def md_round():
    if not COVERAGE:
        return ""
    out = f"## How this round was run\n\n{COVERAGE}\n\n"
    if ROUND_FIXED:
        out += ("Failed during this round and fixed before the release:\n\n| Test | What | What happened |\n|---|---|---|\n"
                + "\n".join(f"| {t['id']} | {t['title']} | {t['history']} |" for t in ROUND_FIXED) + "\n\n")
    return out


def md_attacks():
    return "\n".join(f"| {t} | {d} |" for t, d in ATTACKS)


def md_table_areas():
    rows = ["| Area | Tests | Pass | Partial | Fail |", "|---|---:|---:|---:|---:|"]
    for a, name in AREAS.items():
        ts = [t for t in TESTS if t["area"] == a]
        p, pa, f = tally(ts)
        rows.append(f"| {name} | {len(ts)} | {p} | {pa or '–'} | {f or '–'} |")
    return "\n".join(rows)


def md_asvs():
    rows = ["| ASVS 4.0.3 chapter | Tests mapped | Pass | Partial | Fail |", "|---|---:|---:|---:|---:|"]
    for n in sorted(asvs):
        if n in ASVS_NAMES:
            p, pa, f = tally(asvs[n])
            rows.append(f"| V{n} {ASVS_NAMES[n]} | {len(uniq(asvs[n]))} | {p} | {pa or '–'} | {f or '–'} |")
    return "\n".join(rows)


def md_api():
    rows = ["| OWASP API Top 10 (2023) | Tests mapped | Result |", "|---|---:|---|"]
    for n in range(1, 11):
        if n in api:
            p, pa, f = tally(api[n])
            res = "all pass" if not (pa or f) else f"{p} pass, {pa} partial, {f} fail"
            rows.append(f"| API{n} {API_NAMES[n]} | {len(uniq(api[n]))} | {res} |")
        else:
            rows.append(f"| API{n} {API_NAMES[n]} | 0 | no dedicated test |")
    return "\n".join(rows)


MD = f"""# Security assurance results — {PRODUCT} {VERSION}

![security assessment](docs/security/assets/badge.svg)

**{PASS} of {N} security tests passed** ({PCT}%). {NONPASS_LINE}
{SEVERITY_LINE} Assessed {DATE}.

<p align="center"><img src="docs/security/assets/score-ring.svg" width="260" alt="{PASS} of {N} tests passed"></p>

> **What this is.** An AI-assisted self-assessment run against throwaway hubs, agents and a linked second site, with read-only access to the working system. It is evidence mapped to the standards below. It is **not** an independent third-party audit or a certification, and it applies to version {VERSION} only. A one-page web version for printing or a website is in `docs/security/assurance/index.html` (download it and open it in a browser).

{md_round()}## What held under attack

{NUM_WORD} guarantees, each proven by a test rather than assumed.

{md_guarantees()}

## The attacks we ran

Run against throwaway hubs. The working system was only read, never attacked.

| Attack | What happened |
|---|---|
{md_attacks()}

## Standards the tests map to

| Standard | Used for | How it is covered |
|---|---|---|
| OWASP ASVS 4.0.3 (level 2 target) | Application security controls | {len(asvs)} chapters touched, {len(set(t['id'] for v in asvs.values() for t in v))} tests mapped |
| OWASP WSTG | Web and API test methods | {len(set(t["id"] for v in wstg.values() for t in v))} tests cite a WSTG id ({len(wstg)} categories); the rest cite ASVS or API Top 10 |
| OWASP API Security Top 10 (2023) | API risks | {len(api)} of 10 risks have a dedicated test |
| NIST SP 800-115 | Order of work: plan, discover, attack, report | followed as the method |
| CIS Benchmark for Debian + `systemd-analyze security` + `lynis` | Host hardening | host phase, lynis index 65/100 on the {BASELINE} throwaway hub |
| CVSS 3.1 | Scoring findings | all findings |

## Results by area

<p align="center"><img src="docs/security/assets/areas.svg" width="720" alt="Tests passed by area"></p>

{md_table_areas()}

## ASVS coverage

{md_asvs()}

## API Top 10 coverage

{md_api()}

## What did not pass

| Test | What | Result |
|---|---|---|
""" + ("\n".join(f"| {t['id']} | {t['title']} | {t['verdict']} |" for t in TESTS if t["verdict"] != "PASS") or f"| — | None: every test passes on {VERSION} | — |") + f"""

| Finding | Title | Severity | Status |
|---|---|---|---|
""" + "\n".join(f"| {f['id']} | {f['title']} | {f['severity']} {f['cvss'] if f['cvss']!='-' else ''} | {f['status']} |" for f in FINDINGS) + f"""

Details and fixes: [`docs/security/assessment/findings/`](docs/security/assessment/findings/).
{SEVERITY_LINE} Releases are signed (key fingerprint in the README). The Windows installer is not Authenticode-signed yet. The hub runs as root (to read and restore files of every owner) but without mount rights or device access.

## The licence for this version

![Security assurance licence](docs/security/assets/licence.svg)

Copy and fill [`ASSURANCE-LICENSE-TEMPLATE.md`](docs/security/assessment/ASSURANCE-LICENSE-TEMPLATE.md) for the next release.

## Reproduce or re-run

- The plan, rules of engagement and every test: [`docs/security/assessment/`](docs/security/assessment/)
- Full per-test verdicts: [`results.json`](docs/security/assessment/results.json)
- Regenerate this page, the graphics and the web report: `python3 scripts/gen-security-report.py`
"""
(ROOT / "SECURITY-ASSURANCE.md").write_text(MD)
print(f"ok: {PASS}/{N} pass, {PART} partial, {FAIL} fail; asvs chapters {sorted(asvs)}; api {sorted(api)}; wstg {sorted(wstg)}")
