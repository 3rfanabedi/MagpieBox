/* Plug-in assistant: follows one USB disk from the shelf to "safe to
   remove" — which disk, plugging it in, the backups waiting for it (with
   live progress), ejecting. Everything comes from the API and the event
   stream; nothing here changes the disk except the eject button. */
(function () {
  'use strict';
  var R = window.React, h = R.createElement, F = R.Fragment, MB = window.MB, A = window.MBApp;

  var PENDING = ['waiting_for_disk', 'ready', 'running', 'verifying'];
  var ON_DISK = ['mounted', 'writing', 'verifying', 'eject_pending'];

  function Step(p) {
    return h('li', { className: 'app-plug-step is-' + p.state, 'aria-current': p.state === 'now' ? 'step' : undefined },
      h('span', { className: 'app-plug-step-mark', 'aria-hidden': 'true' }, p.state === 'done' ? h(MB.Icon, { name: 'check', size: 14 }) : p.n),
      h('div', { className: 'app-plug-step-body' },
        h('b', null, p.title),
        p.state === 'todo' ? null : h('div', { className: 'app-plug-step-text' }, p.children)));
  }

  /* Live progress of a running job (polled while it runs). */
  function RunningJob(p) {
    var load = A.useLoad(['/jobs/' + p.id]);
    R.useEffect(function () { var t = setInterval(load.reload, 2000); return function () { clearInterval(t); }; }, []);
    var v = load.data && load.data['/jobs/' + p.id];
    return h(A.LiveJob, { live: v && v.live, label: p.label, compact: true });
  }

  /* #plug: the open requests (and every shelf disk, for plugging one in
     without a request). */
  function Overview(p) {
    var core = p.core, dests = A.index(core.data['/destinations']);
    var open = (core.data['/plug-requests'] || []).filter(function (r) { return r.state === 'open'; });
    var shelf = (core.data['/destinations'] || []).filter(function (d) { return d.class !== 'online' && d.seq_number && ['retired', 'lost', 'new', 'unknown_foreign'].indexOf(d.state) < 0; });
    return h(MB.BentoGrid, null,
      h(MB.BentoCard, { span: 12, icon: 'plug', title: 'Plug-in assistant', meta: open.length ? open.length + ' disk' + (open.length === 1 ? '' : 's') + ' requested' : 'nothing requested' },
        h('p', { className: 'mb-t2' }, 'MagpieBox asks for a shelf disk when a backup needs it. Open a request to be guided from the shelf to “safe to remove”; you can follow it from a phone next to the hub.'),
        open.length ? h('ul', { className: 'app-plug-list' }, open.map(function (r) {
          var d = dests[r.destination_id] || {};
          return h('li', { key: r.id }, h('a', { className: 'mb-btn mb-btn-primary', href: '#plug/' + r.destination_id }, h(MB.Icon, { name: 'plug', size: 15 }), A.destName(d)),
            h('span', { className: 'mb-t2' }, r.reason), h('span', { className: 'mb-t3' }, 'until ' + A.dateTime(r.window_end) + ' UTC'));
        })) : h(MB.Alert, { tone: 'info', title: 'No disk is requested now' }, 'You can still plug one in: pick it below to follow it.')),
      shelf.length ? h(MB.BentoCard, { span: 12, flush: true, icon: 'drive', title: 'Shelf disks' },
        h(A.Table, { cols: ['Disk', 'State', 'Last plugged in', ''], rows: shelf.map(function (d) {
          return h('tr', { key: d.id }, h('td', null, h('b', null, A.destName(d))), h('td', null, h(MB.Badge, { kind: 'disk', state: A.diskState(d) })), h('td', null, d.last_plugged_at ? A.ago(d.last_plugged_at) : 'never'),
            h('td', { className: 'r' }, h(MB.Button, { size: 'sm', variant: 'ghost', icon: 'plug', href: '#plug/' + d.id }, 'Follow')));
        }) })) : null);
  }

  window.MBPages.plug = function Plug(p) {
    var core = p.core, id = p.route.id;
    var load = A.useLoad(id ? ['/disks'] : []), act = A.useAction();
    // When this page was opened: a plug-in after it counts as this visit's.
    var opened = R.useState(function () { return new Date().toISOString(); })[0];
    if (!core.data) return h(MB.BentoGrid, null, h(MB.BentoCard, Object.assign({ span: 12, title: 'Plug-in assistant' }, A.cardState(core))));
    if (!id) return h(Overview, { core: core });
    var d = (core.data['/destinations'] || []).filter(function (x) { return x.id === id; })[0];
    if (!d) return h(MB.BentoGrid, null, h(MB.BentoCard, { span: 12, title: 'Plug-in assistant' }, h(MB.Alert, { tone: 'warning', title: 'Unknown disk' }, h('a', { href: '#disks/plug' }, 'Back to the assistant'))));
    var view = ((load.data && load.data['/disks']) || []).filter(function (x) { return x.id === id; })[0] || {};
    var attached = view.attached || null;
    var req = (core.data['/plug-requests'] || []).filter(function (r) { return r.destination_id === id; })[0] || null;
    var openReq = req && req.state === 'open' ? req : null;
    var since = openReq ? openReq.created_at : opened;
    var jobs = (core.data['/jobs?limit=300'] || []).filter(function (j) { return j.destination_id === id && (j.created_at >= since || PENDING.indexOf(j.state) >= 0); });
    var pending = jobs.filter(function (j) { return PENDING.indexOf(j.state) >= 0; });
    var finished = jobs.filter(function (j) { return PENDING.indexOf(j.state) < 0; });
    var src = A.index(core.data['/backup-jobs']);
    var onDisk = ON_DISK.indexOf(d.state) >= 0;
    var pluggedNow = !!(d.last_plugged_at && d.last_plugged_at >= since);
    var ejecting = d.state === 'eject_pending';
    var safe = !onDisk && pluggedNow;
    var stage = safe ? 4 : onDisk && !pending.length ? 3 : onDisk ? 2 : 1;
    var op = A.can('operator'), name = A.destName(d);
    function eject() { act.run(A.api('/disks/' + id + '/eject', { method: 'POST', body: {} }), 'Ejecting: wait for “safe to remove”'); }
    function st(n) { return n < stage ? 'done' : n === stage ? 'now' : 'todo'; }
    return h(MB.BentoGrid, null,
      h('div', { className: 'mb-span-12 app-back' }, h('a', { href: '#disks/plug' }, '← Plug-in assistant')),
      h(MB.BentoCard, { span: 12, icon: 'plug', title: name, meta: (d.serial || 'no serial') + ' · ' + A.bytes(d.size_bytes, 1), actions: h(MB.Badge, { kind: 'disk', state: A.diskState(d) }) },
        safe ? h('div', { className: 'app-plug-safe', role: 'status' }, h(MB.Icon, { name: 'check', size: 28 }), h('div', null, h('b', null, 'Safe to remove ' + name), h('div', null, 'Unplug it and put it back on the shelf.')))
          : h('div', { className: 'app-plug-big', 'aria-live': 'polite' }, stage === 1 ? 'Plug in ' + name : stage === 2 ? 'Backing up to ' + name + ' — leave it plugged in' : ejecting ? 'Ejecting ' + name + '…' : name + ' is done'),
        openReq ? h('p', { className: 'mb-t2' }, openReq.reason, ' · requested until ', A.dateTime(openReq.window_end), ' UTC') : null,
        h(A.ActionResult, { action: act }),
        h('ol', { className: 'app-plug-steps' },
          h(Step, { n: 1, state: st(1), title: 'Take ' + name + ' from the shelf and plug it in' },
            'Any USB port of the hub works: MagpieBox knows the disk by its serial number', d.serial ? ' (' + d.serial + ')' : '', ', not by the port. Look for the label with ', h('b', null, name), d.last_plugged_at ? '; it was last plugged in ' + A.ago(d.last_plugged_at) + '.' : '.',
            stage === 1 ? h('div', { className: 'app-plug-wait' }, h(MB.Icon, { name: 'loader', size: 14, spin: true }), ' Waiting for the disk… this page updates by itself.') : null),
          h(Step, { n: 2, state: st(2), title: pending.length ? 'Backups run (' + pending.length + ' to go)' : 'Backups' },
            attached && attached.device && attached.device.usb_port ? h('div', { className: 'mb-t3' }, 'In USB port ', h('code', null, attached.device.usb_port), '.') : null,
            !jobs.length ? 'Nothing is waiting for this disk.' : h('ul', { className: 'app-plug-jobs' }, jobs.map(function (j) {
              var label = (src[j.source_id] || {}).name || j.kind;
              return h('li', { key: j.id }, h('a', { href: '#job/' + j.id }, label), ' ', h(MB.Badge, { kind: 'job', state: A.jobState(j.state) }),
                j.state === 'running' ? h(RunningJob, { id: j.id, label: label }) : null);
            })),
            finished.some(function (j) { return j.state === 'failed' || j.state === 'partial'; }) ? h(MB.Alert, { tone: 'warning', title: 'A backup did not finish cleanly' }, 'Open it to see why; the disk can still be removed safely.') : null),
          h(Step, { n: 3, state: st(3), title: 'Eject' },
            ejecting ? 'MagpieBox is writing its catalogue and unmounting the disk.'
              : stage === 3 ? h(F, null, 'Everything for this disk is done. ', d.state === 'mounted' ? 'If the schedule ejects it after its jobs, this happens by itself; otherwise eject it now.' : '',
                op && d.state === 'mounted' ? h('div', { style: { marginTop: 8 } }, h(MB.Button, { variant: 'primary', icon: 'unplug', onClick: eject, disabled: act.state.busy }, 'Safe eject')) : null)
              : 'After the backups.'),
          h(Step, { n: 4, state: safe ? 'done' : 'todo', title: 'Safe to remove' }, 'Unplug it and put it back on the shelf.'))));
  };
  window.MBPlug = { Overview: Overview };
})();
