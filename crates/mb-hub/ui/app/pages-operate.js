/* Operate: Overview, Disks & storage, Backup jobs, Schedules & policies. */
(function () {
  'use strict';
  /* A job's speed limits (KiB/s) in Mbit/s; "no limit" for none. */
  function speedText(b) {
    var m = function (k) { return Math.round(k * 8192 / 10000) / 100 + ' Mbit/s'; };
    if (!b || (!b.upload_kib && !b.download_kib)) return 'no limit';
    return [b.upload_kib ? 'upload ' + m(b.upload_kib) : null, b.download_kib ? 'download ' + m(b.download_kib) : null].filter(Boolean).join(', ');
  }
  var R = window.React, h = R.createElement, F = R.Fragment, MB = window.MB, A = window.MBApp;
  var DATA = ['var(--data-1)', 'var(--data-2)', 'var(--data-3)', 'var(--data-4)', 'var(--data-5)'];

  function tb(n) { return Math.round((n || 0) / 1e10) / 100; }
  function tbLabel(n) { var v = (n || 0) / 1e12; return v >= 10 ? v.toFixed(1) : v.toFixed(2); }
  function sourcesById(core) { return A.index(core.data['/backup-jobs']); }
  function destsById(core) { return A.index(core.data['/destinations']); }
  function backups(core) { return (core.data['/jobs?limit=300'] || []).filter(function (j) { return j.kind === 'backup'; }); }

  /* ------------------------------------------------------------ adapters */
  function outcomes(jobs) {
    var days = [], idx = {}, today = new Date(); today.setUTCHours(0, 0, 0, 0);
    for (var i = 29; i >= 0; i--) {
      var d = new Date(today.getTime() - i * 864e5).toISOString().slice(0, 10);
      idx[d] = days.length; days.push({ date: d, ok: 0, partial: 0, fail: 0 });
    }
    jobs.forEach(function (j) {
      var k = (j.finished_at || '').slice(0, 10);
      if (!(k in idx)) return;
      var b = days[idx[k]];
      if (j.state === 'succeeded') b.ok++; else if (j.state === 'partial') b.partial++; else if (j.state === 'failed' || j.state === 'missed') b.fail++;
    });
    return { days: days, from: days[0].date, to: days[29].date };
  }

  function figures(core) {
    var sources = (core.data['/backup-jobs'] || []).filter(function (s) { return s.enabled; });
    var snaps = (core.data['/snapshots'] || []).filter(function (s) { return s.status === 'present'; });
    var repos = core.data['/repositories'] || [];
    var withSnap = {}; snaps.forEach(function (s) { withSnap[s.source_id] = true; });
    var protectedN = sources.filter(function (s) { return withSnap[s.id]; }).length;
    var newest = snaps.reduce(function (a, s) { return !a || s.time > a.time ? s : a; }, null);
    var day = backups(core).filter(function (j) { return j.finished_at && Date.now() - new Date(j.finished_at) < 864e5; });
    var ok = day.filter(function (j) { return j.state === 'succeeded'; }).length;
    var bad = day.filter(function (j) { return j.state === 'failed' || j.state === 'missed'; }).length;
    var part = day.filter(function (j) { return j.state === 'partial'; }).length;
    var oldest = repos.reduce(function (a, r) { var t = r.last_verify_at || r.created_at; return !a || t < a.t ? { t: t, r: r } : a; }, null);
    var oldAge = oldest ? Date.now() - new Date(oldest.t) : 0;
    return [
      { label: 'Sources protected', value: String(protectedN), unit: '/ ' + sources.length, sub: protectedN < sources.length ? (sources.length - protectedN) + ' without a snapshot' : 'every enabled source', tone: protectedN < sources.length ? 'warning' : undefined },
      { label: 'Newest backup', value: newest ? A.span(Date.now() - new Date(newest.time)) : '—', sub: newest ? A.utcShort(newest.time) : 'no snapshots yet' },
      { label: 'Jobs · 24 h', value: String(ok), unit: 'ok', sub: bad + ' failed or missed · ' + part + ' partial', tone: bad ? 'danger' : part ? 'warning' : undefined },
      { label: 'Oldest unverified', value: oldest ? A.span(oldAge) : '—', sub: oldest ? (oldest.r.source_name + (oldest.r.last_verify_at ? '' : ' · never verified')) : 'no repositories', tone: oldAge > 30 * 864e5 ? 'warning' : undefined }
    ];
  }

  function diskItem(d, core) {
    var plugs = (core.data['/plug-requests'] || []).filter(function (p) { return p.state === 'open' && p.destination_id === d.id; });
    var st = A.diskState(d), online = d.class === 'online';
    if (plugs.length && st === 'offline') st = 'scheduled';
    var note = online ? A.kindLabel(d) + ' · ' + (d.location || '') :
      plugs.length ? 'Requested: ' + plugs[0].reason :
      d.health_detail ? d.health_detail :
      d.state === 'mounted' ? 'Mounted · ' + A.bytes(d.free_bytes_last) + ' free' :
      d.free_bytes_last !== null ? 'On shelf · ' + A.bytes(d.free_bytes_last) + ' free at last mount' : (d.state || '').replace(/_/g, ' ');
    return {
      id: A.destName(d), serial: online ? A.kindLabel(d) : (d.serial || 'no serial'), size: online ? (d.enabled ? 'enabled' : 'disabled') : A.bytes(d.size_bytes, 0),
      state: st, note: note, seen: d.state === 'mounted' || (online && d.available) ? 'live' : d.last_seen_at ? 'seen ' + A.ago(d.last_seen_at) : 'never seen',
      href: (online ? '#storage/' : '#disk/') + d.id
    };
  }

  function jobItem(j, core, prev) {
    var src = sourcesById(core)[j.source_id], dest = destsById(core)[j.destination_id];
    var st = A.jobState(j.state);
    var progress = j.state === 'succeeded' || j.state === 'partial' ? 100 : null;
    return {
      id: A.short(j.id), source: src ? src.name : j.kind, sourcePath: src ? (src.storage_id ? 'storage: ' + A.destName(destsById(core)[src.storage_id]) : (src.paths || []).join(', ')) : j.kind,
      dest: A.destName(dest), destKind: dest && dest.class === 'online' ? 'cloud' : 'disk', state: st, progress: progress,
      progressNote: j.state === 'waiting_for_disk' ? A.destName(dest) + ' not plugged in' : j.error ? j.error.slice(0, 60) : undefined,
      start: j.started_at ? A.utc(j.started_at) : '—', duration: j.started_at ? A.duration(j.started_at, j.finished_at) : '—', last: prev ? A.jobState(prev.state) : undefined
    };
  }
  function jobRows(list, core) {
    var all = backups(core);
    return list.map(function (j) {
      var prev = all.filter(function (x) { return x.source_id === j.source_id && x.destination_id === j.destination_id && x.created_at < j.created_at && x.finished_at; })[0];
      return jobItem(j, core, prev);
    });
  }
  /* JobTable rows link to the job page. */
  function JobLinks(p) {
    return h('div', { className: 'app-linked', onClick: function (e) {
      var tr = e.target.closest('tr'); if (!tr || !tr.parentNode || tr.parentNode.tagName !== 'TBODY') return;
      var i = Array.prototype.indexOf.call(tr.parentNode.children, tr); if (p.ids[i]) location.hash = 'job/' + p.ids[i];
    } }, h(MB.JobTable, { jobs: p.jobs }));
  }

  function timeline(core, upcoming) {
    var start = Date.now() - 18 * 36e5, hours = 24, lanes = {}, src = sourcesById(core);
    function at(t) { return (new Date(t).getTime() - start) / 36e5; }
    backups(core).forEach(function (j) {
      if (!j.started_at) return;
      var a = at(j.started_at), b = j.finished_at ? at(j.finished_at) : 18;
      if (b < 0) return;
      var name = (src[j.source_id] || {}).name || 'source';
      (lanes[name] = lanes[name] || []).push({ start: Math.max(0, a), end: Math.min(hours, b), state: A.jobState(j.state) === 'queued' ? 'running' : A.jobState(j.state), label: A.utcShort(j.started_at) + ' ' + j.state });
    });
    (upcoming || []).forEach(function (u) {
      var a = at(u.at); if (a < 18 || a > hours) return;
      (lanes[u.source] = lanes[u.source] || []).push({ start: a, end: a + .25, state: 'planned', label: A.utcShort(u.at) + ' planned (' + u.schedule + ')' });
    });
    var ticks = [];
    for (var i = 0; i <= 24; i += 4) { var d = new Date(start + i * 36e5); ticks.push(('0' + d.getUTCHours()).slice(-2) + ':00'); }
    return { now: 18, hours: hours, ticks: ticks, lanes: Object.keys(lanes).sort().map(function (k) { return { name: k, runs: lanes[k] }; }), label: 'Backup runs from 18 hours ago to 6 hours ahead, times in UTC' };
  }

  /* Next runs of every enabled schedule (from the hub's cron preview). */
  function useUpcoming(core) {
    var s = R.useState(null), up = s[0], set = s[1];
    var scheds = (core.data && core.data['/schedules']) || [];
    var key = scheds.map(function (x) { return x.id + x.cron + x.enabled; }).join();
    R.useEffect(function () {
      var live = scheds.filter(function (x) { return x.enabled && !x.removed_at; });
      Promise.all(live.map(function (x) { return A.api('/schedules/preview?n=3&cron=' + encodeURIComponent(x.cron)).then(function (r) { return { s: x, next: r.next }; }); }))
        .then(function (rs) {
          var src = core.data ? A.index(core.data['/backup-jobs']) : {}, out = [];
          rs.forEach(function (r) { r.next.forEach(function (t) { out.push({ at: t, schedule: r.s.name, s: r.s, source: (src[r.s.source_id] || {}).name || 'source' }); }); });
          out.sort(function (a, b) { return a.at < b.at ? -1 : 1; });
          set(out);
        }, function () { set([]); });
    }, [key]);
    return up;
  }
  function scheduleItems(up, core) {
    var dests = destsById(core), today = new Date().toISOString().slice(0, 10), tomorrow = new Date(Date.now() + 864e5).toISOString().slice(0, 10);
    return up.slice(0, 6).map(function (u, i) {
      var t = u.s.targets || {}, ids = t.destinations || [], d = ids.length === 1 ? dests[ids[0]] : null;
      var req = null;
      if (d && d.class !== 'online') req = { disk: A.destName(d), state: A.diskState(d), ok: d.state === 'mounted' };
      else if (t.any === 'removable') req = { disk: 'a shelf disk', state: 'offline', ok: false };
      var day = u.at.slice(0, 10), when = new Date(u.at);
      return {
        time: A.utcShort(u.at).replace('Z', ''), day: day === today ? 'Today' : day === tomorrow ? 'Tomorrow' : when.toUTCString().slice(0, 3),
        title: u.source + ' · ' + u.schedule, detail: ids.length ? ids.map(function (x) { return A.destName(dests[x]); }).join(', ') : 'planner picks the disk',
        requires: req, countdown: A.ago(u.at), next: i === 0
      };
    });
  }

  function verification(core) {
    var repos = core.data['/repositories'] || [], dests = destsById(core), now = Date.now();
    var full = repos.filter(function (r) { return r.fully_verified_since; }).length;
    var overdue = 0;
    var rows = repos.map(function (r) {
      var last = r.last_verify_at, age = last ? now - new Date(last) : Infinity, st;
      if (last && r.last_verify_ok === false) st = 'failed';
      else if (!last) st = 'unverified';
      else if (age > 30 * 864e5) { st = 'overdue'; overdue++; }
      else st = 'verified';
      var hist = [];
      for (var i = 0; i < 12; i++) hist.push(i < r.subsets_verified ? 'v' : '');
      if (st === 'failed') hist[Math.max(0, r.subsets_verified)] = 'f';
      return { name: r.source_name + '@' + A.destName(dests[r.destination_id]), state: st, last: last ? A.span(age) : 'never', history: hist };
    });
    var cov = repos.length ? Math.round(repos.reduce(function (a, r) { return a + Math.min(12, r.subsets_verified) / 12; }, 0) / repos.length * 100) : 0;
    return {
      coverage: cov, window: '12 runs', repos: rows,
      summary: 'Each run reads back the next 1/12 of the data · ' + full + ' of ' + repos.length + ' repositories fully read',
      outstanding: overdue ? overdue + ' overdue' : undefined
    };
  }

  function catalogue(core) {
    var snaps = (core.data['/snapshots'] || []).filter(function (s) { return s.status === 'present'; });
    var repos = core.data['/repositories'] || [], src = sourcesById(core), per = {};
    snaps.forEach(function (s) {
      var p = per[s.source_id] = per[s.source_id] || { n: 0, latest: null };
      p.n++; if (!p.latest || s.time > p.latest.time) p.latest = s;
    });
    var ds = Object.keys(per).map(function (k, i) { return { name: (src[k] || {}).name || 'source', snapshots: per[k].n, size: A.bytes(per[k].latest.total_bytes), color: DATA[i % DATA.length], bytes: per[k].latest.total_bytes }; })
      .sort(function (a, b) { return b.bytes - a.bytes; }).slice(0, 5);
    return {
      stats: [{ label: 'Sources', value: String((core.data['/backup-jobs'] || []).length) }, { label: 'Repositories', value: String(repos.length) }, { label: 'Snapshots', value: String(snaps.length) }],
      datasets: ds
    };
  }

  function storage(core) {
    var all = core.data['/destinations'] || [];
    var disks = all.filter(function (d) { return d.class !== 'online' && d.state !== 'retired' && d.state !== 'new' && d.state !== 'unknown_foreign'; });
    var online = all.filter(function (d) { return d.class === 'online'; });
    var total = 0, free = 0, rows = [];
    disks.forEach(function (d) {
      var t = d.total_bytes_last || d.size_bytes || 0, f = d.free_bytes_last !== null ? d.free_bytes_last : t;
      total += t; free += f;
      rows.push({ id: A.destName(d), usedPct: t ? Math.round((t - f) / t * 100) : 0, used: tbLabel(t - f), size: A.bytes(t, 0), stale: d.state !== 'mounted', asOf: A.date(d.last_seen_at) });
    });
    /* Stored size per source on shelf disks: data added by its present snapshots. */
    var per = {}, src = sourcesById(core), onDisk = A.index(disks);
    (core.data['/snapshots'] || []).forEach(function (s) {
      if (s.status !== 'present' || !onDisk[s.destination_id]) return;
      per[s.source_id] = (per[s.source_id] || 0) + (s.data_added_packed || 0);
    });
    var segs = Object.keys(per).map(function (k, i) { return { label: (src[k] || {}).name || 'source', value: tb(per[k]), color: DATA[i % DATA.length] }; });
    var snaps = (core.data['/snapshots'] || []).filter(function (s) { return s.status === 'present'; });
    var newest = snaps.reduce(function (a, s) { return !a || s.time > a.time ? s : a; }, null);
    var mounted = disks.filter(function (d) { return d.state === 'mounted'; }).length;
    return {
      total: tb(total) || 1, totalLabel: tbLabel(total), freeLabel: A.bytes(free) + ' free · as of each disk’s last mount',
      segments: segs, disks: rows, diskCount: disks.length, disksSub: mounted + ' connected · ' + (disks.length - mounted) + ' on shelf · ' + online.length + ' online',
      lastBackup: newest ? A.span(Date.now() - new Date(newest.time)) : '—', lastBackupUnit: newest ? 'ago' : '', lastBackupSub: newest ? (src[newest.source_id] || {}).name + ' · ' + A.utcShort(newest.time) : 'no snapshots yet',
      labels: ['Shelf disks', 'Known capacity', 'Last backup'],
      note: online.length ? '* Last known value. Online storage (' + online.length + ') does not report capacity and is not included.' : '* Last known value: offline disks report usage from their last mount.'
    };
  }

  function eventItems(list) {
    return (list || []).slice(-12).reverse().map(function (e) {
      return { id: String(e.seq), t: A.utc(e.created_at).replace('Z', ''), iso: e.created_at, severity: A.eventSeverity(e), msg: e.title, meta: e.body };
    });
  }

  /* ------------------------------------------------------------ Overview */
  /* Everything that needs the admin, most serious first, as one list that
     runs across the page (two columns where there is room). Long lists
     fold after eight items. */
  var SEV = { error: ['danger', 'alert-octagon'], warning: ['warning', 'alert-triangle'], info: ['info', 'info'] };
  function Attention(p) {
    var os = R.useState(false), all = os[0], setAll = os[1], act = A.useAction();
    var list = all ? p.issues : p.issues.slice(0, 8);
    var role = (A.me() || {}).effective_role, op = role === 'admin' || role === 'operator';
    /* A failed, partial or missed run can be set aside: it stays in the
       history with its log, the next scheduled run goes ahead as usual. */
    function dismiss(id) {
      act.run(A.api('/jobs/' + id + '/dismiss', { method: 'POST', body: {} }).then(p.onChanged), 'Dismissed: it no longer needs attention. The run stays in the history.');
    }
    return h(F, null,
      h(A.ActionResult, { action: act }),
      h('div', { className: 'mb-issues app-attn-list', role: 'list', 'aria-label': 'Needs attention' }, list.map(function (it, i) {
        var t = SEV[it.severity] || SEV.info;
        return h('div', { key: i, role: 'listitem', className: 'mb-issue mb-tone-' + t[0] },
          h(MB.Icon, { name: t[1], size: 16 }),
          h('div', { style: { minWidth: 0 } }, h('div', { className: 'mb-issue-title' }, it.title), h('div', { className: 'mb-issue-detail' }, it.detail)),
          h('div', { className: 'mb-row', style: { gap: 6, flexShrink: 0 } },
            it.dismiss && op ? h(MB.Button, { size: 'sm', variant: 'ghost', icon: 'x', disabled: act.state.busy, title: 'Set this run aside: it stays in the history, the next run goes ahead as usual', onClick: function () { dismiss(it.dismiss); } }, 'Dismiss') : null,
            it.action ? h(MB.Button, { size: 'sm', href: it.action.href || '#', iconAfter: 'chevron-right' }, it.action.label) : null));
      })),
      p.issues.length > 8 ? h('div', { className: 'app-attn-more' }, h(MB.Button, { size: 'sm', variant: 'ghost', icon: all ? 'minus-circle' : 'chevron-down', onClick: function () { setAll(!all); } }, all ? 'Show fewer' : 'Show all ' + p.issues.length)) : null);
  }
  /* The last 30 days of backup runs, big enough to read, with the three
     numbers an admin asks first. */
  function Runs(p) {
    var o = p.outcomes, days = o.days;
    function rate(list) { var n = 0, ok = 0; list.forEach(function (d) { n += d.ok + d.partial + d.fail; ok += d.ok; }); return n ? Math.round(ok / n * 1000) / 10 + '%' : '—'; }
    var week = days.slice(-7), bad = days.filter(function (d) { return d.fail; }).length, part = days.filter(function (d) { return !d.fail && d.partial; }).length;
    var today = days[days.length - 1], todayN = today.ok + today.partial + today.fail;
    return h(F, null,
      h('div', { className: 'mb-metrics app-runs-figs' },
        h(MB.Metric, { label: 'Succeeded · 7 days', value: rate(week), sub: rate(days) + ' over 30 days', size: 'sm' }),
        h(MB.Metric, { label: 'Days with a failure', value: String(bad), unit: '/ 30', sub: part + ' more with partial runs', size: 'sm' }),
        h(MB.Metric, { label: 'Today', value: String(todayN), unit: todayN === 1 ? 'run' : 'runs', sub: today.fail ? today.fail + ' failed' : today.partial ? today.partial + ' partial' : todayN ? 'all succeeded' : 'none yet', size: 'sm' })),
      h('div', { className: 'app-runs' }, h(MB.OutcomeStrip, Object.assign({ label: 'Runs per day' }, o))));
  }

  window.MBPages.overview = function Overview(p) {
    var core = p.core, up = useUpcoming(core), conn = A.useConnected();
    var cs = A.cardState(core);
    if (!core.data) return h(MB.BentoGrid, { layout: 'overview' }, ['health', 'runs', 'storage', 'sched', 'jobs', 'disks', 'verify', 'cat', 'sites', 'events'].map(function (a) { return h(MB.BentoCard, Object.assign({ key: a, area: a, title: '' }, cs)); }));
    var ev = p.health, st = conn === false ? { state: 'disconnected', stateTitle: 'Lost the live connection', stateText: 'Reconnecting; nothing on screen is current.' } : {};
    var jobs = backups(core), recent = jobs.slice(0, 6), dests = core.data['/destinations'] || [];
    var dl = dests.filter(function (d) { return d.state !== 'retired'; }).map(function (d) { return diskItem(d, core); });
    var sum = { connected: 0, offline: 0, scheduled: 0, attention: 0 };
    dl.forEach(function (d) { if (d.state === 'connected') sum.connected++; else if (d.state === 'scheduled') sum.scheduled++; else if (d.state === 'offline') sum.offline++; else sum.attention++; });
    var running = jobs.filter(function (j) { return j.state === 'running' || j.state === 'verifying'; }).length;
    var waiting = jobs.filter(function (j) { return j.state === 'waiting_for_disk'; }).length;
    var status = core.data['/status'];
    var plugs = (core.data['/plug-requests'] || []).filter(function (r) { return r.state === 'open'; }), byId = destsById(core);
    var day = (core.data['/jobs?limit=300'] || []).filter(function (j) { return j.kind === 'backup' && Date.now() - new Date(j.finished_at || j.created_at) < 864e5 && ['succeeded', 'failed', 'partial', 'missed'].indexOf(j.state) >= 0; });
    var dayOk = day.filter(function (j) { return j.state === 'succeeded'; }).length;
    var rules = (core.data['/assurance/copies'] || []).filter(function (j) { return j.enabled && j.status !== 'no_rule'; }), met = rules.filter(function (j) { return j.status === 'met'; }).length;
    var peers = (core.data['/peers'] || []).filter(function (x) { return x.state === 'active'; });
    var first = ev.issues.filter(function (i) { return i.severity !== 'info'; })[0];
    var needs = h(A.Tiles, null,
      h(A.Tile, { href: first ? first.action.href : '#logs', icon: ev.status === 'healthy' ? 'check-circle' : ev.status === 'down' ? 'x-octagon' : 'alert-triangle', tone: ev.status === 'healthy' ? 'good' : ev.status === 'down' ? 'danger' : 'warning', value: ev.status === 'healthy' ? 'All good' : ev.detail, label: 'Hub health', sub: first ? first.title : 'every check passing' }),
      h(A.Tile, { href: plugs.length ? '#plug/' + plugs[0].destination_id : '#disks/usb', icon: 'plug', tone: plugs.length ? 'info' : null, value: plugs.length ? A.destName(byId[plugs[0].destination_id]) : 'Nothing', label: plugs.length ? 'Please plug in' : 'to plug in now', sub: plugs.length ? 'window ends ' + A.ago(plugs[0].window_end) + (plugs.length > 1 ? ' · +' + (plugs.length - 1) + ' more' : '') : sum.connected + ' connected · ' + sum.offline + ' on the shelf' }),
      h(A.Tile, { href: dayOk < day.length ? '#jobs/problems' : '#jobs/history', ring: day.length ? dayOk / day.length : 0, ringLabel: dayOk + ' of ' + day.length + ' backups succeeded in 24 hours', tone: dayOk < day.length ? 'danger' : 'good', value: day.length ? dayOk + ' / ' + day.length : '—', label: 'Backups OK · 24 h', sub: running + ' running · ' + waiting + ' waiting for a disk' }),
      h(A.Tile, { href: '#verification/copies', ring: rules.length ? met / rules.length : 0, ringLabel: met + ' of ' + rules.length + ' copy rules met', tone: met < rules.length ? 'warning' : 'good', value: rules.length ? met + ' / ' + rules.length : '—', label: 'Copy rules met', sub: rules.length ? (rules.length - met ? (rules.length - met) + ' with too few copies' : 'enough copies everywhere') : 'no rules set' }));
    var open = ev.issues.filter(function (i) { return i.severity !== 'info'; }).length;
    return h(F, null, h('div', { className: 'app-overview-band' }, needs), h(MB.BentoGrid, { layout: 'overview', className: ev.issues.length ? 'app-ov-attn' : 'app-ov-calm' },
      ev.issues.length ? h(MB.BentoCard, Object.assign({ area: 'attn', icon: ev.status === 'down' ? 'x-octagon' : open ? 'alert-triangle' : 'info', tone: ev.status === 'down' ? 'danger' : open ? 'warning' : null, title: 'Needs attention',
        meta: ev.issues.length + (ev.issues.length === 1 ? ' item' : ' items') + (open < ev.issues.length ? ' · ' + (ev.issues.length - open) + ' for your information' : '') }, st), h(Attention, { issues: ev.issues, onChanged: core.reload })) : null,
      h(MB.BentoCard, Object.assign({ area: 'health', hero: true, className: 'app-health', tone: ev.status === 'healthy' ? 'good' : ev.status === 'down' ? 'danger' : 'warning', icon: 'activity', title: 'Hub health', meta: status.site_name + ' · evaluated ' + A.utc(new Date().toISOString()),
        actions: h(MB.Button, { size: 'sm', variant: 'ghost', icon: 'refresh', 'aria-label': 'Re-evaluate', onClick: core.reload }) }, st),
        h(MB.HealthPanel, { status: ev.status, verdict: ev.verdict, summary: (ev.issues.length ? ev.issues.length + (ev.issues.length === 1 ? ' open item, listed above' : ' open items, listed above') : 'nothing open') + ' · ' + ev.subsystems.filter(function (s) { return s.state === 'healthy'; }).length + ' of ' + ev.subsystems.length + ' subsystems healthy', subsystems: ev.subsystems, figures: figures(core) })),
      h(MB.BentoCard, Object.assign({ area: 'runs', icon: 'activity', title: 'Backup runs', meta: 'last 30 days · UTC', footerLink: { label: 'Job history', href: '#jobs/history' } }, st), h(Runs, { outcomes: outcomes(jobs) })),
      h(MB.BentoCard, Object.assign({ area: 'storage', icon: 'drive', title: 'Storage', meta: dests.length + ' destinations', footerLink: { label: 'Disks & storage', href: '#disks' } }, st), h(MB.StorageOverview, storage(core))),
      h(MB.BentoCard, Object.assign({ area: 'sched', flush: true, icon: 'calendar', title: 'Upcoming', meta: 'UTC', footerLink: { label: 'All schedules', href: '#schedules' } },
        up === null ? { state: 'loading' } : up.length ? st : { state: 'empty', stateTitle: 'No scheduled runs', stateText: 'Add a schedule to have MagpieBox plan backups and disk plug-ins.', stateAction: h(MB.Button, { size: 'sm', href: '#schedules', icon: 'plus-circle' }, 'Schedules') }),
        up && up.length ? h(MB.ScheduleList, { items: scheduleItems(up, core) }) : null),
      h(MB.BentoCard, Object.assign({ area: 'jobs', flush: true, icon: 'jobs', title: 'Backup operations', meta: running + ' running · ' + waiting + ' waiting', actions: h(MB.Button, { size: 'sm', href: '#jobs', iconAfter: 'arrow-right' }, 'All jobs') },
        recent.length ? st : { state: 'empty', stateTitle: 'No backups yet', stateText: 'Add a source and run its first backup.', stateAction: h(MB.Button, { size: 'sm', href: '#jobs', icon: 'plus-circle' }, 'Sources') }),
        recent.length ? h(F, null, h(JobLinks, { jobs: jobRows(recent, core), ids: recent.map(function (j) { return j.id; }) }), h(MB.ExecutionTimeline, timeline(core, up))) : null),
      h(MB.BentoCard, Object.assign({ area: 'disks', flush: true, icon: 'drive', title: 'Disks & storage', meta: dl.length + ' registered', footerLink: { label: 'Disks & storage', href: '#disks' } },
        dl.length ? st : { state: 'empty', stateTitle: 'No disks or storage yet', stateText: 'Plug in a USB disk or add online storage.' }),
        dl.length ? h(MB.DiskList, { summary: sum, disks: dl }) : null),
      h(MB.BentoCard, Object.assign({ area: 'verify', icon: 'shield-check', title: 'Verification', meta: 'data read back, not just exit codes', footerLink: { label: 'Verification', href: '#verification' } }, st), h(MB.VerificationSummary, verification(core))),
      h(MB.BentoCard, Object.assign({ area: 'cat', icon: 'catalogue', title: 'Snapshots', meta: 'catalogue', footerLink: { label: 'Snapshots & restore', href: '#catalogue' } }, st), h(MB.CatalogueSummary, catalogue(core))),
      h(MB.BentoCard, { area: 'sites', icon: 'sites', title: 'Sites & federation', meta: (peers.length + 1) + ' hub' + (peers.length ? 's' : ''), footerLink: { label: 'Sites & federation', href: '#sites' } },
        h('div', { className: peers.length ? null : 'app-topo-solo' }, h(MB.SiteTopology, { sites: [{ name: status.site_name, state: 'local', short: 'this hub · v' + status.version, detail: 'local' }].concat(peers.map(function (x) { return { name: x.name, state: x.stale ? 'stale' : 'connected', short: x.kind === 'partner' ? 'partner' : 'same organisation', detail: x.stale ? (x.last_error || 'cannot be reached') : 'linked' }; })) }))),
      h(MB.BentoCard, Object.assign({ area: 'events', flush: true, icon: 'logs', title: 'Recent events', meta: 'UTC · live', footerLink: { label: 'Activity logs', href: '#logs' } }, st), h(MB.EventStream, { events: eventItems(core.data['/events?limit=200']) }))));
  };

  /* ------------------------------------------------------------ Disks & storage */
  /* The shelf: every registered USB disk as a tile, as it sits on the
     shelf — name, state, how full it was at its last mount, when it was
     last plugged in, and whether MagpieBox is asking for it. */
  function Shelf(p) {
    var core = p.core;
    var disks = (core.data['/destinations'] || []).filter(function (d) { return d.class !== 'online' && d.seq_number && d.state !== 'retired' && d.state !== 'lost'; });
    if (!disks.length) return null;
    var asked = {};
    (core.data['/plug-requests'] || []).forEach(function (q) { if (q.state === 'open') asked[q.destination_id] = q; });
    return h(MB.BentoCard, { span: 12, icon: 'drive', title: 'Shelf', meta: disks.length + ' USB disk' + (disks.length === 1 ? '' : 's') },
      h('ul', { className: 'app-shelf' }, disks.map(function (d) {
        var total = d.total_bytes_last || d.size_bytes, used = d.free_bytes_last != null && total ? 1 - d.free_bytes_last / total : null;
        var st = asked[d.id] && A.diskState(d) === 'offline' ? 'scheduled' : A.diskState(d);
        return h('li', { key: d.id, className: 'app-shelf-disk' + (asked[d.id] ? ' is-asked' : '') + (d.state === 'mounted' || ['writing', 'verifying', 'eject_pending'].indexOf(d.state) >= 0 ? ' is-in' : '') },
          h('a', { href: '#disk/' + d.id, className: 'app-shelf-name' }, A.destName(d)),
          h(MB.Badge, { kind: 'disk', state: st }),
          h('div', { className: 'app-shelf-bar', role: 'img', 'aria-label': used == null ? 'Fill level not known yet' : Math.round(used * 100) + '% full at last mount' },
            h('i', { style: { width: (used == null ? 0 : Math.max(2, Math.round(used * 100))) + '%' } })),
          h('div', { className: 'mb-t3' }, A.bytes(d.size_bytes, 0), used == null ? '' : ' · ' + A.bytes(d.free_bytes_last) + ' free'),
          h('div', { className: 'mb-t3' }, d.last_plugged_at ? 'plugged in ' + A.ago(d.last_plugged_at) : 'never plugged in'),
          asked[d.id] ? h('a', { className: 'mb-btn mb-btn-primary mb-btn-sm', href: '#plug/' + d.id }, h(MB.Icon, { name: 'plug', size: 13 }), 'Plug it in') : null);
      })));
  }

  /* Destinations of linked hubs this hub may use (ADR-010), as last
     synced, labelled by site. */
  function OtherSites() {
    var peers = A.useLoad(['/peers']), list = ((peers.data && peers.data['/peers']) || []).filter(function (x) { return x.state === 'active'; });
    var inv = A.useLoad(list.map(function (x) { return '/peers/' + x.id + '/inventory'; }));
    if (!list.length) return null;
    var rows = [];
    list.forEach(function (x) {
      var c = inv.data && inv.data['/peers/' + x.id + '/inventory'], ds = c && c.inventory ? c.inventory.destinations : [];
      ds.forEach(function (d) {
        rows.push(h('tr', { key: x.id + d.id },
          h('td', null, h('b', null, d.name), h('div', { className: 'mb-t3' }, d.class === 'online' ? d.kind : 'USB disk')),
          h('td', null, h('a', { href: '#site/' + x.id }, x.name), x.stale ? h(MB.Badge, { kind: 'site', state: 'stale' }) : null),
          h('td', null, d.state.replace(/_/g, ' ')),
          h('td', { className: 'mb-mono' }, d.free_bytes != null ? A.bytes(d.free_bytes) : '—'),
          h('td', { className: 'mb-t3' }, d.usable ? (d.quota_bytes ? 'usable, up to ' + A.bytes(d.quota_bytes, 0) : 'usable') : 'excluded')));
      });
    });
    return h(MB.BentoCard, { span: 12, flush: true, icon: 'sites', title: 'At other sites', meta: 'destinations of linked hubs, as last synced' },
      h(A.Table, { cols: ['Destination', 'Site', 'State', 'Free', 'For this hub'], empty: 'The linked hubs share no destinations with this hub.', rows: rows }));
  }

  /* Disks & storage: a summary band, then one tab at a time (#disks/<tab>):
     USB disks (the shelf), online storage, other sites, the plug-in
     assistant, devices & allow-rules, labels. */
  var DISK_TABS = ['usb', 'online', 'offline', 'sites', 'plug', 'devices', 'labels'];
  var ATTENTION = ['attention', 'failed', 'quarantined', 'new'];

  window.MBPages.disks = function Disks(p) {
    var core = p.core, tab = DISK_TABS.indexOf(p.route.id) >= 0 ? p.route.id : 'usb';
    var peers = A.useLoad(['/peers']);
    if (!core.data) return h(MB.BentoGrid, null, h(MB.BentoCard, Object.assign({ span: 12, title: 'Disks & storage' }, A.cardState(core))));
    var dests = core.data['/destinations'] || [];
    var usb = dests.filter(function (d) { return d.class !== 'online'; }), online = dests.filter(function (d) { return d.class === 'online'; });
    var plugs = (core.data['/plug-requests'] || []).filter(function (r) { return r.state === 'open'; });
    var live = usb.filter(function (d) { return ['retired', 'lost', 'new', 'unknown_foreign'].indexOf(d.state) < 0; });
    var inNow = live.filter(function (d) { var s = A.diskState(d); return s === 'connected' || s === 'writing'; }).length;
    var shelfN = live.filter(function (d) { return A.diskState(d) === 'offline' || A.diskState(d) === 'scheduled'; }).length;
    var attn = usb.filter(function (d) { return ATTENTION.indexOf(A.diskState(d)) >= 0; }).length;
    var reach = online.filter(function (d) { return d.enabled && A.diskState(d) === 'connected'; }).length, onlineOn = online.filter(function (d) { return d.enabled; }).length;
    var linked = ((peers.data && peers.data['/peers']) || []).filter(function (x) { return x.state === 'active'; }).length;
    var next = plugs[0], byId = destsById(core);
    var tabs = [
      { id: 'usb', label: 'USB disks', icon: 'drive', count: attn ? String(attn) : null, tone: 'warning', countLabel: 'need attention' },
      { id: 'online', label: 'Online storage', icon: 'cloud', count: onlineOn - reach ? String(onlineOn - reach) : null, tone: 'warning', countLabel: 'unreachable' },
      { id: 'offline', label: 'Offline', icon: 'unplug' },
      linked ? { id: 'sites', label: 'At other sites', icon: 'sites' } : null,
      { id: 'plug', label: 'Plug-in assistant', icon: 'plug', count: plugs.length ? String(plugs.length) : null, tone: 'info', countLabel: 'requested' },
      { id: 'devices', label: 'Devices & allow-rules', icon: 'shield' },
      { id: 'labels', label: 'Labels', icon: 'catalogue' }
    ];
    var body = tab === 'online' ? h(OnlineTab, { core: core, list: online })
      : tab === 'offline' ? h(OfflineTab, { core: core, online: online })
      : tab === 'sites' ? h(OtherSites)
      : tab === 'plug' ? h('div', { className: 'mb-span-12 app-embed' }, h(window.MBPages.plug, { core: core, route: { id: null }, embedded: true }))
      : tab === 'devices' ? h('div', { className: 'mb-span-12 app-embed' }, h(window.MBPages.devices, { embedded: true }))
      : tab === 'labels' ? h(LabelsTab, { disks: live.filter(function (d) { return d.seq_number; }) })
      : h(UsbTab, { core: core, list: usb, plugs: plugs, reload: core.reload });
    return h(MB.BentoGrid, null,
      h(A.Tiles, null,
        h(A.Tile, { href: '#disks/usb', ring: live.length ? inNow / live.length : 0, ringLabel: inNow + ' of ' + live.length + ' disks plugged in', tone: 'good', value: inNow + ' / ' + live.length, label: 'USB disks plugged in', sub: shelfN + ' on the shelf' }),
        h(A.Tile, { href: '#disks/online', ring: onlineOn ? reach / onlineOn : 0, ringLabel: reach + ' of ' + onlineOn + ' reachable', tone: reach < onlineOn ? 'warning' : 'good', value: onlineOn ? reach + ' / ' + onlineOn : '0', label: 'Online storage reachable', sub: onlineOn ? (onlineOn - reach ? (onlineOn - reach) + ' unreachable' : 'all reachable') : 'none added' }),
        h(A.Tile, { href: next ? '#plug/' + next.destination_id : '#disks/plug', icon: 'plug', tone: next ? 'info' : null, value: next ? A.destName(byId[next.destination_id]) : 'None', label: next ? 'Please plug in' : 'Plug-in requests', sub: next ? 'window ends ' + A.ago(next.window_end) + (plugs.length > 1 ? ' · +' + (plugs.length - 1) + ' more' : '') : 'nothing to plug in now' }),
        h(A.Tile, { href: '#disks/usb', icon: attn ? 'alert-triangle' : 'check', tone: attn ? 'warning' : 'good', value: String(attn), label: 'USB disks need attention', sub: attn ? 'new, failing or quarantined' : 'all healthy' })),
      h(A.Tabs, { base: 'disks', active: tab, tabs: tabs, label: 'Disks & storage sections' }),
      body);
  };

  /* USB disks as tiles on a shelf (or as a table for many disks). */
  function UsbTab(p) {
    var fs = R.useState('active'), f = fs[0], setF = fs[1], vs = R.useState(p.list.length > 24 ? 'table' : 'tiles'), view = vs[0], setView = vs[1];
    var asked = {};
    p.plugs.forEach(function (q) { asked[q.destination_id] = q; });
    function st(d) { var s = A.diskState(d); return asked[d.id] && s === 'offline' ? 'scheduled' : s; }
    var list = p.list.filter(function (d) {
      var s = st(d);
      return f === 'active' ? s !== 'retired' : f === 'in' ? s === 'connected' || s === 'writing' : f === 'shelf' ? s === 'offline' || s === 'scheduled' : f === 'attention' ? ATTENTION.indexOf(s) >= 0 : s === 'retired';
    });
    var admin = A.can('admin'), rescan = A.useRescan(p.reload);
    return h(MB.BentoCard, { span: 12, icon: 'drive', title: 'USB disks', meta: p.list.filter(function (d) { return st(d) !== 'retired'; }).length + ' in use', actions: rescan.button },
      rescan.result,
      h('div', { className: 'app-toolbar' },
        h(A.Chips, { label: 'Show', value: f, onChange: setF, options: [['active', 'All'], ['in', 'Plugged in'], ['shelf', 'On the shelf'], ['attention', 'Need attention'], ['retired', 'Retired']] }),
        h(A.Chips, { label: 'View', value: view, onChange: setView, options: [['tiles', 'Tiles'], ['table', 'Table']] })),
      !list.length ? h('div', { className: 'mb-card-state' }, h('b', null, p.list.length ? 'No disk in this view' : 'No USB disks yet'),
        h('span', { className: 'mb-t2' }, p.list.length ? 'Choose another filter.' : admin ? 'Allow the USB port your disks use (Devices & allow-rules), then plug a disk in.' : 'An admin registers the first disk.'))
      : view === 'table' ? h(MB.DiskList, { disks: list.map(function (d) { return diskItem(d, { data: { '/plug-requests': p.plugs } }); }) })
      : h('ul', { className: 'app-shelf app-disk-tiles' }, list.map(function (d) {
        var total = d.total_bytes_last || d.size_bytes, used = d.free_bytes_last != null && total ? 1 - d.free_bytes_last / total : null, s = st(d);
        var cls = s === 'connected' || s === 'writing' ? ' is-in' : asked[d.id] ? ' is-asked' : ATTENTION.indexOf(s) >= 0 ? ' is-bad' : s === 'retired' ? ' is-retired' : '';
        return h('li', { key: d.id, className: 'app-shelf-disk' + cls },
          h('div', { className: 'app-disk-head' }, h('a', { href: '#disk/' + d.id, className: 'app-shelf-name' }, A.destName(d)), h(MB.Badge, { kind: 'disk', state: s })),
          s === 'new' ? null : h('div', { className: 'app-shelf-bar', role: 'img', 'aria-label': used == null ? 'Fill level not known yet' : Math.round(used * 100) + '% full' },
            h('i', { style: { width: (used == null ? 0 : Math.max(2, Math.round(used * 100))) + '%' } })),
          h('div', { className: 'mb-t3' }, A.bytes(d.size_bytes, 0), used == null || s === 'new' ? '' : ' · ' + A.bytes(d.free_bytes_last) + ' free' + (d.state === 'mounted' ? '' : ' at last mount')),
          h('div', { className: 'mb-t3' }, s === 'new' ? (d.model || 'new disk') + ' · waiting for approval' : d.health_detail ? d.health_detail : d.last_plugged_at ? 'plugged in ' + A.ago(d.last_plugged_at) : 'never plugged in'),
          d.kept_offsite ? h('div', { className: 'mb-t3' }, 'kept offsite') : null,
          asked[d.id] ? h('a', { className: 'mb-btn mb-btn-primary mb-btn-sm', href: '#plug/' + d.id }, h(MB.Icon, { name: 'plug', size: 13 }), 'Plug it in')
            : s === 'new' && admin ? h('a', { className: 'mb-btn mb-btn-secondary mb-btn-sm', href: '#disk/' + d.id }, 'Review') : null);
      })));
  }

  /* Online storage as tiles: kind, where, reachable or not. */
  function OnlineTab(p) {
    var admin = A.can('admin');
    return h(MB.BentoCard, { span: 12, icon: 'cloud', title: 'Online storage', meta: p.list.length + ' added',
      actions: admin ? h(MB.Button, { size: 'sm', variant: 'primary', icon: 'plus-circle', href: '#storage-new' }, 'Add storage') : null },
      !p.list.length ? h('div', { className: 'mb-card-state' }, h('b', null, 'No online storage yet'), h('span', { className: 'mb-t2' }, 'A NAS share, SFTP server, S3 bucket or cloud drive can hold copies next to the USB disks.'))
      : h('ul', { className: 'app-shelf app-disk-tiles' }, p.list.map(function (d) {
        var s = A.diskState(d);
        return h('li', { key: d.id, className: 'app-shelf-disk' + (s === 'connected' ? ' is-in' : s === 'offline' ? ' is-retired' : ' is-bad') },
          h('div', { className: 'app-disk-head' }, h('a', { href: '#storage/' + d.id, className: 'app-shelf-name app-store-name' }, A.destName(d)), h(MB.Badge, { kind: 'disk', state: s, label: !d.enabled ? 'disabled' : s === 'connected' ? 'reachable' : s === 'attention' ? 'unreachable' : undefined })),
          h('div', { className: 'mb-t2' }, A.kindLabel(d)),
          h('div', { className: 'mb-t3 mb-mono app-store-where' }, d.location || ''),
          d.health_detail && s !== 'connected' ? h('div', { className: 'mb-t3' }, d.health_detail) : null,
          d.kept_offsite ? h('div', { className: 'mb-t3' }, 'kept offsite') : null);
      })));
  }

  /* Offline: every USB disk that is not plugged in (on the shelf, lost,
     retired, and new or foreign disks that were unplugged before they were
     formatted) and online storage that is off or cannot be reached, with
     what can be done about each (owner 2026-12-25). */
  var OFF_WORD = { on_shelf: 'on the shelf', requested: 'asked for', lost: 'lost', retired: 'retired', quarantine: 'quarantined', new: 'new, never formatted', unknown_foreign: 'has other data, never formatted', formatting: 'formatting was cut short' };
  /* The name the hub uses in messages and typed confirmations. */
  function hubName(d) { return d.name || ((d.model || 'disk') + ' ' + (d.serial || '(no serial)')); }
  function OfflineTab(p) {
    var load = A.useLoad(['/disks']), act = A.useAction(), dl = R.useState(null), dialog = dl[0], setDialog = dl[1], admin = A.can('admin');
    var fs = R.useState('all'), f = fs[0], setF = fs[1];
    if (!load.data) return h(MB.BentoCard, Object.assign({ span: 12, title: 'Offline' }, A.cardState(load)));
    var repos = p.core.data['/repositories'] || [];
    var count = function (id) { return repos.filter(function (r) { return r.destination_id === id; }).length; };
    var disks = (load.data['/disks'] || []).filter(function (d) { return !d.attached; });
    var shown = disks.filter(function (d) { return f === 'all' ? d.state !== 'retired' : f === 'retired' ? d.state === 'retired' : f === 'lost' ? d.state === 'lost' : d.state === 'new' || d.state === 'unknown_foreign' || d.state === 'formatting'; });
    var off = p.online.filter(function (d) { return !d.enabled || A.diskState(d) !== 'connected'; });
    function done(r) { load.reload(); p.core.reload(); return r; }
    function run(path, method, body, msg) { setDialog(null); act.run(A.api(path, { method: method, body: body || {} }).then(done), msg); }
    function actions(d) {
      if (!admin) return null;
      var n = count(d.id), name = A.destName(d), never = !d.seq_number && (d.state === 'new' || d.state === 'unknown_foreign');
      var b = [];
      if (d.state === 'on_shelf' || d.state === 'requested') b.push(h(MB.Button, { key: 'l', size: 'sm', variant: 'ghost', icon: 'alert-triangle', onClick: function () { setDialog({ lost: d }); } }, 'Mark lost…'));
      if (d.state === 'lost') b.push(h(MB.Button, { key: 'f', size: 'sm', variant: 'ghost', icon: 'check', onClick: function () { run('/disks/' + d.id + '/found', 'POST', {}, name + ' is back on the shelf'); } }, 'Found it'));
      if (['on_shelf', 'requested', 'lost', 'quarantine'].indexOf(d.state) >= 0) b.push(h(MB.Button, { key: 'r', size: 'sm', variant: 'ghost', icon: 'archive', onClick: function () { setDialog({ retire: d, n: n }); } }, 'Retire…'));
      if (never || ((d.state === 'lost' || d.state === 'retired') && !n)) b.push(h(MB.Button, { key: 'x', size: 'sm', variant: 'ghost', icon: 'trash', onClick: function () { setDialog({ remove: d, never: never }); } }, 'Remove…'));
      return h('div', { className: 'mb-row', style: { justifyContent: 'flex-end', flexWrap: 'wrap' } }, b);
    }
    var o = dialog || {};
    return h(F, null,
      h(MB.BentoCard, { span: 12, flush: true, icon: 'unplug', title: 'USB disks not plugged in', meta: disks.filter(function (d) { return d.state !== 'retired'; }).length + ' · ' + disks.filter(function (d) { return d.state === 'retired'; }).length + ' retired' },
        h(A.ActionResult, { action: act }),
        h('div', { className: 'app-toolbar app-pad' }, h(A.Chips, { label: 'Show', value: f, onChange: setF, options: [['all', 'In use'], ['lost', 'Lost'], ['never', 'Never formatted'], ['retired', 'Retired']] })),
        h(A.Table, { cols: ['Disk', 'Model / serial', 'Size', 'State', 'Last plugged in', 'Backups', ''], empty: 'No disk in this view.', rows: shown.map(function (d) {
          return h('tr', { key: d.id },
            h('td', null, h('a', { href: '#disk/' + d.id }, h('b', null, A.destName(d)))),
            h('td', null, d.model || '—', h('div', { className: 'mb-mono mb-t3' }, d.serial || '')),
            h('td', { className: 'mb-mono' }, A.bytes(d.size_bytes, 1)),
            h('td', null, h(MB.Badge, { kind: 'disk', state: A.diskState(d), label: OFF_WORD[d.state] || d.state.replace(/_/g, ' ') }), d.notes ? h('div', { className: 'mb-t3' }, d.notes) : null),
            h('td', { className: 'mb-mono' }, d.last_plugged_at ? A.ago(d.last_plugged_at) : A.ago(d.last_seen_at || d.first_seen_at)),
            h('td', { className: 'mb-mono' }, String(count(d.id))),
            h('td', { className: 'r' }, actions(d)));
        }) }),
        h('p', { className: 'mb-hint app-pad' }, 'Retire a disk you will not use again: its backups stay readable and listed. Remove takes a disk out of this list for good: only one never formatted here, or a lost or retired disk that holds no backups.')),
      h(MB.BentoCard, { span: 12, flush: true, icon: 'cloud', title: 'Online storage that is off or unreachable', meta: String(off.length) },
        h(A.Table, { cols: ['Storage', 'Kind', 'State', 'Why', ''], empty: 'All online storage is on and reachable.', rows: off.map(function (d) {
          return h('tr', { key: d.id },
            h('td', null, h('a', { href: '#storage/' + d.id }, h('b', null, A.destName(d)))),
            h('td', null, A.kindLabel(d)),
            h('td', null, h(MB.Badge, { kind: 'disk', state: A.diskState(d), label: !d.enabled ? 'disabled' : 'unreachable' })),
            h('td', { className: 'mb-t3' }, d.health_detail || (d.enabled ? 'the last connection attempt failed' : 'turned off')),
            h('td', { className: 'r' }, h(MB.Button, { size: 'sm', href: '#storage/' + d.id, iconAfter: 'chevron-right' }, admin ? 'Test, change or remove' : 'Open')));
        }) })),
      o.lost ? h(MB.ConfirmDialog, { icon: 'alert-triangle', title: 'Mark ' + A.destName(o.lost) + ' as lost?', description: 'Use this for a disk that is missing. The planner stops asking for it; its backups stay listed but count as unreachable. Found it later? Press Found it.',
        details: { Disk: A.destName(o.lost) + ' · ' + (o.lost.serial || '') }, confirmText: 'lost', actionLabel: 'Mark lost',
        onCancel: function () { setDialog(null); }, onConfirm: function () { run('/disks/' + o.lost.id + '/mark-lost', 'POST', {}, A.destName(o.lost) + ' marked lost'); } }) : null,
      o.retire ? h(MB.ConfirmDialog, { icon: 'archive', title: 'Retire ' + A.destName(o.retire) + '?', description: 'A retired disk is never used again. Its backups stay readable with plain restic and stay listed in the Catalogue.',
        details: { Disk: A.destName(o.retire) + ' · ' + (o.retire.serial || '') + ' · ' + (OFF_WORD[o.retire.state] || o.retire.state), Repositories: String(o.n) },
        impact: 'The planner stops choosing this disk; the name is not reused.', confirmText: 'retire ' + A.destName(o.retire), actionLabel: 'Retire disk',
        onCancel: function () { setDialog(null); }, onConfirm: function () { run('/disks/' + o.retire.id + '/retire', 'POST', {}, A.destName(o.retire) + ' retired'); } }) : null,
      o.remove ? h(MB.ConfirmDialog, { icon: 'trash', title: 'Remove ' + hubName(o.remove) + ' from the inventory?', description: o.never ? 'It was never formatted here and holds nothing of MagpieBox. If it is plugged in again it shows up as a new disk.' : 'It holds no backups. It is retired and no longer listed; its history stays in the activity log.',
        details: { Disk: A.destName(o.remove) + ' · ' + (o.remove.serial || '') + ' · ' + A.bytes(o.remove.size_bytes, 1) }, confirmText: 'remove ' + hubName(o.remove), actionLabel: 'Remove',
        onCancel: function () { setDialog(null); }, onConfirm: function () { run('/disks/' + o.remove.id, 'DELETE', { confirm: 'remove ' + hubName(o.remove) }, hubName(o.remove) + ' removed'); } }) : null);
  }

  /* Labels: a preview of each disk's label, printed one by one in a chosen
     size or all together on an A4 sheet. */
  function LabelsTab(p) {
    var sizes = A.useLoad(['/disks/label-sizes']), ss = R.useState(''), size = ss[0], setSize = ss[1];
    var list = ((sizes.data && sizes.data['/disks/label-sizes']) || []).filter(function (x) { return x.key !== '70x37'; });
    var q = size ? '?size=' + size : '';
    return h(MB.BentoCard, { span: 12, icon: 'catalogue', title: 'Disk labels', meta: 'stick one on each disk: its name, site and a QR code to its page',
      actions: h('div', { className: 'mb-row' },
        h('select', { className: 'mb-input', 'aria-label': 'Label size', value: size, onChange: function (e) { setSize(e.target.value); }, style: { width: 'auto' } },
          list.map(function (x) { return h('option', { key: x.key, value: x.key }, x.title); })),
        h('a', { className: 'mb-btn mb-btn-secondary mb-btn-sm', href: '/disks/labels', target: '_blank', rel: 'noopener', title: 'Every disk on an A4 sheet (3 × 8 labels of 70 × 37 mm)' }, h(MB.Icon, { name: 'catalogue', size: 14 }), 'Print all on A4')) },
      !p.disks.length ? h('div', { className: 'mb-card-state' }, h('b', null, 'No registered disks'), h('span', { className: 'mb-t2' }, 'A disk gets its name and label when it is approved.'))
      : h('ul', { className: 'app-labels' }, p.disks.map(function (d) {
        return h('li', { key: d.id },
          h('img', { src: '/api/v1/disks/' + d.id + '/label.svg' + q, alt: 'Label of ' + A.destName(d), loading: 'lazy' }),
          h('div', { className: 'mb-row' }, h('b', null, A.destName(d)),
            h('a', { className: 'mb-btn mb-btn-ghost mb-btn-sm', href: '/disks/' + d.id + '/label' + q, target: '_blank', rel: 'noopener' }, h(MB.Icon, { name: 'catalogue', size: 13 }), 'Print')));
      })));
  }

  function DetailFrame(p) {
    return h(MB.BentoGrid, null, h('div', { className: 'mb-span-12 app-back' }, h('a', { href: p.back }, '← ', p.backLabel)), p.children);
  }

  /* Print this disk's label in a size chosen now (it opens its own page;
     the browser's print dialog prints it). */
  function LabelPrint(p) {
    var sizes = A.useLoad(['/disks/label-sizes']), ss = R.useState(''), size = ss[0], setSize = ss[1];
    var list = ((sizes.data && sizes.data['/disks/label-sizes']) || []).filter(function (x) { return x.key !== '70x37'; });
    return h('div', { className: 'mb-row' },
      h('select', { className: 'mb-input', 'aria-label': 'Label size', value: size, onChange: function (e) { setSize(e.target.value); }, style: { width: 'auto' } },
        list.map(function (x) { return h('option', { key: x.key, value: x.key }, x.title); })),
      h('a', { className: 'mb-btn mb-btn-secondary', href: '/disks/' + p.id + '/label' + (size ? '?size=' + size : ''), target: '_blank', rel: 'noopener' }, h(MB.Icon, { name: 'link', size: 15 }), 'Print label'));
  }

  window.MBPages.disk = function DiskPage(p) {
    var dt = A.subTab(p.route, ['overview', 'backups', 'tools', 'history']), id = dt.id, tab = dt.tab, load = A.useLoad(['/disks/' + id, '/repositories', '/backup-jobs', '/disks']), act = A.useAction();
    var dlg = R.useState(null), dialog = dlg[0], setDialog = dlg[1];
    if (!load.data) return h(DetailFrame, { back: '#disks', backLabel: 'Disks & storage' }, h(MB.BentoCard, Object.assign({ span: 12, title: 'Disk' }, A.cardState(load))));
    var d = Object.assign({}, load.data['/disks/' + id].disk, { attached: ((load.data['/disks'] || []).filter(function (x) { return x.id === id; })[0] || {}).attached }), hist = load.data['/disks/' + id].history || [];
    var repos = (load.data['/repositories'] || []).filter(function (r) { return r.destination_id === id; });
    var st = A.diskState(d), role = (A.me() || {}).effective_role, admin = role === 'admin', op = admin || role === 'operator';
    function post(path, body, done) { return act.run(A.api(path, { method: 'POST', body: body || {} }).then(function (r) { load.reload(); return r; }), done); }
    var actions = [];
    if (d.state === 'mounted' && op) actions.push(h(MB.Button, { key: 'e', icon: 'unplug', onClick: function () { post('/disks/' + id + '/eject', {}, 'Ejecting: wait for “safe to remove”'); } }, 'Safe eject'));
    if (d.seq_number && d.state !== 'retired') actions.push(h(MB.Button, { key: 'p', icon: 'plug', href: '#plug/' + id }, 'Plug-in assistant'));
    if (d.seq_number) actions.push(h(LabelPrint, { key: 'l', id: id }));
    var fresh = d.state === 'new' || d.state === 'unknown_foreign';
    if (admin && d.health === 'warning' && d.seq_number && d.state !== 'retired') actions.push(h(MB.Button, { key: 's', variant: 'secondary', icon: 'check', onClick: function () { setDialog('smart'); } }, 'Accept these SMART numbers…'));
    if (admin && d.smart_accepted) actions.push(h(MB.Button, { key: 'su', variant: 'ghost', icon: 'x', onClick: function () { act.run(A.api('/disks/' + id + '/smart-accept', { method: 'DELETE' }).then(function (r) { load.reload(); return r; }), 'Accepted SMART numbers cleared'); } }, 'Stop accepting SMART numbers'));
    if (admin && d.state !== 'retired' && d.state !== 'new' && d.state !== 'unknown_foreign') actions.push(h(MB.Button, { key: 'r', variant: 'ghost', icon: 'archive', onClick: function () { setDialog('retire'); } }, 'Retire…'));
    var foreign = d.state === 'unknown_foreign';
    var tot = d.total_bytes_last || d.size_bytes, used = d.free_bytes_last != null && tot ? 1 - d.free_bytes_last / tot : null, base = 'disk/' + id;
    var snapsN = repos.reduce(function (a, r) { return a + (r.snapshots || 0); }, 0);
    return h(DetailFrame, { back: '#disks', backLabel: 'Disks & storage' },
      h(A.Tiles, null,
        h(A.Tile, { href: '#' + base, ring: used == null ? 0 : used, ringLabel: used == null ? 'fill level not known yet' : Math.round(used * 100) + '% full', tone: used != null && used > 0.9 ? 'warning' : 'good', value: used == null ? '—' : Math.round(used * 100) + '%', label: 'Full', sub: A.bytes(d.free_bytes_last) + ' free of ' + A.bytes(d.size_bytes, 1) }),
        h(A.Tile, { href: '#' + base, icon: d.health === 'ok' ? 'check' : d.health === 'failing' ? 'x-octagon' : 'alert-triangle', tone: d.health === 'ok' ? 'good' : d.health === 'failing' ? 'danger' : 'warning', value: d.health === 'ok' ? 'Healthy' : d.health === 'failing' ? 'Failing' : d.health === 'warning' ? 'Warning' : 'Unknown', label: 'Health (SMART)', sub: d.health_detail || 'checked at every plug-in' }),
        h(A.Tile, { href: '#' + base + '/history', icon: 'plug', value: d.last_plugged_at ? A.ago(d.last_plugged_at) : 'never', label: 'Last plugged in', sub: hist.length + ' events in its history' }),
        h(A.Tile, { href: '#' + base + '/backups', icon: 'catalogue', value: String(repos.length), label: 'Backup jobs on it', sub: snapsN + ' snapshot' + (snapsN === 1 ? '' : 's') })),
      h(A.Tabs, { base: base, active: tab, label: 'Disk sections', tabs: [
        { id: 'overview', label: 'Overview', icon: 'drive' },
        { id: 'backups', label: 'Backups on it', icon: 'catalogue' },
        { id: 'tools', label: 'Tools', icon: 'activity' },
        { id: 'history', label: 'History', icon: 'logs' }] }),
      tab !== 'tools' ? null : h(DiskTools, { d: d, admin: admin, reload: load.reload }),
      tab !== 'overview' ? null : h(MB.BentoCard, { span: 12, icon: 'drive', title: A.destName(d), meta: (d.serial || 'no serial') + ' · ' + (d.model || 'unknown model'), actions: h(MB.Badge, { kind: 'disk', state: st }) },
        h(A.ActionResult, { action: act }),
        h('div', { className: 'mb-metrics' },
          h(MB.Metric, { label: 'Size', value: A.bytes(d.size_bytes, 1) }),
          h(MB.Metric, { label: 'Free', value: A.bytes(d.free_bytes_last), sub: d.state === 'mounted' ? 'live' : 'as of last mount' }),
          h(MB.Metric, { label: 'Last plugged in', value: d.last_plugged_at ? A.ago(d.last_plugged_at) : 'never', sub: A.dateTime(d.last_plugged_at) })),
        d.folder && d.state !== 'retired' ? h(MB.Alert, { tone: 'info', title: 'Your own disk: MagpieBox uses one folder on it' },
          h('p', null, 'Backups go to ', h('span', { className: 'mb-mono' }, d.folder), ' on ' + (d.fs_label || 'the disk') + '. Your other files stay as they are; MagpieBox never formats, erases or repairs this disk.'),
          h('p', { className: 'mb-t3' }, d.attached ? (d.attached.mounted ? 'Mounted now for a job: wait until it finishes before you unplug it.' : 'Not mounted: safe to unplug. It is mounted only while a job uses it.') : 'Plug it in when a job needs it.')) : null,
        h(A.Kv, { items: Object.assign({ State: (d.state || '').replace(/_/g, ' '), Health: d.health + (d.health_detail ? ' · ' + d.health_detail : ''), Serial: d.serial, WWN: d.wwn, Filesystem: (d.filesystem || '—') + ' · ' + (d.fs_label || ''), 'FS UUID': d.fs_uuid }, d.folder ? { 'MagpieBox folder': d.folder } : {}, { USB: (d.usb_vendor_id || '') + ':' + (d.usb_product_id || '') + ' · ' + (d.usb_driver || ''), Registered: A.dateTime(d.registered_at) }, d.smart_accepted ? { 'SMART accepted': smartAccepted(d.smart_accepted) } : {}, { Notes: foreign ? d.foreign_reason : d.notes }) }),
        actions.length ? h('div', { className: 'mb-row', style: { marginTop: 12 } }, actions) : null,
        foreign && admin && d.attached && d.attached.status === 'foreign' ? h(KeepOrErase, { d: d, onFolder: function () { setDialog('folder'); }, whole: dialog === 'whole', onWhole: function () { setDialog('whole'); } }) : null,
        fresh && (!foreign || dialog === 'whole' || dialog === 'approve' || !admin || !(d.attached && d.attached.status === 'foreign')) ? h(QuickCheck, { d: d, admin: admin, onApprove: function () { setDialog('approve'); }, reload: load.reload }) : null,
        foreign ? null : h(window.MBAssure.OffsiteSwitch, { d: d, onDone: load.reload }),
        h(window.MBForms.DiskAdmin, { d: d, repos: repos.length, reload: load.reload })),
      tab !== 'history' ? null : h(MB.BentoCard, Object.assign({ span: 12, flush: true, icon: 'logs', title: 'History', meta: hist.length + ' events' },
        hist.length ? {} : { state: 'empty', stateTitle: 'No history yet', stateText: 'Plugging in, checks, formatting and moves are recorded here.' }),
        h('ol', { className: 'mb-events' }, hist.slice(0, 100).map(function (e, i) {
          return h('li', { key: i, className: 'mb-event mb-tone-neutral' }, h('time', { dateTime: e.at, title: e.at }, A.date(e.at)), h(MB.Icon, { name: 'info', size: 14 }), h('div', { className: 'mb-event-msg' }, historyText(e), h('small', null, A.utc(e.at))));
        }))),
      tab !== 'backups' ? null : h(MB.BentoCard, { span: 12, flush: true, icon: 'catalogue', title: 'Repositories on this disk', meta: repos.length + '' },
        h(A.Table, { cols: ['Source', 'Snapshots', 'Expired', 'Last backup', 'Verified'], empty: 'No backups on this disk yet.', rows: repos.map(function (r) {
          return h('tr', { key: r.id }, h('td', null, h('a', { href: '#source/' + r.source_id }, r.source_name)), h('td', { className: 'mb-mono' }, r.snapshots), h('td', { className: 'mb-mono' }, r.expired), h('td', { className: 'mb-mono' }, A.ago(r.last_backup_at)), h('td', null, r.subsets_verified + '/12'));
        }) })),
      dialog === 'folder' ? h(UseFolderDialog, { d: d, onCancel: function () { setDialog(null); }, onDone: function () { setDialog(null); load.reload(); } }) : null,
      dialog === 'approve' ? h(ApproveDialog, { d: d, onCancel: function () { setDialog(null); }, onDone: function () { setDialog(null); load.reload(); }, act: act }) : null,
      dialog === 'smart' ? h(MB.ConfirmDialog, { icon: 'check', title: 'Accept the SMART numbers of ' + A.destName(d) + '?', description: 'Do this after you checked the backups on it and the numbers stayed the same. The disk then warns again only when a count grows; heat and a failing drive always warn.',
        details: { Disk: A.destName(d) + ' · ' + (d.serial || ''), Now: d.health_detail || '' },
        impact: 'A disk whose counts keep growing is wearing out: move its backups and retire it.', confirmText: 'accept', actionLabel: 'Accept',
        onCancel: function () { setDialog(null); }, onConfirm: function () { setDialog(null); post('/disks/' + id + '/smart-accept', {}, 'SMART numbers accepted'); } }) : null,
      dialog === 'retire' ? h(MB.ConfirmDialog, { icon: 'archive', title: 'Retire ' + A.destName(d) + '?', description: 'A retired disk is never used again. Its backups stay readable with plain restic.',
        details: { Disk: A.destName(d) + ' · ' + (d.serial || '') + ' · ' + d.state, Repositories: repos.length + ' (' + repos.reduce(function (a, r) { return a + r.snapshots; }, 0) + ' snapshots)' },
        impact: 'The planner stops choosing this disk; the name is not reused.', confirmText: 'retire ' + A.destName(d), actionLabel: 'Retire disk',
        onCancel: function () { setDialog(null); }, onConfirm: function () { setDialog(null); post('/disks/' + id + '/retire', {}, A.destName(d) + ' retired'); } }) : null);
  };

  function smartAccepted(a) {
    var parts = [[a.reallocated_sectors, 'reallocated'], [a.pending_sectors, 'pending'], [a.offline_uncorrectable, 'offline uncorrectable'], [a.reported_uncorrectable, 'reported uncorrectable']]
      .filter(function (x) { return x[0]; }).map(function (x) { return x[0] + ' ' + x[1]; });
    return (parts.join(', ') || 'none') + (a.at ? ' · since ' + A.dateTime(a.at) : '');
  }

  /* A new or foreign disk is checked before it is formatted: the quick
     scan reads a sample (both ends and pieces spread over the disk) in a
     minute or two and writes nothing; SMART is read again afterwards. The
     hub formats only a disk whose scan passed within a day. */
  var SCAN_VALID_MS = 24 * 3600e3;
  function QuickCheck(p) {
    var d = p.d, id = d.id, path = '/disks/' + id + '/checks', load = A.useLoad([path]), act = A.useAction();
    var v = load.data && load.data[path], run = v && v.running;
    R.useEffect(function () { if (!run) return undefined; var t = setInterval(load.reload, 1500); return function () { clearInterval(t); }; }, [!!run]);
    var was = R.useRef(false);
    R.useEffect(function () { if (was.current && !run) p.reload(); was.current = !!run; }, [!!run]);
    if (!v) return null;
    var last = (v.history || []).filter(function (e) { return e.kind === 'check_finished' && e.json && e.json.check && (e.json.check.kind === 'quick_scan' || e.json.check.kind === 'surface_scan'); })[0];
    var passed = last && last.json.state === 'passed', recent = last && Date.now() - new Date(last.at).getTime() < SCAN_VALID_MS;
    var failing = d.health === 'failing', ok = passed && recent && !failing;
    var name = A.destName(d), rs = run && run.status;
    function scan() { act.run(A.api(path, { method: 'POST', body: { tool: 'quick_scan' } }).then(load.reload), 'Quick scan started'); }
    var tone = run ? 'info' : failing || (last && !passed) ? 'danger' : ok ? 'good' : 'info';
    var title = run ? 'Checking ' + name + '…' : failing ? 'SMART says this disk is failing' : last && !passed ? 'The disk did not pass its check' : ok ? 'The disk passed its check' : last ? 'Check the disk again' : 'Check the disk first';
    return h('div', { className: 'app-quick-check', style: { marginTop: 12 } },
      h(A.ActionResult, { action: act }),
      h(MB.Alert, { tone: tone, title: title },
        run ? h(F, null,
          h(MB.Progress, { value: (run.percent || 0) * 100, live: true, tone: 'info', label: 'Quick scan progress' }),
          h('p', { className: 'mb-t3', role: 'status' }, rs ? A.bytes(rs.bytes_done) + ' of ' + A.bytes(rs.total_bytes) + ' read' + (rs.bad_count ? ' · ' + rs.bad_count + ' unreadable sectors so far' : '') : 'Starting…'))
          : failing ? h('p', null, (d.health_detail || 'The drive reports that it is failing') + '. Do not use it for backups.')
          : last && !passed ? h('p', null, last.json.summary || last.json.message || 'Some of the disk could not be read.')
          : ok ? h('p', null, (last.json.summary || 'No read errors.') + ' Checked ' + A.ago(last.at) + '.' + (d.health === 'warning' ? ' SMART warns about it, though: ' + (d.health_detail || 'see Health') + '.' : ''))
          : h('p', null, 'Before ' + name + ' is formatted, MagpieBox reads a sample of it (the start, the end and pieces spread in between, about 400 MiB) and its SMART health. It takes a minute or two and writes nothing, so the data on it stays as it is.' + (last ? ' The last check is more than a day old.' : '')),
        p.admin && !run ? h('div', { className: 'mb-row', style: { marginTop: 8 } },
          ok ? h(MB.Button, { variant: 'primary', icon: 'check', onClick: p.onApprove }, 'Approve and format…') : null,
          h(MB.Button, { variant: ok ? 'ghost' : 'primary', icon: 'activity', disabled: act.state.busy || failing, onClick: scan }, last ? 'Run the quick scan again' : 'Run the quick scan')) : null,
        !p.admin ? h('p', { className: 'mb-t3' }, 'An admin checks and formats new disks.') : null));
  }

  /* Disk tools (GET/POST /disks/{id}/checks): the drive's self-test, a
     read-only surface scan, a filesystem check or repair, and the erase
     test. Polled while something runs. */
  function DiskTools(p) {
    var d = p.d, id = d.id, path = '/disks/' + id + '/checks?smart=true', load = A.useLoad([path]), act = A.useAction();
    var dl = R.useState(null), dialog = dl[0], setDialog = dl[1];
    var v = load.data && load.data[path], run = v && v.running, st = v && v.self_test;
    var busy = !!(run || (st && st.running));
    R.useEffect(function () { if (!busy) return undefined; var t = setInterval(load.reload, 3000); return function () { clearInterval(t); }; }, [busy]);
    if (!v) return h(MB.BentoCard, Object.assign({ span: 12, title: 'Tools' }, A.cardState(load)));
    var name = A.destName(d), can = p.admin && v.plugged && !run;
    function start(body, done) { return act.run(A.api('/disks/' + id + '/checks', { method: 'POST', body: body }).then(function (r) { load.reload(); p.reload(); return r; }), done); }
    var why = !p.admin ? 'Only admins run disk tools.' : !v.plugged ? 'Plug ' + name + ' in to use the tools.' : run ? 'One tool at a time: wait for the ' + run.name + ' to finish, or stop it.' : null;
    var hours = function (m) { return m >= 90 ? 'about ' + Math.round(m / 60) + ' h' : 'about ' + m + ' min'; };
    var stText = !st ? 'The drive did not report its self-test status (some USB enclosures do not pass it on).'
      : st.running ? 'Running: ' + (st.remaining_percent !== null && st.remaining_percent !== undefined ? (100 - st.remaining_percent) + '% done' : 'in progress') + '. Backups go on meanwhile.'
      : st.last ? 'Last: ' + st.last.kind + ', ' + st.last.status + (st.last.lifetime_hours ? ' (at ' + st.last.lifetime_hours + ' power-on hours)' : '') + (st.last.lba_first_error !== null && st.last.lba_first_error !== undefined ? '; first failing sector ' + st.last.lba_first_error : '') + '.'
      : 'No self-test has run yet.';
    var rs = run && run.status;
    return h(F, null,
      h(A.ActionResult, { action: act }),
      run ? h(MB.BentoCard, { span: 12, icon: 'loader', title: run.name + ' running on ' + name, meta: 'started by ' + run.by + ' · ' + A.ago(run.started_at) },
        run.percent !== null && run.percent !== undefined ? h(MB.Progress, { value: run.percent * 100, live: true, tone: 'info', label: run.name + ' progress' }) : h('p', { className: 'mb-t3', role: 'status' }, 'Running…'),
        rs ? h('div', { className: 'mb-metrics' },
          rs.passes > 1 ? h(MB.Metric, { label: 'Pass', value: rs.pass + ' of ' + rs.passes, sub: rs.pass === 1 ? 'writing zeros' : 'reading back' }) : null,
          rs.total_bytes && run.check.kind !== 'filesystem' ? h(MB.Metric, { label: 'Done', value: A.bytes(rs.bytes_done), sub: 'of ' + A.bytes(rs.total_bytes) + ' in this pass' }) : null,
          run.check.kind !== 'filesystem' ? h(MB.Metric, { label: 'Speed', value: A.rate(run.bytes_per_second), sub: 'average so far' }) : null,
          run.check.kind !== 'filesystem' ? h(MB.Metric, { label: 'Time left', value: run.seconds_remaining !== null && run.seconds_remaining !== undefined ? 'about ' + A.secs(run.seconds_remaining) : '—', sub: 'at the average speed so far' }) : null,
          run.check.kind !== 'filesystem' ? h(MB.Metric, { label: 'Bad sectors', value: String(rs.bad_count), sub: rs.bad_count ? 'found so far' : 'none so far' }) : null) : null,
        rs && rs.output && rs.output.length ? h('pre', { className: 'app-tool-out' }, rs.output.slice(-12).join('\n')) : null,
        p.admin ? h('div', { className: 'mb-row', style: { marginTop: 12 } }, h(MB.Button, { icon: 'x', onClick: function () { act.run(A.api('/disks/' + id + '/checks/stop', { method: 'POST', body: {} }).then(load.reload), 'Stop asked for'); } }, 'Stop')) : null,
        h('p', { className: 'mb-t3' }, 'Backups to ' + name + ' wait until it has finished; it cannot be ejected meanwhile.')) : null,
      why && !run ? h(MB.Alert, { tone: 'info', title: why }) : null,
      h(MB.BentoCard, { span: 6, icon: 'check-circle', title: 'SMART self-test', meta: 'the drive tests itself' },
        h('p', null, stText),
        h('p', { className: 'mb-t3' }, 'The long test reads the whole surface inside the drive. Some USB enclosures stop it when the drive goes to sleep.'),
        h('div', { className: 'mb-row' },
          h(MB.Button, { icon: 'check-circle', disabled: !can || (st && st.running), onClick: function () { start({ tool: 'self_test', long: false }, 'Short self-test started'); } }, 'Short test' + (st && st.short_minutes ? ' (' + hours(st.short_minutes) + ')' : '')),
          h(MB.Button, { icon: 'clock', disabled: !can || (st && st.running), onClick: function () { start({ tool: 'self_test', long: true }, 'Long self-test started'); } }, 'Long test' + (st && st.long_minutes ? ' (' + hours(st.long_minutes) + ')' : '')))),
      h(MB.BentoCard, { span: 6, icon: 'activity', title: 'Surface scan', meta: 'reads every sector, writes nothing' },
        h('p', null, 'Lists the sectors that cannot be read. About 8–12 hours for 4–5 TB; backups to this disk wait meanwhile.'),
        h('div', { className: 'mb-row' },
          h(MB.Button, { icon: 'activity', disabled: !can, onClick: function () { start({ tool: 'surface_scan' }, 'Surface scan started'); } }, 'Start surface scan'),
          h(MB.Button, { variant: 'ghost', icon: 'activity', disabled: !can, onClick: function () { start({ tool: 'quick_scan' }, 'Quick scan started'); } }, 'Quick scan (a minute or two)'))),
      d.folder ? h(MB.BentoCard, { span: 12, icon: 'folder', title: 'Filesystem check and erase test', meta: 'not on your own disk' },
        h('p', null, name + ' is your own disk with a MagpieBox folder: MagpieBox never repairs or erases it. Check its filesystem with your computer\'s own tools (chkdsk on Windows, fsck on Linux, First Aid on a Mac).')) : null,
      d.folder ? null : h(MB.BentoCard, { span: 6, icon: 'shield-check', title: 'Filesystem check', meta: d.filesystem || '' },
        h('p', null, 'Checks the MagpieBox filesystem on the disk; the repair fixes what it finds. The disk is unmounted meanwhile, then mounted and checked again.'),
        h('div', { className: 'mb-row' },
          h(MB.Button, { icon: 'shield-check', disabled: !can, onClick: function () { start({ tool: 'filesystem_check' }, 'Filesystem check started'); } }, 'Check'),
          h(MB.Button, { variant: 'ghost', icon: 'refresh', disabled: !can, onClick: function () { setDialog('repair'); } }, 'Check and repair…'))),
      d.folder ? null : h(MB.BentoCard, { span: 6, icon: 'trash', title: 'Erase test', meta: 'fixes pending sectors' },
        h('p', null, 'Writes zeros to every sector and reads them back, so the drive rewrites or replaces sectors it could not read. Then ' + name + ' is formatted again under the same name, empty. About 16–24 hours for 4–5 TB.'),
        v.only_copy.length ? h(MB.Alert, { tone: 'warning', title: 'Not yet: these jobs have their newest backup only on ' + name }, v.only_copy.join(', ') + '. Back them up to other storage first (or use Move backups and retire).') : null,
        h(MB.Button, { variant: 'danger', icon: 'trash', disabled: !can || v.only_copy.length > 0, onClick: function () { setDialog('erase'); } }, 'Erase test…')),
      h(MB.BentoCard, Object.assign({ span: 12, flush: true, icon: 'logs', title: 'Results', meta: v.history.length + '' }, v.history.length ? {} : { state: 'empty', stateTitle: 'No tool has run yet', stateText: 'Results of the tools appear here and in the disk\'s history.' }),
        h('ol', { className: 'mb-events' }, v.history.map(function (e, i) {
          var j = e.json || {}, bad = j.state === 'found_problems' || j.state === 'failed';
          return h('li', { key: i, className: 'mb-event mb-tone-' + (bad ? 'warning' : 'neutral') }, h('time', { dateTime: e.at, title: e.at }, A.date(e.at)), h(MB.Icon, { name: bad ? 'alert-triangle' : 'info', size: 14 }),
            h('div', { className: 'mb-event-msg' }, toolText(e), h('small', null, A.utc(e.at))));
        }))),
      dialog === 'repair' ? h(MB.ConfirmDialog, { icon: 'refresh', title: 'Repair the filesystem of ' + name + '?', description: 'The repair changes the filesystem to fix the errors it finds; damaged files may be removed. A check of the backups on the disk runs afterwards.',
        details: { Disk: name + ' · ' + (d.serial || ''), Filesystem: d.filesystem || '' }, confirmText: 'repair', actionLabel: 'Repair',
        onCancel: function () { setDialog(null); }, onConfirm: function () { setDialog(null); start({ tool: 'filesystem_check', repair: true, confirm: 'repair' }, 'Filesystem repair started'); } }) : null,
      dialog === 'erase' ? h(MB.ConfirmDialog, { icon: 'trash', title: 'Erase and test ' + name + '?', description: 'Every byte on the disk is overwritten: its backups are gone. Their newest versions exist on other storage.',
        details: { Disk: name + ' · ' + (d.serial || '') + ' · ' + A.bytes(d.size_bytes, 1), Time: 'about 16–24 hours for 4–5 TB' },
        impact: 'Afterwards the disk is formatted again as ' + name + ', empty. If sectors still fail it is quarantined.', confirmText: 'erase ' + name, actionLabel: 'Erase and test',
        onCancel: function () { setDialog(null); }, onConfirm: function () { setDialog(null); start({ tool: 'erase_test', confirm: 'erase ' + name }, 'Erase test started'); } }) : null);
  }

  function toolText(e) {
    var j = e.json || {};
    if (e.kind === 'self_test_started') return 'SMART ' + (j.kind || '') + ' self-test started by ' + (j.by || '?');
    if (e.kind === 'check_started') return (j.name || 'check') + ' started by ' + (j.by || '?');
    if (e.kind === 'check_finished') return (j.name || 'check') + ': ' + (j.summary || j.state) + (j.bad_sectors && j.bad_sectors.length ? ' Sectors: ' + j.bad_sectors.slice(0, 20).join(', ') + (j.bad_count > 20 ? ', …' : '') + '.' : '') + (j.reformat_error ? ' Formatting again failed: ' + j.reformat_error : '');
    return e.kind.replace(/_/g, ' ');
  }

  function historyText(e) {
    if (e.kind === 'check_started' || e.kind === 'check_finished' || e.kind === 'self_test_started') return toolText(e);
    var j = e.json || {};
    if (e.kind === 'smart_accepted') return 'SMART numbers accepted: ' + smartAccepted(j);
    if (e.kind === 'smart_accept_cleared') return 'SMART numbers no longer accepted';
    if (e.kind === 'state' && j.from) return j.from.replace(/_/g, ' ') + ' → ' + j.to.replace(/_/g, ' ');
    if (e.kind === 'smart') return 'SMART ' + (j.passed === false ? 'failed' : 'passed') + (j.pending_sectors ? ' · ' + j.pending_sectors + ' pending sectors' : '');
    return e.kind.replace(/_/g, ' ');
  }

  /* A disk with data: keep the files and use one folder on it, or give
     MagpieBox the whole disk (quick scan, then format: everything erased). */
  function KeepOrErase(p) {
    return h('div', { className: 'app-choice', role: 'group', 'aria-label': 'How to use this disk', style: { marginTop: 12 } },
      h('h3', null, 'This disk has files on it. How should MagpieBox use it?'),
      h('div', { className: 'app-choice-row' },
        h('div', { className: 'app-choice-opt' },
          h('b', null, h(MB.Icon, { name: 'folder', size: 15 }), ' Keep my files, use a folder'),
          h('p', { className: 'mb-t3' }, 'You keep using the disk for your own files. Backups go into one folder you choose; nothing else is changed. Works with ext4, XFS, Btrfs, NTFS (Windows) and exFAT.'),
          h(MB.Button, { variant: 'primary', icon: 'folder', onClick: p.onFolder }, 'Choose a folder…')),
        h('div', { className: 'app-choice-opt' },
          h('b', null, h(MB.Icon, { name: 'drive', size: 15 }), ' Use the whole disk'),
          h('p', { className: 'mb-t3' }, 'MagpieBox checks, then formats the disk for backups and archives only. Everything on it is erased.'),
          p.whole ? h('p', { className: 'mb-t3' }, 'Below: check the disk, then approve formatting.') : h(MB.Button, { variant: 'ghost', icon: 'alert-triangle', onClick: p.onWhole }, 'Use the whole disk…'))));
  }

  /* Keep the files on the disk, give MagpieBox one folder of a partition
     (POST /disks/{id}/use-folder). Partitions and folders are read with
     the disk mounted read-only for a moment. */
  function UseFolderDialog(p) {
    var d = p.d, id = d.id, path0 = '/disks/' + id + '/partitions', load = A.useLoad([path0]);
    var ps = R.useState(null), part = ps[0], setPart = ps[1];
    var fs = R.useState(''), folder = fs[0], setFolder = fs[1];
    var is = R.useState(null), info = is[0], setInfo = is[1];
    var parts = (load.data && load.data[path0]) || [], usable = parts.filter(function (x) { return !x.unusable; });
    var uuid = part || (usable[0] && usable[0].fs_uuid), cur = parts.filter(function (x) { return x.fs_uuid === uuid; })[0];
    var name = d.model || 'this disk';
    function partName(x) { return (x.label || 'no name') + ' · ' + x.title + ' · ' + A.bytes(x.size_bytes, 1); }
    function list(rel) {
      return A.api('/disks/' + id + '/folders', { method: 'POST', body: { fs_uuid: uuid, path: rel } }).then(function (r) { setInfo(r); return r; });
    }
    return h(A.FormDialog, { title: 'Use a folder on ' + name, icon: 'folder', width: 640, submitLabel: 'Use this folder', submitIcon: 'check',
      description: 'Your files stay as they are. MagpieBox writes only into the folder you choose, and mounts the disk only while a job uses it.',
      disabled: !uuid || !folder, onClose: p.onCancel, onDone: p.onDone,
      onSubmit: function () { return A.api('/disks/' + id + '/use-folder', { method: 'POST', body: { fs_uuid: uuid, folder: folder } }); } },
      !load.data ? h('p', { className: 'mb-t3' }, load.error ? load.error.message : 'Reading the disk…')
        : !usable.length ? h(MB.Alert, { tone: 'warning', title: 'No partition MagpieBox can use' }, (parts[0] && parts[0].unusable) || 'MagpieBox uses folders on ext4, XFS, Btrfs, NTFS and exFAT.')
        : h(F, null,
          parts.length > 1 ? h('div', { className: 'mb-field' }, h('label', { htmlFor: 'uf-part' }, 'Partition'),
            h('select', { id: 'uf-part', className: 'mb-input', value: uuid, onChange: function (e) { setPart(e.target.value); setFolder(''); setInfo(null); } },
              parts.map(function (x) { return h('option', { key: x.fs_uuid, value: x.fs_uuid, disabled: !!x.unusable }, partName(x) + (x.unusable ? ' (cannot be used)' : '')); }))) 
            : h('p', { className: 'mb-t2' }, 'Partition: ' + partName(cur)),
          h('div', { className: 'mb-field' }, h('span', { className: 'app-label' }, 'Folder for the backups'),
            h(window.MBForms.FolderPicker, { key: uuid, path: folder, onPath: setFolder, list: list, rootIcon: 'drive', rootLabel: (cur && cur.label) || 'Disk',
              newNote: 'It does not exist yet: MagpieBox makes it when you click Use this folder.' })),
          folder ? h('p', { className: 'mb-t2' }, 'Backups go to ', h('span', { className: 'mb-mono' }, folder), info && info.total_bytes ? ' · ' + A.bytes(info.free_bytes) + ' free of ' + A.bytes(info.total_bytes, 1) : '')
            : h('p', { className: 'mb-hint' }, 'Open a folder, or name a new one: backups cannot go to the top of the disk.')));
  }

  /* Formatting needs the serial and size typed back, as the hub requires. */
  function ApproveDialog(p) {
    var d = p.d, foreign = d.state === 'unknown_foreign';
    var s = R.useState({ serial: '', size: '', erase: '' }), v = s[0], set = s[1];
    function field(k, label, hint) {
      return h('div', { className: 'mb-field' }, h('label', { htmlFor: 'ap-' + k }, label), h('input', { id: 'ap-' + k, className: 'mb-input', value: v[k], autoComplete: 'off', onChange: function (e) { var o = Object.assign({}, v); o[k] = e.target.value; set(o); } }), hint ? h('span', { className: 'mb-hint' }, hint) : null);
    }
    // As the hub writes it ("5.00 TB"); "5.0 TB" or the byte count work too.
    var size = A.bytes(d.size_bytes, 2);
    return h('div', { className: 'mb-scrim', role: 'presentation' }, h('div', { className: 'mb-dialog', role: 'dialog', 'aria-modal': 'true', 'aria-labelledby': 'ap-title' },
      h('div', { className: 'mb-dialog-head' }, h(MB.Icon, { name: 'alert-triangle', size: 18 }), h('h2', { id: 'ap-title' }, 'Format ' + (d.model || 'this disk') + '?')),
      h('div', { className: 'mb-dialog-body' },
        h('p', null, 'The disk is partitioned and formatted (ext4) and becomes the next MBX disk. Everything on it is erased.'),
        h(A.Kv, { items: { Model: d.model, Serial: d.serial, Size: size + ' (' + d.size_bytes + ' bytes)', Found: foreign ? d.foreign_reason : 'blank disk' } }),
        field('serial', 'Type the serial number', d.serial),
        field('size', 'Type the size as shown', size + ' (or the number of bytes)'),
        foreign ? field('erase', 'Type ERASE to confirm the data on it can be destroyed') : null),
      h('div', { className: 'mb-dialog-foot' }, h('span', { className: 'mb-audit mb-t3' }, 'Written to the audit log'),
        h(MB.Button, { onClick: p.onCancel }, 'Cancel'),
        h(MB.Button, { variant: 'danger', icon: 'check', disabled: !v.serial || !v.size || (foreign && v.erase !== 'ERASE'), onClick: function () {
          p.act.run(A.api('/disks/' + d.id + '/approve-format', { method: 'POST', body: { serial: v.serial, size: v.size, erase: v.erase } }).then(p.onDone), 'Formatting started');
        } }, 'Format disk'))));
  }

  /* #storage/<id>; a bare #storage (an old link or a typed address) has no
     storage to show: open the list instead of asking for /destinations/undefined. */
  window.MBPages.storage = function StorageRoute(p) {
    if (!p.route.id) { location.replace('#disks/online'); return null; }
    return h(StoragePage, p);
  };
  function StoragePage(p) {
    var id = p.route.id, load = A.useLoad(['/destinations/' + id, '/repositories']), act = A.useAction();
    var tr = R.useState(null), test = tr[0], setTest = tr[1];
    if (!load.data) return h(DetailFrame, { back: '#disks', backLabel: 'Disks & storage' }, h(MB.BentoCard, Object.assign({ span: 12, title: 'Storage' }, A.cardState(load))));
    var v = load.data['/destinations/' + id], d = v.destination || v, settings = v.settings || d.settings || {};
    var repos = (load.data['/repositories'] || []).filter(function (r) { return r.destination_id === id; });
    var role = (A.me() || {}).effective_role, op = role === 'admin' || role === 'operator';
    var items = { Kind: A.kindLabel(Object.assign({}, d, { settings: settings })), 'Used for': [d.use_store !== false ? 'stores backups' : null, d.use_from ? 'also a source (picked under Sources)' : null].filter(Boolean).join('; ') || '—', Location: d.location, Health: d.health + (d.health_detail ? ' · ' + d.health_detail : ''), Enabled: d.enabled ? 'yes' : 'no', Added: A.dateTime(d.registered_at) };
    var HIDE = { kind: 1, public_key: 1, host_key: 1, host_key_fingerprint: 1, host_key_confirmed: 1, ca_pem: 1 };
    Object.keys(settings).forEach(function (k) { if (!HIDE[k] && typeof settings[k] !== 'object' && settings[k] !== '' && settings[k] !== null) items[k.replace(/_/g, ' ')] = String(settings[k]); });
    var stS = A.diskState(d), snapsS = repos.reduce(function (a, r) { return a + (r.snapshots || 0); }, 0);
    return h(DetailFrame, { back: '#disks/online', backLabel: 'Disks & storage' },
      h(A.Tiles, null,
        h(A.Tile, { href: '#storage/' + id, icon: stS === 'connected' ? 'connected' : 'disconnect', tone: stS === 'connected' ? 'good' : stS === 'offline' ? null : 'warning', value: !d.enabled ? 'Disabled' : stS === 'connected' ? 'Reachable' : 'Unreachable', label: A.kindLabel(Object.assign({}, d, { settings: settings })), sub: d.health_detail || d.location || '' }),
        h(A.Tile, { href: '#storage/' + id, icon: 'catalogue', value: String(repos.length), label: 'Backup jobs stored here', sub: snapsS + ' snapshot' + (snapsS === 1 ? '' : 's') }),
        h(A.Tile, { href: '#storage/' + id, icon: d.offsite ? 'sites' : 'server', value: d.offsite ? 'Offsite' : 'On site', label: 'Where it is', sub: d.offsite ? 'counts as an offsite copy' : 'mark it if it is elsewhere' })),
      h(MB.BentoCard, { span: 8, icon: 'cloud', title: A.destName(d), meta: A.kindLabel(Object.assign({}, d, { settings: settings })), actions: h(MB.Badge, { kind: 'disk', state: A.diskState(d) }) },
        h(A.ActionResult, { action: act }),
        test ? h(MB.Alert, { tone: test.ok ? 'good' : 'danger', title: test.ok ? 'Reachable' : 'Not reachable', onClose: function () { setTest(null); } }, test.message) : null,
        h(A.Kv, { items: items }),
        h('div', { className: 'mb-row', style: { marginTop: 12 } },
          op ? h(MB.Button, { variant: 'primary', icon: 'activity', disabled: act.state.busy, onClick: function () { setTest(null); act.run(A.api('/destinations/' + id + '/test', { method: 'POST', body: {} }).then(function (r) { setTest(r); load.reload(); })); } }, act.state.busy ? 'Testing…' : 'Test connection') : null,
          op ? h(MB.Button, { icon: 'shield-check', onClick: function () { act.run(A.api('/destinations/' + id + '/verify', { method: 'POST', body: {} }), 'Verification queued'); } }, 'Verify now') : null,
          null),
        h(window.MBAssure.OffsiteSwitch, { d: d, onDone: load.reload }),
        h(window.MBForms.StorageManage, { d: d, repos: repos.length, reload: load.reload })),
      h(MB.BentoCard, { span: 4, flush: true, icon: 'catalogue', title: 'Repositories', meta: String(repos.length) },
        h(A.Table, { cols: ['Source', 'Snapshots', 'Verified'], empty: 'Nothing stored here yet.', rows: repos.map(function (r) {
          return h('tr', { key: r.id }, h('td', null, h('a', { href: '#source/' + r.source_id }, r.source_name)), h('td', { className: 'mb-mono' }, r.snapshots), h('td', null, r.subsets_verified + '/12'));
        }) })));
  }

  /* A source's VM/container selection in words: ids that are UUIDs
     (XCP-ng, VirtualBox, Hyper-V, VMware) are counted rather than listed. */
  var PLATFORM = { proxmox: 'Proxmox VE', libvirt: 'KVM / libvirt', incus: 'Incus', lxd: 'LXD', xcpng: 'XCP-ng', virtualbox: 'VirtualBox', hyperv: 'Hyper-V', vmware: 'VMware' };
  function guestsText(g, core) {
    var pool = g.hypervisor_id ? ((core.data['/hypervisors'] || []).filter(function (x) { return x.id === g.hypervisor_id; })[0] || {}).name : null;
    var where = (PLATFORM[g.platform] || g.platform) + (pool ? (g.platform === 'xcpng' ? ' pool ' : ' ') + pool : '');
    var uuids = g.platform === 'xcpng' || g.platform === 'virtualbox' || g.platform === 'hyperv' || g.platform === 'vmware';
    function some(l) { return uuids ? l.length + (l.length === 1 ? ' VM' : ' VMs') : l.join(', '); }
    return where + ': ' + (g.all ? 'all' + (g.exclude.length ? ' except ' + some(g.exclude) : '') : some(g.include)) + ' · ' + g.mode;
  }

  /* ------------------------------------------------------------ Backup jobs and sources */
  /* Backup jobs: summary tiles, then tabs (#jobs/<tab>): the backup jobs,
     what is running now, problems, and the history of every run. */
  var JOB_TABS = ['jobs', 'running', 'problems', 'history'];
  window.MBPages.jobs = function Jobs(p) {
    var core = p.core, fs = R.useState('all'), f = fs[0], setF = fs[1];
    var tab = JOB_TABS.indexOf(p.route.id) >= 0 ? p.route.id : 'jobs';
    if (!core.data) return h(MB.BentoGrid, null, h(MB.BentoCard, Object.assign({ span: 12, title: 'Jobs' }, A.cardState(core))));
    var all = core.data['/jobs?limit=300'] || [];
    var sources = core.data['/backup-jobs'] || [], repos = core.data['/repositories'] || [], dests = destsById(core);
    var active = all.filter(function (j) { return ['running', 'queued', 'waiting'].indexOf(A.jobState(j.state)) >= 0; });
    var week = all.filter(function (j) { return j.kind === 'backup' && Date.now() - new Date(j.finished_at || j.created_at) < 7 * 864e5 && ['succeeded', 'failed', 'partial', 'missed'].indexOf(j.state) >= 0; });
    var weekOk = week.filter(function (j) { return j.state === 'succeeded'; }).length;
    /* Problems: the newest run of each source → destination when it did not succeed. */
    var seen = {}, problems = [];
    all.forEach(function (j) {
      if (j.kind !== 'backup' || ['succeeded', 'failed', 'partial', 'missed'].indexOf(j.state) < 0) return;
      var k = j.source_id + '>' + j.destination_id;
      if (seen[k]) return;
      seen[k] = true;
      if (j.state !== 'succeeded' && !j.dismissed_at) problems.push(j);
    });
    var protectedN = sources.filter(function (s) { return s.enabled && repos.some(function (r) { return r.source_id === s.id && r.last_backup_at; }); }).length, enabled = sources.filter(function (s) { return s.enabled; }).length;
    function runs(list, title, icon, empty, filters) {
      return h(MB.BentoCard, { span: 12, flush: !filters, icon: icon, title: title, meta: list.length + (filters ? ' recent' : '') },
        filters ? h('div', { className: 'app-toolbar' }, h(A.Chips, { label: 'Filter runs', value: f, onChange: setF, options: [['all', 'All'], ['backup', 'Backups'], ['maintenance', 'Maintenance'], ['restore', 'Restores'], ['move', 'Moves'], ['drill', 'Drills']] })) : null,
        list.length ? h(JobLinks, { jobs: jobRows(list.slice(0, 60), core), ids: list.slice(0, 60).map(function (j) { return j.id; }) }) : h('div', { className: 'mb-card-state' }, h('b', null, empty)));
    }
    var body = tab === 'running' ? runs(active, 'Running and waiting now', 'running', 'Nothing is running now.')
      : tab === 'problems' ? runs(problems, 'Backups that did not succeed', 'alert-triangle', 'No problems: the newest backup of every job to every destination succeeded.')
      : tab === 'history' ? runs(all.filter(function (j) { return f === 'all' || j.kind === f; }), 'Every run', 'clock', 'No runs in this view.', true)
      : h(MB.BentoCard, { span: 12, flush: true, icon: 'folder', title: 'Backup jobs', meta: sources.length + ' · what gets backed up, where and when',
        actions: A.can('admin') ? h('div', { className: 'mb-row' },
          h(MB.Button, { size: 'sm', variant: 'primary', icon: 'plus-circle', href: '#job-new' }, 'New backup job')) : null },
        h(A.Table, { cols: ['Backup job', 'Reads from', 'Copies', 'Last backup', 'Status'], empty: h(F, null, 'No backup jobs yet. ', h('a', { href: '#sources' }, 'Add a source'), ', then make a job from it.'), rows: sources.map(function (s) {
          var rs = repos.filter(function (r) { return r.source_id === s.id; });
          var last = rs.reduce(function (a, r) { return !a || (r.last_backup_at || '') > a ? r.last_backup_at : a; }, null);
          return h('tr', { key: s.id }, h('td', null, h('a', { href: '#source/' + s.id }, h('b', null, s.name))),
            h('td', { className: 'mb-mono' }, (s.agent_id ? 'agent ' + ((A.index(core.data['/agents'])[s.agent_id] || {}).name || '?') + ': ' : '') + (s.producer && s.producer.kind === 'command' ? 'output of ' + s.producer.command.join(' ') : s.producer && s.producer.kind === 'guests' ? guestsText(s.producer, core) : s.producer && s.producer.kind === 'databases' ? window.MBForms.dbText(s.producer, core) : s.storage_id ? 'storage: ' + A.destName(dests[s.storage_id]) + (s.paths.length ? ' / ' + s.paths.join(', ') : '') : s.paths.join(', '))),
            h('td', { className: 'mb-mono' }, rs.length ? rs.map(function (r) { return A.destName(dests[r.destination_id]); }).join(', ') : '—'),
            h('td', { className: 'mb-mono' }, last ? A.ago(last) : 'never'),
            h('td', null, s.enabled ? h(MB.Badge, { kind: 'health', state: rs.length ? 'healthy' : 'unknown', label: rs.length ? 'Protected' : 'No copy yet' }) : h(MB.Badge, { kind: 'disk', state: 'retired', label: 'Disabled' })));
        }) }));
    return h(MB.BentoGrid, null,
      h(A.Tiles, null,
        h(A.Tile, { href: '#jobs/jobs', ring: enabled ? protectedN / enabled : 0, ringLabel: protectedN + ' of ' + enabled + ' jobs have a copy', tone: protectedN < enabled ? 'warning' : 'good', value: protectedN + ' / ' + enabled, label: 'Backup jobs with a copy', sub: sources.length - enabled ? (sources.length - enabled) + ' turned off' : 'all turned on' }),
        h(A.Tile, { href: '#jobs/history', ring: week.length ? weekOk / week.length : 0, ringLabel: weekOk + ' of ' + week.length + ' backups succeeded in 7 days', tone: weekOk < week.length ? 'warning' : 'good', value: week.length ? Math.round(weekOk / week.length * 100) + '%' : '—', label: 'Succeeded · 7 days', sub: weekOk + ' of ' + week.length + ' backups' }),
        h(A.Tile, { href: '#jobs/running', icon: 'running', tone: active.length ? 'info' : null, value: String(active.length), label: 'Running or waiting', sub: active.length ? 'open to follow' : 'nothing right now' }),
        h(A.Tile, { href: '#jobs/problems', icon: problems.length ? 'alert-triangle' : 'check', tone: problems.length ? 'danger' : 'good', value: String(problems.length), label: 'Problems', sub: problems.length ? 'failed, partial or missed' : 'all succeeded' })),
      h(A.Tabs, { base: 'jobs', active: tab, label: 'Backup jobs sections', tabs: [
        { id: 'jobs', label: 'Backup jobs', icon: 'folder' },
        { id: 'running', label: 'Running now', icon: 'running', count: active.length ? String(active.length) : null, tone: 'info', countLabel: 'running or waiting' },
        { id: 'problems', label: 'Problems', icon: 'alert-triangle', count: problems.length ? String(problems.length) : null, tone: 'danger', countLabel: 'problems' },
        { id: 'history', label: 'History', icon: 'clock' }] }),
      body);
  };

  window.MBPages.job = function JobPage(p) {
    var id = p.route.id, load = A.useLoad(['/jobs/' + id]), act = A.useAction(), core = p.core;
    var running = load.data && ['running', 'verifying'].indexOf(load.data['/jobs/' + id].job.state) >= 0;
    R.useEffect(function () { if (!running) return undefined; var t = setInterval(load.reload, 2000); return function () { clearInterval(t); }; }, [running]);
    if (!load.data || !core.data) return h(DetailFrame, { back: '#jobs', backLabel: 'Backup jobs' }, h(MB.BentoCard, Object.assign({ span: 12, title: 'Job' }, A.cardState(load))));
    var v = load.data['/jobs/' + id], j = v.job, src = sourcesById(core)[j.source_id], dest = destsById(core)[j.destination_id];
    var r = j.result || {}, sum = r.summary || {}, pr = v.progress;
    var tone = { succeeded: 'good', failed: 'danger', partial: 'warning', missed: 'warning' }[j.state];
    var cancellable = ['planned', 'waiting_for_disk', 'ready', 'running', 'verifying'].indexOf(j.state) >= 0, stopping = running && v.live && v.live.stopping;
    var role = (A.me() || {}).effective_role, op = role === 'admin' || role === 'operator';
    var dismissable = op && ['failed', 'partial', 'missed'].indexOf(j.state) >= 0;
    var dismissBtn = dismissable ? (j.dismissed_at
      ? h(MB.Button, { key: 'd', size: 'sm', variant: 'ghost', icon: 'alert-triangle', onClick: function () { act.run(A.api('/jobs/' + id + '/dismiss', { method: 'POST', body: { undo: true } }).then(function () { load.reload(); core.reload(); }), 'It needs attention again'); } }, 'Needs attention again')
      : h(MB.Button, { key: 'd', size: 'sm', variant: 'ghost', icon: 'x', onClick: function () { act.run(A.api('/jobs/' + id + '/dismiss', { method: 'POST', body: {} }).then(function () { load.reload(); core.reload(); }), 'Dismissed: it no longer needs attention. The run and its log stay here; the next scheduled run goes ahead as usual.'); } }, 'Dismiss')) : null;
    var stopRow = cancellable && op ? h('div', { className: 'mb-row', style: { margin: '12px 0' } }, stopping ? h(MB.Button, { icon: 'loader', disabled: true }, 'Stopping…')
      : h(MB.Button, { icon: 'x', onClick: function () { act.run(A.api('/jobs/' + id + '/cancel', { method: 'POST', body: {} }).then(load.reload), running ? 'Stop asked for: the job ends as cancelled once its current step has stopped' : 'Cancelled'); } }, running ? 'Stop job' : 'Cancel job')) : null;
    return h(DetailFrame, { back: '#jobs', backLabel: 'Backup jobs' },
      h(MB.BentoCard, { span: 12, icon: 'jobs', title: j.kind + ': ' + (src ? src.name : '—') + ' → ' + A.destName(dest), meta: 'job ' + A.short(j.id), actions: stopping ? h(MB.Badge, { kind: 'job', state: A.jobState(j.state), label: 'Stopping…' }) : h(MB.Badge, { kind: 'job', state: A.jobState(j.state) }) },
        h(A.ActionResult, { action: act }),
        j.error ? h(MB.Alert, { tone: j.dismissed_at ? 'neutral' : (tone || 'danger'), title: 'Why it did not complete', log: j.error, actions: [src && dest && op ? h(MB.Button, { key: 1, size: 'sm', variant: 'primary', icon: 'refresh', onClick: function () { act.run(A.api('/backup-jobs/' + src.id + '/backup', { method: 'POST', body: { destination_id: dest.id } }).then(function (nj) { location.hash = 'job/' + nj.id; }), 'Queued again'); } }, 'Run again') : null, dismissBtn].filter(Boolean) }, j.plan_reason || '') : null,
        !j.error && dismissBtn ? h('div', { className: 'mb-row', style: { margin: '12px 0' } }, dismissBtn) : null,
        j.dismissed_at ? h(MB.Alert, { tone: 'info', title: 'Dismissed: it does not need attention' }, 'By ' + j.dismissed_by + ', ' + A.dateTime(j.dismissed_at) + (j.dismiss_note ? ': ' + j.dismiss_note : '') + '. The next scheduled run goes ahead as usual.') : null,
        running ? h(A.LiveJob, { live: v.live, label: j.kind }) : null,
        running ? stopRow : null,
        running ? null : h('div', { className: 'mb-metrics' },
          h(MB.Metric, { label: 'Files', value: sum.total_files_processed !== undefined ? String(sum.total_files_processed) : '—', sub: sum.files_new !== undefined ? sum.files_new + ' new · ' + sum.files_changed + ' changed' : '' }),
          h(MB.Metric, { label: 'Data added', value: A.bytes(sum.data_added_packed), sub: sum.data_added ? A.bytes(sum.data_added) + ' before compression' : '' }),
          h(MB.Metric, { label: 'Duration', value: A.duration(j.started_at, j.finished_at), sub: j.started_at ? 'started ' + A.dateTime(j.started_at) : 'not started' })),
        h(A.Kv, { items: { Requested: j.requested_by, Created: A.dateTime(j.created_at), 'Due / window': j.due_at ? A.dateTime(j.due_at) + ' → ' + A.dateTime(j.window_end) : null, Planner: j.plan_reason, Snapshot: j.snapshot_id ? j.snapshot_id.slice(0, 12) : null, Verified: r.verified_subset ? 'subset ' + r.verified_subset : null, Pruned: r.pruned !== undefined ? r.pruned + ' snapshots · ' + A.bytes(r.freed_bytes) + ' freed' : null, restic: j.restic_version } }),
        running ? null : stopRow),
      h(MB.BentoCard, { span: 12, flush: true, icon: 'logs', title: 'Log', meta: (v.log || []).length + ' lines · UTC' },
        h('ol', { className: 'mb-events app-log' }, (v.log || []).map(function (l, i) {
          var t = l.level === 'error' ? 'danger' : l.level === 'warn' || l.level === 'warning' ? 'warning' : 'neutral';
          return h('li', { key: i, className: 'mb-event mb-tone-' + t }, h('time', { dateTime: l.at }, A.utc(l.at)), h(MB.Icon, { name: t === 'neutral' ? 'info' : 'alert-triangle', size: 14 }), h('div', { className: 'mb-event-msg mb-mono' }, l.message));
        }))));
  };

  /* How long the next backup should take (GET /backup-jobs/{id}/estimate). */
  function Estimate(p) {
    var e = p.e, s = p.source;
    if (!e) return null;
    var canMeasure = p.op && s.agent_id && !(s.producer && s.producer.kind === 'command') && e.basis !== 'history';
    var text = e.seconds === null ? 'Expected time: not known yet.'
      : 'Expected time: about ' + A.secs(e.seconds) + (e.lower_bound ? ' or more' : '')
        + (e.min_seconds !== null && e.max_seconds !== null && e.min_seconds !== e.max_seconds ? ' (recently ' + A.secs(e.min_seconds) + ' – ' + A.secs(e.max_seconds) + ')' : '');
    return h('div', { className: 'app-estimate' },
      h(A.ActionResult, { action: p.measure }),
      h('p', null, h('b', null, text)),
      h('p', { className: 'mb-t3' }, e.note + (e.expected_bytes !== null ? ' ' + (e.basis === 'history' ? 'New data per run: about ' : 'Size: ') + A.bytes(e.expected_bytes) + '.' : '')),
      canMeasure ? h(MB.Button, { size: 'sm', variant: 'ghost', icon: 'refresh', disabled: p.measure.state.busy, onClick: function () {
        p.measure.run(A.api('/agents/' + s.agent_id + '/probe', { method: 'POST', body: { source_id: s.id } }).then(p.onMeasured), 'Measured');
      } }, p.measure.state.busy ? 'Measuring…' : 'Measure size and link') : null);
  }

  window.MBPages.source = function SourcePage(p) {
    var st = A.subTab(p.route, ['overview', 'copies', 'runs', 'restore']), id = st.id, tab = st.tab, load = A.useLoad(['/backup-jobs/' + id, '/jobs?limit=50&source_id=' + id, '/policies']), act = A.useAction(), core = p.core, dlg = A.useDialog();
    var est = A.useLoad(['/backup-jobs/' + id + '/estimate']), measure = A.useAction();
    var ds = R.useState(''), dest = ds[0], setDest = ds[1];
    if (!load.data || !core.data) return h(DetailFrame, { back: '#jobs', backLabel: 'Backup jobs' }, h(MB.BentoCard, Object.assign({ span: 12, title: 'Backup job' }, A.cardState(load))));
    var v = load.data['/backup-jobs/' + id], s = v.source, repos = v.repositories || [], dests = destsById(core);
    var ready = (core.data['/destinations'] || []).filter(function (d) { return d.available && d.state !== 'quarantine' && d.id !== s.storage_id; });
    var jobs = (load.data['/jobs?limit=50&source_id=' + id] || []).slice(0, 15);
    var role = (A.me() || {}).effective_role, op = role === 'admin' || role === 'operator';
    var chosen = dest || (ready[0] && ready[0].id) || '';
    var pit = s.producer && s.producer.kind === 'databases' && s.producer.point_in_time && op;
    var snapsN = repos.reduce(function (a, r) { return a + (r.snapshots || 0); }, 0);
    var lastAt = repos.reduce(function (a, r) { return !a || (r.last_backup_at || '') > a ? r.last_backup_at : a; }, null);
    var verified = repos.filter(function (r) { return r.last_verify_ok === true; }).length;
    var failedRuns = jobs.filter(function (j) { return ['failed', 'partial', 'missed'].indexOf(j.state) >= 0; }).length;
    var base = 'source/' + id;
    return h(DetailFrame, { back: '#jobs', backLabel: 'Backup jobs' },
      h(A.Tiles, null,
        h(A.Tile, { href: '#' + base + '/copies', icon: 'catalogue', tone: repos.length ? 'good' : 'warning', value: String(repos.length), label: 'Copies', sub: snapsN + ' snapshot' + (snapsN === 1 ? '' : 's') }),
        h(A.Tile, { href: '#' + base + '/runs', icon: 'clock', tone: lastAt && Date.now() - new Date(lastAt) > 7 * 864e5 ? 'warning' : null, value: lastAt ? A.ago(lastAt) : 'never', label: 'Last backup', sub: lastAt ? A.utcShort(lastAt) : 'run it now' }),
        h(A.Tile, { href: '#' + base + '/copies', ring: repos.length ? verified / repos.length : 0, ringLabel: verified + ' of ' + repos.length + ' copies verified', tone: verified < repos.length ? 'warning' : 'good', value: verified + ' / ' + repos.length, label: 'Copies verified', sub: 'data read back' }),
        h(A.Tile, { href: '#' + base + '/runs', icon: failedRuns ? 'alert-triangle' : 'check', tone: failedRuns ? 'danger' : 'good', value: String(failedRuns), label: 'Failed recent runs', sub: jobs.length ? 'of the last ' + jobs.length : 'no runs yet' })),
      h(A.Tabs, { base: base, active: tab, label: 'Backup job sections', tabs: [
        { id: 'overview', label: 'Overview', icon: 'folder' },
        { id: 'copies', label: 'Copies & drills', icon: 'catalogue' },
        { id: 'runs', label: 'Runs', icon: 'jobs', count: failedRuns ? String(failedRuns) : null, tone: 'danger', countLabel: 'failed' },
        pit ? { id: 'restore', label: 'Point-in-time restore', icon: 'refresh' } : null] }),
      tab !== 'overview' ? null : h(MB.BentoCard, { span: 8, icon: 'folder', title: s.name, meta: s.enabled ? 'enabled' : 'disabled', actions: A.can('admin') ? h('div', { className: 'mb-row' }, h(MB.Button, { size: 'sm', icon: 'settings', href: '#job-edit/' + s.id }, 'Edit'), h(MB.Button, { size: 'sm', variant: 'ghost', icon: 'trash', onClick: function () { dlg.show('delete'); } }, 'Delete…')) : null },
        h(A.Kv, { items: { 'Reads from': s.agent_id ? 'agent ' + ((A.index(core.data['/agents'])[s.agent_id] || {}).name || '?') : s.storage_id ? 'storage ' + A.destName(dests[s.storage_id]) + ' (mounted read-only during the job)' : 'this hub', What: s.producer && s.producer.kind === 'command' ? 'output of ' + s.producer.command.join(' ') + ' saved as ' + s.producer.filename
          : s.producer && s.producer.kind === 'guests' ? guestsText(s.producer, core)
          : s.producer && s.producer.kind === 'databases' ? window.MBForms.dbText(s.producer, core)
          : s.paths.join('\n') || '(whole storage)', Excludes: s.excludes.join(', '), 'Backup type': s.producer && (s.producer.kind === 'databases' || s.producer.kind === 'command') ? null : !s.backup_type || s.backup_type.kind === 'incremental' ? 'incremental (reads changed files)' : s.backup_type.kind === 'full' ? 'full (reads every file)' : 'full every ' + s.backup_type.days + ' days, incremental in between', 'Before / after': s.hooks ? [(s.hooks.before || []).join(' '), (s.hooks.after || []).join(' ')].join(' / ') : null, 'One file system': s.one_file_system ? 'yes' : 'no', 'Network speed': speedText(s.bandwidth) } })),
      tab !== 'overview' ? null : h(MB.BentoCard, { span: 4, icon: 'jobs', title: 'Back up now' },
        h(A.ActionResult, { action: act }),
        h(Estimate, { e: est.data && est.data['/backup-jobs/' + id + '/estimate'], source: s, op: op, measure: measure, onMeasured: est.reload }),
        !op ? h('p', { className: 'mb-t3' }, 'Operators and admins can start backups.') :
        ready.length ? h('div', { className: 'app-form' },
          h('div', { className: 'mb-field' }, h('label', { htmlFor: 'bn-d' }, 'Destination'),
            h('select', { id: 'bn-d', className: 'mb-input', value: chosen, onChange: function (e) { setDest(e.target.value); } }, ready.map(function (d) { return h('option', { key: d.id, value: d.id }, A.destName(d) + (d.class === 'online' ? ' (online)' : '')); }))),
          h(MB.Button, { variant: 'primary', icon: 'jobs', disabled: !chosen || act.state.busy, onClick: function () { act.run(A.api('/backup-jobs/' + id + '/backup', { method: 'POST', body: { destination_id: chosen } }).then(function (j) { location.hash = 'job/' + j.id; })); } }, 'Start backup'))
          : h('p', { className: 'mb-t3' }, 'Plug in a registered disk or add online storage first.')),
      tab === 'restore' && pit ? h(MB.BentoCard, { span: 12, icon: 'refresh', title: 'Restore to a point in time' },
        h(window.MBForms.PointInTime, { source: s, core: core })) : null,
      tab !== 'copies' ? null : h(MB.BentoCard, { span: 12, flush: true, icon: 'catalogue', title: 'Copies', meta: repos.length + ' destinations' },
        h(A.Table, { cols: ['Destination', 'Snapshots', 'Expired', 'Last backup', 'Verified'], empty: 'Not backed up yet.', rows: repos.map(function (r) {
          return h('tr', { key: r.id }, h('td', null, h('a', { href: (dests[r.destination_id] && dests[r.destination_id].class === 'online' ? '#storage/' : '#disk/') + r.destination_id }, A.destName(dests[r.destination_id]))), h('td', { className: 'mb-mono' }, r.snapshots), h('td', { className: 'mb-mono' }, r.expired), h('td', { className: 'mb-mono' }, A.ago(r.last_backup_at)), h('td', null, r.subsets_verified + '/12' + (r.fully_verified_since ? ' · all read since ' + A.date(r.fully_verified_since) : '')));
        }) })),
      tab === 'copies' ? h(window.MBAssure.JobCopiesCard, { id: id }) : null,
      tab === 'copies' ? h(window.MBAssure.DrillCard, { id: id }) : null,
      tab !== 'runs' ? null : h(MB.BentoCard, { span: 12, flush: true, icon: 'jobs', title: 'Recent runs' },
        jobs.length ? h(JobLinks, { jobs: jobRows(jobs, core), ids: jobs.map(function (j) { return j.id; }) }) : h('div', { className: 'mb-card-state' }, h('b', null, 'No jobs yet'))),
      dlg.open === 'delete' ? h(MB.ConfirmDialog, { icon: 'trash', title: 'Delete backup job ' + s.name + '?', description: repos.length ? 'This job has backups, so it cannot be deleted: disable it instead (Edit → Options → Enabled) to keep its snapshots restorable.' : 'It has no backups yet, so nothing else is affected.',
        details: { 'Backup job': s.name, Copies: repos.length + ' destinations · ' + repos.reduce(function (a, r) { return a + r.snapshots; }, 0) + ' snapshots' }, impact: 'Nothing new is backed up by this job.', confirmText: 'delete ' + s.name, actionLabel: 'Delete backup job',
        onCancel: dlg.close, onConfirm: function () { dlg.close(); act.run(A.api('/backup-jobs/' + id, { method: 'DELETE' }).then(function () { core.reload(); location.hash = 'jobs'; })); } }) : null);
  };

  /* ------------------------------------------------------------ calendar */
  /* A calendar like any other: a month or a week, moved back and forward.
     Past days show the backups that ran (coloured by how they ended),
     today and later the runs the schedules plan. Days are in the site
     time zone, from /schedules/calendar. */
  var DAY_MS = 864e5;
  function civil(d) { return new Date(d + 'T00:00:00Z'); }
  function iso(t) { return t.toISOString().slice(0, 10); }
  function addDays(d, n) { return iso(new Date(civil(d).getTime() + n * DAY_MS)); }
  function monday(d) { var w = (civil(d).getUTCDay() + 6) % 7; return addDays(d, -w); }
  function browserToday() { var t = new Date(); return iso(new Date(Date.UTC(t.getFullYear(), t.getMonth(), t.getDate()))); }
  var MONTHS = ['January', 'February', 'March', 'April', 'May', 'June', 'July', 'August', 'September', 'October', 'November', 'December'];
  var WEEKDAYS = ['Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat', 'Sun'];
  /* How a run ended, as a colour. */
  function runTone(st) {
    return { succeeded: 'good', partial: 'warning', missed: 'warning', failed: 'danger', cancelled: 'muted' }[st] || 'info';
  }
  var TONE_RANK = { danger: 4, warning: 3, info: 2, good: 1, muted: 0 };
  var STATE_WORD = { succeeded: 'succeeded', partial: 'partial', missed: 'missed', failed: 'failed', cancelled: 'cancelled', running: 'running', verifying: 'verifying', ready: 'ready', planned: 'waiting', waiting_for_disk: 'waiting for a disk' };

  function Calendar(p) {
    var core = p.core;
    var vs = R.useState('month'), view = vs[0], setView = vs[1];
    var as = R.useState(browserToday()), anchor = as[0], setAnchor = as[1];
    var ss = R.useState(null), sel = ss[0], setSel = ss[1];
    var ds = R.useState(null), cal = ds[0], setCal = ds[1];
    var es = R.useState(null), err = es[0], setErr = es[1];
    var month = anchor.slice(0, 7);
    var from = view === 'month' ? monday(month + '-01') : monday(anchor);
    var days = view === 'month' ? 42 : 7;
    var fresh = core.data && [core.data['/schedules'], core.data['/jobs?limit=300']];
    R.useEffect(function () {
      var live = true;
      A.api('/schedules/calendar?from=' + from + '&days=' + days).then(function (r) { if (live) { setCal(r); setErr(null); } }, function (e) { if (live) setErr(e); });
      return function () { live = false; };
    }, [from, days].concat(fresh || []));
    var today = (cal && cal.today) || browserToday();
    var src = A.index(core.data['/backup-jobs']), dests = destsById(core), scheds = A.index(core.data['/schedules']);
    var plugs = (core.data['/plug-requests'] || []).filter(function (q) { return q.state === 'open'; });
    function jobName(id) { return (src[id] || {}).name || 'removed job'; }
    var shown = cal && cal.days[0] && cal.days[0].date === from ? cal.days : null;

    function move(n) {
      if (view === 'month') {
        var y = +month.slice(0, 4), m = +month.slice(5, 7) - 1 + n;
        var t = new Date(Date.UTC(y, m, 1));
        setAnchor(iso(t));
      } else setAnchor(addDays(anchor, 7 * n));
      setSel(null);
    }
    function title() {
      if (view === 'month') return MONTHS[+month.slice(5, 7) - 1] + ' ' + month.slice(0, 4);
      var a = civil(from), b = civil(addDays(from, 6));
      var f = function (t, y) { return t.getUTCDate() + ' ' + MONTHS[t.getUTCMonth()].slice(0, 3) + (y ? ' ' + t.getUTCFullYear() : ''); };
      return f(a, a.getUTCFullYear() !== b.getUTCFullYear()) + ' – ' + f(b, true);
    }
    /* A day's runs, one line per backup job: the worst way it ended, how
       many times it ran. */
    function grouped(day) {
      var by = {}, order = [];
      day.runs.forEach(function (r) {
        var k = r.source_id || '?';
        if (!by[k]) { by[k] = { source_id: r.source_id, runs: [], tone: 'muted' }; order.push(k); }
        by[k].runs.push(r);
        var t = runTone(r.state);
        if (TONE_RANK[t] > TONE_RANK[by[k].tone]) by[k].tone = t;
      });
      return order.map(function (k) { return by[k]; });
    }
    function chips(day, max) {
      var g = grouped(day), lines = [];
      g.forEach(function (x) {
        lines.push(h('li', { key: 'r' + x.source_id, className: 'app-cal2-chip is-' + x.tone, title: jobName(x.source_id) + ': ' + x.runs.map(function (r) { return r.at + ' ' + (STATE_WORD[r.state] || r.state); }).join(', ') },
          h('span', { className: 'app-cal2-dot is-' + x.tone }), h('span', { className: 'mb-mono' }, x.runs.length > 1 ? x.runs.length + '×' : x.runs[0].at), ' ', jobName(x.source_id)));
      });
      day.planned.forEach(function (x) {
        lines.push(h('li', { key: 'p' + x.schedule_id, className: 'app-cal2-chip is-planned', title: 'Planned: ' + jobName(x.source_id) + ' · ' + (scheds[x.schedule_id] || {}).name + (x.count > x.times.length ? ' · ' + x.count + ' runs' : ' · ' + x.times.join(' ')) },
          h(MB.Icon, { name: 'clock', size: 11 }), h('span', { className: 'mb-mono' }, x.count > 2 ? x.count + '×' : x.times.join(' ')), ' ', jobName(x.source_id)));
      });
      return lines.length > max ? lines.slice(0, max - 1).concat([h('li', { key: 'more', className: 'app-cal2-more' }, '+' + (lines.length - max + 1) + ' more')]) : lines;
    }
    function dots(day) {
      var g = grouped(day).map(function (x) { return x.tone; });
      if (day.planned.length) g.push('planned');
      return h('span', { className: 'app-cal2-dots', 'aria-hidden': 'true' }, g.slice(0, 4).map(function (t, i) { return h('span', { key: i, className: 'app-cal2-dot is-' + t }); }));
    }
    function cell(day) {
      var d = civil(day.date), wd = (d.getUTCDay() + 6) % 7;
      var cls = 'app-cal2-day' + (day.date === today ? ' is-today' : '') + (day.date < today ? ' is-past' : '') + (wd > 4 ? ' is-weekend' : '') +
        (view === 'month' && day.date.slice(0, 7) !== month ? ' is-other' : '') + (sel === day.date ? ' is-sel' : '');
      var n = day.runs.length + day.planned.length;
      var req = plugs.filter(function (q) { return q.window_end.slice(0, 10) >= day.date && q.created_at.slice(0, 10) <= day.date; });
      return h('li', { key: day.date, className: cls },
        h('button', { type: 'button', className: 'app-cal2-btn', 'aria-pressed': sel === day.date, 'aria-label': d.getUTCDate() + ' ' + MONTHS[d.getUTCMonth()] + ': ' + (n ? day.runs.length + ' ran, ' + day.planned.length + ' planned' : 'nothing'),
          onClick: function () { setSel(sel === day.date ? null : day.date); } },
          h('span', { className: 'app-cal2-head' },
            h('span', { className: 'app-cal2-num' }, view === 'week' ? h(F, null, h('b', null, WEEKDAYS[wd]), ' ', d.getUTCDate()) : d.getUTCDate() === 1 ? MONTHS[d.getUTCMonth()].slice(0, 3) + ' 1' : String(d.getUTCDate())),
            day.date === today ? h('span', { className: 'app-cal2-today' }, 'Today') : null),
          dots(day),
          req.length ? h('span', { className: 'app-cal2-req', title: A.destName(dests[req[0].destination_id]) + ' requested' }, h(MB.Icon, { name: 'plug', size: 11 })) : null,
          h('ul', { className: 'app-cal2-list' }, chips(day, view === 'week' ? 12 : 3))));
    }
    var selDay = shown && sel ? shown.filter(function (d) { return d.date === sel; })[0] : null;
    var head = h('div', { className: 'app-cal2-bar' },
      h('div', { className: 'mb-row' },
        h(MB.Button, { size: 'sm', variant: 'ghost', icon: 'chevron-left', 'aria-label': view === 'month' ? 'Previous month' : 'Previous week', title: view === 'month' ? 'Previous month' : 'Previous week', onClick: function () { move(-1); } }),
        h(MB.Button, { size: 'sm', onClick: function () { setAnchor(today); setSel(null); } }, 'Today'),
        h(MB.Button, { size: 'sm', variant: 'ghost', icon: 'chevron-right', 'aria-label': view === 'month' ? 'Next month' : 'Next week', title: view === 'month' ? 'Next month' : 'Next week', onClick: function () { move(1); } }),
        h('h3', { className: 'app-cal2-title' }, title())),
      h('div', { className: 'app-seg', role: 'group', 'aria-label': 'Calendar view' },
        ['month', 'week'].map(function (v) { return h('button', { key: v, type: 'button', className: view === v ? 'is-on' : '', 'aria-pressed': view === v, onClick: function () { setView(v); setSel(null); } }, v === 'month' ? 'Month' : 'Week'); })));
    var legend = h('div', { className: 'app-cal2-legend' },
      [['good', 'Succeeded'], ['warning', 'Partial or missed'], ['danger', 'Failed'], ['info', 'Running or waiting'], ['planned', 'Planned']].map(function (x) {
        return h('span', { key: x[0] }, h('span', { className: 'app-cal2-dot is-' + x[0] }), x[1]);
      }), h('span', { className: 'mb-t3' }, 'Time zone ' + ((cal && cal.time_zone) || '…')));
    return h(F, null,
      h(MB.BentoCard, Object.assign({ span: 12, icon: 'calendar', title: 'Calendar', meta: 'past backups and planned runs · click a day for details' }, err ? { state: 'error', stateText: String(err.message || err) } : !shown ? { state: 'loading' } : {}),
        head,
        shown ? h(F, null,
          h('div', { className: 'app-cal2 is-' + view },
            h('div', { className: 'app-cal2-wd', 'aria-hidden': 'true' }, WEEKDAYS.map(function (w) { return h('span', { key: w }, w); })),
            h('ol', { className: 'app-cal2-grid', 'aria-label': title() }, shown.map(cell))),
          legend) : null),
      selDay ? h(CalendarDayCard, { day: selDay, today: today, jobName: jobName, dests: dests, scheds: scheds, onClose: function () { setSel(null); } }) : null);
  }

  /* Everything on one day: each backup that ran, with a link to it, and
     each run still planned. */
  function CalendarDayCard(p) {
    var d = civil(p.day.date), day = p.day;
    var label = WEEKDAYS[(d.getUTCDay() + 6) % 7] + ' ' + d.getUTCDate() + ' ' + MONTHS[d.getUTCMonth()] + ' ' + d.getUTCFullYear();
    var rows = day.runs.map(function (r) {
      return h('tr', { key: r.job_id },
        h('td', { className: 'mb-mono' }, r.at),
        h('td', null, r.source_id ? h('a', { href: '#source/' + r.source_id }, p.jobName(r.source_id)) : '—'),
        h('td', null, r.destination_id ? A.destName(p.dests[r.destination_id]) : '—'),
        h('td', null, h(MB.Badge, { kind: 'job', state: A.jobState(r.state) })),
        h('td', { className: 'r' }, h(MB.Button, { size: 'sm', variant: 'ghost', href: '#job/' + r.job_id }, 'Open')));
    }).concat(day.planned.map(function (x) {
      var s = p.scheds[x.schedule_id] || {}, t = s.targets || {};
      var where = t.destinations ? t.destinations.map(function (id) { return A.destName(p.dests[id]); }).join(', ') : t.any === 'removable' ? 'a shelf disk' : '—';
      return h('tr', { key: 'p' + x.schedule_id },
        h('td', { className: 'mb-mono' }, x.times.join(' ') + (x.count > x.times.length ? ' … (' + x.count + ')' : '')),
        h('td', null, h('a', { href: '#source/' + x.source_id }, p.jobName(x.source_id))),
        h('td', null, where),
        h('td', null, h(MB.Badge, { kind: 'health', state: 'unknown', label: 'Planned' })),
        h('td', { className: 'r' }, h(MB.Button, { size: 'sm', variant: 'ghost', href: '#job-edit/' + x.source_id }, 'Edit')));
    }));
    return h(MB.BentoCard, { span: 12, flush: true, icon: 'calendar', title: label, meta: day.runs.length + ' ran · ' + day.planned.length + ' planned',
      actions: h(MB.Button, { size: 'sm', variant: 'ghost', icon: 'x', onClick: p.onClose }, 'Close') },
      h(A.Table, { cols: ['Time', 'Backup job', 'Where', 'Status', ''], rows: rows,
        empty: p.day.date < p.today ? 'No backups ran this day.' : p.day.date === p.today ? 'Nothing ran or is planned today.' : 'Nothing planned this day.' }));
  }

  /* ------------------------------------------------------------ Schedules & policies */
  window.MBPages.schedules = function Schedules(p) {
    var tab = ['calendar', 'schedules', 'policies', 'capacity', 'dryrun'].indexOf(p.route.id) >= 0 ? p.route.id : 'calendar';
    var core = p.core, up = useUpcoming(core), load = A.useLoad(['/policies', '/plan/forecast']), dlg = A.useDialog(), act = A.useAction();
    if (!core.data) return h(MB.BentoGrid, null, h(MB.BentoCard, Object.assign({ span: 12, title: 'Schedules' }, A.cardState(core))));
    var scheds = (core.data['/schedules'] || []).filter(function (s) { return !s.removed_at; }), src = sourcesById(core), dests = destsById(core);
    var pol = (load.data && load.data['/policies']) || [], fc = (load.data && load.data['/plan/forecast']) || [];
    /* Schedules, jobs and policies are changed by admins (the server refuses others). */
    var op = A.can('admin'), Forms = window.MBForms, S = window.MBSources, jobs = core.data['/backup-jobs'] || [], pols = A.index(pol);
    function targets(t) { return t.destinations ? t.destinations.map(function (x) { return A.destName(dests[x]); }).join(', ') : t.any === 'removable' ? 'any shelf disk (planner)' : JSON.stringify(t); }
    function keep(x) { return ['last', 'hourly', 'daily', 'weekly', 'monthly', 'yearly'].filter(function (k) { return x['keep_' + k]; }).map(function (k) { return k + ' ' + x['keep_' + k]; }).join(' · ') || '—'; }
    function reloadAll() { dlg.close(); core.reload(); load.reload(); }
    function rowActions(edit, remove) {
      return op ? h('div', { className: 'mb-row', style: { justifyContent: 'flex-end' } }, h(MB.Button, { size: 'sm', variant: 'ghost', icon: 'settings', onClick: edit }, 'Edit'), h(MB.Button, { size: 'sm', variant: 'ghost', icon: 'trash', onClick: remove }, 'Delete')) : null;
    }
    var o = dlg.open || {};
    var live = scheds.filter(function (x) { return x.enabled; }), nextRun = up && up[0];
    var soon = fc.filter(function (x) { return x.days_until_full !== null && x.days_until_full < 30; });
    var weekRuns = (up || []).filter(function (u) { return new Date(u.at) - Date.now() < 7 * 864e5; }).length;
    return h(MB.BentoGrid, null,
      h(A.Tiles, null,
        h(A.Tile, { href: '#schedules/calendar', icon: 'clock', tone: nextRun ? 'info' : null, value: nextRun ? A.ago(nextRun.at) : '—', label: 'Next run', sub: nextRun ? nextRun.source + ' · ' + A.utcShort(nextRun.at) : 'nothing scheduled' }),
        h(A.Tile, { href: '#schedules/schedules', ring: scheds.length ? live.length / scheds.length : 0, ringLabel: live.length + ' of ' + scheds.length + ' schedules on', tone: 'good', value: live.length + ' / ' + scheds.length, label: 'Schedules on', sub: jobs.length + ' backup job' + (jobs.length === 1 ? '' : 's') }),
        h(A.Tile, { href: '#schedules/policies', icon: 'scissors', value: String(pol.length), label: 'Retention policies', sub: 'how long backups are kept' }),
        h(A.Tile, { href: '#schedules/capacity', icon: soon.length ? 'alert-triangle' : 'check', tone: soon.length ? 'warning' : 'good', value: String(soon.length), label: 'Full within 30 days', sub: soon.length ? soon.map(function (x) { return x.name; }).join(', ') : 'enough space everywhere' })),
      h(A.Tabs, { base: 'schedules', active: tab, label: 'Schedules sections', tabs: [
        { id: 'calendar', label: 'Calendar', icon: 'calendar', count: weekRuns ? String(weekRuns) : null, countLabel: 'runs in 7 days' },
        { id: 'schedules', label: 'When jobs run', icon: 'clock' },
        { id: 'policies', label: 'Retention policies', icon: 'scissors' },
        { id: 'capacity', label: 'Capacity forecast', icon: 'drive', count: soon.length ? String(soon.length) : null, tone: 'warning', countLabel: 'filling up' },
        { id: 'dryrun', label: 'Planner dry run', icon: 'search' }] }),
      h('div', { className: 'mb-span-12' }, h(A.ActionResult, { action: act })),
      tab === 'calendar' ? h(Calendar, { core: core }) : null,
      tab === 'calendar' ? h(MB.BentoCard, Object.assign({ span: 12, flush: true, icon: 'calendar', title: 'Upcoming', meta: 'UTC' }, up === null ? { state: 'loading' } : up.length ? {} : { state: 'empty', stateTitle: 'Nothing scheduled', stateText: 'Enable or add a schedule.' }),
        up && up.length ? h(MB.ScheduleList, { items: scheduleItems(up, core) }) : null) : null,
      tab === 'schedules' ? h(MB.BentoCard, { span: 12, flush: true, icon: 'calendar', title: 'Backup jobs and when they run', meta: jobs.length + '',
        actions: op ? h('div', { className: 'mb-row' },
          h(MB.Button, { size: 'sm', icon: 'plus-circle', disabled: !jobs.length, title: jobs.length ? 'A second schedule for a job, e.g. to another destination' : 'Make a backup job first', onClick: function () { dlg.show({ sched: null }); } }, 'Add another schedule'),
          h(MB.Button, { size: 'sm', variant: 'primary', icon: 'plus-circle', href: '#job-new' }, 'New backup job')) : null },
        h(A.Table, { cols: ['Backup job', 'When', 'Where', 'Keeps', 'Status', ''], empty: 'No backup jobs yet.', rows: [].concat.apply([], jobs.map(function (j) {
          var mine = scheds.filter(function (s) { return s.source_id === j.id; }), keeps = pols[j.policy_id] ? S.policyText(pols[j.policy_id]) : '—';
          if (!mine.length) return [h('tr', { key: j.id }, h('td', null, h('a', { href: '#source/' + j.id }, h('b', null, j.name))), h('td', { className: 'mb-t3' }, 'not scheduled (by hand only)'), h('td', null, '—'), h('td', { className: 'mb-t3' }, keeps),
            h('td', null, h(MB.Badge, { kind: 'health', state: 'unknown', label: 'By hand' })),
            h('td', { className: 'r' }, op ? h(MB.Button, { size: 'sm', variant: 'ghost', icon: 'settings', href: '#job-edit/' + j.id }, 'Edit') : null))];
          return mine.map(function (s, i) {
            return h('tr', { key: s.id }, h('td', null, i ? h('span', { className: 'mb-t3' }, '…also') : h('a', { href: '#source/' + j.id }, h('b', null, j.name))),
              h('td', { title: s.name + ' · ' + s.cron }, S.cronText(s.cron), h('div', { className: 'mb-t3' }, [s.window_hours + ' h window', s.eject_after ? 'eject after' : null, s.check_data ? null : 'no data check', s.fallback_id ? 'fallback ' + A.destName(dests[s.fallback_id]) : null].filter(Boolean).join(' · '))),
              h('td', null, targets(s.targets || {})), h('td', { className: 'mb-t3' }, i ? '' : keeps),
              h('td', null, h(MB.Badge, { kind: 'health', state: s.enabled ? 'healthy' : 'unknown', label: s.enabled ? 'Enabled' : 'Paused' })),
              // A job with one schedule is edited in its wizard; extra schedules in the schedule form.
              h('td', { className: 'r' }, rowActions(mine.length === 1 ? function () { location.hash = 'job-edit/' + j.id; } : function () { dlg.show({ sched: s }); }, function () { dlg.show({ delSched: s }); })));
          });
        })) })) : null,
      tab === 'policies' ? h(MB.BentoCard, Object.assign({ span: 12, flush: true, icon: 'scissors', title: 'Retention policies', actions: op ? h(MB.Button, { size: 'sm', icon: 'plus-circle', onClick: function () { dlg.show({ policy: null }); } }, 'Add policy') : null }, A.cardState(load)),
        load.data ? h(A.Table, { cols: ['Policy', 'Keeps', 'Guard', ''], empty: 'No policies yet. Every source needs one.', rows: pol.map(function (x) {
          return h('tr', { key: x.id }, h('td', null, h('b', null, x.name)), h('td', { className: 'mb-mono' }, keep(x)), h('td', { className: 'mb-t3' }, 'never the newest ' + x.guard_keep_newest + (x.guard_min_age_days ? ' · nothing younger than ' + x.guard_min_age_days + ' d' : '')),
            h('td', { className: 'r' }, rowActions(function () { dlg.show({ policy: x }); }, function () { dlg.show({ delPolicy: x }); })));
        }) }) : null) : null,
      tab === 'capacity' ? h(MB.BentoCard, Object.assign({ span: 12, flush: true, icon: 'drive', title: 'Capacity forecast' }, A.cardState(load)),
        load.data ? h(A.Table, { cols: ['Destination', 'Free', 'Growth / day', 'Full in'], empty: 'No destinations.', rows: fc.map(function (x) {
          return h('tr', { key: x.destination_id }, h('td', null, x.name), h('td', { className: 'mb-mono' }, A.bytes(x.free_bytes)), h('td', { className: 'mb-mono' }, A.bytes(x.bytes_per_day)), h('td', { className: 'mb-mono' }, x.days_until_full === null ? '—' : Math.round(x.days_until_full) + ' d'));
        }) }) : null) : null,
      tab === 'dryrun' ? h(MB.BentoCard, { span: 12, icon: 'search', title: 'Planner dry run', meta: 'which disk the planner would ask for, and why' }, h(Forms.DryRun)) : null,
      'sched' in o ? h(Forms.ScheduleDialog, { core: core, schedule: o.sched, onClose: dlg.close, onDone: reloadAll }) : null,
      'policy' in o ? h(Forms.PolicyDialog, { policy: o.policy, onClose: dlg.close, onDone: reloadAll }) : null,
      o.delSched ? h(MB.ConfirmDialog, { icon: 'trash', title: 'Delete schedule ' + o.delSched.name + '?', description: 'No new runs are planned. Jobs already waiting are cancelled; finished jobs stay in the history.', details: { Schedule: o.delSched.name + ' · ' + o.delSched.cron, Source: (src[o.delSched.source_id] || {}).name || '—' }, confirmText: 'delete ' + o.delSched.name, actionLabel: 'Delete schedule', onCancel: dlg.close, onConfirm: function () { var x = o.delSched; dlg.close(); act.run(A.api('/schedules/' + x.id, { method: 'DELETE' }).then(reloadAll), 'Schedule deleted'); } }) : null,
      o.delPolicy ? h(MB.ConfirmDialog, { icon: 'trash', title: 'Delete policy ' + o.delPolicy.name + '?', description: 'Only possible while no source uses it.', details: { Policy: o.delPolicy.name, Keeps: keep(o.delPolicy) }, confirmText: 'delete ' + o.delPolicy.name, actionLabel: 'Delete policy', onCancel: dlg.close, onConfirm: function () { var x = o.delPolicy; dlg.close(); act.run(A.api('/policies/' + x.id, { method: 'DELETE' }).then(reloadAll), 'Policy deleted'); } }) : null);
  };
})();
