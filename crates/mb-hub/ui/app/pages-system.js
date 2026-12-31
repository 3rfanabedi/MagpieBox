/* Assure and System: Verification, Snapshots & restore, Sites, Activity logs,
   Notifications, Settings. */
(function () {
  'use strict';
  var R = window.React, h = R.createElement, F = R.Fragment, MB = window.MB, A = window.MBApp;
  function role() { return (A.me() || {}).effective_role; }
  function isOp() { return role() === 'admin' || role() === 'operator'; }
  function loading(core, title) { return h(MB.BentoGrid, null, h(MB.BentoCard, Object.assign({ span: 12, title: title }, A.cardState(core)))); }
  function destLink(d) { return d ? h('a', { href: (d.class === 'online' ? '#storage/' : '#disk/') + d.id }, A.destName(d)) : '—'; }

  /* ------------------------------------------------------------ Verification */
  function ReadBack(p) {
    var core = p.core, act = A.useAction();
    if (!core.data) return loading(core, 'Verification');
    var repos = core.data['/repositories'] || [], dests = A.index(core.data['/destinations']);
    var failed = repos.filter(function (r) { return r.last_verify_ok === false; });
    return h(MB.BentoGrid, null,
      h(MB.BentoCard, { span: 12, icon: 'shield-check', title: 'Read-back verification', meta: 'restic check + rotating 1/12 data subset' },
        h('p', { className: 'mb-t2' }, 'A backup that succeeded is not the same as data that was read back. Every run to a destination checks the repository structure and reads the next twelfth of its data, so all data is read every 12 runs. Shelf disks are checked when they are plugged in.'),
        failed.length ? h(MB.Alert, { tone: 'danger', title: failed.length + ' repositories failed their last check' }, 'Their destination is quarantined until the cause is fixed.') : null,
        h(A.ActionResult, { action: act })),
      h(MB.BentoCard, { span: 12, flush: true, icon: 'catalogue', title: 'Repositories', meta: repos.length + '' },
        h(A.Table, { cols: ['Repository', 'Destination', 'Data read', 'Last check', 'Result', ''], empty: 'No repositories yet.', rows: repos.map(function (r) {
          var d = dests[r.destination_id], st = r.last_verify_ok === false ? 'failed' : !r.last_verify_at ? 'unverified' : Date.now() - new Date(r.last_verify_at) > 30 * 864e5 ? 'overdue' : 'verified';
          return h('tr', { key: r.id },
            h('td', null, h('a', { href: '#source/' + r.source_id }, h('b', null, r.source_name)), h('div', { className: 'mb-mono mb-t3' }, r.rel_path)),
            h('td', null, destLink(d)),
            h('td', null, h(MB.Progress, { value: Math.min(12, r.subsets_verified) / 12 * 100, tone: 'verified', label: 'Data read back' }), r.fully_verified_since ? h('div', { className: 'mb-t3' }, 'all data read since ' + A.date(r.fully_verified_since)) : null),
            h('td', { className: 'mb-mono' }, r.last_verify_at ? A.ago(r.last_verify_at) : 'never'),
            h('td', null, h(MB.Badge, { kind: 'verify', state: st, detail: r.last_verify_subset || undefined })),
            h('td', { className: 'r' }, isOp() && d && d.available ? h(MB.Button, { size: 'sm', variant: 'ghost', icon: 'shield-check', onClick: function () { act.run(A.api('/destinations/' + d.id + '/verify', { method: 'POST', body: {} }), 'Verification of ' + A.destName(d) + ' queued'); } }, 'Verify now') : null));
        }) })));
  }


  /* Verification: summary tiles, then tabs (#verification/<tab>): data read
     back, copies of every job (3-2-1), restore drills, reports. #copies and
     #reports open their tab. */
  var VERIFY_TABS = ['readback', 'copies', 'drills', 'reports'];
  window.MBPages.verification = function Verification(p) {
    var core = p.core, tab = VERIFY_TABS.indexOf(p.route.id) >= 0 ? p.route.id : 'readback';
    if (!core.data) return loading(core, 'Verification');
    var repos = core.data['/repositories'] || [], copies = (core.data['/assurance/copies'] || []).filter(function (j) { return j.enabled; });
    var failed = repos.filter(function (r) { return r.last_verify_ok === false; }).length;
    var read = repos.length ? repos.reduce(function (a, r) { return a + Math.min(12, r.subsets_verified || 0) / 12; }, 0) / repos.length : 0;
    var ruled = copies.filter(function (j) { return j.status !== 'no_rule'; }), met = ruled.filter(function (j) { return j.status === 'met'; }).length;
    var oldest = repos.reduce(function (a, r) { var t = r.last_verify_at || r.created_at; return !a || t < a ? t : a; }, null);
    var body = tab === 'copies' ? h(window.MBPages.copies, { core: core, embedded: true })
      : tab === 'drills' ? h(MB.BentoGrid, null, h(window.MBAssure.DrillsTable, null))
      : tab === 'reports' ? h(window.MBPages.reports, { core: core, embedded: true })
      : h(ReadBack, { core: core });
    return h(MB.BentoGrid, null,
      h(A.Tiles, null,
        h(A.Tile, { href: '#verification/readback', ring: read, ringLabel: Math.round(read * 100) + '% of all data read back', tone: 'good', value: Math.round(read * 100) + '%', label: 'Data read back', sub: 'all of it every 12 runs' }),
        h(A.Tile, { href: '#verification/readback', icon: failed ? 'x-octagon' : 'check', tone: failed ? 'danger' : 'good', value: String(failed), label: 'Failed checks', sub: failed ? 'destinations quarantined' : 'every check passed' }),
        h(A.Tile, { href: '#verification/copies', ring: ruled.length ? met / ruled.length : 0, ringLabel: met + ' of ' + ruled.length + ' copy rules met', tone: met < ruled.length ? 'warning' : 'good', value: ruled.length ? met + ' / ' + ruled.length : '—', label: 'Copy rules met', sub: copies.length - ruled.length ? (copies.length - ruled.length) + ' job' + (copies.length - ruled.length === 1 ? '' : 's') + ' without a rule' : 'every job has a rule' }),
        h(A.Tile, { href: '#verification/readback', icon: 'clock', tone: oldest && Date.now() - new Date(oldest) > 30 * 864e5 ? 'warning' : null, value: oldest ? A.span(Date.now() - new Date(oldest)) : '—', label: 'Oldest check', sub: 'longest since data was checked' })),
      h(A.Tabs, { base: 'verification', active: tab, label: 'Verification sections', tabs: [
        { id: 'readback', label: 'Read-back', icon: 'shield-check', count: failed ? String(failed) : null, tone: 'danger', countLabel: 'failed' },
        { id: 'copies', label: 'Copies (3-2-1)', icon: 'catalogue', count: ruled.length - met ? String(ruled.length - met) : null, tone: 'warning', countLabel: 'too few copies' },
        { id: 'drills', label: 'Restore drills', icon: 'refresh' },
        { id: 'reports', label: 'Reports', icon: 'activity' }] }),
      h('div', { className: 'mb-span-12 app-embed' }, body));
  };

  /* ------------------------------------------------------------ Snapshots & restore */
  window.MBPages.catalogue = function Catalogue(p) {
    var core = p.core, qs = R.useState(''), q = qs[0], setQ = qs[1], sel = R.useState(null), pick = sel[0], setPick = sel[1];
    var inc = R.useState([]), include = inc[0], setInclude = inc[1];
    /* A page of snapshots at a time: hundreds of rows are slow to scroll
       through, above all on a phone. */
    var ns = R.useState(25), shown = ns[0], setShown = ns[1];
    var tab = ['browse', 'find'].indexOf(p.route.id) >= 0 ? p.route.id : 'browse';
    if (!core.data) return loading(core, 'Snapshots');
    var snaps = (core.data['/snapshots'] || []).slice().sort(function (a, b) { return a.time < b.time ? 1 : -1; });
    var src = A.index(core.data['/backup-jobs']), dests = A.index(core.data['/destinations']);
    var ql = q.trim().toLowerCase();
    var list = snaps.filter(function (s) {
      if (!ql) return true;
      return [(src[s.source_id] || {}).name, A.destName(dests[s.destination_id]), s.short_id, s.hostname].concat(s.paths || []).join(' ').toLowerCase().indexOf(ql) >= 0;
    });
    var matching = list.length;
    list = list.slice(0, shown);
    var present = snaps.filter(function (s) { return s.status === 'present'; }), newest = present[0];
    var restores = (core.data['/jobs?limit=300'] || []).filter(function (j) { return j.kind === 'restore'; });
    var restoring = restores.filter(function (j) { return ['running', 'queued', 'waiting'].indexOf(A.jobState(j.state)) >= 0; }).length;
    return h(MB.BentoGrid, null,
      h(A.Tiles, null,
        h(A.Tile, { href: '#catalogue/browse', icon: 'catalogue', value: String(present.length), label: 'Snapshots', sub: (core.data['/repositories'] || []).length + ' repositories' }),
        h(A.Tile, { href: '#catalogue/browse', icon: 'clock', tone: newest && Date.now() - new Date(newest.time) > 2 * 864e5 ? 'warning' : 'good', value: newest ? A.span(Date.now() - new Date(newest.time)) : '—', label: 'Newest backup', sub: newest ? ((src[newest.source_id] || {}).name || '') + ' · ' + A.utcShort(newest.time) : 'none yet' }),
        h(A.Tile, { href: '#catalogue/find', icon: 'search', tone: 'info', value: 'Find', label: 'Find a file', sub: 'by name, in every job and copy' }),
        h(A.Tile, { href: '#jobs/history', icon: restoring ? 'running' : 'refresh', tone: restoring ? 'info' : null, value: String(restoring), label: 'Restores running', sub: restores.length + ' restore' + (restores.length === 1 ? '' : 's') + ' recently' })),
      h(A.Tabs, { base: 'catalogue', active: tab, label: 'Snapshots sections', tabs: [
        { id: 'browse', label: 'Snapshots', icon: 'catalogue' },
        { id: 'find', label: 'Find a file', icon: 'search' }] }),
      tab === 'find' ? h(window.MBAssure.SearchCard, { core: core, onRestore: function (s, path) { setInclude([path]); setPick(s); } }) : null,
      tab === 'find' ? h(FindFile, { core: core, onRestore: function (s, path) { setInclude([path]); setPick(s); } }) : null,
      pick ? h(RestorePanel, { key: pick.id + include.join('\n'), s: pick, include: include, src: src[pick.source_id], dest: dests[pick.destination_id], agents: A.index(core.data['/agents']), conns: A.index(core.data['/databases']), onClose: function () { setPick(null); } }) : null,
      tab === 'browse' ? h(MB.BentoCard, { span: pick ? 6 : 12, flush: true, icon: 'catalogue', title: 'Snapshots', meta: snaps.length + ' in the catalogue',
        actions: h('input', { className: 'mb-input app-search', type: 'search', placeholder: 'Filter by source, disk, path, id', 'aria-label': 'Filter snapshots', value: q, onChange: function (e) { setQ(e.target.value); setShown(25); } }) },
        h(A.Table, { cols: ['Time (UTC)', 'Source', 'Destination', 'Files', 'Size', 'Status', ''], empty: 'No snapshots match.', rows: list.map(function (s) {
          var st = s.status === 'present' ? (s.move_to ? 'On fallback · moves to ' + A.destName(dests[s.move_to]) : s.expired_at ? 'Expired · pruned at next plug-in' : s.partial ? 'Partial' : 'Present') : s.status;
          return h('tr', { key: s.repo_id + s.id, 'aria-selected': pick && pick.id === s.id ? 'true' : undefined },
            h('td', { className: 'mb-mono' }, A.dateTime(s.time), h('div', { className: 'mb-t3' }, s.short_id)),
            h('td', null, (src[s.source_id] || {}).name || '—', guestOf(s) ? h('div', { className: 'mb-t3' }, (guestOf(s).kind === 'vm' ? 'VM ' : 'container ') + guestOf(s).name) : null), h('td', null, destLink(dests[s.destination_id])),
            h('td', { className: 'mb-mono' }, s.total_files), h('td', { className: 'mb-mono' }, A.bytes(s.total_bytes)),
            h('td', null, h(MB.Badge, { kind: 'job', state: s.status !== 'present' ? 'cancelled' : s.move_to ? 'waiting_for_disk' : s.expired_at ? 'missed' : s.partial ? 'partial' : 'succeeded', label: st })),
            h('td', { className: 'r' }, s.status === 'present' && isOp() ? h(MB.Button, { size: 'sm', variant: 'ghost', icon: 'refresh', onClick: function () { setInclude([]); setPick(s); } }, 'Restore…') : null));
        }) }),
        matching > list.length ? h('div', { className: 'app-more-rows' }, h('span', { className: 'mb-t3' }, list.length + ' of ' + matching + ' shown'),
          h(MB.Button, { size: 'sm', onClick: function () { setShown(shown + 25); } }, 'Show 25 more')) : null) : null);
  };

  /* Find a file or folder by name in every snapshot of a backup job (each
     of its copies that can be read now: plugged-in disks, online storage). */
  function FindFile(p) {
    var core = p.core, jobs = (core.data['/backup-jobs'] || []).filter(function (j) { return !j.producer || j.producer.kind === 'command'; });
    var f = A.useForm({ job: (jobs[0] || {}).id || '', q: '' }), v = f.v, act = A.useAction(), rs = R.useState(null), res = rs[0], setRes = rs[1];
    var snaps = core.data['/snapshots'] || [], dests = A.index(core.data['/destinations']);
    if (!jobs.length || !A.can('operator')) return null;
    function search(e) {
      if (e) e.preventDefault();
      var repos = (core.data['/repositories'] || []).filter(function (r) { return r.source_id === v.job; });
      setRes(null);
      act.run(Promise.all(repos.map(function (r) {
        return A.api('/repositories/' + r.id + '/find?q=' + encodeURIComponent(v.q.trim())).then(function (x) { return { repo: r, x: x }; }, function (err) { return { repo: r, err: err.message }; });
      })).then(function (all) { setRes(all); }));
    }
    var rows = [], notes = [];
    (res || []).forEach(function (o) {
      var where = A.destName(dests[o.repo.destination_id]);
      if (o.err) { notes.push(where + ': ' + o.err); return; }
      if (o.x.more) notes.push(where + ': ' + o.x.more + ' more matches not shown; search for a longer name.');
      o.x.matches.forEach(function (m) {
        var s = snaps.filter(function (x) { return x.repo_id === o.repo.id && x.id === m.snapshot_id; })[0];
        rows.push(h('tr', { key: o.repo.id + m.snapshot_id + m.path },
          h('td', { className: 'mb-mono', style: { wordBreak: 'break-all' } }, m.path, m.dir ? h('span', { className: 'mb-t3' }, ' (folder)') : null),
          h('td', { className: 'mb-mono' }, A.dateTime(m.time), h('div', { className: 'mb-t3' }, m.short_id)),
          h('td', null, where), h('td', { className: 'mb-mono' }, m.size === undefined ? '—' : A.bytes(m.size)),
          h('td', { className: 'r' }, s ? h(MB.Button, { size: 'sm', variant: 'ghost', icon: 'refresh', onClick: function () { p.onRestore(s, m.path); } }, 'Restore…') : null)));
      });
    });
    return h(MB.BentoCard, { span: 12, flush: !!res, icon: 'search', title: 'Search the snapshots themselves', meta: 'slower; every snapshot of one job, copies that can be read now' },
      h('form', { className: res ? 'app-find app-find-pad' : 'app-find', onSubmit: search },
        h(A.Field, { label: 'Backup job', bind: f.bind('job'), options: jobs.map(function (j) { return [j.id, j.name]; }) }),
        h(A.Field, { label: 'File or folder name', placeholder: 'e.g. invoice-2026 or *.pdf', bind: f.bind('q'),
          help: 'Part of a name is enough (upper or lower case does not matter); * and ? work as wildcards. The search reads every copy of the job that can be reached now: online storage and plugged-in disks.' }),
        h(MB.Button, { type: 'submit', variant: 'primary', icon: 'search', disabled: !v.job || !v.q.trim() || act.state.busy }, act.state.busy ? 'Searching…' : 'Search')),
      h(A.ActionResult, { action: act }),
      notes.length ? h('div', { className: 'app-find-pad' }, notes.map(function (n, i) { return h('p', { key: i, className: 'mb-hint' }, n); })) : null,
      res ? h(A.Table, { cols: ['Path', 'Snapshot (UTC)', 'Copy on', 'Size', ''], empty: 'Nothing with that name.', rows: rows }) : null);
  }

  /* mb-guest=<platform>:<id>, mb-guest-name=…, mb-guest-kind=vm|container */
  function guestOf(s) {
    var t = {};
    (s.tags || []).forEach(function (x) { var i = x.indexOf('='); if (i > 0) t[x.slice(0, i)] = x.slice(i + 1); });
    if (!t['mb-guest']) return null;
    var k = t['mb-guest'].split(':');
    return { platform: k[0], id: k.slice(1).join(':'), name: t['mb-guest-name'] || k[1], kind: t['mb-guest-kind'] || 'vm' };
  }
  /* mb-db=<connection>/<database, @globals, @server or @logs>, mb-db-engine=… */
  function dbOf(s) {
    var t = {};
    (s.tags || []).forEach(function (x) { var i = x.indexOf('='); if (i > 0) t[x.slice(0, i)] = x.slice(i + 1); });
    if (!t['mb-db']) return null;
    var i = t['mb-db'].indexOf('/');
    return { conn: t['mb-db'].slice(0, i), item: t['mb-db'].slice(i + 1), engine: t['mb-db-engine'] || '' };
  }
  /* A database backup: into its server (a new database by default), the
     roles onto the server, or the dump into a folder where its tools run. */
  function DbRestore(p) {
    var s = p.s, db = p.db, c = p.conn || {}, pg = db.engine === 'postgresql', sqlite = db.engine === 'sqlite', ms = db.engine === 'sqlserver' || db.engine === 'clickhouse' || db.engine === 'neo4j', act = A.useAction();
    var whole = db.item === '@server', roles = db.item === '@globals';
    // app.db → app.restored.db (SQLite files keep their extension).
    var fresh = sqlite ? db.item.replace(/(\.[^./]*)?$/, function (ext) { return '.restored' + ext; }) : db.item + '_restored';
    var f = A.useForm({ to: whole ? 'folder' : roles ? 'globals' : 'database', name: roles || whole ? '' : fresh, replace: false, tables: '', no_owner: false, path: '/srv/restore-' + s.short_id });
    var v = f.v, ask = R.useState(false), asking = ask[0], setAsking = ask[1];
    if (db.item === '@logs') return h(MB.Alert, { tone: 'info', title: 'A change log' }, 'It is replayed by a point-in-time restore: open the source and choose the moment.');
    function target() {
      return v.to === 'folder' ? { to: 'folder', path: v.path.trim() } : v.to === 'globals' ? { to: 'globals' }
        : { to: 'database', name: v.name.trim(), replace: !!v.replace, tables: A.lines(v.tables), no_owner: !!v.no_owner };
    }
    function start() {
      setAsking(false);
      act.run(A.api('/repositories/' + s.repo_id + '/snapshots/' + s.id + '/restore-database', { method: 'POST', body: { target: target(), confirm: v.replace ? v.name.trim() : '' } }).then(function (j) { location.hash = 'job/' + j.id; }));
    }
    var on = c.name ? c.name + ' (' + (c.agent_id ? 'through agent ' + ((p.agents[c.agent_id] || {}).name || '?') : 'from this hub') + ')' : 'its server';
    var opts = whole ? [['folder', db.engine === 'redis' ? 'dump.rdb in a folder (the server loads it at its next start)' : db.engine === 'etcd' ? 'snapshot.db in a folder (then etcdutl snapshot restore)' : db.engine === 'mongodb' ? 'The archive in a folder (mongorestore --archive --oplogReplay onto a spare server)' : 'The files (base.tar) in a folder']] : roles ? [['globals', 'Apply roles and tablespaces on ' + on], ['folder', 'The SQL in a folder']]
      : [['database', sqlite ? 'A database file on ' + on : 'A database on ' + on], ['folder', ms ? 'The .bak file in a folder' : db.engine === 'mongodb' ? 'The archive in a folder' : 'The dump file in a folder']];
    return h('div', { className: 'app-form' },
      h(A.Kv, { items: { Database: roles ? 'roles and tablespaces' : whole ? 'the whole server' : db.item, Engine: window.MBForms.ENGINES[db.engine] || db.engine } }),
      h(A.Field, { label: 'Restore', bind: f.bind('to'), options: opts }),
      v.to === 'database' ? h(F, null,
        h(A.Field, { label: sqlite ? 'Into file (relative to ' + (c.address || 'the connection’s folder') + ', or absolute)' : 'Into database', bind: f.bind('name'),
          hint: v.replace ? (pg || ms ? 'It is replaced: the backup is loaded into a new database first, then they swap names; the current one is kept under another name.' : sqlite ? 'The backup is loaded into a new file first, then copied into this one with SQLite’s backup API (safe while the application has it open).' : '')
            : sqlite ? 'A new file (it must not exist), unless replacing.' : 'A new database (it must not exist), unless replacing.' }),
        pg || sqlite || ms ? h(A.Check, { label: 'Replace it if it exists', hint: 'You type its name to confirm. Its current contents are kept as ' + (sqlite ? '<file>.before-<time>.' : '<name>_before_<time>.'), bind: f.check('replace') }) : null,
        pg || db.engine === 'mongodb' || db.engine === 'clickhouse' || db.engine === 'cassandra' ? h(A.Field, { label: pg || db.engine === 'clickhouse' || db.engine === 'cassandra' ? 'Only these tables (optional, one per line)' : 'Only these collections (optional, one per line)', multiline: true, rows: 2, bind: f.bind('tables'), hint: pg ? 'Into an existing database; with “Replace” they are dropped and restored.' : 'Into the new database.' }) : null,
        pg ? h(A.Check, { label: 'Leave out owners and grants', hint: 'For another server where the original roles do not exist: the restoring login owns everything.', bind: f.check('no_owner') }) : null) : null,
      v.to === 'folder' ? h(A.Field, { label: 'New folder on ' + (c.agent_id ? (p.agents[c.agent_id] || {}).name : 'this hub'), bind: f.bind('path'), hint: 'Must not exist or be empty; nothing is overwritten.' }) : null,
      v.to === 'globals' ? h('p', { className: 'mb-hint' }, 'Roles that exist keep their settings except what the backup changes (passwords, attributes); missing ones are created.') : null,
      h(A.ActionResult, { action: act }),
      h(MB.Button, { variant: 'primary', icon: 'refresh', disabled: act.state.busy || (v.to === 'database' && !v.name.trim()) || (v.to === 'folder' && !v.path.trim()), onClick: function () { if (v.replace || v.to === 'globals') setAsking(true); else start(); } }, 'Start restore'),
      asking ? h(MB.ConfirmDialog, { icon: 'refresh', title: v.replace ? 'Replace database ' + v.name.trim() + '?' : 'Apply roles on ' + on + '?',
        description: v.replace ? (sqlite ? 'The backup is loaded into a new file; on success the current content is copied aside, then replaced in place. The application sees the restored data at its next query.' : 'The backup is loaded into a new database; on success the current one is renamed and kept, and the restored one takes its name. Connections to it are closed.') : 'Missing roles are created; existing ones get the backup’s settings.',
        details: { From: A.dateTime(s.time), Server: on }, confirmText: v.replace ? v.name.trim() : 'apply roles', actionLabel: v.replace ? 'Replace' : 'Apply', onCancel: function () { setAsking(false); }, onConfirm: start }) : null);
  }
  function RestorePanel(p) {
    var agent = p.src && p.src.agent_id ? p.agents[p.src.agent_id] : null;
    var winAgent = !!agent && agent.host && agent.host.os === 'windows';
    var s = p.s, act = A.useAction(), ts = R.useState(winAgent ? 'C:\\MagpieBox-restore-' + s.short_id : '/srv/restore-' + s.short_id), target = ts[0], setTarget = ts[1];
    var guest = guestOf(s);
    var ws = R.useState(agent ? (guest ? 'guest' : 'agent') : 'hub'), where = ws[0], setWhere = ws[1];
    var gf = A.useForm({ new_id: '', storage: '', start: false }), confirm = R.useState(false), asking = confirm[0], setAsking = confirm[1];
    var proxmox = guest && guest.platform === 'proxmox', xcp = guest && guest.platform === 'xcpng', vbox = guest && guest.platform === 'virtualbox', hyperv = guest && guest.platform === 'hyperv', vmw = guest && guest.platform === 'vmware';
    var viaHost = !!(p.src && p.src.producer && p.src.producer.hypervisor_id);
    var on = xcp ? 'the XCP-ng pool (through ' + (agent || {}).name + ')' : vmw ? 'the VMware host or vCenter (through ' + (agent || {}).name + ')' : hyperv && viaHost ? 'the Hyper-V host (through ' + (agent || {}).name + ')' : (agent || {}).name;
    function startGuest() {
      setAsking(false);
      act.run(A.api('/repositories/' + s.repo_id + '/snapshots/' + s.id + '/restore-guest', { method: 'POST', body: { new_id: gf.v.new_id.trim(), storage: gf.v.storage.trim(), start: !!gf.v.start } }).then(function (j) { location.hash = 'job/' + j.id; }));
    }
    var offline = p.dest && p.dest.class !== 'online' && p.dest.state !== 'mounted';
    var db = dbOf(s);
    var top = R.useRef(null);
    R.useEffect(function () { if (top.current && top.current.scrollIntoView) top.current.scrollIntoView({ block: 'start', behavior: 'smooth' }); }, []);
    var sel = R.useState(p.include || []), paths = sel[0], setPaths = sel[1], ws2 = R.useState(paths.length ? 'some' : 'all'), what = ws2[0], setWhat = ws2[1];
    var an = R.useState(false), anyway = an[0], setAnyway = an[1];
    function toggle(x) { setPaths(paths.indexOf(x) >= 0 ? paths.filter(function (y) { return y !== x; }) : paths.filter(function (y) { return y.indexOf(x + '/') !== 0; }).concat([x])); }
    function listSnap(path) { return A.api('/repositories/' + s.repo_id + '/snapshots/' + s.id + '/files?path=' + encodeURIComponent(path || '/')); }
    if (db) return h('div', { ref: top, className: 'mb-span-6' }, h(MB.BentoCard, { span: 12, icon: 'refresh', title: 'Restore database backup', meta: s.short_id, actions: h(MB.Button, { size: 'sm', variant: 'ghost', icon: 'x', 'aria-label': 'Close', onClick: p.onClose }) },
      h(A.Kv, { items: { Source: (p.src || {}).name, Taken: A.dateTime(s.time), From: A.destName(p.dest), Size: A.bytes(s.total_bytes) } }),
      offline ? h(MB.Alert, { tone: 'info', title: A.destName(p.dest) + ' is on the shelf' }, 'The restore waits until you plug it in.') : null,
      h(DbRestore, { s: s, db: db, conn: (p.conns || {})[db.conn], agents: p.agents })));
    return h('div', { ref: top, className: 'mb-span-6' }, h(MB.BentoCard, { span: 12, icon: 'refresh', title: 'Restore snapshot', meta: s.short_id, actions: h(MB.Button, { size: 'sm', variant: 'ghost', icon: 'x', 'aria-label': 'Close', onClick: p.onClose }) },
      h(A.Kv, { items: { Source: (p.src || {}).name, Taken: A.dateTime(s.time), Paths: (s.paths || []).join('\n'), From: A.destName(p.dest), Size: A.bytes(s.total_bytes) + ' · ' + s.total_files + ' files' } }),
      offline ? h(MB.Alert, { tone: 'info', title: A.destName(p.dest) + ' is on the shelf' }, 'The restore waits until you plug it in.') : null,
      h('div', { className: 'app-form' },
        agent ? h('div', { className: 'mb-field' }, h('label', { htmlFor: 'rs-w' }, 'Restore onto'),
          h('select', { id: 'rs-w', className: 'mb-input', value: where, onChange: function (e) { setWhere(e.target.value); } },
            guest ? h('option', { value: 'guest' }, 'a new ' + (guest.kind === 'vm' ? 'VM' : 'container') + ' in ' + on) : null,
            h('option', { value: 'agent' }, (guest ? 'files in a folder on ' : '') + agent.name + (guest ? '' : ' (where it came from)')), h('option', { value: 'hub' }, (guest ? 'files in a folder on ' : '') + 'this hub'))) : null,
        where === 'guest' && guest ? h(F, null,
          h(A.Kv, { items: { Guest: guest.name + ' (' + guest.id + ')' } }),
          h(A.Field, { label: proxmox ? 'New VMID (must be free)' : 'New name (must not exist)', placeholder: proxmox ? 'e.g. 9100' : (xcp || hyperv || vmw ? guest.name : guest.id) + '-restored', hint: xcp ? 'Letters, digits, - and _.' : vmw ? 'The new VM’s name and its folder on the datastore.' : hyperv ? 'The new VM’s name; its files go to the host’s default Hyper-V folders.' : undefined, bind: gf.bind('new_id') }),
          proxmox || xcp || vbox || vmw || guest.platform === 'incus' || guest.platform === 'lxd' ? h(A.Field, { label: xcp ? 'Storage repository (optional)' : vbox ? 'Owner (optional)' : vmw ? 'Datastore (optional)' : 'Storage (optional)', placeholder: proxmox ? 'e.g. local-lvm' : xcp ? 'name or UUID' : vbox ? 'user name' : vmw ? 'e.g. datastore1' : 'storage pool', hint: xcp ? 'Empty: the pool’s default storage.' : vmw ? 'Empty: the datastore it was on. Disks are written at full size; the job checks there is room first.' : vbox ? 'The user whose VirtualBox gets the copy. Empty: the original owner.' : 'Empty: as in the backup.', bind: gf.bind('storage') }) : null,
          h(A.Check, { label: 'Start it when it is restored', hint: hyperv ? 'It gets new IDs, and static MAC addresses become dynamic (the job log says if one could not).' : vmw ? 'It gets new UUIDs and MAC addresses; a static MAC is kept and the job log says so.' : 'It gets new network (MAC) addresses, so it does not clash with the original.', bind: gf.check('start') }),
          h(A.ActionResult, { action: act }),
          h(MB.Button, { variant: 'primary', icon: 'refresh', disabled: !gf.v.new_id.trim() || act.state.busy, onClick: function () { setAsking(true); } }, 'Restore as new guest'),
          asking ? h(MB.ConfirmDialog, { icon: 'refresh', title: 'Restore ' + guest.name + ' as ' + gf.v.new_id.trim() + '?', description: 'A new guest is created in ' + on + '. The original and every other guest are left untouched; an id or name in use is refused.',
            details: { From: guest.name + ' · ' + A.dateTime(s.time), New: gf.v.new_id.trim(), Start: gf.v.start ? 'yes' : 'no' }, confirmText: gf.v.new_id.trim(), actionLabel: 'Restore', onCancel: function () { setAsking(false); }, onConfirm: startGuest }) : null)
        : h(F, null,
        h(A.Field, { label: 'What', bind: { value: what, onChange: function (e) { setWhat(e.target.value); } }, options: [['all', 'Everything in the snapshot'], ['some', 'Chosen files and folders']] }),
        what === 'some' ? (offline ? h('p', { className: 'mb-hint' }, 'Plug in ' + A.destName(p.dest) + ' to look inside the snapshot.')
          : h(F, null, h(window.MBSources.FileTree, { list: listSnap, start: '/', verb: 'Restore', selected: paths, onToggle: toggle }),
            paths.length ? h('div', { className: 'app-chips' }, paths.map(function (x) { return h('span', { key: x, className: 'app-chip' }, x, h('button', { type: 'button', 'aria-label': 'Remove ' + x, onClick: function () { toggle(x); } }, '×')); })) : h('p', { className: 'mb-hint' }, 'Tick what to restore; a ticked folder brings everything below it.'))) : null,
        h('div', { className: 'mb-field' }, h('label', { htmlFor: 'rs-t' }, 'Restore into a new folder on ' + (where === 'agent' && agent ? agent.name : 'the hub')), h('input', { id: 'rs-t', className: 'mb-input', value: target, onChange: function (e) { setTarget(e.target.value); } }), h('span', { className: 'mb-hint' }, 'The folder must not exist yet; nothing is overwritten. Files keep their full path below it.' + (where === 'agent' && agent ? '' : ' On this hub: below /srv, /mnt or /media (the hub’s service may write only there).'))),
        where === 'agent' && agent ? null : h(A.Check, { label: 'Restore even if it looks larger than the free space', hint: 'Only for sparse files such as disk images, which take less room than their size. The restore stops before the folder’s file system fills up.', bind: { checked: anyway, onChange: function (e) { setAnyway(e.target.checked); } } }),
        h(A.ActionResult, { action: act }),
        h(MB.Button, { variant: 'primary', icon: 'refresh', disabled: !target || act.state.busy || (what === 'some' && !paths.length), onClick: function () {
          act.run(A.api('/repositories/' + s.repo_id + '/snapshots/' + s.id + '/restore', { method: 'POST', body: { target: target, agent_id: where === 'agent' && agent ? agent.id : null, include: what === 'some' ? paths : [], restore_anyway: !(where === 'agent' && agent) && anyway } }).then(function (j) { location.hash = 'job/' + j.id; }));
        } }, what === 'some' ? 'Restore ' + paths.length + ' item' + (paths.length === 1 ? '' : 's') : 'Start restore')))));
  }

  /* ------------------------------------------------------------ Sites */
  /* ------------------------------------------------------------ Activity logs */
  window.MBPages.logs = function Logs(p) {
    var load = A.useLoad(['/events?limit=500', '/audit']), sev = 'all';
    var tab = p.route.id === 'audit' ? 'audit' : 'events';
    if (!load.data) return loading(load, 'Activity');
    var raw = load.data['/events?limit=500'] || [], day = 864e5, now = Date.now();
    var recent = raw.filter(function (e) { return now - new Date(e.created_at) < day; });
    var perDay = []; for (var i = 13; i >= 0; i--) perDay.push(0);
    raw.forEach(function (e) { var d = Math.floor((now - new Date(e.created_at)) / day); if (d >= 0 && d < 14) perDay[13 - d]++; });
    var evs = raw.slice().reverse().filter(function (e) { return sev === 'all' || (sev === 'warning' ? e.severity !== 'info' : e.severity === 'critical'); }).map(function (e) {
      return { id: String(e.seq), t: A.utc(e.created_at).replace('Z', ''), iso: e.created_at, severity: A.eventSeverity(e), msg: e.title, meta: A.date(e.created_at) + ' · ' + e.type + ' · ' + e.body };
    });
    var audit = load.data['/audit'] || [];
    var warn = recent.filter(function (e) { return e.severity === 'warning'; }).length, crit = recent.filter(function (e) { return e.severity === 'critical'; }).length;
    var auditDay = audit.filter(function (a) { return now - new Date(a.at) < day; }).length;
    return h(MB.BentoGrid, null,
      h(A.Tiles, null,
        h(A.Tile, { href: '#logs/events', bars: perDay, ringLabel: 'Events per day, last 14 days', value: String(recent.length), label: 'Events · 24 h', sub: raw.length + ' kept here' }),
        h(A.Tile, { href: '#logs/events', icon: warn ? 'alert-triangle' : 'check', tone: warn ? 'warning' : 'good', value: String(warn), label: 'Warnings · 24 h', sub: 'something needs a look' }),
        h(A.Tile, { href: '#logs/events', icon: crit ? 'alert-octagon' : 'check', tone: crit ? 'danger' : 'good', value: String(crit), label: 'Critical · 24 h', sub: 'data may be at risk' }),
        h(A.Tile, { href: '#logs/audit', icon: 'user', value: String(auditDay), label: 'Changes · 24 h', sub: 'in the audit log' })),
      h(A.Tabs, { base: 'logs', active: tab, label: 'Activity sections', tabs: [
        { id: 'events', label: 'Events', icon: 'logs', count: crit ? String(crit) : null, tone: 'danger', countLabel: 'critical in 24 h' },
        { id: 'audit', label: 'Audit log', icon: 'user' }] }),
      tab === 'events'
        ? h(MB.BentoCard, { span: 12, flush: true, icon: 'logs', title: 'Events', meta: evs.length + ' · UTC · live' },
          evs.length ? h(MB.EventStream, { events: evs }) : h('div', { className: 'mb-card-state' }, h('b', null, 'No events in this view')))
        : h(MB.BentoCard, { span: 12, flush: true, icon: 'user', title: 'Audit log', meta: audit.length + ' latest · who, what, from where' },
        h(A.Table, { cols: ['Time (UTC)', 'Who', 'Action', 'Target', 'From'], rows: audit.map(function (a) {
          return h('tr', { key: a.id }, h('td', { className: 'mb-mono' }, A.dateTime(a.at)), h('td', null, a.actor, h('div', { className: 'mb-t3' }, a.actor_kind)), h('td', { className: 'mb-mono' }, a.action), h('td', null, a.target || '—'), h('td', { className: 'mb-mono' }, a.source || '—'));
        }) })));
  };


  /* ------------------------------------------------------------ Settings */
  /* The Recovery Kit: every backup job's restic password and where its
     repositories are, on a sheet to print and keep offline. It is fetched
     after the password and a two-factor code, shown once and kept only in
     this page's memory until it is closed. */
  function RecoveryKit() {
    var f = A.useForm({ password: '', code: '' }), act = A.useAction(), ks = R.useState(null), kit = ks[0], setKit = ks[1];
    var me = A.me() || {}, tfa = !!(me.user && me.user.totp_enabled);
    function make(e) {
      if (e) e.preventDefault();
      act.run(A.api('/recovery-kit', { method: 'POST', body: { password: f.v.password, code: f.v.code.trim() } }).then(function (k) { f.replace({ password: '', code: '' }); setKit(k); }));
    }
    return h(F, null,
      h('p', { className: 'mb-t2' }, 'If this hub is lost, the backups can still be restored with plain restic on any computer: you need each backup job’s password and where its copies are. The Recovery Kit lists both on one sheet. Print it (or save it as a PDF on a USB stick) and keep it offline, somewhere safe: anyone holding it can read every backup.'),
      !tfa ? h(MB.Alert, { tone: 'info', title: 'Turn on two-factor sign-in first' }, 'The kit is given out only after your password and a code from your authenticator app. Turn it on under My account.')
        : h('form', { className: 'app-find', onSubmit: make },
          h(A.Field, { label: 'Your password', type: 'password', autoComplete: 'current-password', bind: f.bind('password') }),
          h(A.Field, { label: 'Two-factor code', inputMode: 'numeric', placeholder: '123456', bind: f.bind('code') }),
          h(MB.Button, { type: 'submit', variant: 'primary', icon: 'file', disabled: !f.v.password || f.v.code.trim().length !== 6 || act.state.busy }, act.state.busy ? 'Making…' : 'Make the Recovery Kit')),
      h(A.ActionResult, { action: act }),
      h('p', { className: 'mb-t3' }, 'Each kit is recorded in the activity log and sent as a vault.recovery_kit_exported event. Make a new one after adding backup jobs.'),
      kit ? h(KitSheet, { kit: kit, onClose: function () { setKit(null); } }) : null);
  }
  function KitSheet(p) {
    var k = p.kit;
    R.useEffect(function () {
      document.body.classList.add('app-kit-open');
      return function () { document.body.classList.remove('app-kit-open'); };
    }, []);
    // Outside the app's layout, so printing shows only the sheet.
    return window.ReactDOM.createPortal(h('div', { className: 'app-kit', role: 'dialog', 'aria-modal': 'true', 'aria-label': 'Recovery Kit' },
      h('div', { className: 'app-kit-bar' },
        h(MB.Button, { variant: 'primary', icon: 'file', onClick: function () { window.print(); } }, 'Print or save as PDF'),
        h(MB.Button, { icon: 'x', onClick: p.onClose }, 'Close (forgets it)')),
      h('article', { className: 'app-kit-page' },
        h('h1', null, 'MagpieBox Recovery Kit'),
        h('p', null, h('b', null, k.site_name), ' · site ', h('code', null, k.site_id), ' · MagpieBox ', k.version),
        h('p', null, 'Made ', A.dateTime(k.generated_at), ' UTC by ', k.generated_by, '.'),
        h('div', { className: 'app-kit-warn' }, 'Anyone holding this sheet can read every backup listed on it. Keep it offline and locked away; destroy old copies when you make a new one.'),
        h('h2', null, 'Restore without the hub'),
        h('ol', null,
          h('li', null, 'Install restic 0.18 or newer (restic.net) on any computer.'),
          h('li', null, 'USB disk: plug it in and mount it (e.g. at /mnt/disk). Network storage: mount the share, or use its address with restic and its own login (for S3: AWS_ACCESS_KEY_ID and AWS_SECRET_ACCESS_KEY).'),
          h('li', null, 'Give restic the job’s password: ', h('code', null, 'read -rs RESTIC_PASSWORD; export RESTIC_PASSWORD'), ' and type it.'),
          h('li', null, 'List the backups: ', h('code', null, 'restic -r <storage>/<repository> snapshots')),
          h('li', null, 'Restore the newest into a new folder: ', h('code', null, 'restic -r <storage>/<repository> restore latest --target /restore'), ' (or a snapshot id instead of latest; add ', h('code', null, '--include /path'), ' for part of it).')),
        h('p', null, 'Database and VM backups are files in these repositories too: a database dump is restored with its engine’s own tool (pg_restore, mysql, mongorestore, …), a VM disk with its hypervisor’s import.'),
        k.hub_backup ? h(F, null,
          h('h2', null, 'Rebuild this hub'),
          h('p', null, 'The hub keeps a copy of its own catalog, settings and vault on every destination, at linked hubs and in its own folder. With the code below and any one copy, a new machine becomes this hub again, with all its disks, jobs, schedules, users and links.'),
          h('p', null, 'Recovery code: ', h('code', { className: 'app-kit-pw' }, k.hub_backup.code)),
          h('ol', null,
            h('li', null, 'Install MagpieBox on the new machine (the install script or the installer ISO); do not set it up in the browser.'),
            h('li', null, 'Keep the old hub switched off.'),
            h('li', null, 'Plug in one of the disks (or have the storage’s address and login at hand) and run, as root: ', h('code', null, 'systemctl stop mb-hub; mb-hub restore --from /dev/sdX1'), ' (a disk’s partition, a storage location, or a .mbhub file from a linked hub) and type the recovery code.'),
            h('li', null, 'Start it: ', h('code', null, 'systemctl start mb-hub'), ', and sign in as before.')),
          h('table', null,
            h('thead', null, h('tr', null, h('th', null, 'Copies of the hub are on'))),
            h('tbody', null, (k.hub_backup.places.length ? k.hub_backup.places : ['(none yet: they are made with the next backup to each place)']).map(function (x, i) { return h('tr', { key: i }, h('td', null, h('code', null, x))); })))) : null,
        h('h2', null, 'Backup jobs'),
        !k.jobs.length ? h('p', null, 'No backup job has a copy yet.') : null,
        k.jobs.map(function (j) {
          return h('section', { key: j.id, className: 'app-kit-job' },
            h('h3', null, j.name),
            h('p', null, 'Password: ', h('code', { className: 'app-kit-pw' }, j.password)),
            h('table', null,
              h('thead', null, h('tr', null, h('th', null, 'Copy on'), h('th', null, 'Storage'), h('th', null, 'Repository below it'), h('th', null, 'Last backup (UTC)'))),
              h('tbody', null, j.repositories.map(function (r, i) {
                return h('tr', { key: i }, h('td', null, r.destination, h('div', { className: 'mb-t3' }, r.kind)), h('td', null, h('code', null, r.location)), h('td', null, h('code', null, r.path)), h('td', null, r.last_backup_at ? A.dateTime(r.last_backup_at) : '—'));
              }))));
        }))), document.body);
  }

  /* The hub's own backup (ADR-011): where copies of the catalog and vault
     are, the local files, and linked hubs' copies kept here. */
  /* Every program a feature runs (packaging/hub-tools.txt): installed
     with the hub and on every upgrade; this shows one that went missing. */
  function HubTools() {
    var load = A.useLoad(['/system/tools']), all = R.useState(false), showAll = all[0], setAll = all[1];
    var t = load.data && load.data['/system/tools'];
    if (!t) return h('p', { className: 'mb-t3' }, load.error ? String(load.error.message || load.error) : 'Loading…');
    var rows = t.tools.filter(function (x) { return showAll || !x.path; });
    return h(F, null,
      t.missing ? h(MB.Alert, { tone: 'warning', title: t.missing + (t.missing === 1 ? ' program is' : ' programs are') + ' missing' },
          'Features that use ' + (t.missing === 1 ? 'it' : 'them') + ' fail until ' + (t.missing === 1 ? 'it is' : 'they are') + ' back. Install them again on the hub, as root:',
          h('div', { className: 'app-secret mb-mono' }, t.repair))
        : t.checked === false ? h('p', { className: 'mb-t2' }, 'Missing programs are not reported on this hub ([tools] check = false in hub.toml, for a development hub): ' + t.tools.filter(function (x) { return x.path; }).length + ' of ' + t.tools.length + ' are installed.')
        : h('p', { className: 'mb-t2' }, h(MB.Badge, { kind: 'job', state: A.jobState('succeeded'), label: 'complete' }), ' All ' + t.tools.length + ' programs MagpieBox uses on this hub are installed: database clients, cloud and network-share tools, disk tools, SNMP. Every upgrade installs what a new feature needs.'),
      h('p', { className: 'mb-t3' }, t.on_source_machines + ' more run on the machines being backed up, through the agent there (hypervisor tools, and databases whose server writes its backup on its own disk: SQL Server, Oracle, ClickHouse, Elasticsearch, Neo4j, Cassandra).'),
      rows.length ? h(A.Table, { cols: ['Program', 'Used for', 'Installed from', 'Where'], rows: rows.map(function (x) {
        return h('tr', { key: x.program }, h('td', { className: 'mb-mono' }, x.program), h('td', null, x.used_for), h('td', { className: 'mb-t3' }, x.source),
          h('td', null, x.path ? h('span', { className: 'mb-mono mb-t3' }, x.path) : h(MB.Badge, { kind: 'job', state: A.jobState('failed'), label: 'missing' })));
      }) }) : null,
      h('div', { className: 'app-actions' }, h(MB.Button, { size: 'sm', variant: 'ghost', onClick: function () { setAll(!showAll); } }, showAll ? 'Show only missing ones' : 'Show all ' + t.tools.length)));
  }

  function HubBackup() {
    var load = A.useLoad(['/hub-backup']), act = A.useAction();
    var st = load.data && load.data['/hub-backup'];
    if (!st) return h('p', { className: 'mb-t3' }, load.error ? String(load.error.message || load.error) : 'Loading…');
    var kinds = { destination: 'Destination', peer: 'Linked hub', local: 'This hub' };
    function dl(which, f) { return h('a', { href: '/api/v1/hub-backup/' + which + '/' + encodeURIComponent(f), download: f }, 'Download'); }
    return h(F, null,
      h('p', { className: 'mb-t2' }, 'A copy of this hub’s catalog, settings and vault goes to every destination with each backup, to linked hubs of your organisation every day, and to the hub’s own folder. With the recovery code from the Recovery Kit and any one copy, a new machine becomes this hub again (', h('code', null, 'mb-hub restore'), ').'),
      !st.kit_has_code ? h(MB.Alert, { tone: 'warning', title: 'Make the Recovery Kit again' }, 'Kits made before this version do not hold the recovery code that opens the hub’s own backup.') : null,
      h(A.Table, { cols: ['Copy at', 'Kind', 'Last copy', 'Result'], empty: 'No copy yet: one is made with the next backup to each destination, and every day here and at linked hubs.', rows: st.places.map(function (x) {
        return h('tr', { key: x.kind + x.id }, h('td', null, x.name), h('td', null, kinds[x.kind] || x.kind), h('td', null, A.dateTime(x.at), x.bytes != null ? h('div', { className: 'mb-t3' }, A.bytes(x.bytes)) : null), h('td', null, x.ok ? h(MB.Badge, { kind: 'job', state: A.jobState('succeeded'), label: 'saved' }) : h(F, null, h(MB.Badge, { kind: 'job', state: A.jobState('failed'), label: 'failed' }), h('div', { className: 'mb-t3' }, x.detail))));
      }) }),
      st.local_files.length ? h(F, null, h('h3', { className: 'mb-t2' }, 'Files on this hub'), h(A.Table, { cols: ['File', 'Size', ''], rows: st.local_files.map(function (x) { return h('tr', { key: x.file }, h('td', { className: 'mb-mono' }, x.file), h('td', null, A.bytes(x.bytes)), h('td', null, dl('local', x.file))); }) })) : null,
      st.received.length ? h(F, null, h('h3', { className: 'mb-t2' }, 'Kept for linked hubs'), h('p', { className: 'mb-t3' }, 'Their own backups, encrypted with their recovery codes. If one of those hubs is lost, download its newest file here and restore it there.'),
        h(A.Table, { cols: ['Hub', 'Made', 'Size', ''], rows: st.received.map(function (x) { return h('tr', { key: x.file }, h('td', null, x.site_name, h('div', { className: 'mb-t3' }, x.link || x.site_id)), h('td', null, A.dateTime(x.created_at)), h('td', null, A.bytes(x.bytes)), h('td', null, dl('received', x.file))); }) })) : null,
      h(A.ActionResult, { action: act }),
      h(MB.Button, { icon: 'refresh', disabled: act.state.busy, onClick: function () { act.run(A.api('/hub-backup/run', { method: 'POST' }).then(function () { load.reload(); })); } }, act.state.busy ? 'Saving…' : 'Back up the hub now'));
  }

  /* Settings: a menu down the left side (#settings/<section>). */
  /* Settings › Updates (ADR-013 B): what the daily check found. */
  function Updates(p) {
    var core = p.core, act = A.useAction(), up = core.data && core.data['/updates'];
    if (!up) return h('p', { className: 'mb-t3' }, 'Loading…');
    var last = up.last, o = last && last.offer;
    var send = function (path, method, body) { return A.api(path, { method: method, body: body || {} }).then(core.reload); };
    var safeUrl = o && /^https:\/\/github\.com\//.test(o.url) ? o.url : null;
    return h(F, null,
      h(A.ActionResult, { action: act }),
      h(A.Kv, { items: {
        'This hub': up.current,
        'Checking': up.enabled ? 'once a day, for signed releases (nothing about this site is sent)' : 'off',
        'Last check': last ? A.dateTime(last.checked_at) + (last.error ? ' · did not work: ' + last.error : '') : (up.enabled ? 'not yet (a few minutes after the hub starts)' : '—'),
        'Newest release': o ? o.version + (o.security ? ' · security fix: ' + o.security : '') : (last && !last.error ? 'this hub is up to date' : '—'),
        'Withdrawn': last && last.ours_withdrawn ? 'the version this hub runs was withdrawn: ' + last.ours_withdrawn : null } }),
      o ? h(F, null,
        h('div', { className: 'mb-eyebrow', style: { marginTop: 12 } }, 'What’s new in ' + o.version),
        h('pre', { className: 'mb-t2', style: { whiteSpace: 'pre-wrap', maxHeight: 320, overflow: 'auto' } }, o.notes || '(no notes)'),
        safeUrl ? h('p', null, h('a', { href: safeUrl, target: '_blank', rel: 'noopener noreferrer' }, 'Release page')) : null,
        h('p', { className: 'mb-t3' }, 'Upgrade on the hub, as root. It checks the release signature, waits for running backups, and goes back by itself if the new version does not start:'),
        h('div', { className: 'app-secret mb-mono' }, up.command)) : null,
      h('div', { className: 'app-actions' },
        up.enabled && A.can('operator') ? h(MB.Button, { size: 'sm', icon: 'refresh', disabled: act.state.busy, onClick: function () { act.run(send('/updates/check', 'POST'), 'Checked'); } }, act.state.busy ? 'Checking…' : 'Check now') : null,
        A.can('admin') ? h(MB.Button, { size: 'sm', variant: 'ghost', onClick: function () { act.run(send('/updates', 'PUT', { enabled: !up.enabled }), up.enabled ? 'Update checks turned off' : 'Update checks turned on'); } }, up.enabled ? 'Turn checks off' : 'Turn checks on') : null));
  }

  window.MBPages.settings = function Settings(p) {
    var core = p.core, admin = role() === 'admin', Forms = window.MBForms;
    var st = core.data && core.data['/status'], eng = core.data && core.data['/backup/status'];
    var k = R.useState(0), bump = k[1], dlg = A.useDialog();
    var me = A.me() || {}, tfa = !!(me.user && me.user.totp_enabled);
    var sections = [
      { id: 'account', label: 'My account', icon: 'user', count: tfa ? null : '!', tone: 'warning', countLabel: 'two-factor sign-in is off' },
      { id: 'tokens', label: 'API tokens', icon: 'key' },
      admin ? { id: 'users', label: 'Users', icon: 'user' } : null,
      { id: 'vault', label: 'Vault', icon: 'shield', count: st && st.vault !== 'unlocked' ? '!' : null, tone: 'danger', countLabel: 'locked' },
      admin ? { id: 'recovery', label: 'Recovery', icon: 'archive' } : null,
      { id: 'updates', label: 'Updates', icon: 'refresh', count: core.data && core.data['/updates'] && core.data['/updates'].last && core.data['/updates'].last.offer ? '1' : null, tone: 'info', countLabel: 'a newer release' },
      { id: 'about', label: 'About this hub', icon: 'info' }].filter(Boolean);
    var ids = sections.map(function (x) { return x.id; }), tab = ids.indexOf(p.route.id) >= 0 ? p.route.id : 'account';
    var body = tab === 'tokens' ? [h(MB.BentoCard, { key: 't', span: 12, flush: true, icon: 'key', title: 'My API tokens', meta: 'for scripts, monitoring and mbctl' }, h(Forms.Tokens))]
      : tab === 'users' ? [h(MB.BentoCard, { key: 'u', span: 12, flush: true, icon: 'user', title: 'Users', meta: 'who can sign in' }, h(Forms.Users))]
      : tab === 'vault' ? [h(MB.BentoCard, { key: 'v', span: 12, icon: 'key', title: 'Vault', meta: 'keeps every backup password encrypted' }, h(Forms.Vault, { status: st, reload: core.reload }))]
      : tab === 'recovery' ? [h(MB.BentoCard, { key: 'r', span: 12, icon: 'archive', title: 'Recovery Kit', meta: 'restore without this hub' }, h(RecoveryKit)),
          h(MB.BentoCard, { key: 'b', span: 12, icon: 'server', title: 'Hub backup', meta: 'this hub’s own catalog and vault' }, h(HubBackup))]
      : tab === 'updates' ? [h(MB.BentoCard, { key: 'up', span: 12, icon: 'refresh', title: 'Updates', meta: 'new MagpieBox releases' }, h(Updates, { core: core }))]
      : tab === 'about' ? [h(MB.BentoCard, { key: 'a', span: 12, icon: 'server', title: 'About this hub',
          actions: admin && st ? h(MB.Button, { size: 'sm', icon: 'settings', onClick: function () { dlg.show('rename'); } }, 'Rename site…') : null },
          dlg.open === 'rename' && window.MBSiteNameDialog ? h(window.MBSiteNameDialog, { name: st.site_name, onClose: dlg.close, onDone: function () { dlg.close(); core.reload(); } }) : null,
          st ? h(A.Kv, { items: { MagpieBox: st.version, restic: eng && eng.restic_version, Site: st.site_name, 'Site id': st.site_id, Uptime: A.span(st.uptime_seconds * 1000), 'Last event': '#' + st.last_event_seq } }) : null,
          st && st.memory ? h('p', { className: 'mb-hint' }, 'Memory: the hub and the programs it runs use ' + A.bytes(st.memory.program_bytes) + (st.memory.limit_bytes ? ' of a ' + A.bytes(st.memory.limit_bytes) + ' limit' : ' (no limit)') + '; ' + A.bytes(st.memory.cache_bytes) + ' of file cache, given back first. To change the limit: systemctl edit mb-hub, add [Service] and MemoryHigh=4G (or another size), then systemctl restart mb-hub.') : null,
          h('p', { className: 'mb-t3', style: { marginTop: 12 } }, 'Metrics for Prometheus at ', h('code', null, '/metrics'), '; health at ', h('code', null, '/healthz'), '. USB allow-rules: ', h('a', { href: '#disks/devices' }, 'Disks › Devices & allow-rules'), '.')),
          h(MB.BentoCard, { key: 'tools', span: 12, icon: 'settings', title: 'Tools on this hub', meta: 'installed with MagpieBox' }, h(HubTools))]
      : [h(MB.BentoCard, { key: 'm', span: 12, icon: 'user', title: 'My account' }, h(Forms.Account, { reload: function () { bump(function (n) { return n + 1; }); core.reload(); } }))];
    return h(MB.BentoGrid, null,
      h('div', { className: 'mb-span-12 app-settings' },
        h(A.Tabs, { base: 'settings', active: tab, tabs: sections, vertical: true, label: 'Settings sections' }),
        h('div', { className: 'app-settings-body' }, h(MB.BentoGrid, null, body))));
  };

})();
