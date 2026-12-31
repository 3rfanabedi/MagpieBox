/* MagpieBox web app: routing, the app shell, shared "core" data and the
   health evaluation used by the top bar and the Overview. */
(function () {
  'use strict';
  var R = window.React, h = R.createElement, MB = window.MB, A = window.MBApp;

  /* Routes are hashes: #disks, #disk/<id>, #job/<id>, … ; detail routes
     belong to an area of the sidebar. */
  var AREA = { sources: 'sources', 'source-new': 'sources', 'location-new': 'sources', 'job-new': 'jobs', 'job-edit': 'jobs', agent: 'sources', disk: 'disks', storage: 'disks', 'storage-new': 'disks', 'storage-edit': 'disks', devices: 'disks', plug: 'disks', site: 'sites', job: 'jobs', source: 'jobs', repo: 'verification', snapshot: 'catalogue', copies: 'verification', reports: 'verification' };
  var PAGE_TITLES = { 'source-new': 'Add a source', 'location-new': 'Add a source', 'job-new': 'New backup job', 'job-edit': 'Edit backup job', 'storage-new': 'Add storage', 'storage-edit': 'Change storage', devices: 'Devices & allow-rules', agent: 'Agent', plug: 'Plug-in assistant', site: 'Linked hub', copies: 'Copies of every backup job', reports: 'Reports' };
  var TITLES = { overview: 'Overview', disks: 'Disks & storage', sources: 'Sources', jobs: 'Backup jobs', schedules: 'Schedules & policies', verification: 'Verification', catalogue: 'Storage catalogue', sites: 'Sites & federation', logs: 'Activity logs', notifications: 'Notifications', settings: 'Settings', more: 'More' };
  /* A page that fails to draw says so in its place; the menu and the other
     pages keep working. Going to another page clears it. */
  function Boundary(props) { R.Component.call(this, props); this.state = { err: null }; }
  Boundary.prototype = Object.create(R.Component.prototype);
  Boundary.prototype.constructor = Boundary;
  Boundary.getDerivedStateFromError = function (e) { return { err: e }; };
  Boundary.prototype.componentDidUpdate = function (prev) { if (prev.where !== this.props.where && this.state.err) this.setState({ err: null }); };
  Boundary.prototype.render = function () {
    if (!this.state.err) return this.props.children;
    return h(MB.BentoGrid, null, h(MB.BentoCard, { span: 12, icon: 'info', title: 'This page could not be shown', state: 'empty', stateTitle: 'Something went wrong on this page',
      stateText: 'The rest of MagpieBox still works: choose another page from the menu, or reload. Details for a bug report: ' + String((this.state.err && this.state.err.message) || this.state.err) }));
  };
  function route() {
    var parts = (location.hash || '#overview').slice(1).split('/');
    var page = parts[0] || 'overview', id = parts.slice(1).join('/') || null;
    /* Sections that became tabs keep their old addresses. */
    var ALIAS = { copies: ['verification', 'copies'], reports: ['verification', 'reports'], devices: ['disks', 'devices'] };
    if (ALIAS[page] && !id) { id = ALIAS[page][1]; page = ALIAS[page][0]; }
    if (page === 'plug' && !id) { page = 'disks'; id = 'plug'; }
    return { page: page, id: id, area: AREA[page] || page };
  }

  var CORE = ['/status', '/backup/status', '/destinations', '/jobs?limit=300', '/repositories', '/plug-requests', '/backup-jobs', '/sources', '/schedules', '/events?limit=200', '/snapshots', '/agents', '/hypervisors', '/databases', '/assurance/copies', '/peers', '/updates', '/devices', '/system/tools'];

  /* Every check the hub can make from the data it has; nothing is guessed. */
  function evaluate(d) {
    var issues = [], subsystems = [], now = Date.now();
    var status = d['/status'], engine = d['/backup/status'], dests = d['/destinations'] || [];
    var jobs = d['/jobs?limit=300'] || [], events = d['/events?limit=200'] || [];
    var plugs = (d['/plug-requests'] || []).filter(function (p) { return p.state === 'open'; });
    var byId = A.index(dests);

    /* A newer release, or a withdrawn one running here (ADR-013 B). */
    var tl = d['/system/tools'];
    if (tl && tl.missing) issues.push({ severity: 'warning', title: tl.missing + (tl.missing === 1 ? ' program MagpieBox uses is' : ' programs MagpieBox uses are') + ' missing on this hub', detail: tl.tools.filter(function (x) { return !x.path; }).map(function (x) { return x.program; }).join(', ') + '. Install them again: ' + tl.repair, action: { label: 'See tools', href: '#settings/about' } });
    var up = d['/updates'], last = up && up.last;
    if (last && last.ours_withdrawn) issues.push({ severity: 'warning', title: 'MagpieBox ' + up.current + ' was withdrawn', detail: last.ours_withdrawn, action: { label: 'Updates', href: '#settings/updates' } });
    if (last && last.offer) issues.push({ severity: last.offer.security ? 'warning' : 'info', title: 'MagpieBox ' + last.offer.version + ' is available', detail: last.offer.security ? 'Security fix: ' + last.offer.security : 'This hub runs ' + up.current + '. Upgrade with ' + up.command + '.', action: { label: 'What’s new', href: '#settings/updates' } });
    if (status.vault !== 'unlocked') issues.push({ severity: 'error', title: 'The vault is locked', detail: 'Backups and restores cannot read their keys until it is unlocked.', action: { label: 'Unlock', href: '#settings/vault' } });
    if (!engine.available) issues.push({ severity: 'error', title: 'restic is not usable', detail: engine.error || 'restic was not found', action: { label: 'Settings', href: '#settings' } });
    dests.forEach(function (x) {
      var name = A.destName(x);
      if (x.state === 'retired') return;
      if (x.state === 'quarantine') issues.push({ severity: 'error', title: name + ' is quarantined', detail: x.health_detail || 'Identity mismatch, SMART failure or failed check; nothing is written to it.', action: { label: 'Inspect', href: '#disk/' + x.id } });
      else if (x.state === 'new' || x.state === 'unknown_foreign') issues.push({ severity: 'warning', title: 'New disk waiting for approval', detail: (x.model || 'Disk') + ' · ' + (x.serial || 'no serial') + ' · ' + A.bytes(x.size_bytes), action: { label: 'Review', href: '#disk/' + x.id } });
      else if (x.health === 'failing') issues.push({ severity: 'error', title: name + ' is failing', detail: x.health_detail || 'SMART reports a failing disk', action: { label: 'Inspect', href: '#disk/' + x.id } });
      else if (x.health === 'warning' && x.class === 'online') {
        var why = events.filter(function (e) { return e.type === 'destination.unreachable' && e.payload && e.payload.destination_id === x.id; }).pop();
        issues.push({ severity: 'warning', title: name + ' is unreachable', detail: (why && why.body) || 'The last connection attempt failed.', action: { label: 'Test', href: '#storage/' + x.id } });
      } else if (x.health === 'warning') issues.push({ severity: 'warning', title: name + ' needs attention', detail: x.health_detail || 'SMART warning', action: { label: 'Inspect', href: '#disk/' + x.id } });
    });
    /* A failure stays an issue until a later run of the same source to the
       same destination succeeds, or someone dismisses it. */
    var seen = {};
    jobs.forEach(function (j) {
      if (j.kind !== 'backup') return;
      var k = j.source_id + '>' + j.destination_id;
      if (seen[k]) return;
      if (['succeeded', 'failed', 'partial', 'missed'].indexOf(j.state) < 0) return;
      seen[k] = true;
      if (j.state === 'succeeded' || j.dismissed_at) return;
      var age = now - new Date(j.finished_at || j.created_at).getTime();
      if (age > 7 * 864e5) return;
      var src = A.index(d['/backup-jobs'])[j.source_id];
      issues.push({ severity: j.state === 'failed' ? 'error' : 'warning', title: 'Backup ' + j.state + ': ' + (src ? src.name : 'source') + ' → ' + A.destName(byId[j.destination_id]), detail: j.error || A.ago(j.finished_at), action: { label: 'Open job', href: '#job/' + j.id }, dismiss: j.id });
    });
    /* Disks plugged in right now that MagpieBox does not use yet: a new
       one waits for approval, one on a port no rule allows is otherwise
       only listed under Devices, one it could not read needs a look. */
    var flagged = {};
    issues.forEach(function (i) { var m = /^#disk\/(.+)$/.exec(i.action.href); if (m) flagged[m[1]] = true; });
    (d['/devices'] || []).forEach(function (x) {
      var dv = x.device || {}, what = (dv.model || 'Disk') + ' · ' + (dv.serial || 'no serial') + ' · ' + A.bytes(dv.size_bytes);
      if (x.disk_id && flagged[x.disk_id]) return;
      if (x.status === 'new') issues.push({ severity: 'warning', title: 'New disk waiting for approval', detail: what, action: { label: 'Review', href: '#disk/' + x.disk_id } });
      else if (x.status === 'foreign') issues.push({ severity: 'info', title: 'Disk with existing data plugged in', detail: what + ' · not touched until an admin chooses a folder on it or approves erasing it', action: { label: 'Review', href: '#disk/' + x.disk_id } });
      else if (x.status === 'not_allowed') issues.push({ severity: 'warning', title: 'USB disk plugged in but not allowed', detail: what + (dv.usb_port ? ' · USB port ' + dv.usb_port : '') + ' · allow its port or model to use it', action: { label: 'Devices', href: '#disks/devices' } });
      else if (x.status === 'error') issues.push({ severity: 'error', title: 'Could not read a plugged-in disk', detail: what + ' · ' + (x.message || 'read error') + ' · MagpieBox tries again every few minutes', action: { label: 'Devices', href: '#disks/devices' } });
      else if (x.status === 'hardware_changed') issues.push({ severity: 'warning', title: 'A known disk came back in different hardware', detail: what, action: { label: 'Review', href: x.disk_id ? '#disk/' + x.disk_id : '#disks/devices' } });
    });
    plugs.forEach(function (p) {
      issues.push({ severity: 'info', title: 'Plug in ' + A.destName(byId[p.destination_id]), detail: p.reason + ' · window ends ' + A.dateTime(p.window_end), action: { label: 'Open disk', href: '#disk/' + p.destination_id } });
    });
    if (status.failed_deliveries > 0) issues.push({ severity: 'warning', title: status.failed_deliveries + ' notification deliveries failed', detail: 'Check the channel settings and the delivery log.', action: { label: 'Delivery log', href: '#notifications' } });

    var online = dests.filter(function (x) { return x.class === 'online' && x.enabled; });
    var unreachable = online.filter(function (x) { return x.health === 'warning'; }).length;
    subsystems.push({ name: 'Hub API', state: 'healthy', detail: 'up ' + A.span(status.uptime_seconds * 1000) });
    subsystems.push({ name: 'Vault', state: status.vault === 'unlocked' ? 'healthy' : 'down', label: status.vault === 'unlocked' ? 'Unlocked' : 'Locked', detail: (status.vault_mode || '').replace('_', ' ') });
    subsystems.push({ name: 'restic', state: engine.available ? 'healthy' : 'down', detail: engine.restic_version || 'missing' });
    subsystems.push({ name: 'Online storage', state: unreachable ? 'degraded' : 'healthy', detail: online.length ? (online.length - unreachable) + ' of ' + online.length + ' reachable' : 'none added' });
    /* The service's own memory and its soft limit (MemoryHigh=); the file
       cache charged to it is evicted first and is not counted as use. */
    var mem = status.memory;
    if (mem) {
      var near = mem.limit_bytes && mem.program_bytes * 10 >= mem.limit_bytes * 8;
      subsystems.push({ name: 'Memory', state: near ? 'degraded' : 'healthy', label: A.bytes(mem.program_bytes),
        detail: (mem.limit_bytes ? 'limit ' + A.bytes(mem.limit_bytes) : 'no limit') + ' · cache ' + A.bytes(mem.cache_bytes) });
      if (near) issues.push({ severity: 'warning', title: 'The hub is near its memory limit', detail: 'Its programs use ' + A.bytes(mem.program_bytes) + ' of ' + A.bytes(mem.limit_bytes) + '; past the limit backups slow down. Raise it: systemctl edit mb-hub, add [Service] and MemoryHigh=4G, then restart mb-hub.', action: { label: 'How', href: '#settings/about' } });
    }
    subsystems.push({ name: 'Notifier', state: status.failed_deliveries ? 'degraded' : 'healthy', detail: status.pending_deliveries + ' pending · ' + status.failed_deliveries + ' failed' });
    var peers = (d['/peers'] || []).filter(function (x) { return x.state === 'active'; });
    var stale = peers.filter(function (x) { return x.stale; });
    var paused = peers.filter(function (x) { return x.paused; });
    subsystems.push(peers.length
      ? { name: 'Federation', state: stale.length || paused.length ? 'degraded' : 'healthy', detail: paused.length ? paused.length + ' of ' + peers.length + ' links paused (versions do not fit)' : stale.length ? stale.length + ' of ' + peers.length + ' linked hubs unreachable' : peers.length + (peers.length === 1 ? ' linked hub' : ' linked hubs') }
      : { name: 'Federation', state: 'unknown', label: 'Not linked', detail: 'no linked hubs' });
    paused.forEach(function (x) { issues.push({ severity: 'warning', title: 'The link with ' + x.name + ' is paused', detail: x.paused + '. It resumes by itself after the upgrade.', action: { label: 'Open', href: '#site/' + x.id } }); });
    stale.forEach(function (x) { issues.push({ severity: 'warning', title: x.name + ' cannot be reached', detail: x.last_error || 'The link is stale.', action: { label: 'Open', href: '#site/' + x.id } }); });
    (d['/assurance/copies'] || []).filter(function (j) { return j.status === 'not_met' && j.enabled; }).forEach(function (j) {
      issues.push({ severity: 'warning', title: j.job + ' has too few good copies', detail: j.missing.join(', ') + ' (rule: ' + j.rule_text + ')', action: { label: 'Copies', href: '#copies' } });
    });

    /* Most serious first; the order they were found in otherwise. */
    var rank = { error: 0, warning: 1, info: 2 };
    issues = issues.map(function (x, i) { return [x, i]; }).sort(function (a, b) { return (rank[a[0].severity] - rank[b[0].severity]) || a[1] - b[1]; }).map(function (x) { return x[0]; });
    var errors = issues.filter(function (i) { return i.severity === 'error'; }).length;
    var warnings = issues.filter(function (i) { return i.severity === 'warning'; }).length;
    var state = (status.vault !== 'unlocked' || !engine.available) ? 'down' : (errors || warnings) ? 'degraded' : 'healthy';
    var n = errors + warnings;
    return {
      status: state, issues: issues, subsystems: subsystems,
      verdict: n ? n + (n === 1 ? ' issue needs' : ' issues need') + ' attention' : 'All checks passing',
      detail: n ? n + (n === 1 ? ' issue' : ' issues') : 'ok'
    };
  }

  function Shell(p) {
    var core = p.core, rt = p.route, me = A.me();
    var th = R.useState(function () { try { return localStorage.getItem('mb-theme'); } catch (e) { return null; } }), theme = th[0], setTheme = th[1];
    R.useEffect(function () { if (theme) document.documentElement.setAttribute('data-theme', theme); }, [theme]);
    var effective = theme || (window.matchMedia && window.matchMedia('(prefers-color-scheme: light)').matches ? 'light' : 'dark');
    function toggle() {
      var n = effective === 'dark' ? 'light' : 'dark';
      try { localStorage.setItem('mb-theme', n); } catch (e) { /* per-viewer convenience only */ }
      setTheme(n);
    }
    var d = core.data, ev = d ? evaluate(d) : null;
    var status = d && d['/status'];
    var site = status ? status.site_name : '…';
    var name = me.user ? me.user.username : me.actor;
    var counts = {};
    if (ev) {
      var dIssues = ev.issues.filter(function (i) { return /^#(disks?|storage)\//.test(i.action.href) && i.severity !== 'info'; }).length;
      var jIssues = ev.issues.filter(function (i) { return /^#job\//.test(i.action.href); }).length;
      if (dIssues) counts.disks = { n: dIssues, tone: 'warning', label: dIssues + ' need attention' };
      if (jIssues) counts.jobs = { n: jIssues, tone: 'danger', label: jIssues + ' failed or partial' };
    }
    var notes = d ? (d['/events?limit=200'] || []).filter(function (e) { return e.severity !== 'info'; }).slice(-6).reverse().map(function (e) {
      return { severity: A.eventSeverity(e), title: e.title, time: A.ago(e.created_at), href: '#logs' };
    }) : [];
    var Page = window.MBPages[rt.page] || window.MBPages.notFound;
    /* key: the shell keeps its hub selection in state, so remount once the site name is known. */
    return h(MB.AppShell, {
      key: site, active: rt.area, title: p.title || PAGE_TITLES[rt.page] || TITLES[rt.area] || 'MagpieBox', crumbs: [site],
      sites: [{ name: site, state: 'local', short: 'this hub', detail: 'local' }],
      health: ev ? { state: ev.status, detail: ev.detail } : { state: 'unknown', detail: '…' },
      notifications: notes, counts: counts,
      user: { name: name, initials: (name || '?').slice(0, 2).toUpperCase(), role: (me.effective_role || '') + ' · ' + site },
      theme: effective, onToggleTheme: toggle,
      topExtra: window.MBHelp ? h('a', { className: 'app-top-help', href: window.MBHelp.url(rt, status && status.version), target: '_blank', rel: 'noopener', 'aria-label': 'Help for this page', title: 'How this page works, step by step (opens the MagpieBox help)' },
        h(MB.Icon, { name: 'help-circle', size: 15 }), h('span', { className: 'hide-sm' }, 'Help')) : null,
      version: status ? 'magpiebox ' + status.version + ' · restic ' + ((d['/backup/status'] || {}).restic_version || '—') : ''
    }, h(Boundary, { where: rt.page + '/' + (rt.id || '') }, h(Page, { core: core, health: ev, route: rt, shell: { counts: counts, theme: effective, onToggleTheme: toggle, version: status ? status.version : '' } })));
  }

  function App() {
    var rs = R.useState(route), rt = rs[0], setRt = rs[1];
    R.useEffect(function () {
      function f() {
        if (location.hash === '#signout') { signOut(); return; }
        if (location.hash === '#health') { location.hash = 'overview'; return; }
        setRt(route()); window.scrollTo(0, 0);
      }
      window.addEventListener('hashchange', f);
      return function () { window.removeEventListener('hashchange', f); };
    }, []);
    var core = A.useLoad(CORE);
    return h(Shell, { core: core, route: rt });
  }

  function signOut() {
    var f = document.createElement('form');
    f.method = 'post'; f.action = '/logout';
    var i = document.createElement('input');
    i.type = 'hidden'; i.name = 'csrf'; i.value = A.me().csrf || '';
    f.appendChild(i); document.body.appendChild(f); f.submit();
  }

  window.MBPages.notFound = function () {
    return h(MB.BentoGrid, null, h(MB.BentoCard, { span: 12, icon: 'info', title: 'Not found', state: 'empty', stateTitle: 'This page does not exist', stateText: 'Pick an area from the menu.',
      stateAction: h('a', { className: 'mb-btn mb-btn-secondary', href: '#overview' }, 'Overview') }));
  };
  /* "More" in the phone's bottom bar: the areas the bar has no room for
     (it shows Overview, Disks, Jobs and Activity),
     and what the top bar hides on a phone (theme, health, sign out). */
  var MORE = [
    ['sources', 'box', 'Sources', 'What is backed up: machines, databases, hypervisors, storage'],
    ['schedules', 'calendar', 'Schedules & policies', 'When jobs run, what is kept'],
    ['verification', 'shield-check', 'Verification', 'Read-back, copies, drills, reports'],
    ['catalogue', 'catalogue', 'Storage catalogue', 'Snapshots, find a file, restore'],
    ['sites', 'sites', 'Sites & federation', 'Linked hubs and approvals'],
    ['notifications', 'bell', 'Notifications', 'Channels, routes, heartbeat'],
    ['settings', 'settings', 'Settings', 'Account, users, vault, Recovery Kit']
  ];
  window.MBPages.more = function (p) {
    var sh = p.shell || {}, ev = p.health, counts = sh.counts || {};
    return h(MB.BentoGrid, null,
      h('nav', { className: 'mb-span-12 app-more', 'aria-label': 'All areas' }, MORE.map(function (m) {
        var c = counts[m[0]];
        return h('a', { key: m[0], href: '#' + m[0], className: 'app-more-item' },
          h('span', { className: 'app-tile-icon' }, h(MB.Icon, { name: m[1], size: 20 })),
          h('span', { className: 'app-more-text' }, h('b', null, m[2]), h('small', null, m[3])),
          c ? h('span', { className: 'app-tab-count is-' + (c.tone || 'info'), 'aria-label': c.label }, c.n) : null,
          h(MB.Icon, { name: 'chevron-right', size: 16 }));
      })),
      h(MB.BentoCard, { span: 12, icon: 'settings', title: 'You and this hub' },
        h(A.Kv, { items: { 'Hub health': ev ? h('a', { href: '#overview' }, ev.verdict) : '…', 'Signed in as': (A.me().user || {}).username || A.me().actor, 'Version': sh.version || '—' } }),
        h('div', { className: 'app-actions' },
          sh.onToggleTheme ? h(MB.Button, { icon: sh.theme === 'light' ? 'moon' : 'sun', onClick: sh.onToggleTheme }, sh.theme === 'light' ? 'Dark theme' : 'Light theme') : null,
          h('a', { className: 'mb-btn mb-btn-secondary', href: '#signout' }, h(MB.Icon, { name: 'logout', size: 15 }), 'Sign out'))));
  };
  window.MBApp.evaluate = evaluate;

  A.loadMe().then(function () {
    A.startStream();
    window.ReactDOM.createRoot(document.getElementById('root')).render(h(App));
  }, function (e) {
    document.getElementById('root').textContent = 'MagpieBox could not start: ' + e.message;
  });
})();
