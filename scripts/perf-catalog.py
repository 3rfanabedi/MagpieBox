#!/usr/bin/env python3
"""Catalog performance at scale (Phase 9).

Starts a throw-away hub, fills its catalog with a synthetic installation
(the plan's targets: 50 disks, 500 sources, 1 million snapshot records,
plus a file-name index), then measures how long the API calls the web app
makes take, the hub's memory, its start-up time and the size and time of
its own backup.

    scripts/perf-catalog.py --hub target/release/mb-hub --work /var/tmp/mb-perf \
        [--disks 50] [--online 10] [--sources 500] [--snapshots 1000000] \
        [--files 1000000] [--copies 2]

Only the standard library. Nothing outside --work is touched; it is
removed at the end unless --keep.
"""

import argparse
import json
import os
import random
import shutil
import signal
import socket
import sqlite3
import subprocess
import sys
import time
import urllib.error
import urllib.request
import uuid
from datetime import datetime, timedelta, timezone

PASSWORD = "perf admin password 1"
PASSPHRASE = "perf vault passphrase 1"


def free_port():
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    p = s.getsockname()[1]
    s.close()
    return p


def http(method, url, token=None, body=None, form=None, timeout=300):
    data, headers = None, {}
    if body is not None:
        data = json.dumps(body).encode()
        headers["content-type"] = "application/json"
    if form is not None:
        data = urllib.parse.urlencode(form).encode()
        headers["content-type"] = "application/x-www-form-urlencoded"
    if token:
        headers["authorization"] = f"Bearer {token}"
    req = urllib.request.Request(url, data=data, method=method, headers=headers)

    class NoRedirect(urllib.request.HTTPRedirectHandler):
        def redirect_request(self, *a, **k):
            return None

    opener = urllib.request.build_opener(NoRedirect)
    try:
        with opener.open(req, timeout=timeout) as r:
            return r.status, r.read()
    except urllib.error.HTTPError as e:
        return e.code, e.read()


def start(hub, cfg, log):
    p = subprocess.Popen([hub, "--config", cfg], stdout=log, stderr=log)
    return p


def wait_up(base, timeout=600):
    t0 = time.time()
    while time.time() - t0 < timeout:
        try:
            s, _ = http("GET", base + "/healthz", timeout=5)
            if s == 200:
                return time.time() - t0
        except (urllib.error.URLError, ConnectionError, socket.timeout):
            pass
        time.sleep(0.1)
    raise SystemExit("the hub did not start")


def rss_kb(pid):
    with open(f"/proc/{pid}/status") as f:
        for line in f:
            if line.startswith("VmRSS:"):
                return int(line.split()[1])
    return 0


def cpu_ticks(pid):
    with open(f"/proc/{pid}/stat") as f:
        parts = f.read().rsplit(")", 1)[1].split()
    return int(parts[11]) + int(parts[12])


def ts(t):
    return t.strftime("%Y-%m-%dT%H:%M:%S.%f000Z")


def fill(db_path, a, site_id):
    rnd = random.Random(42)
    c = sqlite3.connect(db_path)
    c.execute("PRAGMA journal_mode=WAL")
    c.execute("PRAGMA synchronous=OFF")
    now = datetime.now(timezone.utc)
    t0 = time.time()
    pol = str(uuid.uuid4())
    c.execute(
        "INSERT INTO policies (id, name, keep_daily, keep_weekly, keep_monthly, created_at, updated_at) "
        "VALUES (?, 'perf', 7, 4, 12, ?, ?)",
        (pol, ts(now), ts(now)),
    )
    dests = []
    for i in range(a.disks):
        d = str(uuid.uuid4())
        dests.append(d)
        c.execute(
            "INSERT INTO destinations (id, seq_number, name, serial, model, size_bytes, filesystem, fs_uuid, "
            "state, health, site_id, first_seen_at, registered_at, last_plugged_at, free_bytes_last, total_bytes_last) "
            "VALUES (?, ?, ?, ?, 'WDC WD40', 4000787030016, 'ext4', ?, 'on_shelf', 'ok', ?, ?, ?, ?, ?, ?)",
            (d, i + 1, f"MBX-{i + 1:02d}", f"PERF{i:06d}", str(uuid.uuid4()), site_id,
             ts(now - timedelta(days=700)), ts(now - timedelta(days=700)), ts(now - timedelta(days=rnd.randint(0, 60))),
             rnd.randint(10**11, 3 * 10**12), 4000787030016),
        )
    for i in range(a.online):
        d = str(uuid.uuid4())
        dests.append(d)
        c.execute(
            "INSERT INTO destinations (id, name, size_bytes, state, health, site_id, first_seen_at, registered_at, "
            "class, kind, location, enabled, free_bytes_last, total_bytes_last) "
            "VALUES (?, ?, 0, 'mounted', 'ok', ?, ?, ?, 'online', 'local_path', ?, 1, ?, ?)",
            (d, f"online-{i}", site_id, ts(now), ts(now), f"/srv/perf-online-{i}", 10**12, 4 * 10**12),
        )
    sources, repos = [], []
    for i in range(a.sources):
        s = str(uuid.uuid4())
        sources.append(s)
        c.execute(
            "INSERT INTO sources (id, name, kind, paths, policy_id, created_at, updated_at) "
            "VALUES (?, ?, 'fs_paths', ?, ?, ?, ?)",
            (s, f"job-{i:04d}", json.dumps([f"/srv/data/{i}"]), pol, ts(now), ts(now)),
        )
        c.execute(
            "INSERT INTO schedules (id, name, source_id, cron, window_hours, targets, reminders, created_at, updated_at) "
            "VALUES (?, ?, ?, ?, 24, '{\"any\":\"removable\"}', '4h, 24h', ?, ?)",
            (str(uuid.uuid4()), f"sched-{i:04d}", s, f"{rnd.randint(0, 59)} {rnd.randint(0, 23)} * * *", ts(now), ts(now)),
        )
        for d in rnd.sample(dests, a.copies):
            r = str(uuid.uuid4())
            repos.append((r, s, d))
            c.execute(
                "INSERT INTO repositories (id, source_id, destination_id, rel_path, created_at, last_backup_at) "
                "VALUES (?, ?, ?, ?, ?, ?)",
                (r, s, d, f"magpiebox/repos/{s}", ts(now), ts(now - timedelta(hours=rnd.randint(1, 200)))),
            )
    per_repo = max(1, a.snapshots // len(repos))
    rows = []
    n = 0
    for r, s, d in repos:
        for k in range(per_repo):
            sid = os.urandom(32).hex()
            t = now - timedelta(hours=k * 24 + rnd.randint(0, 23))
            status = "present" if k < 60 else ("expired" if k < 70 else "forgotten")
            rows.append((r, sid, sid[:8], s, d, ts(t), "host", json.dumps(["/srv/data"]), 1200, 30, 10**8, 6 * 10**7,
                         50000, 2 * 10**11, status, ts(t)))
            n += 1
        if len(rows) > 50000:
            c.executemany(
                "INSERT INTO snapshots (repo_id, id, short_id, source_id, destination_id, time, hostname, paths, "
                "files_new, files_changed, data_added, data_added_packed, total_files, total_bytes, status, first_seen_at) "
                "VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)", rows)
            rows = []
    if rows:
        c.executemany(
            "INSERT INTO snapshots (repo_id, id, short_id, source_id, destination_id, time, hostname, paths, "
            "files_new, files_changed, data_added, data_added_packed, total_files, total_bytes, status, first_seen_at) "
            "VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)", rows)
    c.commit()
    t_snap = time.time() - t0

    # File-name index: `files` names spread over the jobs, each in `copies`
    # repositories, with realistic name reuse (common names repeat).
    t1 = time.time()
    common = [f"{w}.{e}" for w in ["index", "README", "config", "photo", "invoice", "report", "notes", "main",
                                     "data", "backup", "IMG", "DSC", "scan", "letter", "draft"] for e in
              ["txt", "pdf", "jpg", "png", "json", "md", "docx", "xlsx"]]
    words = {}
    job_ids = {}
    repo_ids = {}
    for s in sources:
        cur = c.execute("INSERT INTO file_jobs (source_id) VALUES (?)", (s,))
        job_ids[s] = cur.lastrowid
    for r, s, d in repos:
        cur = c.execute("INSERT INTO file_repos (repo_id) VALUES (?)", (r,))
        repo_ids[r] = cur.lastrowid
    repos_of = {}
    for r, s, d in repos:
        repos_of.setdefault(s, []).append(r)
    per_job = max(1, a.files // len(sources))
    word_rows, name_rows, ver_rows = [], [], []
    next_word = 1
    next_name = 1

    def word(w):
        nonlocal next_word
        i = words.get(w)
        if i is None:
            i = next_word
            next_word += 1
            words[w] = i
            word_rows.append((i, w))
        return i

    def flush():
        if word_rows:
            c.executemany("INSERT INTO file_words (id, name) VALUES (?, ?)", word_rows)
            word_rows.clear()
        if name_rows:
            c.executemany("INSERT INTO file_names (id, job, parent, word, kind) VALUES (?,?,?,?,?)", name_rows)
            name_rows.clear()
        if ver_rows:
            c.executemany(
                "INSERT OR IGNORE INTO file_versions (name, repo, size, mtime, first_seen, last_seen) VALUES (?,?,?,?,?,?)",
                ver_rows)
            ver_rows.clear()

    for s in sources:
        j = job_ids[s]
        # 1 root, ~100 folders, files below them.
        folders = []
        for f in range(max(1, per_job // 100)):
            nid = next_name
            next_name += 1
            name_rows.append((nid, j, 0, word(f"folder-{f % 300}"), 1))
            folders.append(nid)
        seen = {}
        for k in range(per_job):
            nm = rnd.choice(common) if rnd.random() < 0.3 else f"file-{rnd.getrandbits(40):x}.{rnd.choice(['jpg', 'pdf', 'txt', 'mkv'])}"
            key = (folders[k % len(folders)], word(nm))
            nid = seen.get(key)
            if nid is None:
                nid = next_name
                next_name += 1
                seen[key] = nid
                name_rows.append((nid, j, key[0], key[1], 0))
            size = rnd.randint(1000, 10**8)
            mt = int((now - timedelta(days=rnd.randint(0, 2000))).timestamp())
            for r in repos_of[s]:
                ver_rows.append((nid, repo_ids[r], size, mt, mt, int(now.timestamp())))
        if len(ver_rows) > 100000:
            flush()
            c.commit()
    flush()
    c.commit()
    t_files = time.time() - t1
    c.execute("PRAGMA wal_checkpoint(TRUNCATE)")
    c.close()
    return {"snapshots": n, "repos": len(repos), "names": next_name - 1, "words": next_word - 1,
            "fill_snapshots_s": round(t_snap, 1), "fill_files_s": round(t_files, 1)}


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--hub", required=True)
    ap.add_argument("--restic", default="/usr/bin/restic")
    ap.add_argument("--work", required=True)
    ap.add_argument("--disks", type=int, default=50)
    ap.add_argument("--online", type=int, default=10)
    ap.add_argument("--sources", type=int, default=500)
    ap.add_argument("--snapshots", type=int, default=1_000_000)
    ap.add_argument("--files", type=int, default=1_000_000)
    ap.add_argument("--copies", type=int, default=2)
    ap.add_argument("--keep", action="store_true")
    a = ap.parse_args()

    work = os.path.abspath(a.work)
    if os.path.exists(work):
        raise SystemExit(f"{work} exists; give a new folder")
    os.makedirs(work)
    port = free_port()
    cfg = os.path.join(work, "hub.toml")
    with open(cfg, "w") as f:
        f.write(f"""[server]
listen = "127.0.0.1:{port}"
tls = "off"
[storage]
data_dir = "{work}/data"
[disks]
enabled = false
mount_root = "{work}/mnt"
[agents]
enabled = false
[peers]
enabled = false
[connections]
run_dir = "{work}/run"
[backup]
restic = "{a.restic}"
[scheduler]
tick_seconds = 30
""")
    base = f"http://127.0.0.1:{port}"
    log = open(os.path.join(work, "hub.log"), "ab")
    hub = start(a.hub, cfg, log)
    try:
        wait_up(base)
        with open(os.path.join(work, "data", "setup-token")) as f:
            token = f.read().strip()
        s, _ = http("POST", base + "/setup", form={
            "token": token, "username": "admin", "password": PASSWORD, "password2": PASSWORD,
            "passphrase": PASSPHRASE, "passphrase2": PASSPHRASE, "mode": "auto_unlock"})
        assert s == 303, s
        site = None
        s, b = http("POST", base + "/api/v1/auth/token", body={"username": "admin", "password": PASSWORD, "name": "perf"})
        tok = json.loads(b)["token"]
        site = json.loads(http("GET", base + "/api/v1/status", tok)[1])["site_id"]
        hub.send_signal(signal.SIGTERM)
        hub.wait(60)

        print(f"filling the catalog ({a.disks} disks, {a.online} online, {a.sources} sources × {a.copies} copies, "
              f"{a.snapshots} snapshots, {a.files} files)…", flush=True)
        filled = fill(os.path.join(work, "data", "hub.db"), a, site)
        db_mb = os.path.getsize(os.path.join(work, "data", "hub.db")) / 1e6
        print(json.dumps(filled), f"database {db_mb:.0f} MB", flush=True)

        hub = start(a.hub, cfg, log)
        startup = wait_up(base)
        s, b = http("POST", base + "/api/v1/auth/token", body={"username": "admin", "password": PASSWORD, "name": "perf"})
        tok = json.loads(b)["token"]
        time.sleep(5)
        rss_idle = rss_kb(hub.pid)
        c0 = cpu_ticks(hub.pid)
        time.sleep(60)
        idle_cpu = (cpu_ticks(hub.pid) - c0) / os.sysconf("SC_CLK_TCK") / 60 * 100

        core = ["/status", "/backup/status", "/destinations", "/jobs?limit=300", "/repositories", "/plug-requests",
                "/backup-jobs", "/sources", "/schedules", "/events?limit=200", "/snapshots", "/agents", "/hypervisors",
                "/databases", "/assurance/copies", "/peers"]
        extra = ["/reports", "/search?q=invoice", "/search?q=file-a1b2", "/search?q=zzzz-not-there",
                 "/snapshots?source_id=__S__", "/metrics", "/hub-backup"]
        src0 = json.loads(http("GET", base + "/api/v1/backup-jobs", tok)[1])[0]["id"]
        results = []
        peak = rss_idle
        for p in core + extra:
            path = p.replace("__S__", src0)
            url = base + ("/api/v1" + path if not path.startswith("/metrics") else path)
            times = []
            size = 0
            for _ in range(3):
                t = time.time()
                s, b = http("GET", url, tok)
                times.append(time.time() - t)
                size = len(b)
                peak = max(peak, rss_kb(hub.pid))
            results.append((path, s, min(times), max(times), size))
        # The overview loads all of CORE at once, in parallel.
        import concurrent.futures as cf
        t = time.time()
        with cf.ThreadPoolExecutor(16) as ex:
            list(ex.map(lambda p: http("GET", base + "/api/v1" + p, tok), core))
        overview = time.time() - t
        peak = max(peak, rss_kb(hub.pid))

        # The hub's own backup at this size.
        t = time.time()
        s, b = http("POST", base + "/api/v1/hub-backup/run", tok, body={}, timeout=1800)
        hub_backup_s = time.time() - t
        hb = json.loads(b) if s == 200 else {}
        local = (hb.get("local_files") or [{}])[0].get("bytes")
        peak = max(peak, rss_kb(hub.pid))

        print()
        print(f"start-up with the full catalog: {startup:.1f} s; memory idle {rss_idle / 1024:.0f} MB, "
              f"peak during the calls {peak / 1024:.0f} MB; idle CPU {idle_cpu:.2f} % of one core")
        print(f"overview (16 calls in parallel): {overview:.2f} s")
        print(f"hub's own backup: {hub_backup_s:.1f} s, file {local / 1e6 if local else 0:.0f} MB (HTTP {s})")
        print()
        print(f"{'call':<32} {'status':>6} {'fastest':>9} {'slowest':>9} {'bytes':>10}")
        for p, s, lo, hi, size in results:
            print(f"{p:<32} {s:>6} {lo * 1000:>7.0f}ms {hi * 1000:>7.0f}ms {size:>10}")
    finally:
        if hub.poll() is None:
            hub.send_signal(signal.SIGTERM)
            try:
                hub.wait(60)
            except subprocess.TimeoutExpired:
                hub.kill()
        if not a.keep:
            shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    import urllib.parse  # noqa: E402
    main()
