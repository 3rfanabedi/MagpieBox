/* Sources and backup jobs (owner's redesign, 2026-10-31).
   Sources: everything backups read from (this hub's files, agents'
   machines and their VMs, storage connections, hypervisors, database
   servers), each with a test that says what it can reach and a folder
   browser. Backup jobs: one source, some of what it holds, and where,
   when and how long to keep it, made step by step. Every action is in
   /api/v1 (/sources, /backup-jobs/setup, …). */
(function () {
  'use strict';
  var R = window.React, h = R.createElement, F = R.Fragment, MB = window.MB, A = window.MBApp;
  var api = A.api;
  function post(path, body) { return api(path, { method: 'POST', body: body || {} }); }
  function put(path, body) { return api(path, { method: 'PUT', body: body }); }
  function num(v, dflt) { var n = parseInt(v, 10); return isNaN(n) ? dflt : n; }
  /* Speed limits: typed in Mbit/s, stored in KiB/s (restic's unit).
     "" or 0: no limit; -1: not a number. */
  function kibOf(x) {
    var t = String(x == null ? '' : x).trim().replace(',', '.');
    if (!t) return 0;
    var n = Number(t);
    return isNaN(n) || n < 0 ? -1 : Math.round(n * 1000000 / 8 / 1024);
  }
  function mbitOf(k) { return k ? String(Math.round(k * 1024 * 8 / 10000) / 100) : ''; }
  function limitOk(x) { var k = kibOf(x); return k === 0 || (k >= 16 && k <= 10000000); }
  function LIMIT_WORD(v) {
    if (!v.lim) return '';
    var up = kibOf(v.up) > 0 ? '↑ ' + v.up.trim() : '', down = kibOf(v.down) > 0 ? '↓ ' + v.down.trim() : '';
    return up || down ? ' · ' + [up, down].filter(Boolean).join(' ') + ' Mbit/s' : '';
  }
  function M() { return window.MBForms; }

  var GROUPS = [
    ['Files', ['files'], 'folder'],
    ['Storage connections', ['storage'], 'cloud'],
    ['Virtual machines and containers', ['host', 'hypervisor'], 'server'],
    ['Database servers', ['database'], 'archive']
  ];
  var KIND_WORD = { files: 'Files', storage: 'Storage', host: 'VMs and containers', hypervisor: 'Hypervisor', database: 'Database server' };
  function keyOf(s) { return s.kind + '/' + s.id; }
  function stateBadge(s) {
    if (s.state === 'offline') return h(MB.Badge, { kind: 'site', state: 'stale', label: 'Offline' });
    if (s.state === 'warning') return h(MB.Badge, { kind: 'site', state: 'stale', label: 'Unreachable' });
    return h(MB.Badge, { kind: 'site', state: 'connected', label: 'Ready' });
  }
  function browsable(s) { return s.kind === 'files' || s.kind === 'storage'; }
  /* Where a source's connection is kept: what Edit and Remove act on. */
  var CONN = { database: '/databases/', hypervisor: '/hypervisors/' };
  var FORGETS = {
    database: 'MagpieBox forgets the server and deletes the stored password. Nothing changes on the server; backups already made stay restorable.',
    hypervisor: 'MagpieBox forgets the host and deletes its stored password or key. Nothing changes on the host; backups already made stay restorable.'
  };

  /* Edit and Remove of a source's connection. Machines (agents) are
     managed on their own page; this hub's folders need nothing. */
  function SourceActions(p) {
    var s = p.s;
    if (s.kind === 'files' && s.id === 'hub') return null;
    if (s.kind === 'files' || s.kind === 'host') return h(MB.Button, { size: 'sm', variant: 'ghost', icon: 'settings', href: '#agent/' + encodeURIComponent(s.id) }, 'Manage');
    if (s.kind === 'storage') return h(F, null,
      h(MB.Button, { size: 'sm', variant: 'ghost', icon: 'settings', href: '#storage-edit/' + encodeURIComponent(s.id) }, 'Edit'),
      h(MB.Button, { size: 'sm', variant: 'ghost', icon: 'x', disabled: s.jobs > 0, title: s.jobs ? 'Backup jobs back up from it: change or remove them first' : 'It stays under Disks & storage', onClick: function () { p.onStop(s); } }, 'Not a source'));
    var used = s.jobs > 0 || s.stored > 0;
    return h(F, null,
      h(MB.Button, { size: 'sm', variant: 'ghost', icon: 'settings', onClick: function () { p.onDialog({ what: 'edit', s: s }); } }, 'Edit'),
      h(MB.Button, { size: 'sm', variant: 'ghost', icon: 'trash', disabled: used, title: used ? 'Backup jobs use it: change or remove them first' : undefined, onClick: function () { p.onDialog({ what: 'remove', s: s }); } }, 'Remove'));
  }
  function SourceDialog(p) {
    var x = p.open, s = x.s, core = p.core, act = p.act;
    function find(path) { return (core.data[path] || []).filter(function (c) { return c.id === s.id; })[0]; }
    if (x.what === 'edit' && s.kind === 'database') { var c = find('/databases'); return c ? h(M().DatabaseDialog, { conn: c, agents: core.data['/agents'] || [], onClose: p.onClose, onDone: core.reload }) : null; }
    if (x.what === 'edit' && s.kind === 'hypervisor') { var hv = find('/hypervisors'); return hv ? h(M().HypervisorDialog, { hypervisor: hv, agents: core.data['/agents'] || [], onClose: p.onClose, onDone: core.reload }) : null; }
    if (x.what !== 'remove') return null;
    return h(MB.ConfirmDialog, { icon: 'trash', title: 'Remove ' + s.name + '?', description: FORGETS[s.kind],
      details: { Source: s.name, Kind: KIND_WORD[s.kind] || s.kind, Where: s.detail }, impact: 'No backup job uses it. To use it again, add it again.',
      confirmText: 'remove ' + s.name, actionLabel: 'Remove', onCancel: p.onClose,
      onConfirm: function () { p.onClose(); act.run(api(CONN[s.kind] + encodeURIComponent(s.id), { method: 'DELETE' }).then(core.reload), s.name + ' removed'); } });
  }

  /* ------------------------------------------------------------ test */
  /* "Does it work, and what can MagpieBox reach?" */
  function TestPanel(p) {
    var act = A.useAction(), r = R.useState(null), rep = r[0], setRep = r[1];
    function run() { setRep(null); act.run(post('/sources/' + p.kind + '/' + encodeURIComponent(p.id) + '/test').then(setRep)); }
    R.useEffect(function () { if (p.auto) run(); }, [p.kind, p.id]);
    return h('div', { className: 'app-form' },
      h('div', { className: 'mb-row' },
        h(MB.Button, { size: 'sm', icon: 'refresh', disabled: act.state.busy, onClick: run }, act.state.busy ? 'Testing…' : rep ? 'Test again' : 'Test the connection'),
        h('span', { className: 'mb-hint' }, 'Logs in and looks around; nothing is changed.')),
      act.state.error ? h(MB.Alert, { tone: 'danger', title: 'The test could not run', onClose: act.clear }, act.state.error) : null,
      rep ? h(MB.Alert, { tone: rep.ok ? 'good' : 'danger', title: rep.summary },
        rep.can.length ? h(F, null, h('div', { className: 'mb-eyebrow' }, 'What MagpieBox can reach'), h('ul', { className: 'app-findings' }, rep.can.map(function (x, i) { return h('li', { key: i }, x); }))) : null,
        rep.problems.length ? h(F, null, h('div', { className: 'mb-eyebrow' }, 'Problems'), h('ul', { className: 'app-findings' }, rep.problems.map(function (x, i) { return h('li', { key: i }, x); }))) : null,
        rep.notes.length ? h(F, null, h('div', { className: 'mb-eyebrow' }, 'Good to know'), h('ul', { className: 'app-findings' }, rep.notes.map(function (x, i) { return h('li', { key: i }, x); }))) : null) : null);
  }

  /* ------------------------------------------------------------ folder tree */
  /* A path below a listed folder: absolute for machines, relative to the
     root for storage connections (as a backup job names them). */
  function childPath(kind, listing, name) {
    if (kind === 'storage') return (listing.path === '/' || !listing.path ? '' : listing.path.replace(/^\//, '') + '/') + name;
    if (!listing.path) return name;
    var sep = listing.path.indexOf('\\') >= 0 ? '\\' : '/';
    return /[\\/]$/.test(listing.path) ? listing.path + name : listing.path + sep + name;
  }
  function TreeLevel(p) {
    var s = R.useState(null), l = s[0], set = s[1], e = R.useState(null), err = e[0], setErr = e[1];
    R.useEffect(function () {
      var live = true;
      (p.list ? p.list(p.path || '') : api('/sources/' + p.kind + '/' + encodeURIComponent(p.id) + '/list?path=' + encodeURIComponent(p.path || ''))).then(function (x) { if (live) set(x); }, function (x) { if (live) setErr(x.message); });
      return function () { live = false; };
    }, [p.kind, p.id, p.path]);
    if (err) return h('div', { className: 'mb-hint' }, err);
    if (!l) return h('div', { className: 'mb-t3' }, 'Reading…');
    if (l.error) return h('div', { className: 'mb-hint' }, l.error);
    if (!l.entries.length) return h('div', { className: 'mb-t3' }, 'Empty.');
    return h('ul', { className: 'app-tree' }, l.entries.map(function (x) {
      return h(TreeNode, { key: x.name, kind: p.kind, id: p.id, list: p.list, verb: p.verb, entry: x, path: childPath(p.kind, l, x.name), selected: p.selected, onToggle: p.onToggle, depth: (p.depth || 0) + 1 });
    }), l.more ? h('li', { className: 'mb-t3' }, '… and ' + l.more + ' more not shown') : null);
  }
  function TreeNode(p) {
    var o = R.useState(false), open = o[0], setOpen = o[1], x = p.entry;
    var on = p.selected && p.selected.indexOf(p.path) >= 0;
    var under = p.selected && p.selected.some(function (s) { return p.path !== s && (p.path.indexOf(s + '/') === 0 || p.path.indexOf(s + '\\') === 0); });
    return h('li', null,
      h('div', { className: 'app-tree-row' },
        h('button', { type: 'button', className: 'app-tree-toggle', disabled: !x.dir || x.link, 'aria-expanded': x.dir ? String(open) : undefined, 'aria-label': (open ? 'Close ' : 'Open ') + x.name, onClick: function () { setOpen(!open); } },
          h(MB.Icon, { name: open ? 'chevron-down' : 'chevron-right', size: 13 })),
        p.onToggle ? h('input', { type: 'checkbox', checked: on || under, disabled: under, 'aria-label': (p.verb || 'Back up') + ' ' + p.path, onChange: function () { p.onToggle(p.path); } }) : null,
        h(MB.Icon, { name: x.dir ? 'folder' : 'archive', size: 14 }),
        h('span', { className: 'app-tree-name' }, x.name, x.link ? h('small', { className: 'mb-t3' }, ' (link, not followed)') : null),
        !x.dir && x.size !== undefined ? h('span', { className: 'mb-t3' }, A.bytes(x.size)) : null),
      open ? h(TreeLevel, { kind: p.kind, id: p.id, list: p.list, verb: p.verb, path: p.path, selected: p.selected, onToggle: p.onToggle, depth: p.depth }) : null);
  }
  /* A folder tree with tick boxes: a source's folders as MagpieBox reads
     them, or (with `list`) any other listing such as a snapshot's. */
  function FileTree(p) {
    return h('div', { className: 'app-tree-box' }, h(TreeLevel, { kind: p.kind, id: p.id, list: p.list, verb: p.verb, path: p.start || '', selected: p.selected, onToggle: p.onToggle }));
  }

  /* ------------------------------------------------------------ sources page */
  /* Sources (owner 2026-11-09): what backup jobs read: this hub, machines
     with an agent and their VMs, database servers, hypervisors, and
     storage picked to back up from (storage itself is added under Disks
     & storage). Summary tiles, then one tab at a time (#sources/<tab>);
     the connection cards (agents, hypervisors, database servers) sit in
     their tab. */
  var SOURCE_TABS = ['all', 'files', 'machines', 'storage', 'databases', 'hypervisors'];
  function sourceRows(core) {
    var dests = {};
    (core.data['/destinations'] || []).forEach(function (d) { dests[d.id] = d; });
    return (core.data['/sources'] || []).map(function (s) {
      var d = s.kind === 'storage' ? dests[s.id] : null;
      return Object.assign({}, s, { stored: d ? d.repositories || 0 : 0, peer: !!(d && d.kind === 'peer'), d: d });
    });
  }
  function usage(r) {
    var parts = [];
    parts.push(r.jobs ? h('a', { key: 'j', href: '#jobs' }, r.jobs + ' job' + (r.jobs === 1 ? '' : 's') + ' back up from it') : h('span', { key: 'j', className: 'mb-t3' }, 'not backed up yet'));
    if (r.stored) parts.push(h('a', { key: 's', href: '#storage/' + r.id, className: 'app-also', title: 'A reminder: it is also used to store backups' }, h(MB.Icon, { name: 'info', size: 12 }), ' also stores backups of ' + r.stored + ' job' + (r.stored === 1 ? '' : 's')));
    return h('div', { className: 'app-usage' }, parts);
  }
  window.MBPages.sources = function Sources(p) {
    var core = p.core, o = R.useState(null), open = o[0], setOpen = o[1], sd = R.useState(null), dialog = sd[0], setDialog = sd[1], act = A.useAction();
    var tab = SOURCE_TABS.indexOf(p.route.id) >= 0 ? p.route.id : 'all';
    if (!core.data) return h(MB.BentoGrid, null, h(MB.BentoCard, Object.assign({ span: 12, title: 'Sources' }, A.cardState(core))));
    /* Testing, browsing and making jobs read the source as root: admins only, as the server has it. */
    var list = sourceRows(core), admin = A.can('admin');
    var agents = (core.data['/agents'] || []).filter(function (a) { return !a.revoked_at; }), agentsOn = agents.filter(function (a) { return a.online; }).length;
    function bad(r) { return r.state === 'offline' || r.state === 'warning'; }
    var ready = list.filter(function (r) { return !bad(r); }).length, unused = list.filter(function (r) { return !r.jobs && !(r.kind === 'files' && r.id !== 'hub'); }).length;
    function of(kinds) { return list.filter(function (r) { return kinds.indexOf(r.kind) >= 0; }); }
    function badCount(kinds) { var n = of(kinds).filter(bad).length; return n ? String(n) : null; }
    function toggle(what, r) { var k = what + ':' + keyOf(r); setOpen(open === k ? null : k); }
    /* Not a source any more: nothing is deleted, it stays under Disks &
       storage; refused while a backup job reads from it. */
    function stop(r) { act.run(post('/destinations/' + encodeURIComponent(r.id) + '/stop-as-source').then(core.reload), r.name + ' is not a source any more; it stays under Disks & storage'); }
    function title(r) {
      return h('td', null, r.kind === 'storage' ? h('a', { href: '#storage/' + r.id }, h('b', null, r.name)) : h('b', null, r.name), h('span', { className: 'mb-t3' }, r.detail));
    }
    function table(rows, heading, icon, empty, withKind) {
      return h(MB.BentoCard, { key: heading, span: 12, flush: true, icon: icon, title: heading, meta: String(rows.length),
        actions: admin ? h(MB.Button, { size: 'sm', variant: 'primary', icon: 'plus-circle', href: '#source-new' }, 'Add a source') : null },
        h(A.Table, { cols: withKind ? ['Source', 'Kind', 'Status', 'Backup jobs', ''] : ['Source', 'Status', 'Backup jobs', ''], empty: empty, rows: rows.reduce(function (acc, r) {
          var k = keyOf(r), n = withKind ? 5 : 4;
          acc.push(h('tr', { key: k, className: 'app-source-row' },
            title(r),
            withKind ? h('td', null, KIND_WORD[r.kind] || r.kind) : null,
            h('td', null, stateBadge(r)),
            h('td', null, usage(r)),
            h('td', { className: 'r' }, h('div', { className: 'mb-row', style: { justifyContent: 'flex-end', flexWrap: 'wrap' } },
              admin ? h(MB.Button, { size: 'sm', variant: 'ghost', icon: 'shield-check', onClick: function () { toggle('test', r); } }, 'Test') : null,
              admin && browsable(r) ? h(MB.Button, { size: 'sm', variant: 'ghost', icon: 'folder', onClick: function () { toggle('browse', r); } }, 'Browse') : null,
              admin ? h(MB.Button, { size: 'sm', icon: 'plus-circle', href: '#job-new/' + r.kind + '/' + encodeURIComponent(r.id) }, 'New backup job') : null,
              admin ? h(SourceActions, { s: r, onDialog: setDialog, onStop: stop }) : null))));
          if (open === 'test:' + k) acc.push(h('tr', { key: k + '-t' }, h('td', { colSpan: n }, h(TestPanel, { kind: r.kind, id: r.id, auto: true }))));
          if (open === 'browse:' + k) acc.push(h('tr', { key: k + '-b' }, h('td', { colSpan: n }, h('p', { className: 'mb-hint' }, 'What the account MagpieBox uses there can see. Folders open on click; nothing is changed.'), h(FileTree, { kind: r.kind, id: r.id }))));
          return acc;
        }, []) }));
    }
    var body = tab === 'files' ? [table(of(['files']).filter(function (r) { return r.id === 'hub'; }), 'Folders on this hub', 'folder', 'This hub is always here.')]
      : tab === 'machines' ? [h(M().AgentsCard, { key: 'a', core: core }), table(of(['files', 'host']).filter(function (r) { return r.id !== 'hub'; }), 'Machines and their VMs and containers', 'server', 'None yet: add a machine with “Add a source”.')]
      : tab === 'hypervisors' ? [h(M().HypervisorsCard, { key: 'h', core: core }), table(of(['hypervisor']), 'VMs on these hypervisors', 'server', 'None yet: connect Hyper-V, XCP-ng or VMware above.')]
      : tab === 'databases' ? [h(M().DatabasesCard, { key: 'd', core: core })]
      : tab === 'storage' ? [table(of(['storage']), 'Storage backed up from', 'cloud', h(F, null, 'None yet. Storage is added under ', h('a', { href: '#disks/online' }, 'Disks & storage'), '; “Add a source” then picks it to back up the files on it.'))]
      : [table(list, 'All sources', 'box', 'None yet: add one with “Add a source”.', true)];
    return h(MB.BentoGrid, null,
      h(A.Tiles, null,
        h(A.Tile, { href: '#sources/all', ring: list.length ? ready / list.length : 0, ringLabel: ready + ' of ' + list.length + ' sources ready', tone: ready < list.length ? 'warning' : 'good', value: ready + ' / ' + list.length, label: 'Sources ready', sub: list.length - ready ? (list.length - ready) + ' offline or unreachable' : 'all reachable' }),
        h(A.Tile, { href: '#sources/machines', ring: agents.length ? agentsOn / agents.length : 0, ringLabel: agentsOn + ' of ' + agents.length + ' agents online', tone: agentsOn < agents.length ? 'warning' : 'good', value: agentsOn + ' / ' + agents.length, label: 'Machines online', sub: agents.length ? 'with the agent' : 'no agents yet' }),
        h(A.Tile, { href: '#sources/all', icon: unused ? 'alert-triangle' : 'check', tone: unused ? 'warning' : 'good', value: String(unused), label: 'Not backed up', sub: unused ? 'no backup job backs them up' : 'every source is backed up' }),
        admin ? h(A.Tile, { href: '#source-new', icon: 'plus-circle', tone: 'info', value: 'Add', label: 'Add a source', sub: 'a machine, a database, a hypervisor, storage' }) : null),
      h(A.Tabs, { base: 'sources', active: tab, label: 'Kinds of source', tabs: [
        { id: 'all', label: 'All', icon: 'box', count: list.length - ready ? String(list.length - ready) : null, tone: 'warning', countLabel: 'not ready' },
        { id: 'files', label: 'This hub', icon: 'folder' },
        { id: 'machines', label: 'Machines', icon: 'server', count: agents.length - agentsOn ? String(agents.length - agentsOn) : null, tone: 'warning', countLabel: 'offline' },
        { id: 'databases', label: 'Databases', icon: 'archive', count: badCount(['database']), tone: 'warning', countLabel: 'unreachable' },
        { id: 'hypervisors', label: 'Hypervisors', icon: 'server', count: badCount(['hypervisor']), tone: 'warning', countLabel: 'unreachable' },
        { id: 'storage', label: 'Storage', icon: 'cloud', count: badCount(['storage']), tone: 'warning', countLabel: 'unreachable' }] }),
      h(A.ActionResult, { action: act }),
      body,
      dialog ? h(SourceDialog, { open: dialog, core: core, act: act, onClose: function () { setDialog(null); } }) : null);
  };

  /* ------------------------------------------------------------ add a source */
  function AgentConnect(p) {
    var core = p.core, f = A.useForm({ name: '', hours: 24 }), act = A.useAction(), r = R.useState(null), made = r[0], setMade = r[1], sys = R.useState('linux'), os = sys[0], setOs = sys[1];
    var agent = made ? (core.data['/agents'] || []).filter(function (a) { return a.name === made.name && !a.revoked_at; })[0] : null;
    R.useEffect(function () { if (agent) p.onDone({ kind: 'files', id: agent.id, name: agent.name }); }, [agent && agent.id]);
    if (!made) return h('form', { className: 'app-form', onSubmit: function (e) { e.preventDefault(); act.run(post('/agents/tokens', { name: f.v.name.trim(), hours: num(f.v.hours, 24) }).then(setMade)); } },
      h(A.Field, { label: 'Name of the machine', placeholder: 'e.g. pve-01', bind: f.bind('name'), help: 'Any short name you will recognise: it names this machine everywhere in MagpieBox. Letters, digits, - _ and . only. It does not have to be the host name.' }),
      h(A.Field, { label: 'Install command valid for (hours)', type: 'number', bind: f.bind('hours'), help: 'The command carries a one-time token. It enrols one machine and stops working after this many hours, so a leaked command cannot be used later.' }),
      h(A.ActionResult, { action: act }),
      h('div', { className: 'app-actions' }, h(MB.Button, { variant: 'primary', type: 'submit', icon: 'check', disabled: act.state.busy || !f.v.name.trim() }, 'Make the install command')));
    var ways = M().installWays(made.install), w = ways[os];
    return h('div', { className: 'app-form' },
      h(A.Field, { label: 'The machine runs', bind: { value: os, onChange: function (e) { setOs(e.target.value); } }, options: Object.keys(ways).map(function (k) { return [k, ways[k][0]]; }) }),
      h('p', { className: 'mb-t2' }, w[1] + ' The token works once, until ' + A.dateTime(made.expires_at) + '.'),
      h('div', { className: 'app-secret mb-mono' }, w[2]), h(M().CopyButton, { text: w[2] }),
      h(A.Help, { title: 'The command does not work?' }, 'The machine must reach this hub at ' + made.install.url + ' (check a firewall in between). The agent only connects out to the hub; nothing on the machine needs to be reachable. The hub’s agent CA fingerprint (SHA-256) is ' + made.install.ca_fingerprint + '; the script checks it before it trusts the hub.'),
      agent ? h(MB.Alert, { tone: 'good', title: agent.name + ' is connected' }, 'Go on to test it.')
        : h(MB.Alert, { tone: 'info', title: 'Waiting for ' + made.name + ' to connect…' }, 'This page notices by itself when the agent enrols.'));
  }
  function HypervisorConnect(p) {
    var core = p.core, ks = R.useState('hyperv'), kind = ks[0], setKind = ks[1];
    var agents = (core.data['/agents'] || []).filter(function (a) { return !a.revoked_at; });
    if (!agents.length) return h(MB.Alert, { tone: 'warning', title: 'Add an agent first' }, 'An agent that can reach the hypervisor does the work (nothing is installed on the hypervisor). Go back and choose “Another machine” to add one.');
    return h('div', { className: 'app-form' },
      h('div', { className: 'app-kinds', role: 'group', 'aria-label': 'Hypervisor' }, [['hyperv', 'Hyper-V host', 'Over SSH with a key made for it'], ['xcpng', 'XCP-ng pool', 'Through its API (XAPI)'], ['vmware', 'VMware ESXi or vCenter', 'SSH to ESXi, or the vSphere API']].map(function (x) {
        return h('button', { key: x[0], type: 'button', className: 'app-kind', 'aria-pressed': String(kind === x[0]), onClick: function () { setKind(x[0]); } }, h('b', null, x[1]), h('small', null, x[2]));
      })),
      h(M().HypervisorDialog, { key: kind, kind: kind, inline: true, agents: core.data['/agents'] || [], onDone: function (x) { core.reload(); p.onDone({ kind: 'hypervisor', id: x.id, name: x.name }); } }));
  }
  /* ------------------------------------------------------------ backup job wizard */
  function policyText(x) {
    var parts = M().KEEP.filter(function (k) { return x[k[0]]; }).map(function (k) { return x[k[0]] + ' ' + k[1].toLowerCase(); });
    return parts.length ? 'keeps ' + parts.join(', ') : 'keeps nothing';
  }
  function whenText(v) {
    if (v.every === 'none') return 'by hand only';
    var t = v.time || '02:00';
    if (v.every === 'hours') return 'every ' + num(v.n, 4) + ' h';
    if (v.every === 'day') return 'daily at ' + t;
    if (v.every === 'week') return M().DAYS.filter(function (_, i) { return v['d' + i]; }).join(', ') + ' at ' + t;
    if (v.every === 'month') return 'monthly on day ' + num(v.day, 1) + ' at ' + t;
    return 'cron ' + v.cron;
  }
  /* The form of a job being made or edited, from the job (and its
     schedule) when editing. */
  function initial(job, sched, srcKey) {
    var gs = job && job.producer && job.producer.kind === 'guests' ? job.producer : null;
    var ds = job && job.producer && job.producer.kind === 'databases' ? job.producer : null;
    var cmd = job && job.producer && job.producer.kind === 'command' ? job.producer : null;
    var hk = (job && job.hooks) || {}, v = {
      source: srcKey || '', name: job ? job.name : '', paths: job ? job.paths.join('\n') : '', whole: !!(job && job.storage_id && !job.paths.length),
      excludes: job ? job.excludes.join('\n') : '', what: cmd ? 'command' : 'files', command: cmd ? cmd.command.join('\n') : '', filename: cmd ? cmd.filename : '', one_file_system: job ? job.one_file_system : true, enabled: job ? job.enabled : true,
      before: (hk.before || []).join('\n'), after: (hk.after || []).join('\n'), hook_timeout: hk.timeout_seconds || '',
      platform: gs ? gs.platform : '', all: gs ? gs.all : false, mode: gs ? gs.mode : 'snapshot',
      dball: ds ? ds.all : true, dbsys: ds ? ds.system : false, dbmethod: ds ? ds.method : 'logical', lock_tables: !!(ds && ds.options.lock_tables === 'true'), stop_server: !!(ds && ds.options.stop_server === 'true'),
      pitr: ds ? !!ds.point_in_time : false, full_every: ds && ds.full_every_hours ? ds.full_every_hours : 24,
      lim: !!(job && job.bandwidth && (job.bandwidth.upload_kib || job.bandwidth.download_kib)),
      up: job && job.bandwidth ? mbitOf(job.bandwidth.upload_kib) : '', down: job && job.bandwidth ? mbitOf(job.bandwidth.download_kib) : '',
      bt: job && job.backup_type ? job.backup_type.kind : 'incremental', bt_days: job && job.backup_type && job.backup_type.days ? job.backup_type.days : 7,
      target: sched && sched.targets && sched.targets.destinations ? 'pick' : 'any',
      every: sched ? 'cron' : job ? 'none' : 'day', cron: sched ? sched.cron : '', n: 4, minute: 0, time: '02:00', day: 1, d1: true, d2: true, d3: true, d4: true, d5: true,
      window_hours: sched ? sched.window_hours : 48, check_data: sched ? sched.check_data : true, eject_after: sched ? sched.eject_after : true,
      keep: job ? 'preset' : 'custom', policy_id: job ? job.policy_id : '', guard_keep_newest: 3, guard_min_age_days: 0
    };
    M().KEEP.forEach(function (k) { v[k[0]] = k[0] === 'keep_daily' ? 7 : k[0] === 'keep_weekly' ? 4 : k[0] === 'keep_monthly' ? 6 : 0; });
    if (sched) Object.assign(v, fromCron(sched.cron));
    if (sched && sched.targets && sched.targets.destinations) sched.targets.destinations.forEach(function (id) { v['t_' + id] = true; });
    Object.keys((job && job.dest_folders) || {}).forEach(function (id) { v['f_' + id] = job.dest_folders[id]; });
    if (gs) { gs.include.forEach(function (id) { v['g_' + id] = true; }); gs.exclude.forEach(function (id) { v['x_' + id] = true; }); }
    if (ds) { ds.include.forEach(function (n) { v['d_' + n] = true; }); ds.exclude.forEach(function (n) { v['dx_' + n] = true; }); }
    return v;
  }
  /* A cron line MagpieBox's own form makes, back into that form. */
  function fromCron(c) {
    var f = String(c || '').trim().split(/\s+/), t = function () { return (f[1].length < 2 ? '0' : '') + f[1] + ':' + (f[0].length < 2 ? '0' : '') + f[0]; };
    if (f.length !== 5 || !/^\d+$/.test(f[0]) || f[3] !== '*') return {};
    var m = /^\*\/(\d+)$/.exec(f[1]);
    if ((m || f[1] === '*') && f[2] === '*' && f[4] === '*') return { every: 'hours', n: m ? num(m[1], 4) : 1, minute: num(f[0], 0) };
    if (!/^\d+$/.test(f[1])) return {};
    if (f[2] === '*' && f[4] === '*') return { every: 'day', time: t() };
    if (/^\d+$/.test(f[2]) && f[4] === '*') return { every: 'month', time: t(), day: num(f[2], 1) };
    if (f[2] === '*' && /^[0-6](,[0-6])*$/.test(f[4])) {
      var d = { every: 'week', time: t() };
      for (var i = 0; i < 7; i++) d['d' + i] = f[4].split(',').indexOf(String(i)) >= 0;
      return d;
    }
    return {};
  }
  function jobSourceKey(job) {
    var p = job.producer;
    if (p && p.kind === 'databases') return 'database/' + p.connection_id;
    if (p && p.kind === 'guests') return p.hypervisor_id ? 'hypervisor/' + p.hypervisor_id : 'host/' + job.agent_id;
    if (job.storage_id) return 'storage/' + job.storage_id;
    return 'files/' + (job.agent_id || 'hub');
  }
  var BT_OPTIONS = [['incremental', 'Incremental: read only changed files (default)'], ['full', 'Full: read every file, every time'], ['full_every', 'Full every few days, incremental in between']];
  function BT_WORD(v) { return v.bt === 'full' ? 'full' : v.bt === 'full_every' ? 'full every ' + num(v.bt_days, 7) + ' days' : 'incremental'; }
  /* Storage whose folder a job can choose: online, not a rest-server or a
     linked hub (they keep their own layout). */
  function hasFolders(d) { return d.class === 'online' && d.kind !== 'rest' && d.kind !== 'peer'; }

  /* Choose the folder a job's backups go to inside saved storage. */
  function JobFolderDialog(p) {
    var ps = R.useState(p.start), path = ps[0], setPath = ps[1];
    function list(rel) { return post('/destinations/' + p.d.id + '/folders', { path: rel }); }
    return h(A.Dialog, { title: 'Folder on ' + A.destName(p.d), icon: 'folder', width: 620, onClose: p.onClose,
      description: 'Where this job keeps its backups on ' + A.destName(p.d) + ' (' + A.kindLabel(p.d) + '). The top is the folder the storage itself uses.',
      footer: h(F, null, h(MB.Button, { onClick: p.onClose }, 'Cancel'),
        h(MB.Button, { variant: 'primary', icon: 'check', onClick: function () { p.onUse(path); } }, path ? 'Use this folder' : 'Use the top')) },
      h(M().FolderPicker, { list: list, path: path, onPath: setPath, rootIcon: 'cloud', rootLabel: A.destName(p.d),
        newNote: 'It does not exist yet: MagpieBox makes it with the first backup.' }),
      h('div', { className: 'app-picker-chosen' }, 'Backups go to: ', h('b', { className: 'mb-mono' }, (path ? path + '/' : '') + 'magpiebox/repos/…')));
  }

  function JobWizard(p) {
    var core = p.core, job = p.job, sched = p.schedule;
    var pol = A.useLoad(['/policies']);
    var form = A.useForm(initial(job, sched, p.preset)), v = form.v;
    var st = R.useState(job ? 6 : p.preset ? 1 : 0), step = st[0], setStep = st[1], act = A.useAction(), plat = R.useRef(null);
    var pk = R.useState(null), picking = pk[0], setPicking = pk[1];
    var sources = core.data['/sources'] || [], src = sources.filter(function (s) { return keyOf(s) === v.source; })[0] || null;
    var agents = A.index(core.data['/agents']), hvs = A.index(core.data['/hypervisors']), dbs = A.index(core.data['/databases']);
    var dests = (core.data['/destinations'] || []).filter(function (d) { return d.state !== 'retired' && d.state !== 'new' && d.state !== 'unknown_foreign' && (d.class !== 'online' || d.use_store !== false); });
    var policies = (pol.data && pol.data['/policies']) || [];
    var agentId = src ? (src.kind === 'hypervisor' ? (hvs[src.id] || {}).agent_id : src.kind === 'database' ? (dbs[src.id] || {}).agent_id || null : src.kind === 'files' && src.id !== 'hub' ? src.id : src.kind === 'host' ? src.id : null) : null;
    var windows = !!(agentId && agents[agentId] && agents[agentId].host && agents[agentId].host.os === 'windows');
    var paths = A.lines(v.paths), cmdJob = !!src && src.kind === 'files' && v.what === 'command';
    function togglePath(x) { form.put('paths', (paths.indexOf(x) >= 0 ? paths.filter(function (y) { return y !== x; }) : paths.filter(function (y) { return y.indexOf(x + '/') !== 0 && y.indexOf(x + '\\') !== 0; }).concat([x])).join('\n')); }
    function picked(prefix) { return Object.keys(v).filter(function (k) { return k.indexOf(prefix) === 0 && v[k]; }); }
    var whatReady = !src ? false : cmdJob ? A.lines(v.command).length > 0 && !!v.filename.trim() : (src.kind === 'files' || src.kind === 'storage') ? (paths.length > 0 || (src.kind === 'storage' && v.whole))
      : src.kind === 'database' ? (v.dball || picked('d_').length > 0) : (v.all || picked('g_').length > 0);
    var targets = dests.filter(function (d) { return v['t_' + d.id]; });
    // "Any shelf disk" on a hub without a single USB disk would make a job
    // that can never run: a new job must name storage then.
    var shelf = dests.some(function (d) { return d.class !== 'online'; });
    var whereReady = v.target === 'any' ? (shelf || !!job) : targets.length > 0;
    /* Editing: storage that already holds this job's backups but is no
       longer chosen. Those backups are not moved; on the new storage the
       job starts over with a full first backup, like a new job. */
    var allDests = A.index(core.data['/destinations']);
    var withBackups = job ? (core.data['/repositories'] || []).filter(function (r) { return r.source_id === job.id && r.last_backup_at && allDests[r.destination_id]; }) : [];
    var leaving = v.every === 'none' ? [] : withBackups.filter(function (r) {
      var d = allDests[r.destination_id];
      return v.target === 'any' ? d.class === 'online' || d.kind === 'peer' : !v['t_' + r.destination_id];
    }).map(function (r) { return allDests[r.destination_id]; });
    var fresh = job && v.target === 'pick' ? targets.filter(function (d) { return !withBackups.some(function (r) { return r.destination_id === d.id; }); }) : [];
    var storageAck = !leaving.length || !!v.ack_storage;
    function storageChange() {
      if (!leaving.length && !fresh.length) return null;
      return h(MB.Alert, { tone: leaving.length ? 'warning' : 'info', title: leaving.length ? 'This job moves to other storage' : 'New storage for this job' },
        leaving.length ? h('p', null, 'Backups already on ', h('b', null, leaving.map(A.destName).join(', ')), ' are not moved and not deleted: they stay there and can still be restored (Catalogue). This job stops adding new ones there; its retention still thins them out when that storage is used.') : null,
        fresh.length ? h('p', null, 'On ', h('b', null, fresh.map(A.destName).join(', ')), ' the job starts over, like a new backup job: the first run there is a full backup (it takes longer and needs room for everything), and its history there begins with that run.') : null,
        leaving.length ? h(A.Check, { label: 'I understand: the backups on the old storage stay where they are', bind: form.check('ack_storage') }) : null);
    }
    var keepReady = v.keep === 'preset' ? !!v.policy_id : M().KEEP.some(function (k) { return num(v[k[0]], 0) > 0; });
    var cron = v.every === 'none' ? '' : M().cronOf(v);
    // Editing: a retention of the job's own opens as its own rules.
    R.useEffect(function () {
      if (!job || !pol.data) return;
      var own = policies.filter(function (x) { return x.id === job.policy_id; })[0];
      var shared = (core.data['/backup-jobs'] || []).some(function (j) { return j.id !== job.id && j.policy_id === job.policy_id; });
      if (!own || shared || !/ keep$/.test(own.name)) return;
      form.put('keep', 'custom');
      M().KEEP.forEach(function (k) { form.put(k[0], own[k[0]]); });
      form.put('guard_keep_newest', own.guard_keep_newest); form.put('guard_min_age_days', own.guard_min_age_days);
    }, [!!pol.data]);

    function jobBody() {
      var hooks = agentId && src.kind !== 'database' && (A.lines(v.before).length || A.lines(v.after).length)
        ? { before: A.lines(v.before).length ? A.lines(v.before) : null, after: A.lines(v.after).length ? A.lines(v.after) : null, timeout_seconds: String(v.hook_timeout).trim() ? num(v.hook_timeout, 600) : null } : null;
      var files = (src.kind === 'files' && !cmdJob) || src.kind === 'storage';
      var producer = cmdJob ? { kind: 'command', filename: v.filename.trim(), command: A.lines(v.command) } : src.kind === 'database' ? M().dbSelection(v, src.id)
        : src.kind === 'hypervisor' ? M().guestSelection(v, (hvs[src.id] || {}).kind, src.id)
        : src.kind === 'host' ? M().guestSelection(v, v.platform || plat.current, null) : null;
      return {
        name: v.name.trim(), paths: files ? (src.kind === 'storage' && v.whole ? [] : paths) : [], excludes: files ? A.lines(v.excludes) : [],
        one_file_system: !!v.one_file_system, policy_id: v.keep === 'preset' ? v.policy_id : '', enabled: !!v.enabled,
        storage_id: src.kind === 'storage' ? src.id : null, agent_id: agentId, producer: producer, hooks: hooks,
        backup_type: typed() ? (v.bt === 'full_every' ? { kind: 'full_every', days: num(v.bt_days, 7) } : { kind: v.bt }) : { kind: 'incremental' },
        dest_folders: folders(),
        bandwidth: v.lim ? { upload_kib: Math.max(kibOf(v.up), 0), download_kib: Math.max(kibOf(v.down), 0) } : { upload_kib: 0, download_kib: 0 }
      };
    }
    /* The folder chosen on each picked storage ("" or none: its top). */
    function folders() {
      var o = {};
      if (v.target === 'pick') targets.forEach(function (d) { if (hasFolders(d) && v['f_' + d.id]) o[d.id] = v['f_' + d.id]; });
      return o;
    }
    /* Where this job's backups already are on a storage, if anywhere. */
    function repoOn(d) { return job ? (core.data['/repositories'] || []).filter(function (r) { return r.source_id === job.id && r.destination_id === d.id; })[0] : null; }
    function folderLine(d) {
      if (!hasFolders(d)) return null;
      var r = repoOn(d), f = v['f_' + d.id] || '';
      if (r) {
        var at = r.rel_path.replace(/\/?magpiebox\/repos\/[^/]+$/, '');
        return h('div', { className: 'app-job-folder' }, h(MB.Icon, { name: 'folder', size: 13 }), h('span', null, 'Backups are in ', h('b', { className: 'mb-mono' }, at || 'the top'), h('span', { className: 'mb-t3' }, ' (they stay there)')));
      }
      return h('div', { className: 'app-job-folder' }, h(MB.Icon, { name: 'folder', size: 13 }), h('span', null, 'Folder: ', h('b', { className: 'mb-mono' }, f || 'the top')),
        h(MB.Button, { size: 'sm', variant: 'ghost', onClick: function () { setPicking(d); } }, 'Choose a folder…'),
        f ? h(MB.Button, { size: 'sm', variant: 'ghost', onClick: function () { form.put('f_' + d.id, ''); } }, 'Use the top') : null);
    }
    /* Jobs that read files (folders, storage, VM disks) have a backup
       type; database dumps and command output are whole every time. */
    function typed() { return !!src && src.kind !== 'database' && !cmdJob; }
    function retention() {
      var r = { name: (v.name.trim() || 'job') + ': keep', guard_keep_newest: num(v.guard_keep_newest, 1), guard_min_age_days: num(v.guard_min_age_days, 0) };
      M().KEEP.forEach(function (k) { r[k[0]] = num(v[k[0]], 0); });
      return r;
    }
    function scheduleBody() {
      if (v.every === 'none') return null;
      var b = v.every === 'cron' ? null : M().builderOf(v);
      return { name: (v.name.trim() || 'job') + ': ' + whenText(v), cron: b ? null : cron, builder: b, window_hours: num(v.window_hours, 48),
        targets: v.target === 'any' ? { any: 'removable' } : { destinations: targets.map(function (d) { return d.id; }) },
        eject_after: !!v.eject_after, check_data: !!v.check_data, enabled: true };
    }
    function save() {
      if (!job) {
        return act.run(post('/backup-jobs/setup', { job: jobBody(), retention: v.keep === 'custom' ? retention() : null, schedule: scheduleBody() }).then(function (r) { core.reload(); location.hash = 'source/' + r.job.id; }));
      }
      // Editing: the retention (its own one is changed in place), the job, its schedule.
      var own = policies.filter(function (x) { return x.id === job.policy_id; })[0];
      var others = (core.data['/backup-jobs'] || []).filter(function (j) { return j.id !== job.id && j.policy_id === job.policy_id; }).length;
      var keep = v.keep === 'preset' ? Promise.resolve(v.policy_id)
        : own && !others && / keep$/.test(own.name) ? put('/policies/' + own.id, Object.assign(retention(), { name: own.name })).then(function () { return own.id; })
        : post('/policies', retention()).then(function (x) { return x.id; });
      return act.run(keep.then(function (pid) {
        var body = jobBody(); body.policy_id = pid;
        return put('/backup-jobs/' + job.id, body);
      }).then(function () {
        var sb = scheduleBody();
        if (!sb) return sched ? api('/schedules/' + sched.id, { method: 'DELETE' }) : null;
        sb.source_id = job.id;
        // A name MagpieBox made ("job: daily at 02:00") follows the change.
        if (sched && sched.name.indexOf(job.name + ': ') !== 0) sb.name = sched.name;
        return sched ? put('/schedules/' + sched.id, sb) : post('/schedules', sb);
      }).then(function () { core.reload(); location.hash = 'source/' + job.id; }));
    }

    var steps = [
      { title: 'Back up from', summary: src ? src.name + ' · ' + KIND_WORD[src.kind] : null, ready: !!src, why: 'Choose a source to back up from',
        help: 'The source to read from. Add new ones under Sources; one source can feed several jobs (for example some databases daily, others weekly).',
        render: function () {
          if (!sources.length) return h(MB.Alert, { tone: 'info', title: 'No sources yet' }, h('a', { href: '#source-new' }, 'Add a source'), ' first.');
          return GROUPS.map(function (g) {
            var rows = sources.filter(function (s) { return g[1].indexOf(s.kind) >= 0; });
            if (!rows.length) return null;
            return h(F, { key: g[0] }, h('div', { className: 'mb-eyebrow' }, g[0]),
              h('div', { className: 'app-kinds', role: 'radiogroup', 'aria-label': g[0] }, rows.map(function (s) {
                return h('button', { key: keyOf(s), type: 'button', role: 'radio', 'aria-checked': String(v.source === keyOf(s)), className: 'app-kind', 'aria-pressed': String(v.source === keyOf(s)), disabled: !!job,
                  onClick: function () { form.replace(Object.assign(initial(null, null, keyOf(s)), { name: v.name })); } },
                  h('b', null, s.name), h('small', null, s.detail + (s.state === 'offline' ? ' · offline' : '')));
              })));
          });
        } },
      { title: 'What to back up', summary: !src ? null : cmdJob ? (v.filename.trim() ? 'output of ' + (A.lines(v.command)[0] || '…') + ' as ' + v.filename.trim() : null) : (src.kind === 'files' || src.kind === 'storage') ? (v.whole && src.kind === 'storage' ? 'all of it' : paths.length ? paths.length + ' item(s): ' + paths.slice(0, 2).join(', ') + (paths.length > 2 ? '…' : '') : null) : src.kind === 'database' ? (v.dball ? 'all databases' : picked('d_').length + ' database(s)') : (v.all ? 'all guests' : picked('g_').length + ' guest(s)'),
        ready: whatReady, why: 'Choose at least one item',
        help: src && (src.kind === 'files' || src.kind === 'storage') ? 'Tick folders or files; a ticked folder includes everything below it, also files added later. Make another job from the same source for other folders that need another schedule.' : 'Pick some, or all (also ones added later). Make another job from the same source for the others when they need another schedule or retention.',
        render: function () {
          if (!src) return null;
          if (src.kind === 'database') { var c = dbs[src.id]; return c ? h(M().DbPicker, { key: src.id, conn: c, form: form }) : h('p', { className: 'mb-t3' }, 'Loading…'); }
          if (src.kind === 'hypervisor') return h(M().GuestPicker, { key: src.id, agentId: agentId, hypervisor: hvs[src.id], form: form });
          if (src.kind === 'host') return h(M().GuestPicker, { key: src.id, agentId: src.id, form: form, onPlatform: function (x) { plat.current = x; } });
          var choose = src.kind === 'files' ? h(A.Field, { label: 'Back up', bind: form.bind('what'), options: [['files', 'Files and folders'], ['command', 'What a command prints (e.g. a dump made by your own tool)']],
            help: 'A command’s output is saved as one file in the backup, streamed straight into restic (no copy on disk). For database servers MagpieBox knows, add the server as a source instead: it lists the databases and restores them.' }) : null;
          if (cmdJob) return h(F, null, choose,
            h(A.Field, { label: 'Command, one argument per line (no shell)', multiline: true, rows: 3, placeholder: '/usr/bin/pg_dump\n--format=custom\nappdb', bind: form.bind('command'), hint: 'Runs on ' + (src.id === 'hub' ? 'this hub' : src.name) + '; if it fails, the backup fails.',
              help: 'The program with its full path on the first line, then each argument on its own line. There is no shell: pipes, > and $VARIABLES do not work; write a small script and run that if you need them. It runs as the account MagpieBox runs as there.' }),
            h(A.Field, { label: 'Save it as', placeholder: 'appdb.dump', bind: form.bind('filename'), help: 'The file name the output gets in the backup; a restore gives you this file.' }));
          return h(F, null, choose,
            src.kind === 'storage' ? h(A.Check, { label: 'All of it', hint: 'Everything this connection can read, also what is added later.', bind: form.check('whole') }) : null,
            src.kind === 'storage' && v.whole ? null : h(F, null,
              h(FileTree, { kind: src.kind, id: src.id, selected: paths, onToggle: togglePath }),
              paths.length ? h('div', { className: 'app-chips' }, paths.map(function (x) { return h('span', { key: x, className: 'app-chip' }, x, h('button', { type: 'button', 'aria-label': 'Remove ' + x, onClick: function () { togglePath(x); } }, '×')); })) : null,
              h(A.Field, { label: 'Or type paths (one per line)', multiline: true, rows: 2, bind: form.bind('paths'), placeholder: src.kind === 'storage' ? 'Photos/2026' : windows ? 'C:\\Users' : '/srv/data',
                help: src.kind === 'storage' ? 'Paths inside the storage, without a leading /. A folder that does not exist yet is skipped with a warning.' : 'Absolute paths on ' + src.name + (windows ? '. Open files are read through a Volume Shadow Copy.' : '. A folder that does not exist yet is skipped with a warning.') })));
        } },
      { title: 'Options', summary: (typed() ? BT_WORD(v) + ' · ' : '') + (src && (src.kind === 'files' || src.kind === 'storage') && A.lines(v.excludes).length ? A.lines(v.excludes).length + ' exclude(s)' : 'defaults') + LIMIT_WORD(v) + (v.enabled ? '' : ' · disabled'),
        ready: (v.bt !== 'full_every' || (num(v.bt_days, 0) >= 1 && num(v.bt_days, 0) <= 366)) && (!v.lim || (limitOk(v.up) && limitOk(v.down))),
        why: v.lim && !(limitOk(v.up) && limitOk(v.down)) ? 'A speed limit is a number of Mbit/s from 0.13 (or empty for none)' : 'A full backup every 1 to 366 days',
        render: function () {
          if (!src) return null;
          var files = (src.kind === 'files' && !cmdJob) || src.kind === 'storage';
          return h(F, null,
            typed() ? h(F, null,
              h(A.Field, { label: 'Backup type', bind: form.bind('bt'), options: BT_OPTIONS,
                help: 'Every backup can be restored in full on its own, and only data that changed is stored again. The type says how much each backup reads: incremental skips files whose size and time did not change (fast); full reads every file again, catching changes those do not show (slower, more disk and network reads).' }),
              v.bt === 'full_every' ? h(A.Field, { label: 'Full backup every (days)', type: 'number', bind: form.bind('bt_days'), hint: 'The first backup to each place is full; then incremental until this many days passed.' }) : null)
              : src.kind === 'database' ? h('p', { className: 'mb-hint' }, 'Database backups are full dumps every run. With point in time (under What to back up), a full one runs every few hours and the change log in between.') : null,
            files ? h(A.Field, { label: 'Leave out (one pattern per line, optional)', multiline: true, rows: 3, placeholder: '*.tmp\nnode_modules\n.cache', bind: form.bind('excludes'),
              help: 'restic patterns: *.tmp leaves out every .tmp file; a name like node_modules leaves out every folder with that name; a full path leaves out exactly that path. Leave out caches and temporary files to keep backups small.' }) : null,
            files && !windows && src.kind !== 'storage' ? h(A.Check, { label: 'Stay on one file system', hint: 'Do not cross into other disks mounted below these folders.', bind: form.check('one_file_system'),
              help: 'With / ticked, this keeps /proc, /sys, network shares and other disks out. Untick it to follow every mount below the chosen folders.' }) : null,
            agentId && src.kind !== 'database' ? h(F, null,
              h('div', { className: 'mb-eyebrow' }, 'Commands before and after (optional, on ' + ((agents[agentId] || {}).name || 'the agent') + ')'),
              h('p', { className: 'mb-hint' }, 'They run with full rights on that machine (as root, or as the agent service on Windows). Only admins can set them, and each change is in the audit log.'),
              h('div', { className: 'app-grid2' },
                h(A.Field, { label: 'Before (one argument per line)', multiline: true, rows: 2, placeholder: '/usr/bin/systemctl\nstop\nmyapp', bind: form.bind('before'), help: 'A program and its arguments, one per line (no shell). Use it to pause an application for a consistent copy. If it fails, nothing is backed up.' }),
                h(A.Field, { label: 'After (one argument per line)', multiline: true, rows: 2, placeholder: '/usr/bin/systemctl\nstart\nmyapp', bind: form.bind('after'), help: 'Runs after the backup, also when it failed, so a paused application always starts again.' })),
              h(A.Field, { label: 'Time limit per command (seconds; default 600)', type: 'number', bind: form.bind('hook_timeout') })) : null,
            h(A.Check, { label: 'Limit the network speed', hint: 'Keep backups from filling a slow or shared line.', bind: form.check('lim'),
              help: 'Applies whenever this job’s data crosses the network: network and cloud storage, linked hubs, and every job that runs on an agent. USB disks and folders on this hub always run at full speed. Leave a field empty for no limit.' }),
            v.lim ? h('div', { className: 'app-grid2' },
              h(A.Field, { label: 'Upload (Mbit/s)', placeholder: 'e.g. 20', bind: form.bind('up'), inputMode: 'decimal',
                hint: limitOk(v.up) ? 'Backups: what goes to the storage.' : 'A number from 0.13 up, or empty for no limit.' }),
              h(A.Field, { label: 'Download (Mbit/s)', placeholder: 'no limit', bind: form.bind('down'), inputMode: 'decimal',
                hint: limitOk(v.down) ? 'Restores and checks: what is read back.' : 'A number from 0.13 up, or empty for no limit.' })) : null,
            h(A.Check, { label: 'Enabled', hint: 'A disabled job keeps its settings and backups but does not run.', bind: form.check('enabled') }));
        } },
      { title: 'Store on', summary: v.target === 'any' ? 'any shelf disk' : targets.map(function (d) { var f = folders()[d.id]; return A.destName(d) + (f ? ' › ' + f : ''); }).join(', ') || null, ready: whereReady && storageAck, why: !storageAck ? 'Confirm the change of storage' : v.target === 'any' ? 'No USB disk is registered: choose “This storage”' : 'Choose at least one storage location',
        help: 'Shelf disks are USB disks kept offline: the planner picks one, asks you to plug it in, and rotates them. Online storage (NAS, cloud) is always there. Choose several for more copies.',
        render: function () {
          return h(F, null,
            h(A.Field, { label: 'Store the backups on', bind: form.bind('target'), options: [['any', 'Any shelf disk (the planner picks one and asks for it)'], ['pick', 'This storage']] }),
            v.target === 'any' && !shelf ? h(MB.Alert, { tone: 'warning', title: 'No USB disk is registered yet' }, 'A job for “any shelf disk” has nowhere to go until one is. Choose “This storage” to use storage you already added, or register a USB disk under Disks & storage first.') : null,
            v.target === 'pick' ? (dests.length ? h('div', { className: 'app-form' }, dests.map(function (d) {
              return h(F, { key: d.id }, h(A.Check, { label: A.destName(d), hint: (d.class === 'online' ? A.kindLabel(d) + ' · online' : 'USB disk · ' + A.bytes(d.size_bytes)) + (d.use_from && d.class === 'online' ? ' · also a source (a reminder: its backups are left out when it is backed up)' : ''), bind: form.check('t_' + d.id) }),
                v['t_' + d.id] ? folderLine(d) : null);
            }))
              : h(MB.Alert, { tone: 'info', title: 'No storage yet' }, h('a', { href: '#storage-new' }, 'Add storage'), ' or plug in a USB disk.')) : null,
            storageChange(),
            picking ? h(JobFolderDialog, { d: picking, start: v['f_' + picking.id] || '', onUse: function (f) { form.put('f_' + picking.id, f); setPicking(null); }, onClose: function () { setPicking(null); } }) : null);
        } },
      { title: 'When', summary: whenText(v), ready: v.every === 'none' || (!!cron && cron.indexOf('?') < 0),
        why: 'Fix the time first',
        help: 'Times are in the hub’s time zone. A shelf disk may arrive late: the window says how long the run may wait for it before it counts as missed. Choose “By hand only” to run the job yourself.',
        render: function () {
          return h(F, null,
            h(A.Field, { label: 'How often', bind: form.bind('every'), options: [['day', 'Every day'], ['hours', 'Every few hours'], ['week', 'On days of the week'], ['month', 'Once a month'], ['cron', 'Cron line'], ['none', 'By hand only']] }),
            v.every === 'hours' ? h('div', { className: 'app-grid2' }, h(A.Field, { label: 'Every N hours', type: 'number', bind: form.bind('n') }), h(A.Field, { label: 'At minute', type: 'number', bind: form.bind('minute') })) : null,
            v.every === 'day' || v.every === 'week' || v.every === 'month' ? h('div', { className: 'app-grid2' }, h(A.Field, { label: 'Time (HH:MM)', placeholder: '02:00', bind: form.bind('time') }), v.every === 'month' ? h(A.Field, { label: 'Day of month (1-28)', type: 'number', bind: form.bind('day') }) : h('span')) : null,
            v.every === 'week' ? h('div', { className: 'mb-row', style: { flexWrap: 'wrap' } }, M().DAYS.map(function (d, i) { return h(A.Check, { key: d, label: d, bind: form.check('d' + i) }); })) : null,
            v.every === 'cron' ? h(A.Field, { label: 'Cron line (minute hour day month weekday)', placeholder: '30 2 * * *', bind: form.bind('cron'), help: 'Five fields: minute (0-59), hour (0-23), day of month, month, day of week (0 = Sunday). 30 2 * * 1-5 means 02:30 on weekdays.' }) : null,
            v.every !== 'none' ? h(F, null, h(M().SchedulePreview, { cron: cron }),
              h('div', { className: 'app-grid2' },
                h(A.Field, { label: 'Window (hours)', type: 'number', bind: form.bind('window_hours'), help: 'How long a run may wait for its destination (a shelf disk to be plugged in) before it is missed. Online storage starts at once.' }),
                h('span')),
              h(A.Check, { label: 'Read some data back after each run', hint: 'Verifies 1/12 of the backup each time; turn off for paid cloud storage that charges for downloads.', bind: form.check('check_data') }),
              v.target === 'any' ? h(A.Check, { label: 'Eject the disk when done', bind: form.check('eject_after') }) : null) : null);
        } },
      { title: 'Keep', summary: v.keep === 'preset' ? ((policies.filter(function (x) { return x.id === v.policy_id; })[0] || {}).name || null) : policyText(Object.assign({}, v, M().KEEP.reduce(function (o, k) { o[k[0]] = num(v[k[0]], 0); return o; }, {}))),
        ready: keepReady, why: 'Keep at least one snapshot',
        help: 'Each run makes a snapshot. Older ones are thinned out: e.g. 7 daily, 4 weekly and 6 monthly keeps a week of days, a month of weeks and half a year of months. The safety guards never remove the newest snapshots or very young ones, whatever the rules say.',
        render: function () {
          return h(F, null,
            h(A.Field, { label: 'Retention', bind: form.bind('keep'), options: [['custom', 'Its own rules']].concat(policies.length ? [['preset', 'A named preset']] : []) }),
            v.keep === 'preset' ? h(A.Field, { label: 'Preset', bind: form.bind('policy_id'), options: [['', 'Choose…']].concat(policies.map(function (x) { return [x.id, x.name + ' — ' + policyText(x)]; })),
              help: 'Presets are shared: changing one (under Schedules & policies) changes every job that uses it.' })
              : h(F, null,
                h('div', { className: 'app-grid2' }, M().KEEP.map(function (k) { return h(A.Field, { key: k[0], label: 'Keep ' + k[1].toLowerCase(), type: 'number', bind: form.bind(k[0]) }); })),
                h('div', { className: 'app-grid2' },
                  h(A.Field, { label: 'Never remove the newest', type: 'number', bind: form.bind('guard_keep_newest'), help: 'However the rules count, at least this many newest snapshots stay.' }),
                  h(A.Field, { label: 'Never remove younger than (days)', type: 'number', bind: form.bind('guard_min_age_days') }))));
        } },
      { title: 'Review', ready: !!v.name.trim(),
        render: function () {
          return h(F, null,
            h(A.Field, { label: 'Name of the job', placeholder: src ? src.name + '-daily' : 'e.g. photos-daily', bind: form.bind('name'), help: 'Shown in the job list, notifications and the catalogue. Name it after what it backs up and how often.' }),
            h(A.Kv, { items: { 'Back up from': src ? src.name + ' (' + KIND_WORD[src.kind] + ')' : '—', What: steps[1].summary, Options: steps[2].summary, 'Store on': steps[3].summary, When: steps[4].summary, Keep: steps[5].summary } }),
            h('p', { className: 'mb-hint' }, 'Click a step to change it.'),
            storageChange(),
            h(A.ActionResult, { action: act }));
        } }
    ];
    var allReady = steps.every(function (s) { return s.ready; });
    return h(A.Wizard, { title: job ? 'Edit ' + job.name : 'New backup job', icon: 'jobs', back: job ? ['#source/' + job.id, job.name] : ['#jobs', 'Backup jobs'], steps: steps, step: step, onStep: setStep,
      finish: h(MB.Button, { variant: 'primary', icon: 'check', disabled: !allReady || act.state.busy, onClick: save }, act.state.busy ? 'Saving…' : job ? 'Save changes' : 'Create backup job') });
  }
  window.MBPages['job-new'] = function JobNew(p) {
    var core = p.core;
    if (!core.data) return h(MB.BentoGrid, null, h(MB.BentoCard, Object.assign({ span: 12, title: 'New backup job' }, A.cardState(core))));
    if (!A.can('admin')) return h(MB.BentoGrid, null, h(MB.BentoCard, { span: 12, title: 'New backup job', state: 'empty', stateTitle: 'Admins make and change backup jobs', stateText: 'Operators run them: open a job and press Back up now.' }));
    var preset = p.route.id ? p.route.id.split('/').map(decodeURIComponent).join('/') : '';
    return h(JobWizard, { key: preset, core: core, preset: preset });
  };
  window.MBPages['job-edit'] = function JobEdit(p) {
    var core = p.core, id = p.route.id, load = A.useLoad(['/backup-jobs/' + id]);
    if (!core.data || !load.data) return h(MB.BentoGrid, null, h(MB.BentoCard, Object.assign({ span: 12, title: 'Edit backup job' }, A.cardState(load.data ? core : load))));
    var job = load.data['/backup-jobs/' + id].source;
    var sched = (core.data['/schedules'] || []).filter(function (s) { return s.source_id === id; })[0] || null;
    return h(JobWizard, { key: id, core: core, job: job, schedule: sched, preset: jobSourceKey(job) });
  };
  /* A schedule's cron in words, as the job wizard says it. */
  function cronText(c) { var v = fromCron(c); return v.every ? whenText(v) : 'cron ' + c; }
  window.MBSources = { TestPanel: TestPanel, FileTree: FileTree, AgentConnect: AgentConnect, HypervisorConnect: HypervisorConnect, jobSourceKey: jobSourceKey, cronText: cronText, policyText: policyText };
})();
