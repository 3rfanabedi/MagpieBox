/* MagpieBox web app: API access, live events, formatting and the mapping from
   hub states to the design system's state language. No build step: plain
   ES5-style scripts on top of window.React and window.MB (ui/ds/bundle.js). */
(function () {
  'use strict';
  var R = window.React, h = R.createElement;
  var me = null;

  /* ------------------------------------------------------------ API */
  function ApiError(status, code, message) {
    this.status = status; this.code = code; this.message = message;
  }
  ApiError.prototype = Object.create(Error.prototype);

  function api(path, opts) {
    opts = opts || {};
    var headers = { Accept: 'application/json' };
    if (opts.body !== undefined) headers['Content-Type'] = 'application/json';
    if (opts.method && opts.method !== 'GET' && me && me.csrf) headers['X-CSRF-Token'] = me.csrf;
    return fetch('/api/v1' + path, {
      method: opts.method || 'GET', headers: headers, credentials: 'same-origin',
      body: opts.body === undefined ? undefined : JSON.stringify(opts.body)
    }).then(function (r) {
      if (r.status === 401) { location.href = '/login'; throw new ApiError(401, 'unauthorized', 'Signed out'); }
      if (r.status === 204) return null;
      return r.text().then(function (t) {
        var j = null;
        try { j = t ? JSON.parse(t) : null; } catch (e) { j = null; }
        if (!r.ok) {
          throw new ApiError(r.status, (j && j.error) || 'http_' + r.status, (j && j.message) || ('HTTP ' + r.status));
        }
        return j;
      });
    });
  }

  function loadMe() {
    return api('/me').then(function (m) { me = m; return m; });
  }

  /* Load several endpoints at once; reload when hub events arrive. */
  function useLoad(paths, deps) {
    var st = R.useState({ key: null, state: 'loading', data: null, error: null }), s = st[0], set = st[1];
    var key = paths.join('|'), cur = R.useRef(key);
    cur.current = key;
    var reload = R.useCallback(function () {
      var mine = key;
      return Promise.all(paths.map(function (p) { return api(p); })).then(function (rs) {
        if (cur.current !== mine) return; // the page moved on meanwhile
        var d = {}; paths.forEach(function (p, i) { d[p] = rs[i]; });
        set({ key: mine, state: 'ready', data: d, error: null });
      }, function (e) {
        if (cur.current !== mine) return;
        set(function (old) { return old.data && old.key === mine ? Object.assign({}, old, { stale: e }) : { key: mine, state: 'error', data: null, error: e }; });
      });
    }, [key]);
    R.useEffect(function () { reload(); }, [key].concat(deps || []));
    R.useEffect(function () { return onEvent(debounce(reload, 400)); }, [reload]);
    // Data for other paths (the previous page) is never shown as this one's.
    var mine = s.key === key ? s : { state: 'loading', data: null, error: null };
    return Object.assign({}, mine, { reload: reload });
  }

  /* ------------------------------------------------------------ live events (SSE) */
  var listeners = [], connListeners = [], connected = null, source = null;
  function startStream() {
    if (source) return;
    source = new EventSource('/api/v1/events/stream');
    source.onopen = function () { setConn(true); };
    source.onerror = function () { setConn(false); };
    source.onmessage = function (m) {
      var ev = null;
      try { ev = JSON.parse(m.data); } catch (e) { return; }
      listeners.slice().forEach(function (f) { f(ev); });
    };
  }
  function setConn(v) { if (connected !== v) { connected = v; connListeners.slice().forEach(function (f) { f(v); }); } }
  function onEvent(f) { listeners.push(f); return function () { listeners = listeners.filter(function (x) { return x !== f; }); }; }
  function useConnected() {
    var s = R.useState(connected), v = s[0], set = s[1];
    R.useEffect(function () { connListeners.push(set); return function () { connListeners = connListeners.filter(function (x) { return x !== set; }); }; }, []);
    return v;
  }
  function debounce(f, ms) {
    var t = null;
    return function () { clearTimeout(t); t = setTimeout(f, ms); };
  }

  /* ------------------------------------------------------------ formatting */
  function bytes(n, digits) {
    if (n === null || n === undefined) return '—';
    var u = ['B', 'kB', 'MB', 'GB', 'TB', 'PB'], i = 0, v = Number(n);
    while (v >= 1000 && i < u.length - 1) { v /= 1000; i++; }
    var d = digits !== undefined ? digits : (v >= 100 || i === 0 ? 0 : 1);
    return v.toFixed(d) + ' ' + u[i];
  }
  function parse(t) { return t ? new Date(t) : null; }
  function pad(n) { return (n < 10 ? '0' : '') + n; }
  function utc(t) {
    var d = parse(t);
    return d ? pad(d.getUTCHours()) + ':' + pad(d.getUTCMinutes()) + ':' + pad(d.getUTCSeconds()) + 'Z' : '—';
  }
  function utcShort(t) { var d = parse(t); return d ? pad(d.getUTCHours()) + ':' + pad(d.getUTCMinutes()) + 'Z' : '—'; }
  function date(t) { var d = parse(t); return d ? d.toISOString().slice(0, 10) : '—'; }
  function dateTime(t) { var d = parse(t); return d ? date(t) + ' ' + utc(t) : '—'; }
  function span(ms) {
    var s = Math.round(Math.abs(ms) / 1000);
    if (s < 60) return s + ' s';
    var m = Math.floor(s / 60);
    if (m < 60) return m + ' m';
    var hh = Math.floor(m / 60);
    if (hh < 48) return hh + ' h' + (m % 60 ? ' ' + (m % 60) + ' m' : '');
    return Math.floor(hh / 24) + ' d';
  }
  function ago(t) {
    var d = parse(t);
    if (!d) return 'never';
    var ms = Date.now() - d.getTime();
    return ms >= 0 ? span(ms) + ' ago' : 'in ' + span(ms);
  }
  function duration(a, b) {
    var x = parse(a), y = parse(b) || (a ? new Date() : null);
    if (!x || !y) return '—';
    var s = Math.max(0, Math.round((y - x) / 1000));
    return pad(Math.floor(s / 3600)) + ':' + pad(Math.floor(s / 60) % 60) + ':' + pad(s % 60);
  }
  /* Bytes per second as a speed (decimal units, like disk vendors). */
  function rate(bps) { return bps === null || bps === undefined ? '—' : bytes(bps) + '/s'; }
  /* A length of time given in seconds. */
  function secs(s) { return s === null || s === undefined ? '—' : span(s * 1000); }
  function short(id) { return id ? String(id).slice(-6) : '—'; }

  /* ------------------------------------------------------------ hub → design state language */
  var ACTIVE_DISK = { writing: 1, verifying: 1, formatting: 1, eject_pending: 1 };
  /* A destination row (removable disk or online storage) → DiskState. */
  function diskState(d) {
    if (d.state === 'quarantine') return 'quarantined';
    if (d.state === 'retired' || d.state === 'lost') return 'retired';
    if (d.state === 'new' || d.state === 'unknown_foreign') return 'new';
    if (d.class === 'online') {
      if (!d.enabled) return 'offline';
      return d.health === 'warning' ? 'attention' : 'connected';
    }
    if (d.health === 'failing') return 'failed';
    if (ACTIVE_DISK[d.state]) return 'writing';
    if (d.health === 'warning') return 'attention';
    if (d.state === 'mounted') return 'connected';
    if (d.state === 'requested') return 'scheduled';
    return 'offline';
  }
  var JOB = { planned: 'queued', ready: 'queued', waiting_for_disk: 'waiting', running: 'running', verifying: 'running' };
  function jobState(s) { return JOB[s] || s; }
  var SEV = { info: 'info', warning: 'warning', error: 'error', critical: 'error' };
  function eventSeverity(e) {
    if (/\.succeeded$|reachable$|registered$|eject_safe$|unlocked$|restore\.done$/.test(e.type) && e.severity === 'info') return 'ok';
    if (/^user\.|^vault\./.test(e.type) && e.severity === 'info') return 'audit';
    return SEV[e.severity] || 'info';
  }
  function kindLabel(d) {
    var k = { usb_disk: 'USB disk', local_path: 'Local folder', nfs: 'NFS', smb: 'SMB', sftp: 'SFTP', rest: 'rest-server', s3: 'S3', b2: 'Backblaze B2', azure: 'Azure Blob', gcs: 'Google Cloud Storage', webdav: 'WebDAV', gdrive: 'Google Drive', onedrive: 'OneDrive', rclone: 'rclone remote', peer: 'linked hub' };
    var v = d.settings && d.settings.vendor;
    if (d.kind === 'webdav' && v === 'nextcloud') return 'Nextcloud';
    if (d.kind === 'webdav' && v === 'owncloud') return 'ownCloud';
    return k[d.kind] || d.kind;
  }
  function destName(d) { return d ? (d.name || d.model || short(d.id)) : '—'; }
  function index(list, key) { var m = {}; (list || []).forEach(function (x) { m[x[key || 'id']] = x; }); return m; }

  /* ------------------------------------------------------------ small shared pieces */
  function Kv(p) {
    return h('dl', { className: 'mb-kv' }, Object.keys(p.items).map(function (k) {
      return R.createElement(R.Fragment, { key: k }, h('dt', null, k), h('dd', null, p.items[k] === null || p.items[k] === undefined || p.items[k] === '' ? '—' : p.items[k]));
    }));
  }
  function Table(p) {
    /* On a phone the rows become cards: each cell carries its column's
       name (data-label) to show above the value. */
    var ref = R.useRef(null);
    R.useEffect(function () {
      if (!ref.current) return;
      ref.current.querySelectorAll('tbody > tr').forEach(function (tr) {
        var col = 0;
        Array.prototype.forEach.call(tr.children, function (td) {
          var name = p.cols[col];
          if (name && td.colSpan === 1) td.setAttribute('data-label', name); else td.removeAttribute('data-label');
          col += td.colSpan || 1;
        });
      });
    });
    return h('div', { className: 'mb-table-wrap' }, h('table', { ref: ref, className: 'mb-table app-table' },
      h('thead', null, h('tr', null, p.cols.map(function (c) { return h('th', { key: c, scope: 'col' }, c); }))),
      h('tbody', null, p.rows.length ? p.rows : h('tr', null, h('td', { colSpan: p.cols.length, className: 'mb-t3' }, p.empty || 'Nothing here yet.')))));
  }
  /* Run an action with a busy flag and an error/result message. */
  function useAction() {
    var s = R.useState({ busy: false, error: null, done: null }), st = s[0], set = s[1];
    function run(promise, doneText) {
      set({ busy: true, error: null, done: null });
      return promise.then(function (r) { set({ busy: false, error: null, done: doneText || null }); return r; },
        function (e) { set({ busy: false, error: e.message || String(e), done: null }); throw e; });
    }
    return { state: st, run: function (p, t) { return run(p, t).catch(function () { }); }, clear: function () { set({ busy: false, error: null, done: null }); } };
  }
  function ActionResult(p) {
    var st = p.action.state;
    if (st.error) return h(window.MB.Alert, { tone: 'danger', title: p.failTitle || 'That did not work', onClose: p.action.clear }, st.error);
    if (st.done) return h(window.MB.Alert, { tone: 'good', title: st.done, onClose: p.action.clear });
    return null;
  }
  /* A card in loading/error state while `load` is not ready. */
  function cardState(load) {
    if (load.state === 'loading') return { state: 'loading' };
    if (load.state === 'error') return { state: 'error', stateTitle: 'Could not load this', stateText: load.error.message, stateAction: h(window.MB.Button, { size: 'sm', icon: 'refresh', onClick: load.reload }, 'Retry') };
    return {};
  }
  /* ------------------------------------------------------------ forms */
  var uid = 0;
  /* Form state: values by name; `bind(name)` wires an input to it. */
  function useForm(init) {
    var s = R.useState(init || {}), v = s[0], set = s[1];
    function put(k, x) { set(function (o) { var n = Object.assign({}, o); n[k] = x; return n; }); }
    return {
      v: v, put: put, replace: set,
      bind: function (k) { return { value: v[k] === undefined || v[k] === null ? '' : v[k], onChange: function (e) { put(k, e.target.value); } }; },
      check: function (k) { return { checked: !!v[k], onChange: function (e) { put(k, e.target.checked); } }; }
    };
  }
  /* A "?" next to a label: shows how to find what the field asks for. */
  function HelpButton(p) {
    return h('button', { type: 'button', className: 'app-help-btn', 'aria-expanded': String(!!p.open), 'aria-label': 'Help: ' + p.label, title: 'How do I find this?', onClick: p.onClick }, '?');
  }
  function useOpen() { var s = R.useState(false); return [s[0], function () { s[1](!s[0]); }]; }
  function Field(p) {
    var id = R.useMemo(function () { return 'f' + (++uid); }, []);
    var o = useOpen(), open = o[0], toggle = o[1];
    var ctl;
    var common = Object.assign({ id: id, className: 'mb-input' + (p.multiline ? ' app-textarea' : ''), autoComplete: p.autoComplete || 'off', spellCheck: false, placeholder: p.placeholder, required: p.required, disabled: p.disabled, maxLength: p.maxLength, autoFocus: p.autoFocus }, p.bind);
    if (p.options) ctl = h('select', common, p.options.map(function (o) { return h('option', { key: o[0], value: o[0] }, o[1]); }));
    else if (p.multiline) ctl = h('textarea', Object.assign({ rows: p.rows || 4 }, common));
    else ctl = h('input', Object.assign({ type: p.type || 'text', inputMode: p.inputMode }, common));
    /* Always three parts, head (label, "?" and its help), control and hint,
       so fields side by side (.app-grid2) share rows and line up. */
    var label = p.help ? h('div', { className: 'app-label' }, h('label', { htmlFor: id }, p.label), h(HelpButton, { open: open, label: p.label, onClick: toggle })) : h('label', { htmlFor: id }, p.label);
    return h('div', { className: 'mb-field' }, h('div', { className: 'app-field-head' }, label, open ? h('div', { className: 'app-help', role: 'note' }, p.help) : null), ctl,
      h('span', { className: 'mb-hint' + (p.hint ? '' : ' app-hint-none') }, p.hint || null));
  }
  function Check(p) {
    var o = useOpen(), open = o[0], toggle = o[1];
    return h('div', { className: 'app-check-wrap' },
      h('div', { className: 'app-label' }, h('label', { className: 'app-check' }, h('input', Object.assign({ type: 'checkbox' }, p.bind)), h('span', null, p.label, p.hint ? h('small', null, p.hint) : null)),
        p.help ? h(HelpButton, { open: open, label: p.label, onClick: toggle }) : null),
      open ? h('div', { className: 'app-help', role: 'note' }, p.help) : null);
  }
  /* Help for a whole step or card: a link that unfolds an explanation. */
  function Help(p) {
    var o = useOpen(), open = o[0], toggle = o[1];
    return h('div', { className: 'app-help-block' },
      h('button', { type: 'button', className: 'app-help-link', 'aria-expanded': String(open), onClick: toggle },
        h(window.MB.Icon, { name: 'help', size: 14 }), ' ', p.title || 'How does this work?'),
      open ? h('div', { className: 'app-help', role: 'note' }, p.children) : null);
  }
  /* A step-by-step page: a rail of the steps on the left (done steps show
     what was chosen and can be opened again; a step opens only once the
     ones before it are ready), the current step on the right.
     steps: [{ title, summary, ready, help, render }]. */
  function Wizard(p) {
    var MB = window.MB, cur = p.step, st = p.steps[cur], last = cur === p.steps.length - 1;
    function reachable(i) { for (var j = 0; j < i; j++) if (!p.steps[j].ready) return false; return true; }
    var rail = h('ol', { className: 'app-steps' }, p.steps.map(function (s, i) {
      var done = i < cur && s.ready, here = i === cur;
      return h('li', { key: i, className: 'app-step' + (here ? ' is-current' : '') + (done ? ' is-done' : '') },
        h('button', { type: 'button', disabled: here || !reachable(i), 'aria-current': here ? 'step' : undefined, onClick: function () { p.onStep(i); } },
          h('span', { className: 'app-step-n', 'aria-hidden': 'true' }, done ? h(MB.Icon, { name: 'check', size: 12 }) : String(i + 1)),
          h('span', { className: 'app-step-text' }, h('b', null, s.title), !here && s.summary ? h('small', null, s.summary) : null)));
    }));
    return h(MB.BentoGrid, null,
      p.back ? h('div', { className: 'mb-span-12 app-back' }, h('a', { href: p.back[0] }, '← ' + p.back[1])) : null,
      h(MB.BentoCard, { span: 4, icon: p.icon || 'jobs', title: p.title, meta: 'step ' + (cur + 1) + ' of ' + p.steps.length }, rail),
      h(MB.BentoCard, { span: 8, title: (cur + 1) + '. ' + st.title, meta: st.meta },
        st.help ? h(Help, { title: st.helpTitle }, st.help) : null,
        h('div', { className: 'app-form' }, st.render()),
        h('div', { className: 'app-actions app-wizard-nav' },
          cur > 0 ? h(MB.Button, { onClick: function () { p.onStep(cur - 1); } }, 'Back') : null,
          last ? (p.finish || null) : h(MB.Button, { variant: 'primary', iconAfter: 'chevron-right', disabled: !st.ready, title: st.ready ? undefined : (st.why || 'Fill in this step first'), onClick: function () { p.onStep(cur + 1); } }, 'Next'),
          !st.ready && st.why ? h('span', { className: 'mb-hint' }, st.why) : null)));
  }
  /* A modal in the design's dialog style. */
  function Dialog(p) {
    var ref = R.useRef(null);
    R.useEffect(function () {
      var el = ref.current && ref.current.querySelector('input:not([type=hidden]):not([disabled]), select, textarea');
      if (el) el.focus();
    }, []);
    return h('div', { className: 'mb-scrim', onKeyDown: function (e) { if (e.key === 'Escape' && p.onClose) p.onClose(); } },
      h('div', { className: 'mb', role: 'dialog', 'aria-modal': 'true', 'aria-label': p.title, ref: ref, style: { width: 'min(' + (p.width || 560) + 'px, 100%)' } },
        h('div', { className: 'mb-dialog app-dialog' },
          h('div', { className: 'mb-dialog-head' }, h('span', { className: 'mb-ico' }, h(window.MB.Icon, { name: p.icon || 'settings', size: 17 })),
            h('div', null, h('h2', null, p.title), p.description ? h('p', null, p.description) : null)),
          h('div', { className: 'mb-dialog-body' }, p.children),
          p.footer ? h('div', { className: 'mb-dialog-foot' }, p.footer) : null)));
  }
  /* A dialog with a form: `onSubmit` returns a promise; errors stay in the dialog. */
  /* A form, in a dialog or (inline) in a page. With onTest (and testKey,
     the details being tested): a Test connection button that saves
     nothing, its result (connected, or what to change), and Save only
     once the current details passed. */
  function FormDialog(p) {
    var act = useAction(), tact = useAction(), ts = R.useState(null), tr = ts[0], setTr = ts[1];
    var tested = !!tr && tr.key === p.testKey, passed = tested && tr.r.ok, blocked = !!p.onTest && !passed;
    function submit(e) {
      if (e) e.preventDefault();
      if (blocked) return;
      /* Done: a dialog closes by itself (no Cancel needed), before onDone,
         which may open the next one (a secret shown once). stayOpen: the
         dialog shows the result itself (an install command). */
      act.run(p.onSubmit().then(function (r) {
        if (!p.inline && !p.stayOpen && p.onClose) p.onClose();
        if (p.onDone) p.onDone(r);
      }));
    }
    function test() {
      var k = p.testKey;
      setTr(null);
      tact.run(p.onTest().then(function (r) { setTr({ key: k, r: r }); }));
    }
    var MB = window.MB, F = R.Fragment;
    var testBtn = p.onTest ? h(MB.Button, { variant: passed ? undefined : 'primary', icon: 'activity', disabled: tact.state.busy || p.testDisabled, onClick: test }, tact.state.busy ? 'Testing…' : tr ? 'Test again' : 'Test connection') : null;
    var testView = p.onTest ? h(F, null,
      h(ActionResult, { action: tact, failTitle: 'Could not test' }),
      tested ? h(MB.Alert, { tone: tr.r.ok ? 'good' : 'danger', title: tr.r.ok ? 'Connected' : 'Not connected: change the details above and test again' }, tr.r.message) : null,
      tr && !tested ? h(MB.Alert, { tone: 'info', title: 'The details changed' }, 'Test the connection again before you save.') : null,
      !tr ? h('p', { className: 'mb-hint' }, 'Test the connection first: nothing is saved until it works.') : null) : null;
    var disabled = act.state.busy || p.disabled || blocked;
    /* Inline: the same form inside a page (a wizard step), no modal. */
    if (p.inline) {
      return h('form', { className: 'app-form', onSubmit: submit },
        p.description ? h('p', { className: 'mb-t2' }, p.description) : null,
        p.children, testView, h(ActionResult, { action: act }),
        h('div', { className: 'app-actions' }, testBtn,
          h(MB.Button, { variant: p.onTest && !passed ? undefined : 'primary', type: 'submit', icon: p.submitIcon || 'check', disabled: disabled }, act.state.busy ? 'Working…' : (p.submitLabel || 'Save')),
          p.audit === false ? null : h('span', { className: 'mb-audit mb-t3' }, 'Written to the audit log')));
    }
    return h(Dialog, { title: p.title, description: p.description, icon: p.icon, width: p.width, onClose: p.onClose,
      footer: h(R.Fragment, null, p.audit === false ? null : h('span', { className: 'mb-audit mb-t3' }, 'Written to the audit log'),
        h(MB.Button, { onClick: p.onClose }, 'Cancel'), testBtn,
        h(MB.Button, { variant: p.danger ? 'danger' : 'primary', icon: p.submitIcon || 'check', disabled: disabled, onClick: submit }, act.state.busy ? 'Working…' : (p.submitLabel || 'Save'))) },
      h('form', { className: 'app-form app-form-dialog', onSubmit: submit }, p.children, testView, h(ActionResult, { action: act }), h('button', { type: 'submit', hidden: true })));
  }
  /* A secret shown exactly once, with a copy button. */
  function SecretOnce(p) {
    var MB = window.MB, cs = R.useState(false), copied = cs[0], setCopied = cs[1];
    return h(Dialog, { title: p.title, icon: 'key', onClose: p.onClose, footer: h(MB.Button, { variant: 'primary', onClick: p.onClose }, 'I have saved it') },
      h('p', { className: 'mb-t2' }, p.note || 'Copy it now: it is shown only this once.'),
      h('div', { className: 'app-secret mb-mono' }, p.secret),
      h('div', { className: 'mb-row', style: { marginTop: 8 } }, h(MB.Button, { size: 'sm', icon: copied ? 'check' : 'link', onClick: function () {
        try { navigator.clipboard.writeText(p.secret).then(function () { setCopied(true); }); } catch (e) { /* select and copy by hand */ }
      } }, copied ? 'Copied' : 'Copy')));
  }
  /* Typed-confirmation delete built on MB.ConfirmDialog. */
  function useDialog() { var s = R.useState(null); return { open: s[0], show: s[1], close: function () { s[1](null); } }; }
  function lines(t) { return String(t || '').split('\n').map(function (x) { return x.trim(); }).filter(Boolean); }
  function role() { return (me || {}).effective_role; }
  function can(r) { var order = { viewer: 0, operator: 1, admin: 2 }; return (order[role()] || 0) >= order[r]; }

  /* An area's sub-menu: tabs that change the address (#area/tab), so links,
     the back button and notifications can open a tab directly. */
  function Tabs(p) {
    var MB = window.MB, ref = R.useRef(null), fs = R.useState(''), fade = fs[0], setFade = fs[1];
    /* On a narrow screen the bar scrolls sideways: keep the open tab in
       sight and fade the edge that has more tabs behind it. */
    function measure() {
      var el = ref.current;
      if (!el) return;
      var more = el.scrollWidth > el.clientWidth + 2;
      setFade((more && el.scrollLeft > 2 ? ' is-more-l' : '') + (more && el.scrollLeft + el.clientWidth < el.scrollWidth - 2 ? ' is-more-r' : ''));
    }
    R.useEffect(function () {
      var el = ref.current, on = el && el.querySelector('.is-on');
      if (on && el.scrollWidth > el.clientWidth) el.scrollLeft = Math.max(0, el.scrollLeft + on.getBoundingClientRect().left - el.getBoundingClientRect().left - (el.clientWidth - on.offsetWidth) / 2);
      measure();
    }, [p.active]);
    R.useEffect(function () {
      window.addEventListener('resize', measure);
      return function () { window.removeEventListener('resize', measure); };
    }, []);
    return h('nav', { ref: ref, onScroll: measure, className: (p.vertical ? 'app-tabs app-tabs-v' : 'app-tabs mb-span-12') + fade, 'aria-label': p.label || 'Sections' },
      p.tabs.filter(Boolean).map(function (t) {
        var on = t.id === p.active;
        return h('a', { key: t.id, href: '#' + p.base + '/' + t.id, className: 'app-tab' + (on ? ' is-on' : ''), 'aria-current': on ? 'page' : undefined },
          t.icon ? h(MB.Icon, { name: t.icon, size: 15 }) : null, h('span', null, t.label),
          t.count ? h('span', { className: 'app-tab-count' + (t.tone ? ' is-' + t.tone : ''), 'aria-label': t.count + ' ' + (t.countLabel || '') }, t.count) : null);
      }));
  }
  /* A ring showing a part of a whole (0..1). */
  function Ring(p) {
    var r = 15, c = 2 * Math.PI * r, v = Math.max(0, Math.min(1, p.value || 0));
    return h('svg', { className: 'app-ring' + (p.tone ? ' is-' + p.tone : ''), viewBox: '0 0 40 40', role: 'img', 'aria-label': p.label || Math.round(v * 100) + '%' },
      h('circle', { cx: 20, cy: 20, r: r, className: 'app-ring-bg' }),
      v <= 0 ? null : h('circle', { cx: 20, cy: 20, r: r, className: 'app-ring-fg', strokeDasharray: (v * c).toFixed(2) + ' ' + c.toFixed(2), transform: 'rotate(-90 20 20)' }));
  }
  /* A summary tile at the top of an area: a ring or an icon, a big value, a
     label and a line; the whole tile links to the tab it summarises. */
  function Tile(p) {
    var MB = window.MB;
    return h('a', { href: p.href, className: 'app-tile' + (p.tone ? ' is-' + p.tone : '') + (p.on ? ' is-on' : '') },
      p.bars ? h(Bars, { values: p.bars, label: p.ringLabel, tone: p.tone }) : p.ring != null ? h(Ring, { value: p.ring, tone: p.tone, label: p.ringLabel }) : h('span', { className: 'app-tile-icon' }, h(MB.Icon, { name: p.icon || 'info', size: 20 })),
      h('span', { className: 'app-tile-text' },
        h('span', { className: 'app-tile-value' }, p.value),
        h('span', { className: 'app-tile-label' }, p.label),
        p.sub ? h('span', { className: 'app-tile-sub' }, p.sub) : null));
  }
  /* Small bars (e.g. events per day), values as counts. */
  function Bars(p) {
    var max = Math.max.apply(null, p.values.concat([1])), n = p.values.length, w = 44 / n;
    return h('svg', { className: 'app-bars' + (p.tone ? ' is-' + p.tone : ''), viewBox: '0 0 44 44', role: 'img', 'aria-label': p.label || '' },
      p.values.map(function (v, i) { var bh = v ? Math.max(2, v / max * 40) : 1; return h('rect', { key: i, x: i * w + 0.5, y: 44 - bh, width: Math.max(1, w - 1), height: bh, rx: 0.5 }); }));
  }
  /* A detail page's address with an optional tab at the end:
     #disk/<id>/history → { id, tab: 'history' }. */
  function subTab(route, tabs) {
    var parts = String(route.id || '').split('/'), last = parts[parts.length - 1];
    if (parts.length > 1 && tabs.indexOf(last) >= 0) return { id: parts.slice(0, -1).join('/'), tab: last };
    return { id: route.id, tab: tabs[0] };
  }
  function Tiles(p) { return h('div', { className: 'app-tiles mb-span-12' }, p.children); }
  /* A small switch between views of one list (e.g. tiles / table). */
  function Chips(p) {
    return h('div', { className: 'mb-filters', role: 'group', 'aria-label': p.label || 'Filter' }, p.options.map(function (x) {
      return h('button', { key: x[0], type: 'button', className: 'mb-chip', 'aria-pressed': String(p.value === x[0]), onClick: function () { p.onChange(x[0]); } }, x[1]);
    }));
  }

  /* A running job's live state (GET /jobs/{id} › live): what it does now,
     how far it is, how fast, and the file being read. The bar never goes
     back within a step; while restic still counts the files there is no
     percentage (its total keeps growing). `compact` for small places. */
  function LiveJob(p) {
    var l = p.live, MB = window.MB;
    if (!l) return h('p', { className: 'mb-t3', role: 'status' }, 'Starting…');
    var step = l.steps ? 'Part ' + l.step + ' of ' + l.steps + (l.item ? ' (' + l.item + ')' : '') + ': ' : '';
    var head = l.stopping
      ? h('p', { className: 'app-live-head', role: 'status' }, h(MB.Icon, { name: 'loader', size: 15, spin: true }), h('b', null, 'Stopping…'), h('span', { className: 'mb-t3' }, ' waiting for the current step to stop; the job then ends as cancelled.'))
      : h('p', { className: 'app-live-head', role: 'status' }, h(MB.Icon, { name: 'loader', size: 15, spin: true }), h('b', null, step + l.phase), h('span', { className: 'mb-t3' }, ' · for ' + secs(l.seconds_elapsed)));
    var bar = null;
    if (l.reading && l.counting) bar = h('p', { className: 'mb-t3' }, 'Still counting what to back up: ' + l.total_files + ' files, ' + bytes(l.total_bytes) + ' found so far; ' + bytes(l.bytes_done) + ' read. The percentage starts once counting is done.');
    else if (l.reading && l.percent !== null && l.percent !== undefined) bar = h(MB.Progress, { value: l.percent * 100, live: true, tone: 'info', label: (p.label || 'Job') + ' progress' });
    else if (l.reading) bar = h('p', { className: 'mb-t3' }, bytes(l.bytes_done) + ' read so far (this kind of backup has no known total size)');
    var left = l.seconds_remaining !== null && l.seconds_remaining !== undefined ? 'about ' + secs(l.seconds_remaining) : l.counting ? 'after counting' : '—';
    if (p.compact) return h('div', { className: 'app-live is-compact' }, head, bar,
      l.reading && !l.stopping ? h('p', { className: 'mb-t3' }, rate(l.bytes_per_second) + ' · ' + left + ' left') : null);
    return h('div', { className: 'app-live' }, head, bar,
      l.reading ? h('div', { className: 'mb-metrics' },
        h(MB.Metric, { label: 'Read', value: bytes(l.bytes_done), sub: l.total_bytes ? 'of ' + bytes(l.total_bytes) + (l.counting ? ' found so far' : '') : '' }),
        h(MB.Metric, { label: 'Files', value: String(l.files_done), sub: l.total_files ? 'of ' + l.total_files + (l.counting ? ' found so far' : '') : '' }),
        h(MB.Metric, { label: 'Speed', value: rate(l.bytes_per_second), sub: 'average so far' }),
        h(MB.Metric, { label: 'Time left', value: left, sub: l.seconds_remaining !== null && l.seconds_remaining !== undefined ? 'at the average speed so far' : '' })) : null,
      l.current_files && l.current_files.length ? h('div', { className: 'app-live-files' }, h('span', { className: 'mb-t3' }, 'Reading now'),
        h('ul', null, l.current_files.map(function (f, i) { return h('li', { key: i, className: 'mb-mono' }, f); }))) : null,
      l.error_count ? h('p', { className: 'mb-t3' }, l.error_count + ' file' + (l.error_count === 1 ? '' : 's') + ' could not be read so far (listed in the log at the end).') : null);
  }

  /* "Check for new disks": the hub asks the system to read the USB disks
     again and looks at every device it does not use yet. Read-only, for
     operators and admins. Returns the button and the result line. */
  function useRescan(onDone) {
    var s = R.useState({ busy: false, msg: null, tone: null }), st = s[0], set = s[1];
    function go() {
      set({ busy: true, msg: null, tone: null });
      api('/devices/rescan', { method: 'POST', body: {} }).then(function (r) {
        var devs = r.devices || [];
        var usb = devs.filter(function (d) { return d.device && d.device.usb; }).length;
        var open = devs.filter(function (d) { return ['new', 'foreign', 'not_allowed', 'error', 'hardware_changed'].indexOf(d.status) >= 0; }).length;
        var msg = usb + ' USB disk' + (usb === 1 ? '' : 's') + ' plugged in' + (open ? ' · ' + open + ' waiting for a decision (Devices)' : '') + '.';
        if (r.probe_error) msg += ' The system could not read the disks again (' + r.probe_error + '); if a disk is still missing, unplug it and plug it in again.';
        else if (!usb) msg += ' If the disk is plugged in, check the cable and, on a virtual machine, that its USB port or device is passed through to this machine.';
        set({ busy: false, tone: r.probe_error ? 'warning' : 'good', msg: msg });
        if (onDone) onDone();
      }, function (e) { set({ busy: false, tone: 'danger', msg: e.message || String(e) }); });
    }
    var MB = window.MB;
    return {
      button: can('operator') ? h(MB.Button, { size: 'sm', variant: 'ghost', icon: 'refresh', onClick: go, disabled: st.busy }, st.busy ? 'Checking…' : 'Check for new disks') : null,
      result: st.msg ? h(MB.Alert, { tone: st.tone, title: st.tone === 'danger' ? 'Could not check for disks' : 'Checked the USB disks', onClose: function () { set({ busy: false, msg: null, tone: null }); } }, st.msg) : null
    };
  }

  window.MBApp = {
    useForm: useForm, Field: Field, Check: Check, Help: Help, Wizard: Wizard, Dialog: Dialog, FormDialog: FormDialog, SecretOnce: SecretOnce, useDialog: useDialog, lines: lines, can: can,
    api: api, loadMe: loadMe, me: function () { return me; }, useLoad: useLoad, startStream: startStream, onEvent: onEvent, useConnected: useConnected,
    bytes: bytes, utc: utc, utcShort: utcShort, date: date, dateTime: dateTime, ago: ago, span: span, duration: duration, short: short, rate: rate, secs: secs,
    diskState: diskState, jobState: jobState, eventSeverity: eventSeverity, kindLabel: kindLabel, destName: destName, index: index,
    Kv: Kv, Table: Table, useAction: useAction, ActionResult: ActionResult, cardState: cardState,
    Tabs: Tabs, Ring: Ring, Bars: Bars, subTab: subTab, Tile: Tile, Tiles: Tiles, Chips: Chips, LiveJob: LiveJob, useRescan: useRescan
  };
  window.MBPages = window.MBPages || {};
})();
