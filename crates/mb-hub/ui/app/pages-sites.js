/* Sites & federation (ADR-010): this hub and the hubs linked with it —
   pairing with a code both admins compare, the two kinds of link, and what
   each linked hub may see and use here. */
(function () {
  'use strict';
  var R = window.React, h = R.createElement, F = R.Fragment, MB = window.MB, A = window.MBApp;
  function post(path, body) { return A.api(path, { method: 'POST', body: body || {} }); }

  var KINDS = [
    ['organisation', 'Same organisation', 'Sites of one backup system (e.g. head office, branch, data centre). Each hub sees the other’s disks, jobs and snapshots read-only and may back up to all its destinations except the ones you exclude.'],
    ['partner', 'Partner', 'A separate organisation sharing some storage with you. It sees only the destinations you share with it (each with a space quota) and the backups it made there itself; it cannot read anything else.']
  ];
  var KIND_WORD = { organisation: 'same organisation', partner: 'partner' };
  var LEVELS = [['read', 'Read: see only'], ['operate', 'Operate: also run, verify and eject here'], ['admin', 'Admin: also change settings here']];

  function siteState(p) {
    if (p.state !== 'active') return 'stale';
    if (p.paused) return 'stale';
    return p.stale ? (p.last_error ? 'lost' : 'stale') : 'connected';
  }
  function stateText(p) {
    if (p.state === 'outgoing') return 'waiting for you to confirm the code';
    if (p.state === 'confirmed') return 'waiting for ' + p.name + '’s admin';
    if (p.state === 'incoming') return 'asks to link: confirm the code';
    if (p.state === 'approved') return 'approved, waiting for ' + p.name + ' to finish';
    if (p.paused) return 'Paused: ' + p.paused;
    if (p.last_error) return p.last_error;
    return p.last_seen_at ? 'seen ' + A.ago(p.last_seen_at) : 'not synced yet';
  }

  /* What a linked hub may use here: the destinations, with quotas. */
  function Shares(p) {
    var f = p.form, v = f.v, dests = p.dests, partner = p.kind === 'partner';
    if (!dests.length) return h('p', { className: 'mb-t3' }, 'This hub has no destinations yet.');
    return h('div', { className: 'app-form' },
      h('div', { className: 'mb-eyebrow' }, partner ? 'Shared with ' + p.name : 'Usable by ' + p.name),
      dests.map(function (d) {
        var on = !!v['d_' + d.id];
        return h('div', { key: d.id, className: 'app-share' },
          h(A.Check, { label: A.destName(d), hint: d.class === 'online' ? A.kindLabel(d) : 'USB disk · ' + A.bytes(d.size_bytes, 0), bind: f.check('d_' + d.id) }),
          on && partner ? h('div', { className: 'app-grid2' },
            h(A.Field, { label: 'Space it may use (GB)', type: 'number', bind: f.bind('q_' + d.id), help: 'Its backups here may not grow beyond this; the next backup that would is refused, and its hub is told why.' }),
            h(A.Field, { label: 'Only between (optional)', placeholder: '22:00-06:00', bind: f.bind('h_' + d.id), help: 'Hours in this hub’s time zone when its backups may run here, e.g. at night. Empty: any time.' })) : null);
      }));
  }
  function sharesBody(v, dests, kind) {
    // Organisation links store the excluded ones; partners the shared ones.
    return dests.filter(function (d) { return kind === 'partner' ? v['d_' + d.id] : !v['d_' + d.id]; }).map(function (d) {
      var q = String(v['q_' + d.id] || '').trim(), hrs = String(v['h_' + d.id] || '').trim();
      return { destination_id: d.id, quota_bytes: kind === 'partner' && q ? Math.round(Number(q) * 1e9) : null, hours: hrs || null };
    });
  }
  function shareForm(peer, dests) {
    var v = { level: peer.level || 'read', allow_destructive: !!peer.allow_destructive }, by = {};
    (peer.shares || []).forEach(function (s) { by[s.destination_id] = s; });
    dests.forEach(function (d) {
      var s = by[d.id];
      v['d_' + d.id] = peer.kind === 'partner' ? !!s : !s;
      v['q_' + d.id] = s && s.quota_bytes ? String(Math.round(s.quota_bytes / 1e9)) : '';
      v['h_' + d.id] = s && s.hours ? s.hours : '';
    });
    return v;
  }

  /* Settings of a link: what it may do and use here. */
  function LinkSettings(p) {
    var peer = p.peer, dests = p.dests, f = A.useForm(shareForm(peer, dests)), v = f.v, org = peer.kind === 'organisation';
    return h(A.FormDialog, { title: (p.confirming ? 'Confirm the link with ' : 'What ') + peer.name + (p.confirming ? '' : ' may use here'), icon: 'link', width: 640, onClose: p.onClose,
      submitLabel: p.confirming ? 'The code matches: link' : 'Save',
      description: p.confirming ? h(F, null, 'Compare this code with the one shown on ', h('b', null, peer.name), ' (', peer.url, '). Link only if they are the same: a different code means something between the two hubs is not what it claims.') : KINDS.filter(function (k) { return k[0] === peer.kind; })[0][2],
      onSubmit: function () {
        var body = { shares: sharesBody(v, dests, peer.kind) };
        if (org) { body.level = v.level; body.allow_destructive = !!v.allow_destructive; }
        return p.confirming ? post('/peers/' + peer.id + '/confirm', body) : A.api('/peers/' + peer.id, { method: 'PUT', body: body });
      }, onDone: p.onDone },
      p.confirming ? h('div', { className: 'app-code', 'aria-label': 'Pairing code' }, peer.code) : null,
      p.confirming && peer.clock_skew_ms != null && Math.abs(peer.clock_skew_ms) > 120000 ? h(MB.Alert, { tone: 'warning', title: 'The clocks differ by ' + A.span(Math.abs(peer.clock_skew_ms)) }, 'Set both hubs to use NTP; schedules and snapshot times compare badly otherwise.') : null,
      h(A.Kv, { items: { Hub: peer.name, Address: peer.url, Kind: KIND_WORD[peer.kind] || peer.kind, Key: peer.pin || 'none (plain HTTP)' } }),
      org ? h(F, null,
        h(A.Field, { label: 'What it may do here', bind: f.bind('level'), options: LEVELS, help: 'It always sees this hub read-only. Operate lets it start backups, verify and eject disks here; admin also lets it change settings here.' }),
        h(A.Check, { label: 'Allow destructive actions', hint: 'Deleting snapshots, formatting disks, changing keys; each still needs a confirmation by an admin here.', bind: f.check('allow_destructive') })) : null,
      h(Shares, { form: f, dests: dests, kind: peer.kind, name: peer.name }));
  }

  /* Link another hub: its address, the kind, how it reaches us. */
  function PairDialog(p) {
    var f = A.useForm({ url: 'https://', kind: 'organisation', our_url: location.origin, network: '' }), v = f.v;
    var sc = A.useAction(), rs = R.useState(null), found = rs[0], setFound = rs[1];
    function find() {
      setFound(null);
      sc.run(post('/peers/scan', v.network.trim() ? { network: v.network.trim() } : {}).then(setFound));
    }
    return h(A.FormDialog, { title: 'Link another hub', icon: 'link', width: 600, onClose: p.onClose, submitLabel: 'Contact it',
      description: 'This hub contacts the other one and both show the same code. Each admin compares it and confirms on their own hub; only then are the two linked. Nothing is shared before that.',
      onSubmit: function () { return post('/peers', { url: v.url.trim(), kind: v.kind, our_url: v.our_url.trim() }); }, onDone: p.onDone },
      h(A.Field, { label: 'The other hub’s address', placeholder: 'https://backup.branch.lan:8443', bind: f.bind('url'), help: 'The address you open its web interface with. It must be reachable from this hub, and this hub from it (through your VPN or site-to-site tunnel).' }),
      h('div', { className: 'app-find' },
        h(A.Field, { label: 'Find hubs on (optional)', placeholder: 'this hub’s own networks, or e.g. 10.20.0.0/24', bind: f.bind('network'),
          help: 'Tries this hub’s port on every address of the network (at most a /24) and lists the MagpieBox hubs that answer. It only suggests: nothing is linked until both admins confirm the code.' }),
        h(MB.Button, { icon: 'search', onClick: find, disabled: sc.state.busy }, sc.state.busy ? 'Looking…' : 'Find hubs')),
      h(A.ActionResult, { action: sc }),
      found ? (found.found.length ? h('ul', { className: 'app-plug-list' }, found.found.map(function (x) {
        return h('li', { key: x.site_id }, h(MB.Button, { size: 'sm', icon: 'link', disabled: x.known, onClick: function () { f.put('url', x.url); } }, x.known ? 'Linked already' : 'Use'),
          h('b', null, x.name), h('span', { className: 'mb-t3' }, x.url + ' · v' + x.version));
      })) : h('p', { className: 'mb-hint' }, 'No hub answered on ' + found.networks.join(', ') + ' (' + found.tried + ' addresses tried).')) : null,
      h('div', { className: 'app-kinds', role: 'radiogroup', 'aria-label': 'Kind of link' }, KINDS.map(function (k) {
        return h('button', { key: k[0], type: 'button', role: 'radio', 'aria-checked': String(v.kind === k[0]), className: 'app-kind', 'aria-pressed': String(v.kind === k[0]), onClick: function () { f.put('kind', k[0]); } },
          h('b', null, k[1]), h('small', null, k[2]));
      })),
      h(A.Field, { label: 'This hub’s address, as the other one reaches it', bind: f.bind('our_url'), help: 'The other hub calls this one back with it. Set [peers] public_url in the configuration to fill it in for you.' }));
  }

  // Renaming this site (admin): shown in the UI, notifications, disk
  // labels, the Recovery Kit and to linked hubs at their next sync.
  function SiteNameDialog(p) {
    var f = A.useForm({ name: p.name }), v = f.v;
    return h(A.FormDialog, { title: 'Rename this site', icon: 'server', width: 520, onClose: p.onClose, submitLabel: 'Rename',
      description: 'What people call this hub. It is shown here, in every notification, on disk labels printed from now on, in the Recovery Kit and to linked hubs (at their next sync). Backups, links and certificates are not affected.',
      onSubmit: function () { return A.api('/settings/site', { method: 'PUT', body: { name: v.name } }); }, onDone: p.onDone },
      h(A.Field, { label: 'Site name', bind: f.bind('name'), maxLength: 64, autoFocus: true, help: 'For example “Head office” or “Home”. 1 to 64 characters.' }));
  }
  window.MBSiteNameDialog = SiteNameDialog;

  window.MBPages.sites = function Sites(p) {
    var core = p.core, load = A.useLoad(['/peers']), dlg = A.useDialog(), act = A.useAction();
    var tab = ['links', 'approvals', 'hub'].indexOf(p.route.id) >= 0 ? p.route.id : 'links';
    if (!core.data) return h(MB.BentoGrid, null, h(MB.BentoCard, Object.assign({ span: 12, title: 'Sites' }, A.cardState(core))));
    var st = core.data['/status'], peers = (load.data && load.data['/peers']) || [], admin = A.can('admin');
    var dests = (core.data['/destinations'] || []).filter(function (d) { return d.state !== 'retired' && d.state !== 'lost' && d.kind !== 'peer' && (d.class === 'online' || d.seq_number); });
    var active = peers.filter(function (x) { return x.state === 'active'; });
    var incoming = peers.filter(function (x) { return x.state === 'incoming'; });
    var outgoing = peers.filter(function (x) { return x.state === 'outgoing'; });
    function done() { dlg.close(); load.reload(); }
    var o = dlg.open || {};
    var sites = [{ name: st.site_name, state: 'local', short: 'v' + st.version, detail: 'this hub' }].concat(peers.map(function (x) {
      return { name: x.name, state: siteState(x), short: KIND_WORD[x.kind], detail: stateText(x) };
    }));
    var stale = active.filter(function (x) { return x.stale; });
    return h(MB.BentoGrid, null,
      h(A.Tiles, null,
        h(A.Tile, { href: '#sites/links', ring: active.length ? (active.length - stale.length) / active.length : 0, ringLabel: (active.length - stale.length) + ' of ' + active.length + ' linked hubs reachable', tone: stale.length ? 'warning' : 'good', value: (active.length - stale.length) + ' / ' + active.length, label: 'Linked hubs reachable', sub: active.length ? active.filter(function (x) { return x.kind === 'partner'; }).length + ' partner · ' + active.filter(function (x) { return x.kind !== 'partner'; }).length + ' same organisation' : 'no links yet' }),
        h(A.Tile, { href: '#sites/links', icon: stale.length ? 'disconnect' : 'connected', tone: stale.length ? 'warning' : 'good', value: String(stale.length), label: 'Cannot be reached', sub: stale.length ? stale.map(function (x) { return x.name; }).join(', ') : 'all links fresh' }),
        h(A.Tile, { href: '#sites/links', icon: 'link', tone: incoming.length + outgoing.length ? 'info' : null, value: String(incoming.length + outgoing.length), label: 'Pairings in progress', sub: incoming.length ? incoming.length + ' waiting for you' : 'compare the code on both hubs' }),
        h(A.Tile, { href: '#sites/hub', icon: 'server', value: st.site_name, label: 'This hub', sub: 'MagpieBox ' + st.version })),
      h(A.Tabs, { base: 'sites', active: tab, label: 'Sites sections', tabs: [
        { id: 'links', label: 'Linked hubs', icon: 'sites', count: stale.length ? String(stale.length) : null, tone: 'warning', countLabel: 'unreachable' },
        admin ? { id: 'approvals', label: 'Approvals', icon: 'shield-check' } : null,
        { id: 'hub', label: 'This hub', icon: 'server' }] }),
      h('div', { className: 'mb-span-12' }, h(A.ActionResult, { action: act })),
      incoming.map(function (x) {
        return h('div', { key: x.id, className: 'mb-span-12' }, h(MB.Alert, { tone: 'warning', title: x.name + ' asks to link with this hub (' + KIND_WORD[x.kind] + ')' },
          'From ', h('code', null, x.url), '. Its code: ', h('b', { className: 'mb-mono' }, x.code), '. Approve only if its admin sees the same code. ',
          admin ? h('span', { className: 'mb-row', style: { marginTop: 8 } },
            h(MB.Button, { size: 'sm', variant: 'primary', icon: 'check', onClick: function () { dlg.show({ confirm: x }); } }, 'Compare and approve…'),
            h(MB.Button, { size: 'sm', variant: 'ghost', icon: 'x', onClick: function () { act.run(A.api('/peers/' + x.id, { method: 'DELETE' }).then(load.reload), 'Request refused'); } }, 'Refuse')) : null));
      }),
      outgoing.map(function (x) {
        return h('div', { key: x.id, className: 'mb-span-12' }, h(MB.Alert, { tone: 'info', title: 'Linking with ' + x.name + ': compare the code' },
          'This hub shows ', h('b', { className: 'mb-mono' }, x.code), '; ', x.name, ' shows its own under Sites. If they match, confirm here, and its admin confirms there. ',
          admin ? h(MB.Button, { size: 'sm', variant: 'primary', icon: 'check', onClick: function () { dlg.show({ confirm: x }); } }, 'Compare and confirm…') : null));
      }),
      tab === 'approvals' && admin ? h(Approvals, { showEmpty: true }) : null,
      tab === 'links' ? h(MB.BentoCard, { span: 5, icon: 'sites', title: 'Sites', meta: (active.length + 1) + ' hub' + (active.length ? 's' : '') },
        h('div', { className: sites.length < 2 ? 'app-topo-solo' : null }, h(MB.SiteTopology, { sites: sites }))) : null,
      tab === 'links' ? h(MB.BentoCard, Object.assign({ span: 7, flush: true, icon: 'link', title: 'Linked hubs', meta: 'each hub works on its own; links add views and storage',
        actions: admin ? h(MB.Button, { size: 'sm', variant: 'primary', icon: 'plus-circle', onClick: function () { dlg.show({ pair: true }); } }, 'Link another hub') : null }, A.cardState(load)),
        load.data ? h(A.Table, { cols: ['Hub', 'Kind', 'State', 'May use here', ''], empty: 'No linked hubs. Link another MagpieBox hub to see its disks here and keep copies at more than one site.', rows: peers.map(function (x) {
          var uses = x.kind === 'partner' ? (x.shares.length ? x.shares.map(function (s) { var d = dests.filter(function (y) { return y.id === s.destination_id; })[0]; return A.destName(d) + (s.quota_bytes ? ' (' + A.bytes(s.quota_bytes, 0) + ')' : ''); }).join(', ') : 'nothing yet')
            : x.shares.length ? 'all but ' + x.shares.length : 'all destinations';
          return h('tr', { key: x.id },
            h('td', null, x.state === 'active' ? h('a', { href: '#site/' + x.id }, h('b', null, x.name)) : h('b', null, x.name), h('div', { className: 'mb-t3' }, x.url + (x.version ? ' · v' + x.version : ''))),
            h('td', null, KIND_WORD[x.kind], x.kind === 'organisation' ? h('div', { className: 'mb-t3' }, x.level + (x.allow_destructive ? ' · destructive allowed' : '')) : null),
            h('td', null, h(MB.Badge, { kind: 'site', state: siteState(x), label: x.state !== 'active' ? 'Pairing' : x.paused ? 'Paused' : undefined }), h('div', { className: 'mb-t3' }, stateText(x))),
            h('td', { className: 'mb-t2' }, x.state === 'active' ? uses : '—'),
            h('td', { className: 'r' }, admin ? h('div', { className: 'mb-row', style: { justifyContent: 'flex-end' } },
              x.state === 'active' ? h(MB.Button, { size: 'sm', variant: 'ghost', icon: 'refresh', onClick: function () { act.run(post('/peers/' + x.id + '/refresh').then(load.reload)); } }, 'Sync') : null,
              x.state === 'active' ? h(MB.Button, { size: 'sm', variant: 'ghost', icon: 'settings', onClick: function () { dlg.show({ settings: x }); } }, 'Settings') : null,
              h(MB.Button, { size: 'sm', variant: 'ghost', icon: 'trash', onClick: function () { dlg.show({ remove: x }); } }, 'Remove…')) : null));
        }) }) : null) : null,
      tab === 'hub' ? h(MB.BentoCard, { span: 12, icon: 'server', title: 'This hub', meta: st.site_name,
        actions: admin ? h(MB.Button, { size: 'sm', icon: 'settings', onClick: function () { dlg.show({ rename: true }); } }, 'Rename…') : null },
        h(A.Kv, { items: { 'Site name': st.site_name, 'Site id': st.site_id, Version: st.version, Uptime: A.span(st.uptime_seconds * 1000) } })) : null,
      o.rename ? h(SiteNameDialog, { name: st.site_name, onClose: dlg.close, onDone: function () { dlg.close(); core.reload(); } }) : null,
      o.pair ? h(PairDialog, { onClose: dlg.close, onDone: done }) : null,
      o.confirm ? h(LinkSettings, { peer: o.confirm, dests: dests, confirming: true, onClose: dlg.close, onDone: done }) : null,
      o.settings ? h(LinkSettings, { peer: o.settings, dests: dests, onClose: dlg.close, onDone: done }) : null,
      o.remove ? h(MB.ConfirmDialog, { icon: 'trash', title: 'Remove the link with ' + o.remove.name + '?', description: 'It can no longer see or use anything here, and you no longer see it. Backups it already stored here stay on the disks until you remove them. To link again, pair again with a new code.',
        details: { Hub: o.remove.name, Kind: KIND_WORD[o.remove.kind] }, confirmText: 'remove ' + o.remove.name, actionLabel: 'Remove link', onCancel: dlg.close,
        onConfirm: function () { var x = o.remove; dlg.close(); act.run(A.api('/peers/' + x.id, { method: 'DELETE' }).then(load.reload), 'Link removed'); } }) : null);
  };

  /* #site/<peer id>: one linked hub as this hub last saw it. */
  window.MBPages.site = function Site(p) {
    var stt = A.subTab(p.route, ['overview', 'jobs', 'events']), id = stt.id, tab = stt.tab, load = A.useLoad(['/peers/' + id + '/inventory']), act = A.useAction(), dlg = A.useDialog();
    var c = load.data && load.data['/peers/' + id + '/inventory'];
    if (!c) return h(MB.BentoGrid, null, h('div', { className: 'mb-span-12 app-back' }, h('a', { href: '#sites' }, '← Sites')), h(MB.BentoCard, Object.assign({ span: 12, title: 'Linked hub' }, A.cardState(load))));
    var peer = c.peer, inv = c.inventory || { destinations: [], jobs: [], runs: [], snapshots: [] };
    var org = peer.kind === 'organisation';
    var lv = { read: 0, operate: 1, admin: 2 }[inv.level] || 0, destructive = !!inv.allow_destructive;
    var canRun = org && lv >= 1 && A.can('operator'), canAdmin = org && lv >= 2 && A.can('admin');
    var o = dlg.open || {};
    function send(body, label) {
      return act.run(A.api('/peers/' + id + '/act', { method: 'POST', body: body }).then(function (a) { load.reload(); return a; }), label);
    }
    // The owner's own destinations (never a linked hub's).
    var own = inv.destinations.filter(function (d) { return d.kind !== 'peer'; });
    function btn(label, icon, onClick) { return h(MB.Button, { key: label, size: 'sm', variant: 'ghost', icon: icon, onClick: onClick, disabled: act.state.busy }, label); }
    var base = 'site/' + id;
    var running = inv.runs.filter(function (r) { return r.state === 'running' || r.state === 'ready'; }).length;
    var bad = inv.runs.filter(function (r) { return ['failed', 'partial', 'missed'].indexOf(r.state) >= 0; }).length;
    return h(MB.BentoGrid, null,
      h('div', { className: 'mb-span-12 app-back' }, h('a', { href: '#sites' }, '← Sites')),
      h(A.Tiles, null,
        h(A.Tile, { href: '#' + base, icon: peer.stale ? 'disconnect' : 'connected', tone: peer.stale ? 'warning' : 'good', value: peer.stale ? 'Stale' : 'Linked', label: KIND_WORD[peer.kind], sub: peer.inventory_at ? 'synced ' + A.ago(peer.inventory_at) : 'not synced yet' }),
        h(A.Tile, { href: '#' + base, icon: 'drive', value: String(inv.destinations.length), label: org ? 'Disks and storage' : 'Shared with this hub', sub: inv.destinations.filter(function (d) { return d.usable; }).length + ' usable by this hub' }),
        org ? h(A.Tile, { href: '#' + base + '/jobs', icon: 'folder', value: String(inv.jobs.length), label: 'Backup jobs', sub: running + ' running' }) : null,
        org ? h(A.Tile, { href: '#' + base + '/jobs', icon: bad ? 'alert-triangle' : 'check', tone: bad ? 'warning' : 'good', value: String(bad), label: 'Recent problems', sub: 'failed, partial or missed' }) : null),
      org ? h(A.Tabs, { base: base, active: tab, label: 'Linked hub sections', tabs: [
        { id: 'overview', label: 'Overview', icon: 'sites' },
        { id: 'jobs', label: 'Backup jobs', icon: 'folder', count: bad ? String(bad) : null, tone: 'warning', countLabel: 'problems' },
        { id: 'events', label: 'Events', icon: 'logs' }] }) : null,
      h('div', { className: 'mb-span-12' }, h(A.ActionResult, { action: act })),
      peer.paused ? h('div', { className: 'mb-span-12' }, h(MB.Alert, { tone: 'warning', title: 'The link with ' + peer.name + ' is paused' }, peer.paused + '. Backups to its storage and requests between the two hubs wait; nothing is lost, and the link resumes by itself once both hubs fit again.')) : null,
      peer.stale ? h('div', { className: 'mb-span-12' }, h(MB.Alert, { tone: 'warning', title: 'Stale: ' + peer.name + ' could not be reached' }, (peer.last_error || 'No answer') + '. Shown as last seen ' + (peer.inventory_at ? A.ago(peer.inventory_at) : 'never') + '; this hub keeps working on its own.')) : null,
      tab !== 'overview' ? null : h(MB.BentoCard, { span: 12, icon: 'sites', title: peer.name, meta: KIND_WORD[peer.kind] + ' · ' + peer.url,
        actions: h(MB.Button, { size: 'sm', icon: 'refresh', onClick: function () { act.run(post('/peers/' + id + '/refresh').then(load.reload)); }, disabled: act.state.busy }, 'Sync now') },
        h(A.Kv, { items: { Version: peer.version || inv.version || '—', Vault: inv.vault || '—', Backups: inv.backups_available ? 'available' : 'not available', 'Last synced': peer.inventory_at ? A.dateTime(peer.inventory_at) + ' UTC' : 'never', 'It lets this hub': org ? (inv.level || 'read') + (inv.allow_destructive ? ' + destructive' : '') : 'use the destinations below' } })),
      tab !== 'overview' ? null : h(MB.BentoCard, { span: 12, flush: true, icon: 'drive', title: org ? 'Its disks and storage' : 'Destinations it shares with this hub' },
        h(A.Table, { cols: ['Destination', 'State', 'Free', 'This hub may back up there', 'Limits', ''], empty: org ? 'It has no destinations.' : 'It shares nothing with this hub yet.', rows: inv.destinations.map(function (d) {
          return h('tr', { key: d.id }, h('td', null, h('b', null, d.name), h('div', { className: 'mb-t3' }, d.class === 'online' ? d.kind : 'USB disk')),
            h('td', null, d.state.replace(/_/g, ' '), d.health && d.health !== 'ok' ? h('div', { className: 'mb-t3' }, d.health) : null),
            h('td', { className: 'mb-mono' }, d.free_bytes != null ? A.bytes(d.free_bytes) : '—'),
            h('td', null, d.usable ? 'yes' : 'no (excluded)'),
            h('td', { className: 'mb-t3' }, [d.quota_bytes ? 'up to ' + A.bytes(d.quota_bytes, 0) : null, d.hours ? 'only ' + d.hours : null].filter(Boolean).join(' · ') || '—'),
            h('td', { className: 'r' }, org && d.kind !== 'peer' ? h('div', { className: 'mb-row', style: { justifyContent: 'flex-end' } },
              canRun ? btn('Verify', 'shield-check', function () { send({ action: 'verify', destination_id: d.id }, 'Verification started at ' + peer.name); }) : null,
              canRun && d.class !== 'online' && d.state === 'mounted' ? btn('Eject', 'unplug', function () { send({ action: 'eject', destination_id: d.id }, 'Ejecting at ' + peer.name); }) : null,
              canAdmin && destructive && d.class !== 'online' && d.state !== 'retired' ? btn('Retire…', 'archive', function () { dlg.show({ destroy: { action: 'retire_disk', destination_id: d.id }, what: 'retire ' + d.name }); }) : null) : null));
        }) })),
      org && tab === 'jobs' ? h(MB.BentoCard, { span: 12, flush: true, icon: 'folder', title: 'Its backup jobs', meta: inv.jobs.length + '' },
        h(A.Table, { cols: ['Backup job', 'Enabled', 'Last runs', ''], empty: 'No backup jobs.', rows: inv.jobs.map(function (j) {
          var runs = inv.runs.filter(function (r) { return r.source_id === j.id; }).slice(0, 5);
          return h('tr', { key: j.id }, h('td', null, h('b', null, j.name)), h('td', null, j.enabled ? 'yes' : 'no'),
            h('td', null, runs.length ? runs.map(function (r) { return h(MB.Badge, { key: r.id, kind: 'job', state: A.jobState(r.state), variant: 'dot', label: A.dateTime(r.created_at) }); }) : h('span', { className: 'mb-t3' }, '—')),
            h('td', { className: 'r' }, h('div', { className: 'mb-row', style: { justifyContent: 'flex-end' } },
              canRun && own.length ? btn('Back up now…', 'refresh', function () { dlg.show({ run: j }); }) : null,
              canRun ? runs.filter(function (r) { return r.state === 'running' || r.state === 'ready'; }).map(function (r) { return btn('Cancel run', 'x', function () { send({ action: 'cancel', run_id: r.id }, 'Cancelled at ' + peer.name); }); }) : null,
              canAdmin ? btn(j.enabled ? 'Turn off' : 'Turn on', j.enabled ? 'minus-circle' : 'check', function () { send({ action: 'set_job_enabled', job_id: j.id, enabled: !j.enabled }, (j.enabled ? 'Turned off' : 'Turned on') + ' at ' + peer.name); }) : null,
              canAdmin && destructive ? btn('Delete…', 'trash', function () { dlg.show({ destroy: { action: 'delete_job', job_id: j.id }, what: 'delete backup job ' + j.name }); }) : null)));
        }) })) : null,
      org && tab === 'events' ? h(MB.BentoCard, { span: 12, flush: true, icon: 'logs', title: 'Its recent events', meta: 'UTC' },
        h(A.Table, { cols: ['Time', 'Event'], empty: 'No events from it yet.', rows: c.events.slice().reverse().slice(0, 30).map(function (e) {
          return h('tr', { key: e.seq }, h('td', { className: 'mb-mono' }, A.dateTime(e.created_at)), h('td', null, h('b', null, e.title), h('div', { className: 'mb-t3' }, e.body)));
        }) })) : null,
      o.run ? h(RunDialog, { job: o.run, dests: own, peer: peer, onClose: dlg.close, onSend: function (dest) { var j = o.run; dlg.close(); send({ action: 'backup_now', job_id: j.id, destination_id: dest }, 'Backup started at ' + peer.name); } }) : null,
      o.destroy ? h(MB.ConfirmDialog, { icon: 'trash', title: 'Ask ' + peer.name + ' to ' + o.what + '?', description: 'This cannot be undone. It does not happen yet: an admin of ' + peer.name + ' must approve it there, typing the same words.',
        details: { Hub: peer.name, Action: o.what }, confirmText: o.what, actionLabel: 'Ask for approval', onCancel: dlg.close,
        onConfirm: function () { var b = o.destroy; dlg.close(); send(b, 'Asked: waiting for an admin of ' + peer.name + ' to approve it there'); } }) : null);
  };

  /* Back up one of a linked hub's jobs now, to one of its destinations. */
  function RunDialog(p) {
    var f = A.useForm({ dest: (p.dests[0] || {}).id || '' });
    return h(A.FormDialog, { title: 'Back up ' + p.job.name + ' now', icon: 'refresh', onClose: p.onClose, submitLabel: 'Start at ' + p.peer.name,
      description: 'The backup runs at ' + p.peer.name + ', recorded there as started by you.',
      onSubmit: function () { p.onSend(f.v.dest); return Promise.resolve(); } },
      h(A.Field, { label: 'To', bind: f.bind('dest'), options: p.dests.map(function (d) { return [d.id, d.name + (d.class === 'online' ? '' : ' (USB disk, ' + d.state.replace(/_/g, ' ') + ')')]; }) }));
  }

  /* On this hub: destructive actions linked hubs asked for, waiting for an
     admin here. */
  function Approvals(p) {
    var load = A.useLoad(['/peers/approvals']), act = A.useAction(), dlg = A.useDialog(), o = dlg.open;
    var list = ((load.data && load.data['/peers/approvals']) || []).filter(function (x) { return x.state === 'pending'; });
    // Kept while it has an outcome to show (the list may be empty by then).
    if (!list.length && !act.state.done && !act.state.error) return p && p.showEmpty ? h(MB.BentoCard, { span: 12, icon: 'shield-check', title: 'Waiting for your approval', state: 'empty', stateTitle: 'Nothing is waiting', stateText: 'A linked hub of your organisation asks here before a destructive action (deleting a backup job, retiring a disk); you approve by typing its summary.' }) : null;
    function decide(x, approve, confirm) {
      act.run(A.api('/peers/approvals/' + x.id, { method: 'POST', body: { approve: approve, confirm: confirm || '' } }).then(load.reload), approve ? 'Approved and done' : 'Refused');
    }
    return h(MB.BentoCard, { span: 12, flush: true, icon: 'shield-alert', title: 'Waiting for your approval', meta: 'destructive actions linked hubs asked for' },
      h(A.ActionResult, { action: act }),
      h(A.Table, { cols: ['Linked hub', 'Asks to', 'Asked by', 'When', ''], empty: 'Nothing waits for approval.', rows: list.map(function (x) {
        return h('tr', { key: x.id }, h('td', null, h('b', null, x.peer)), h('td', null, x.summary), h('td', { className: 'mb-t3' }, x.requested_by), h('td', { className: 'mb-mono' }, A.dateTime(x.created_at)),
          h('td', { className: 'r' }, h('div', { className: 'mb-row', style: { justifyContent: 'flex-end' } },
            h(MB.Button, { size: 'sm', variant: 'primary', icon: 'check', onClick: function () { dlg.show(x); } }, 'Approve…'),
            h(MB.Button, { size: 'sm', variant: 'ghost', icon: 'x', onClick: function () { decide(x, false); } }, 'Refuse'))));
      }) }),
      o ? h(MB.ConfirmDialog, { icon: 'trash', title: o.peer + ' asks to ' + o.summary, description: 'Approving does it now, here, as ' + o.requested_by + '. It cannot be undone.',
        details: { 'Linked hub': o.peer, 'Asked by': o.requested_by }, confirmText: o.summary, actionLabel: 'Approve and do it', onCancel: dlg.close,
        onConfirm: function () { var x = o; dlg.close(); decide(x, true, x.summary); } }) : null);
  }
})();
