/* Assure: Copies (Phase 8): each backup job's copies against its copy
   rule (owner, 2026-11-03: no default rule; the copies are listed either
   way), the rule editor, and the "kept offsite" switch for destinations. */
(function () {
  'use strict';
  var R = window.React, h = R.createElement, F = R.Fragment, MB = window.MB, A = window.MBApp;

  var STATUS = {
    met: ['healthy', 'Rule met'],
    not_met: ['degraded', 'Too few copies'],
    no_rule: ['unknown', 'No rule']
  };
  function StatusBadge(p) {
    var s = STATUS[p.status] || STATUS.no_rule;
    return h(MB.Badge, { kind: 'health', state: s[0], label: s[1] });
  }

  /* One copy as a chip: where it is, offsite/offline, and why it does not
     count when it does not. */
  function CopyChip(p) {
    var c = p.c;
    /* A linked hub's destination has the site in its name; the others are here. */
    var tags = [].concat(c.offsite ? ['offsite'] : [], c.offline ? ['offline'] : []);
    var title = c.destination + ' · ' + c.site + (tags.length ? ' · ' + tags.join(' · ') : '') + ' · ' + c.snapshots + ' snapshots' +
      (c.newest ? ' · newest ' + A.ago(c.newest) : '') + (c.why_not ? ' · does not count: ' + c.why_not : '');
    return h('li', { className: 'app-copy' + (c.counts ? '' : ' is-out'), title: title },
      h(MB.Icon, { name: c.offline ? 'drive' : c.kind === 'peer' ? 'sites' : 'cloud', size: 14 }),
      h('a', { href: (c.offline && c.kind !== 'peer' ? '#disk/' : '#storage/') + c.destination_id }, c.destination),
      tags.length ? h('span', { className: 'mb-t3' }, ' ' + tags.join(' · ')) : null,
      c.counts ? null : h('span', { className: 'app-copy-why' }, c.why_not));
  }
  function Copies(p) {
    var cs = p.copies || [];
    if (!cs.length) return h('span', { className: 'mb-t3' }, 'no copies yet');
    return h('ul', { className: 'app-copies', 'aria-label': 'Copies' }, cs.map(function (c) { return h(CopyChip, { key: c.destination_id, c: c }); }));
  }

  function ruleForm(r) {
    r = r || {};
    return {
      copies: String(r.copies || 2), sites: String(r.sites || 0), offsite: String(r.offsite || 0), offline: String(r.offline || 0),
      max_age: r.max_age_hours ? String(r.max_age_hours % 24 === 0 ? r.max_age_hours / 24 : r.max_age_hours) : '',
      max_age_unit: r.max_age_hours && r.max_age_hours % 24 !== 0 ? 'hours' : 'days',
      verified: r.verified_within_days ? String(r.verified_within_days) : ''
    };
  }
  function int(s) { var n = parseInt(s, 10); return isNaN(n) ? 0 : n; }
  var COUNT = [0, 1, 2, 3, 4, 5].map(function (n) { return [String(n), n ? String(n) : 'no requirement']; });

  /* Set, change or remove a job's copy rule. */
  function RuleDialog(p) {
    var j = p.job, f = A.useForm(ruleForm(j.rule)), v = f.v;
    var del = R.useState(false), removing = del[0], setRemoving = del[1];
    function body() {
      if (removing) return { rule: null };
      var age = int(v.max_age), ver = int(v.verified);
      return { rule: {
        copies: int(v.copies), sites: int(v.sites), offsite: int(v.offsite), offline: int(v.offline),
        max_age_hours: age ? (v.max_age_unit === 'days' ? age * 24 : age) : null,
        verified_within_days: ver || null
      } };
    }
    return h(A.FormDialog, { title: 'Copy rule for ' + j.job, icon: 'shield-check', width: 600, onClose: p.onClose,
      submitLabel: removing ? 'Remove the rule' : 'Save rule',
      description: 'How many good copies this job needs, and where. A copy is its backups on one destination; it counts while it can be used, its last check found no damage, and (if you set it) its newest snapshot is recent enough. When the job has too few, MagpieBox warns (copies.below_rule).',
      onSubmit: function () { return A.api('/backup-jobs/' + j.job_id + '/copy-rule', { method: 'PUT', body: body() }); }, onDone: p.onDone },
      removing ? h(MB.Alert, { tone: 'info', title: 'The job will have no rule' }, 'Its copies are still listed; nothing warns when there are too few.') : h(F, null,
        h('div', { className: 'app-grid-2' },
          h(A.Field, { label: 'Copies', type: 'number', inputMode: 'numeric', bind: f.bind('copies'), help: 'Each on a different destination: a USB disk, a NAS, cloud storage, a linked hub’s disk. 3-2-1 means 3 copies of your data (the original and 2 backups), so 2 here.' }),
          h(A.Field, { label: 'On different sites', options: COUNT, bind: f.bind('sites'), help: 'Sites are this hub and the hubs linked to it (Sites page). 2 means at least one copy at another site.' }),
          h(A.Field, { label: 'Offsite', options: COUNT, bind: f.bind('offsite'), help: 'Copies away from this place: at a linked hub, in cloud storage (S3, B2, Azure, Google Cloud, Google Drive, OneDrive), or on a destination you marked “kept offsite” (e.g. a USB disk stored at another building).' }),
          h(A.Field, { label: 'Offline', options: COUNT, bind: f.bind('offline'), help: 'Copies on USB disks, which are unplugged between backups and so out of reach of ransomware or a mistake on the hub.' })),
        h('div', { className: 'app-grid-2' },
          h('div', { className: 'app-row-fields' },
            h(A.Field, { label: 'A copy counts if its newest snapshot is at most', type: 'number', inputMode: 'numeric', placeholder: 'any age', bind: f.bind('max_age'), help: 'Older copies do not count: a disk that has not been plugged in for months is not a current copy. Leave empty for any age.' }),
            h(A.Field, { label: 'Unit', options: [['days', 'days'], ['hours', 'hours']], bind: f.bind('max_age_unit') })),
          h(A.Field, { label: 'Verified within (days)', type: 'number', inputMode: 'numeric', placeholder: 'not required', bind: f.bind('verified'), help: 'Only copies whose last read-back check passed this recently count. Online storage is checked at every run; shelf disks when they are plugged in.' }))),
      j.rule ? h(A.Check, { label: 'Remove the rule', hint: 'Keep listing the copies without a requirement.', bind: { checked: removing, onChange: function (e) { setRemoving(e.target.checked); } } }) : null);
  }

  function Summary(p) {
    var all = p.jobs, by = function (s) { return all.filter(function (j) { return j.status === s; }).length; };
    return h('div', { className: 'mb-row', style: { gap: 24, flexWrap: 'wrap' } },
      h(MB.Metric, { label: 'Rule met', value: String(by('met')) }),
      h(MB.Metric, { label: 'Too few copies', value: String(by('not_met')) }),
      h(MB.Metric, { label: 'No rule', value: String(by('no_rule')) }));
  }

  window.MBPages.copies = function CopiesPage(p) {
    var load = A.useLoad(['/assurance/copies']), dlg = A.useDialog();
    var q = R.useState('all'), show = q[0], setShow = q[1];
    if (!load.data) return h(MB.BentoGrid, null, h(MB.BentoCard, Object.assign({ span: 12, title: 'Copies' }, A.cardState(load))));
    var jobs = load.data['/assurance/copies'] || [];
    var rows = jobs.filter(function (j) { return show === 'all' || j.status === show; });
    var admin = A.can('admin'), editing = jobs.filter(function (j) { return j.job_id === dlg.open; })[0];
    return h(MB.BentoGrid, null,
      h(MB.BentoCard, { span: 12, icon: 'shield-check', title: 'Copies of every backup job', meta: '3-2-1 and your own rules' },
        h('p', { className: 'mb-t2' }, 'One backup is not enough: a disk fails, a building burns, ransomware reaches what the hub can write to. Give a job a copy rule (for example 2 copies, 1 offsite) and MagpieBox tells you when it has fewer good copies than that. Jobs have no rule until you set one.'),
        h(Summary, { jobs: jobs })),
      h(MB.BentoCard, { span: 12, flush: true, icon: 'catalogue', title: 'Backup jobs', meta: rows.length + ' of ' + jobs.length,
        actions: h('select', { className: 'mb-input', 'aria-label': 'Show', value: show, onChange: function (e) { setShow(e.target.value); } },
          [['all', 'All jobs'], ['not_met', 'Too few copies'], ['met', 'Rule met'], ['no_rule', 'No rule']].map(function (o) { return h('option', { key: o[0], value: o[0] }, o[1]); })) },
        h(A.Table, { cols: ['Backup job', 'Rule', 'Status', 'Copies', 'Missing', ''], empty: show === 'all' ? 'No backup jobs yet.' : 'None.', rows: rows.map(function (j) {
          return h('tr', { key: j.job_id },
            h('td', { className: 'app-nowrap' }, h('a', { href: '#source/' + j.job_id }, h('b', null, j.job)), j.enabled ? null : h('div', { className: 'mb-t3' }, 'disabled')),
            h('td', null, j.rule_text || h('span', { className: 'mb-t3' }, '—')),
            h('td', null, h(StatusBadge, { status: j.status }), j.status !== 'no_rule' ? h('div', { className: 'mb-t3' }, j.counted + ' counted') : null),
            h('td', null, h(Copies, { copies: j.copies })),
            h('td', null, j.missing.length ? j.missing.join(', ') : '—'),
            h('td', { className: 'r' }, admin ? h(MB.Button, { size: 'sm', variant: 'ghost', icon: 'settings', onClick: function () { dlg.show(j.job_id); } }, j.rule ? 'Change rule' : 'Set rule') : null));
        }) })),
      editing ? h(RuleDialog, { job: editing, onClose: dlg.close, onDone: function () { dlg.close(); load.reload(); } }) : null);
  };

  /* For the job page: its copies, status and rule button. */
  function JobCopiesCard(p) {
    var load = A.useLoad(['/assurance/copies']), dlg = A.useDialog();
    var j = load.data && (load.data['/assurance/copies'] || []).filter(function (x) { return x.job_id === p.id; })[0];
    if (!j) return null;
    return h(MB.BentoCard, { span: 12, icon: 'shield-check', title: 'Copy rule', meta: j.rule_text || 'none',
      actions: h('div', { className: 'mb-row' }, h(StatusBadge, { status: j.status }),
        A.can('admin') ? h(MB.Button, { size: 'sm', icon: 'settings', onClick: function () { dlg.show('rule'); } }, j.rule ? 'Change…' : 'Set a rule…') : null) },
      j.missing.length ? h(MB.Alert, { tone: 'warning', title: 'Too few good copies: ' + j.missing.join(', ') }, 'Back it up to more destinations, plug in its disks, or see below why a copy does not count.') : null,
      h(Copies, { copies: j.copies }),
      h('p', { className: 'mb-t3' }, h('a', { href: '#copies' }, 'All jobs’ copies')),
      dlg.open === 'rule' ? h(RuleDialog, { job: j, onClose: dlg.close, onDone: function () { dlg.close(); load.reload(); } }) : null);
  }

  /* Restore drills: off by default (owner, 2026-11-03), on per job. */
  function DrillDialog(p) {
    var j = p.job, d = j.drill || { every_days: 30, files: 20, max_bytes: 1073741824 };
    var f = A.useForm({ on: !!j.drill, every: String(d.every_days), files: String(d.files), mb: String(Math.round(d.max_bytes / 1048576)) }), v = f.v;
    return h(A.FormDialog, { title: 'Restore drills for ' + j.job, icon: 'refresh', width: 560, onClose: p.onClose, submitLabel: 'Save',
      description: 'A drill reads a random sample of the files of each copy back (restic dump, nothing is written to the hub’s disk) and checks it: every file must have its size in the snapshot, and files on this hub that have not changed since are compared with the original (SHA-256). A copy that cannot be read back raises a critical alert; damage quarantines its destination.',
      onSubmit: function () {
        var body = { drill: v.on ? { every_days: int(v.every), files: int(v.files), max_bytes: int(v.mb) * 1048576 } : null };
        return A.api('/backup-jobs/' + j.job_id + '/drill', { method: 'PUT', body: body });
      }, onDone: p.onDone },
      h(A.Check, { label: 'Run restore drills', hint: 'Each copy is drilled when it can be read: online storage at once, shelf disks at their next plug-in.', bind: f.check('on') }),
      v.on ? h('div', { className: 'app-grid-2' },
        h(A.Field, { label: 'Every (days)', type: 'number', inputMode: 'numeric', bind: f.bind('every'), help: 'How often each copy is drilled. Monthly is a good start.' }),
        h(A.Field, { label: 'Files per drill', type: 'number', inputMode: 'numeric', bind: f.bind('files'), help: 'Chosen at random from the newest snapshot each time.' }),
        h(A.Field, { label: 'Read at most (MiB)', type: 'number', inputMode: 'numeric', bind: f.bind('mb'), help: 'Over slow links or paid cloud storage keep this small: reading back is downloading. A file bigger than what is left is read in part.' })) : null);
  }

  function DrillCard(p) {
    var load = A.useLoad(['/assurance/copies']), dlg = A.useDialog(), act = A.useAction();
    var j = load.data && (load.data['/assurance/copies'] || []).filter(function (x) { return x.job_id === p.id; })[0];
    if (!j) return null;
    var d = j.drill;
    return h(MB.BentoCard, { span: 12, flush: !!d, icon: 'refresh', title: 'Restore drills',
      meta: d ? 'every ' + d.every_days + ' days · ' + d.files + ' files · at most ' + A.bytes(d.max_bytes) : 'off',
      actions: A.can('admin') ? h(MB.Button, { size: 'sm', icon: 'settings', onClick: function () { dlg.show('drill'); } }, d ? 'Change…' : 'Turn on…') : null },
      h(A.ActionResult, { action: act }),
      d ? h(A.Table, { cols: ['Copy', 'Last drill', 'Result', ''], empty: 'No copies yet.', rows: j.copies.map(function (c) {
        var l = c.last_drill;
        return h('tr', { key: c.destination_id },
          h('td', null, c.destination),
          h('td', { className: 'mb-mono' }, l ? A.ago(l.at) : 'not yet'),
          h('td', null, l ? h(F, null, h(MB.Badge, { kind: 'verify', state: l.ok ? 'verified' : 'failed', label: l.ok ? 'Read back' : 'Failed' }), h('div', { className: 'mb-t3' }, l.detail)) : h('span', { className: 'mb-t3' }, 'runs when the copy can be read')),
          h('td', { className: 'r' }, A.can('operator') ? h(MB.Button, { size: 'sm', variant: 'ghost', icon: 'refresh', disabled: act.state.busy, onClick: function () {
            act.run(A.api('/backup-jobs/' + j.job_id + '/drill-now', { method: 'POST', body: { destination_id: c.destination_id } }).then(function (r) { location.hash = 'job/' + r.id; }));
          } }, 'Drill now') : null));
      }) }) : h('p', { className: 'mb-t2' }, 'Off. A drill reads a sample of each copy back and compares it with the original, so you know the backups can really be restored.'),
      dlg.open === 'drill' ? h(DrillDialog, { job: j, onClose: dlg.close, onDone: function () { dlg.close(); load.reload(); } }) : null);
  }

  /* For the Verification page: every drilled copy, newest first. */
  function DrillsTable() {
    var load = A.useLoad(['/assurance/copies']);
    if (!load.data) return null;
    var rows = [];
    (load.data['/assurance/copies'] || []).forEach(function (j) {
      if (j.drill && !j.copies.length) rows.push({ j: j, c: { destination_id: '', destination: 'no copies yet' } });
      j.copies.forEach(function (c) { if (j.drill || c.last_drill) rows.push({ j: j, c: c }); });
    });
    rows.sort(function (a, b) { return ((b.c.last_drill || {}).at || '') < ((a.c.last_drill || {}).at || '') ? -1 : 1; });
    return h(MB.BentoCard, { span: 12, flush: true, icon: 'refresh', title: 'Restore drills', meta: rows.length ? rows.length + ' copies' : 'off for every job' },
      h(A.Table, { cols: ['Backup job', 'Copy', 'Last drill', 'Result'], empty: 'No job has restore drills. Turn them on per job (job page › Restore drills).', rows: rows.map(function (r) {
        var l = r.c.last_drill;
        return h('tr', { key: r.j.job_id + r.c.destination_id },
          h('td', { className: 'app-nowrap' }, h('a', { href: '#source/' + r.j.job_id }, r.j.job)),
          h('td', null, r.c.destination),
          h('td', { className: 'mb-mono' }, l ? A.ago(l.at) : 'not yet'),
          h('td', null, l ? h(F, null, h(MB.Badge, { kind: 'verify', state: l.ok ? 'verified' : 'failed', label: l.ok ? 'Read back' : 'Failed' }), h('div', { className: 'mb-t3' }, l.detail)) : '—'));
      }) }));
  }

  /* Retire a disk that holds backups: move them first (Phase 8). The job
     copies every backup, confirms each snapshot arrived, reads the copy
     back in full and only then retires the disk (a USB disk is ejected). */
  function ConsolidateDialog(p) {
    var d = p.d, name = A.destName(d), load = A.useLoad(['/destinations']);
    var targets = ((load.data && load.data['/destinations']) || []).filter(function (x) { return x.id !== d.id && x.enabled && x.state !== 'retired'; });
    var f = A.useForm({ to: '', confirm: '' }), v = f.v;
    var to = v.to || (targets.filter(function (x) { return x.available; })[0] || targets[0] || {}).id || '';
    return h(A.FormDialog, { title: 'Move the backups off ' + name + ' and retire it', icon: 'drive', width: 600, onClose: p.onClose,
      submitLabel: 'Move and retire', disabled: v.confirm.trim() !== 'retire ' + name || !to,
      description: 'Every backup on ' + name + ' is copied to the destination you choose, each snapshot is checked to have arrived, and the copy is read back in full. Only then is ' + name + ' marked retired' + (d.class === 'online' ? '' : ' and ejected') + '. If anything fails, ' + name + ' stays as it is. Both must be reachable while it runs' + (d.class === 'online' ? '' : ' (plug in both disks if the target is a USB disk too)') + '.',
      onSubmit: function () { return A.api('/disks/' + d.id + '/consolidate', { method: 'POST', body: { to: to, confirm: v.confirm.trim() } }); },
      onDone: function (j) { p.onClose(); location.hash = 'job/' + j.id; } },
      targets.length ? h(A.Field, { label: 'Copy the backups to', bind: { value: to, onChange: function (e) { f.put('to', e.target.value); } }, options: targets.map(function (x) { return [x.id, A.destName(x) + (x.available ? '' : ' (not reachable now)')]; }),
        help: 'A disk or storage with room for all of ' + name + '’s backups. Copy rules count the new copy as soon as it is there.' }) : h(MB.Alert, { tone: 'warning', title: 'No other destination' }, 'Add a disk or storage first.'),
      h(A.Field, { label: 'Type “retire ' + name + '” to confirm', bind: f.bind('confirm'), placeholder: 'retire ' + name }));
  }

  /* For disk and storage pages: kept offsite or not. */
  function OffsiteSwitch(p) {
    var d = p.d, act = A.useAction();
    var auto = d.kind === 'peer' || ['s3', 'b2', 'azure', 'gcs', 'gdrive', 'onedrive'].indexOf(d.kind) >= 0;
    if (auto) return h('p', { className: 'mb-t3' }, 'Counts as offsite: ' + (d.kind === 'peer' ? 'it is at another site.' : 'cloud storage.'));
    if (!A.can('admin')) return h('p', { className: 'mb-t3' }, d.offsite ? 'Kept offsite.' : 'Kept at this site.');
    return h('div', null,
      h(A.Check, { label: 'Kept offsite', hint: 'Stored away from this site (another building, a safe deposit box). Copy rules count it as an offsite copy.',
        bind: { checked: !!d.offsite, disabled: act.state.busy, onChange: function (e) {
          act.run(A.api('/destinations/' + d.id + '/offsite', { method: 'PUT', body: { offsite: e.target.checked } }).then(function () { if (p.onDone) p.onDone(); }));
        } } }),
      h(A.ActionResult, { action: act }));
  }

  /* Find a file by name in the file-name index: every job, this hub and
     linked hubs of the same organisation, also copies on the shelf. */
  function SearchCard(p) {
    var core = p.core, f = A.useForm({ q: '' }), v = f.v, act = A.useAction(), rs = R.useState(null), res = rs[0], setRes = rs[1];
    var snaps = (core.data && core.data['/snapshots']) || [];
    function search(e) {
      if (e) e.preventDefault();
      setRes(null);
      act.run(A.api('/search?q=' + encodeURIComponent(v.q.trim())).then(setRes));
    }
    var rows = [], notes = [];
    (res || []).forEach(function (site, si) {
      if (site.error) notes.push(site.site + ' could not be searched: ' + site.error);
      if (site.more) notes.push(site.site + ': more matches than shown; type more of the name.');
      site.hits.forEach(function (hit) {
        hit.versions.forEach(function (ver, vi) {
          var here = si === 0, canRestore = null;
          if (here && A.can('admin')) {
            ver.copies.some(function (c) {
              var s = c.available && c.snapshot_id && snaps.filter(function (x) { return x.repo_id === c.repo_id && x.id === c.snapshot_id; })[0];
              if (s) canRestore = s;
              return !!s;
            });
          }
          rows.push(h('tr', { key: site.site + hit.job_id + hit.path + vi },
            h('td', { className: 'mb-mono', style: { wordBreak: 'break-all' } }, vi === 0 ? hit.path : h('span', { className: 'mb-t3' }, 'older version'), vi === 0 && hit.kind === 'dir' ? h('span', { className: 'mb-t3' }, ' (folder)') : null,
              vi === 0 ? h('div', { className: 'mb-t3' }, hit.job + (here ? '' : ' · at ' + site.site)) : null),
            h('td', { className: 'mb-mono' }, hit.kind === 'dir' ? '—' : A.bytes(ver.size), ver.mtime ? h('div', { className: 'mb-t3' }, 'changed ' + A.dateTime(ver.mtime)) : null),
            h('td', { className: 'mb-mono' }, A.date(ver.first_seen) + (ver.first_seen.slice(0, 10) !== ver.last_seen.slice(0, 10) ? ' – ' + A.date(ver.last_seen) : '')),
            h('td', null, h('ul', { className: 'app-copies' }, ver.copies.map(function (c) {
              return h('li', { key: c.repo_id, className: 'app-copy', title: c.available ? 'can be read now' : 'not reachable now (on the shelf or offline)' },
                h(MB.Icon, { name: c.available ? 'check-circle' : 'drive', size: 14 }), c.destination,
                h('span', { className: 'mb-t3' }, c.available ? ' readable now' : ' on the shelf'));
            }))),
            h('td', { className: 'r' }, canRestore ? h(MB.Button, { size: 'sm', variant: 'ghost', icon: 'refresh', onClick: function () { p.onRestore(canRestore, hit.path); } }, 'Restore…')
              : here ? h('span', { className: 'mb-t3' }, 'plug in a copy to restore') : h('span', { className: 'mb-t3' }, 'restore at ' + site.site))));
        });
      });
    });
    var total = (res || []).reduce(function (n, s) { return n + s.hits.length; }, 0);
    return h(MB.BentoCard, { span: 12, flush: !!res, icon: 'search', title: 'Find a file', meta: 'by name, in every backup job, also on shelf disks and at linked hubs' },
      h('form', { className: res ? 'app-find app-find-1 app-find-pad' : 'app-find app-find-1', onSubmit: search },
        h(A.Field, { label: 'File or folder name', placeholder: 'e.g. invoice-2026 or *.pdf', bind: f.bind('q'),
          help: 'At least 3 letters of the name; upper or lower case does not matter, * and ? work as wildcards. MagpieBox keeps the names, sizes and dates of the files in the newest snapshot of every copy (never their contents), so this also finds files on disks that are not plugged in, and at linked hubs of the same organisation.' }),
        h(MB.Button, { type: 'submit', variant: 'primary', icon: 'search', disabled: v.q.trim().replace(/[*?]/g, '').length < 3 || act.state.busy }, act.state.busy ? 'Searching…' : 'Search')),
      h(A.ActionResult, { action: act }),
      notes.length ? h('div', { className: 'app-find-pad' }, notes.map(function (n, i) { return h('p', { key: i, className: 'mb-hint' }, n); })) : null,
      res ? h(A.Table, { cols: ['Path', 'Size', 'In snapshots (UTC)', 'Copies', ''], empty: 'Nothing with that name' + (total ? '' : ' in the index') + '.', rows: rows }) : null);
  }

  /* Reports (Phase 8): capacity, recovery point and time, disk ageing. */
  var POINT = { ok: ['healthy', 'On time'], late: ['degraded', 'Late'], none: ['down', 'No copy'], unscheduled: ['unknown', 'No schedule'] };
  var ADVICE = { fine: ['healthy', 'Fine'], plan_replacement: ['degraded', 'Plan a replacement'], replace_now: ['down', 'Replace now'] };
  function secs(s) { return s == null ? '—' : s < 90 ? s + ' s' : s < 5400 ? Math.round(s / 60) + ' min' : (s / 3600).toFixed(1) + ' h'; }
  window.MBPages.reports = function Reports() {
    var load = A.useLoad(['/reports']);
    if (!load.data) return h(MB.BentoGrid, null, h(MB.BentoCard, Object.assign({ span: 12, title: 'Reports' }, A.cardState(load))));
    var r = load.data['/reports'];
    return h(MB.BentoGrid, null,
      h(MB.BentoCard, { span: 12, flush: true, icon: 'drive', title: 'Capacity', meta: 'growth measured over the last 90 days, or estimated from the schedules' },
        h(A.Table, { cols: ['Destination', 'Free', 'Growth per day', 'Full in', 'Based on'], empty: 'No destinations.', rows: r.capacity.map(function (c) {
          var soon = c.days_left != null && c.days_left < 30;
          return h('tr', { key: c.destination_id },
            h('td', null, c.name),
            h('td', { className: 'mb-mono' }, c.free_bytes == null ? '—' : A.bytes(c.free_bytes) + (c.total_bytes ? ' of ' + A.bytes(c.total_bytes) : '')),
            h('td', { className: 'mb-mono' }, c.bytes_per_day == null ? '—' : A.bytes(c.bytes_per_day)),
            h('td', null, c.days_left == null ? h('span', { className: 'mb-t3' }, 'not growing') : soon ? h(MB.Badge, { kind: 'health', state: 'degraded', label: c.days_left + ' days' }) : c.days_left + ' days'),
            h('td', { className: 'mb-t3' }, c.basis === 'history' ? 'measured' : 'schedules'));
        }) })),
      h(MB.BentoCard, { span: 12, flush: true, icon: 'refresh', title: 'Recovery point and time', meta: 'how old the newest good copy is, and how long reading it back would take' },
        h(A.Table, { cols: ['Backup job', 'Newest copy', 'Promised', 'Point', 'Size', 'Restore time'], empty: 'No backup jobs.', rows: r.recovery.map(function (x) {
          var p = POINT[x.point] || POINT.unscheduled;
          return h('tr', { key: x.job_id },
            h('td', { className: 'app-nowrap' }, h('a', { href: '#source/' + x.job_id }, x.job)),
            h('td', null, x.newest ? A.ago(x.newest) : '—', x.copy ? h('div', { className: 'mb-t3' }, 'on ' + x.copy) : null),
            h('td', { className: 'mb-mono' }, x.promised_hours != null ? 'within ' + x.promised_hours + ' h' : '—'),
            h('td', null, h(MB.Badge, { kind: 'health', state: p[0], label: p[1] })),
            h('td', { className: 'mb-mono' }, x.size_bytes == null ? '—' : A.bytes(x.size_bytes)),
            h('td', null, x.restore_seconds == null ? h('span', { className: 'mb-t3' }, 'no restore measured yet') : '≈ ' + secs(x.restore_seconds),
              x.needs_plug_in ? h('div', { className: 'mb-t3' }, '+ plugging in ' + x.copy) : null));
        }) })),
      h(MB.BentoCard, { span: 12, flush: true, icon: 'drive', title: 'Disk ageing', meta: 'from each disk’s age and SMART history' },
        h(A.Table, { cols: ['Disk', 'In use since', 'Powered on', 'Reallocated', 'Advice'], empty: 'No USB disks.', rows: r.disks.map(function (d) {
          var a = ADVICE[d.advice] || ADVICE.fine;
          return h('tr', { key: d.destination_id },
            h('td', null, h('a', { href: '#disk/' + d.destination_id }, d.name), h('div', { className: 'mb-t3 mb-mono' }, d.serial || '')),
            h('td', { className: 'mb-mono' }, d.in_use_since ? A.date(d.in_use_since) : '—'),
            h('td', { className: 'mb-mono' }, d.power_on_hours == null ? '—' : d.power_on_hours + ' h'),
            h('td', { className: 'mb-mono' }, d.reallocated == null ? '—' : String(d.reallocated)),
            h('td', null, h(MB.Badge, { kind: 'health', state: a[0], label: a[1] }), d.why ? h('div', { className: 'mb-t3' }, d.why) : null));
        }) })));
  };

  window.MBAssure = { ConsolidateDialog: ConsolidateDialog, SearchCard: SearchCard, DrillCard: DrillCard, DrillsTable: DrillsTable, JobCopiesCard: JobCopiesCard, OffsiteSwitch: OffsiteSwitch, RuleDialog: RuleDialog, StatusBadge: StatusBadge };
})();
