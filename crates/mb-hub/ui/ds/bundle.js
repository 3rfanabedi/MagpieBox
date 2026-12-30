/* @ds-bundle: {"format":4,"namespace":"MB","components":[{"name":"Icon"},{"name":"Logo"},{"name":"Button"},{"name":"Badge"},{"name":"BentoGrid"},{"name":"BentoCard"},{"name":"Metric"},{"name":"HealthPanel"},{"name":"OutcomeStrip"},{"name":"StorageOverview"},{"name":"Progress"},{"name":"JobTable"},{"name":"ExecutionTimeline"},{"name":"DiskList"},{"name":"VerificationSummary"},{"name":"ScheduleList"},{"name":"CatalogueSummary"},{"name":"SiteTopology"},{"name":"EventStream"},{"name":"Alert"},{"name":"ConfirmDialog"},{"name":"Menu"},{"name":"AppShell"}]} */
(function () {
  var R = window.React, h = R.createElement, F = R.Fragment;
  function cx() { return Array.prototype.filter.call(arguments, Boolean).join(' '); }
  function pct(v) { return Math.max(0, Math.min(100, v)) + '%'; }

  /* ------------------------------------------------------------ icons (24 grid, 1.6 stroke) */
  var C9 = 'M12 3a9 9 0 1 0 0 18 9 9 0 0 0 0-18z';
  var P = {
    overview: ['M4 4h7v9H4z', 'M13 4h7v5h-7z', 'M13 11h7v9h-7z', 'M4 15h7v5H4z'],
    drive: ['M4 13.5h16a1 1 0 0 1 1 1V19a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1v-4.5a1 1 0 0 1 1-1z', 'M3.3 14.2L6.4 5.3A1.8 1.8 0 0 1 8.1 4h7.8a1.8 1.8 0 0 1 1.7 1.3l3.1 8.9', 'M17 16.8v.1', 'M14 16.8v.1'],
    jobs: ['M5 5.5l6 4-6 4z', 'M14 7h6', 'M14 12h6', 'M5 17.5h15'],
    calendar: ['M5 5h14a1 1 0 0 1 1 1v13a1 1 0 0 1-1 1H5a1 1 0 0 1-1-1V6a1 1 0 0 1 1-1z', 'M4 10h16', 'M9 3v4', 'M15 3v4'],
    'shield-check': ['M12 3l7.5 3v5.6c0 4.4-3.1 8-7.5 9.4-4.4-1.4-7.5-5-7.5-9.4V6z', 'M8.8 12.2l2.3 2.3 4.2-4.6'],
    shield: ['M12 3l7.5 3v5.6c0 4.4-3.1 8-7.5 9.4-4.4-1.4-7.5-5-7.5-9.4V6z'],
    'shield-alert': ['M12 3l7.5 3v5.6c0 4.4-3.1 8-7.5 9.4-4.4-1.4-7.5-5-7.5-9.4V6z', 'M12 8v4.5', 'M12 15.6v.1'],
    catalogue: ['M12 3c4.4 0 8 1.3 8 3s-3.6 3-8 3-8-1.3-8-3 3.6-3 8-3z', 'M4 6v12c0 1.7 3.6 3 8 3s8-1.3 8-3V6', 'M4 12c0 1.7 3.6 3 8 3s8-1.3 8-3'],
    sites: ['M12 4.5a2 2 0 1 0 0 4 2 2 0 0 0 0-4z', 'M5 15.5a2 2 0 1 0 0 4 2 2 0 0 0 0-4z', 'M19 15.5a2 2 0 1 0 0 4 2 2 0 0 0 0-4z', 'M11 8.3l-4.8 7.4', 'M13 8.3l4.8 7.4', 'M7 17.5h10'],
    logs: ['M6 4h9l4 4v12H6z', 'M15 4v4h4', 'M9 12h7', 'M9 15.5h7', 'M9 8.5h3'],
    bell: ['M6 16v-5a6 6 0 0 1 12 0v5l1.5 2h-15z', 'M10 20.5a2 2 0 0 0 4 0'],
    settings: ['M4 7h9', 'M17 7h3', 'M4 17h3', 'M11 17h9', 'M15 5a2 2 0 1 0 0 4 2 2 0 0 0 0-4z', 'M9 15a2 2 0 1 0 0 4 2 2 0 0 0 0-4z'],
    'panel-left': ['M4 5h16v14H4z', 'M9.5 5v14'],
    search: ['M11 4a7 7 0 1 0 0 14 7 7 0 0 0 0-14z', 'M20 20l-4-4'],
    'chevron-down': ['M6.5 9.5l5.5 5.5 5.5-5.5'],
    'help-circle': ['M12 21a9 9 0 1 0 0-18 9 9 0 0 0 0 18z', 'M9.6 9.3a2.5 2.5 0 0 1 4.8.9c0 1.7-2.4 2.3-2.4 3.6', 'M12 17.2h.01'],
    'chevron-left': ['M14.5 6.5L9 12l5.5 5.5'],
    'chevron-right': ['M9.5 6.5l5.5 5.5-5.5 5.5'],
    'arrow-right': ['M5 12h14', 'M13.5 6.5L19 12l-5.5 5.5'],
    check: ['M5 12.5l4.5 4.5L19 7.5'],
    'check-circle': [C9, 'M8 12.2l2.7 2.7L16.2 9.4'],
    x: ['M6.5 6.5l11 11', 'M17.5 6.5l-11 11'],
    'alert-triangle': ['M12 3.8l9 15.7H3z', 'M12 10v4.2', 'M12 17.2v.1'],
    'alert-octagon': ['M8.2 3h7.6L21 8.2v7.6L15.8 21H8.2L3 15.8V8.2z', 'M12 7.8v5', 'M12 16.2v.1'],
    'x-octagon': ['M8.2 3h7.6L21 8.2v7.6L15.8 21H8.2L3 15.8V8.2z', 'M9.2 9.2l5.6 5.6', 'M14.8 9.2l-5.6 5.6'],
    info: [C9, 'M12 11v5', 'M12 7.8v.1'],
    help: [C9, 'M9.6 9.4a2.5 2.5 0 1 1 3.4 2.4c-.6.3-1 .8-1 1.4v.6', 'M12 16.8v.1'],
    clock: [C9, 'M12 7.5V12l3 2'],
    loader: ['M12 3a9 9 0 1 1-9 9'],
    queue: ['M9 6.5h11', 'M9 12h11', 'M9 17.5h11', 'M4.5 6.5v.1', 'M4.5 12v.1', 'M4.5 17.5v.1'],
    plug: ['M9 2.5v4.5', 'M15 2.5v4.5', 'M6.5 7h11v3.5a5.5 5.5 0 0 1-11 0z', 'M12 16v5.5'],
    unplug: ['M9 2.5v4.5', 'M15 2.5v4.5', 'M6.5 7h11v3.5a5.5 5.5 0 0 1-11 0z', 'M12 16v5.5', 'M3.5 3.5l17 17'],
    ban: [C9, 'M5.7 5.7l12.6 12.6'],
    'minus-circle': [C9, 'M8 12h8'],
    'plus-circle': [C9, 'M12 8v8', 'M8 12h8'],
    archive: ['M4 4.5h16v4H4z', 'M5.5 8.5v10.5h13V8.5', 'M10 12.5h4'],
    link: ['M10 14a4 4 0 0 0 5.7 0l3-3a4 4 0 0 0-5.7-5.7l-1 1', 'M14 10a4 4 0 0 0-5.7 0l-3 3a4 4 0 0 0 5.7 5.7l1-1'],
    unlink: ['M15.5 13.2l3.2-3.2a4 4 0 0 0-5.7-5.7l-1 1', 'M8.5 10.8l-3.2 3.2a4 4 0 0 0 5.7 5.7l1-1', 'M4 4l16 16'],
    server: ['M5 4h14a1 1 0 0 1 1 1v5a1 1 0 0 1-1 1H5a1 1 0 0 1-1-1V5a1 1 0 0 1 1-1z', 'M5 13h14a1 1 0 0 1 1 1v5a1 1 0 0 1-1 1H5a1 1 0 0 1-1-1v-5a1 1 0 0 1 1-1z', 'M7.5 7.5v.1', 'M7.5 16.5v.1'],
    cloud: ['M7 18.5a4.5 4.5 0 0 1-.6-8.96 6 6 0 0 1 11.6 1.46 3.75 3.75 0 0 1-.5 7.5z'],
    box: ['M4 7.5L12 4l8 3.5v9L12 20l-8-3.5z', 'M4 7.5l8 3.5 8-3.5', 'M12 11v9'],
    folder: ['M3.5 6.5A1.5 1.5 0 0 1 5 5h4.5l2 2.5H19a1.5 1.5 0 0 1 1.5 1.5v9A1.5 1.5 0 0 1 19 19.5H5A1.5 1.5 0 0 1 3.5 18z'],
    user: ['M12 4a4 4 0 1 0 0 8 4 4 0 0 0 0-8z', 'M4.5 20.5a7.5 7.5 0 0 1 15 0'],
    key: ['M8 11a4 4 0 1 0 0 8 4 4 0 0 0 0-8z', 'M10.8 12.2L19.5 3.5', 'M16.5 6.5l3 3'],
    logout: ['M10 5H5v14h5', 'M14 8l4 4-4 4', 'M18 12H9'],
    moon: ['M20 14.5A8 8 0 0 1 9.5 4a8 8 0 1 0 10.5 10.5z'],
    sun: ['M12 8a4 4 0 1 0 0 8 4 4 0 0 0 0-8z', 'M12 2.5v2M12 19.5v2M4.5 12h-2M21.5 12h-2M6.3 6.3L4.9 4.9M19.1 19.1l-1.4-1.4M17.7 6.3l1.4-1.4M4.9 19.1l1.4-1.4'],
    refresh: ['M19.5 10.5A7.5 7.5 0 0 0 5.8 7.2L4.5 8.5', 'M4.5 4.5v4h4', 'M4.5 13.5a7.5 7.5 0 0 0 13.7 3.3l1.3-1.3', 'M19.5 19.5v-4h-4'],
    trash: ['M4.5 6.5h15', 'M9 6.5V4.5h6v2', 'M6.5 6.5l1 13h9l1-13', 'M10 10.5v6', 'M14 10.5v6'],
    scissors: ['M6 4a2.5 2.5 0 1 0 0 5 2.5 2.5 0 0 0 0-5z', 'M6 15a2.5 2.5 0 1 0 0 5 2.5 2.5 0 0 0 0-5z', 'M8.2 8.2L20 19', 'M8.2 15.8L20 5'],
    more: ['M5.5 12v.1', 'M12 12v.1', 'M18.5 12v.1'],
    menu: ['M4 6.5h16', 'M4 12h16', 'M4 17.5h16'],
    activity: ['M3 12h4l3 7 4-14 3 7h4'],
    disconnect: ['M5 12.5a10 10 0 0 1 4-2.4', 'M2 9a14.5 14.5 0 0 1 5.3-3.2', 'M19 12.5a10 10 0 0 0-2.9-2', 'M22 9a14.5 14.5 0 0 0-8.5-3.9', 'M8.5 16a5 5 0 0 1 4.5-1.2', 'M12 19.5v.1', 'M3.5 3.5l17 17'],
    inbox: ['M4 13.5l2.5-8.5h11L20 13.5V19H4z', 'M4 13.5h5l1 2h4l1-2h5']
  };
  var FILLED = {};
  function Icon(p) {
    var name = p.name || 'info', d = P[name] || P.info, s = p.size || 16;
    return h('svg', { className: cx('mb-icon', p.spin && 'mb-spin', p.className), width: s, height: s, viewBox: '0 0 24 24', fill: FILLED[name] ? 'currentColor' : 'none', stroke: 'currentColor', strokeWidth: p.strokeWidth || 1.6, strokeLinecap: 'round', strokeLinejoin: 'round', 'aria-hidden': p.title ? undefined : 'true', role: p.title ? 'img' : undefined },
      p.title ? h('title', null, p.title) : null, d.map(function (x, i) { return h('path', { key: i, d: x }); }));
  }

  /* ------------------------------------------------------------ brand */
  function Mark(p) {
    var s = p.size || 28;
    return h('svg', { className: 'mb-mark', width: s, height: s, viewBox: '0 0 32 32', role: 'img', 'aria-label': p.label || 'MagpieBox' },
      h('rect', { className: 'box', width: 32, height: 32, rx: 7 }),
      h('circle', { className: 'ink', cx: 21, cy: 10.2, r: 3.7 }),
      h('path', { className: 'ink', d: 'M24.2 8.8L29 10.7l-4.8 1.5z' }),
      h('path', { className: 'ink', d: 'M17.4 9.4l7.2 2.2-1.4 5-4.6 3.8-5-2-1.2-3.4z' }),
      h('path', { className: 'ink', d: 'M12.2 14.6l4.2 4.2-9.8 9.6-3.2-.6z' }),
      h('path', { className: 'lit', d: 'M17.6 19.6l6-5.4-1 3z' }),
      h('path', { className: 'lit', d: 'M14.2 15.2l5.4-2.2-2.4 4z' }),
      h('circle', { className: 'eye', cx: 21.9, cy: 9.4, r: .85 }),
      h('path', { className: 'ink', d: 'M18.8 20l.6 3.2h1v-3.6z' }),
      h('rect', { className: 'ink', x: 15, y: 23.2, width: 13, height: 1.7, rx: .85 }));
  }
  function Logo(p) {
    var s = p.size || 28;
    return h(p.href ? 'a' : 'span', { className: 'mb-logo', href: p.href, 'aria-label': 'MagpieBox' + (p.href ? ' — Overview' : '') },
      h(Mark, { size: s, label: '' }),
      p.wordmark === false ? null : h('span', { className: 'mb-logo-word', style: { fontSize: Math.round(s * .55) } }, 'Magpie', h('b', null, 'Box')));
  }

  /* ------------------------------------------------------------ status language */
  var S = {
    disk: {
      connected: ['good', 'plug', 'Connected'], offline: ['offline', 'drive', 'Offline · available'], scheduled: ['info', 'calendar', 'Scheduled'],
      writing: ['info', 'loader', 'Writing'], attention: ['warning', 'alert-triangle', 'Needs attention'], failed: ['danger', 'x-octagon', 'Failed'],
      quarantined: ['danger', 'shield-alert', 'Quarantined'], new: ['warning', 'plus-circle', 'New · approve'], retired: ['offline', 'archive', 'Retired']
    },
    job: {
      running: ['info', 'loader', 'Running'], queued: ['neutral', 'queue', 'Queued'], waiting: ['warning', 'plug', 'Waiting for disk'],
      succeeded: ['good', 'check-circle', 'Succeeded'], partial: ['warning', 'alert-triangle', 'Partial'], failed: ['danger', 'x-octagon', 'Failed'],
      missed: ['warning', 'minus-circle', 'Missed'], cancelled: ['offline', 'ban', 'Cancelled']
    },
    verify: {
      verified: ['verified', 'shield-check', 'Verified'], unverified: ['neutral', 'shield', 'Not verified yet'], overdue: ['warning', 'clock', 'Check overdue'],
      failed: ['danger', 'shield-alert', 'Integrity failed'], running: ['info', 'loader', 'Verifying']
    },
    site: { local: ['verified', 'server', 'Local hub'], connected: ['good', 'link', 'Connected'], stale: ['warning', 'clock', 'Stale'], lost: ['danger', 'unlink', 'Lost'] },
    severity: { info: ['info', 'info', 'Info'], ok: ['good', 'check-circle', 'OK'], verified: ['verified', 'shield-check', 'Verified'], warning: ['warning', 'alert-triangle', 'Warning'], error: ['danger', 'alert-octagon', 'Error'], audit: ['neutral', 'user', 'Admin'] },
    health: { healthy: ['good', 'check-circle', 'Healthy'], degraded: ['warning', 'alert-triangle', 'Degraded'], down: ['danger', 'alert-octagon', 'Down'], unknown: ['offline', 'help', 'Unknown'] }
  };
  function stateOf(kind, state) { var s = (S[kind] || {})[state]; return s ? { tone: s[0], icon: s[1], label: s[2] } : { tone: 'neutral', icon: 'help', label: String(state) }; }
  function Badge(p) {
    var s = stateOf(p.kind || 'job', p.state), label = p.label || s.label;
    if (p.variant === 'dot') return h('span', { className: cx('mb-badge-dot', 'mb-tone-' + s.tone, p.className) }, h('i', { className: s.icon === 'loader' ? 'mb-pulse' : '' }), label);
    return h('span', { className: cx('mb-badge', 'mb-tone-' + s.tone, p.className), title: p.title },
      h(Icon, { name: s.icon, size: 12, spin: s.icon === 'loader', strokeWidth: 1.9 }), label,
      p.detail ? h('span', { style: { opacity: .75, fontWeight: 400 } }, '· ' + p.detail) : null);
  }

  /* ------------------------------------------------------------ button */
  function Button(p) {
    var iconOnly = !p.children;
    return h(p.href && !p.disabled ? 'a' : 'button', {
      type: p.href ? undefined : (p.type || 'button'), href: p.disabled ? undefined : p.href,
      className: cx('mb-btn', 'mb-btn-' + (p.variant || 'secondary'), p.size === 'sm' && 'mb-btn-sm', iconOnly && 'mb-btn-icon', p.className),
      onClick: p.disabled ? undefined : p.onClick, disabled: p.disabled || undefined, title: p.title || p['aria-label'],
      'aria-label': p['aria-label'], 'aria-expanded': p['aria-expanded'], 'aria-haspopup': p['aria-haspopup'], style: p.style
    }, p.icon ? h(Icon, { name: p.icon, size: p.size === 'sm' ? 14 : 16, spin: p.icon === 'loader' }) : null, p.children, p.iconAfter ? h(Icon, { name: p.iconAfter, size: 14 }) : null);
  }

  /* ------------------------------------------------------------ menu (popover) */
  function Menu(p) {
    var st = R.useState(false), open = st[0], setOpen = st[1], ref = R.useRef(null);
    R.useEffect(function () {
      if (!open) return;
      function off(e) { if (ref.current && !ref.current.contains(e.target)) setOpen(false); }
      function esc(e) { if (e.key === 'Escape') setOpen(false); }
      document.addEventListener('mousedown', off); document.addEventListener('keydown', esc);
      return function () { document.removeEventListener('mousedown', off); document.removeEventListener('keydown', esc); };
    }, [open]);
    var trig = p.renderTrigger({ onClick: function () { setOpen(!open); }, 'aria-expanded': open, 'aria-haspopup': 'menu' });
    return h('div', { className: 'mb-menu-wrap', ref: ref }, trig,
      open ? h('div', { className: cx('mb-menu', p.align === 'left' && 'left'), role: 'menu', style: p.width ? { minWidth: p.width } : undefined }, (p.items || []).map(function (it, i) {
        if (it.sep) return h('div', { key: i, className: 'mb-menu-sep', role: 'separator' });
        if (it.heading) return h('div', { key: i, className: 'mb-menu-label mb-eyebrow' }, it.heading);
        if (it.render) return h(F, { key: i }, it.render());
        return h('button', { key: i, type: 'button', className: 'mb-menu-item', role: it.checked != null ? 'menuitemradio' : 'menuitem', 'aria-checked': it.checked != null ? String(!!it.checked) : undefined,
          onClick: function () { setOpen(false); if (it.onSelect) it.onSelect(); } },
          it.icon ? h(Icon, { name: it.icon, size: 15 }) : null, it.label, it.meta ? h('small', null, it.meta) : null, it.checked ? h(Icon, { name: 'check', size: 14 }) : null);
      })) : null);
  }

  /* ------------------------------------------------------------ bento */
  function BentoGrid(p) {
    return h('div', { className: 'mb-bento-wrap' }, h('div', { className: cx('mb-bento', p.layout && 'mb-bento-' + p.layout, p.className), style: p.style }, p.children));
  }
  function CardState(p) {
    var map = { loading: null, empty: ['inbox', 'Nothing here yet'], error: ['alert-octagon', 'Could not load'], disconnected: ['disconnect', 'Hub unreachable'] };
    if (p.state === 'loading') {
      return h('div', { className: 'mb-card-body', 'aria-busy': 'true' }, h('span', { className: 'mb-sr' }, 'Loading'),
        [70, 92, 54, 80].map(function (w, i) { return h('span', { key: i, className: 'mb-skel', style: { height: i ? 12 : 26, width: w + '%' } }); }));
    }
    var m = map[p.state];
    return h('div', { className: 'mb-card-state', role: p.state === 'error' ? 'alert' : undefined },
      h(Icon, { name: m[0], size: 22 }), h('b', null, p.title || m[1]), p.text ? h('p', null, p.text) : null, p.action || null);
  }
  function BentoCard(p) {
    var state = p.state || 'ready';
    var body = state === 'ready' || state === 'stale'
      ? h('div', { className: 'mb-card-body' }, p.children)
      : h(CardState, { state: state, title: p.stateTitle, text: p.stateText, action: p.stateAction });
    return h('section', {
      className: cx('mb-card', p.area && 'mb-area-' + p.area, p.span && 'mb-span-' + p.span, p.rows === 2 && 'mb-rows-2', p.flush && 'mb-card-flush', p.hero && 'mb-card-hero', p.tone && 'mb-tone-' + p.tone, state === 'error' && 'is-error', state === 'stale' && 'is-stale', p.className),
      'aria-labelledby': p.id ? p.id + '-t' : undefined, id: p.id, style: p.style
    },
      (p.title || p.actions) ? h('header', { className: 'mb-card-head' },
        p.icon ? h(Icon, { name: p.icon, size: 15 }) : null,
        h('h2', { className: 'mb-card-title', id: p.id ? p.id + '-t' : undefined }, p.title),
        p.meta ? h('span', { className: 'mb-card-meta' }, p.meta) : null,
        p.actions ? h('div', { className: 'mb-card-actions' }, p.actions) : null) : null,
      state === 'stale' ? h('div', { className: 'mb-stale-bar', role: 'status' }, h(Icon, { name: 'clock', size: 13 }), p.staleText || 'Showing last known data') : null,
      body,
      (p.footer || p.footerLink) ? h('footer', { className: 'mb-card-foot' }, p.footer, p.footerLink ? h('a', { href: p.footerLink.href || '#' }, p.footerLink.label, h(Icon, { name: 'arrow-right', size: 13 })) : null) : null);
  }

  /* ------------------------------------------------------------ metric + outcomes */
  function Metric(p) {
    return h('div', { className: cx('mb-metric', p.size === 'sm' && 'mb-metric-sm') },
      h('span', { className: 'mb-eyebrow' }, p.label),
      h('span', { className: 'mb-metric-value' }, p.value, p.unit ? h('small', null, p.unit) : null),
      p.sub ? h('span', { className: 'mb-metric-sub' }, p.sub) : null);
  }
  function OutcomeStrip(p) {
    var days = p.days || [], max = Math.max.apply(null, days.map(function (d) { return d.ok + d.partial + d.fail; }).concat([1]));
    var tot = days.reduce(function (a, d) { return { ok: a.ok + d.ok, partial: a.partial + d.partial, fail: a.fail + d.fail }; }, { ok: 0, partial: 0, fail: 0 });
    var all = tot.ok + tot.partial + tot.fail;
    return h('div', { className: 'mb-outcomes' },
      h('div', { className: 'mb-row', style: { justifyContent: 'space-between' } },
        h('span', { className: 'mb-eyebrow' }, p.label || 'Backup runs · last ' + days.length + ' days'),
        h('span', { className: 'mb-mono mb-t2', style: { fontSize: 11.5 } }, all + ' runs · ' + (all ? (tot.ok / all * 100).toFixed(1) : '0') + '% succeeded')),
      h('div', { className: 'mb-outcomes-bars', role: 'img', 'aria-label': tot.ok + ' succeeded, ' + tot.partial + ' partial, ' + tot.fail + ' failed' }, days.map(function (d, i) {
        var n = d.ok + d.partial + d.fail;
        return h('span', { key: i, title: (d.date || '') + ' · ' + d.ok + ' ok · ' + d.partial + ' partial · ' + d.fail + ' failed' },
          h('i', { className: 'ok', style: { height: (d.ok / max * 100) + '%' } }), h('i', { className: 'partial', style: { height: (d.partial / max * 100) + '%' } }), h('i', { className: 'fail', style: { height: (d.fail / max * 100) + '%' } }),
          h('i', { style: { flex: 1 } }));
      })),
      h('div', { className: 'mb-outcomes-axis' }, h('span', null, p.from || ''), h('span', null, p.to || 'today')),
      h('div', { className: 'mb-legend' },
        h('span', null, h('i', { style: { background: 'color-mix(in srgb, var(--good) 70%, var(--surface))' } }), 'Succeeded ' + tot.ok),
        h('span', null, h('i', { style: { background: 'var(--warning)' } }), 'Partial ' + tot.partial),
        h('span', null, h('i', { style: { background: 'var(--danger)' } }), 'Failed ' + tot.fail)));
  }

  /* ------------------------------------------------------------ health */
  function HealthPanel(p) {
    var s = stateOf('health', p.status || 'healthy');
    return h(F, null,
      h('div', { className: cx('mb-health-top', 'mb-tone-' + s.tone) },
        h('div', { className: 'mb-health-ring' }, h(Icon, { name: s.icon, size: 24 })),
        h('div', { style: { minWidth: 0 } },
          h('p', { className: 'mb-health-verdict' }, h('span', null, s.label), p.verdict ? ' — ' + p.verdict : ''),
          p.summary ? h('div', { className: 'mb-health-sub' }, p.summary) : null)),
      p.issues && p.issues.length ? h('div', { className: 'mb-issues', role: 'list', 'aria-label': 'Active issues' }, p.issues.map(function (it, i) {
        var t = stateOf('severity', it.severity);
        return h('div', { key: i, role: 'listitem', className: cx('mb-issue', 'mb-tone-' + t.tone) },
          h(Icon, { name: t.icon, size: 16 }),
          h('div', { style: { minWidth: 0 } }, h('div', { className: 'mb-issue-title' }, it.title), h('div', { className: 'mb-issue-detail' }, it.detail)),
          it.action ? h(Button, { size: 'sm', href: it.action.href || '#', iconAfter: 'chevron-right' }, it.action.label) : null);
      })) : null,
      p.subsystems ? h('div', { className: 'mb-subsys', role: 'list', 'aria-label': 'Subsystems' }, p.subsystems.map(function (x) {
        return h('div', { key: x.name, role: 'listitem', className: 'mb-subsys-item' },
          h('span', { className: 'mb-eyebrow' }, x.name), h(Badge, { kind: x.kind || 'health', state: x.state, variant: 'dot', label: x.label }), x.detail ? h('small', null, x.detail) : null);
      })) : null,
      p.figures ? h('div', { className: 'mb-health-figs', role: 'list', 'aria-label': 'Key figures' }, p.figures.map(function (f) {
        return h('div', { key: f.label, role: 'listitem', className: f.tone ? 'mb-tone-' + f.tone : undefined }, h(Metric, { label: f.label, value: f.value, unit: f.unit, sub: f.sub, size: 'sm' }));
      })) : null,
      p.outcomes ? h('div', { className: 'mb-outcomes-fill' }, h(OutcomeStrip, p.outcomes)) : null);
  }

  /* ------------------------------------------------------------ storage */
  function StorageOverview(p) {
    var segs = p.segments || [], total = p.total || 1;
    var used = segs.reduce(function (a, s) { return a + s.value; }, 0);
    var L = p.labels || ['Registered disks', 'Known capacity', 'Last good backup'];
    return h(F, null,
      h('div', { className: 'mb-metrics' },
        h(Metric, { label: L[0], value: p.diskCount != null ? p.diskCount : p.disks.length, unit: p.diskUnit, sub: p.disksSub }),
        h(Metric, { label: L[1], value: p.totalLabel, unit: 'TB', sub: p.freeLabel }),
        h(Metric, { label: L[2], value: p.lastBackup, unit: p.lastBackupUnit, sub: p.lastBackupSub })),
      h('div', { className: 'mb-cap' },
        h('div', { className: 'mb-cap-bar', role: 'img', 'aria-label': 'Storage distribution by dataset class' },
          segs.map(function (s) { return h('i', { key: s.label, title: s.label + ': ' + s.value + ' TB', style: { width: (s.value / total * 100) + '%', background: s.color } }); }),
          h('i', { className: 'free', style: { flex: 1 }, title: 'Free (as of last mount): ' + (total - used).toFixed(1) + ' TB' })),
        h('div', { className: 'mb-legend' }, segs.map(function (s) { return h('span', { key: s.label }, h('i', { style: { background: s.color } }), s.label, h('span', { className: 'mb-mono mb-t3' }, s.value + ' TB')); }),
          h('span', null, h('i', { style: { background: 'var(--surface-3)' } }), 'Free', h('span', { className: 'mb-mono mb-t3' }, (total - used).toFixed(1) + ' TB')))),
      h('div', { className: 'mb-cap-rows' }, p.disks.map(function (d) {
        var tone = d.usedPct >= 90 ? 'danger' : d.usedPct >= 80 ? 'warning' : null;
        return h('div', { key: d.id, className: cx('mb-cap-row', tone && 'mb-tone-' + tone) },
          h('span', { className: 'mb-diskid', style: { fontSize: 12 } }, d.id),
          h('span', { className: cx('mb-meter', d.stale && 'is-stale'), role: 'meter', 'aria-valuenow': d.usedPct, 'aria-valuemin': 0, 'aria-valuemax': 100, 'aria-label': d.id + ' used' }, h('i', { style: { width: pct(d.usedPct) } })),
          h('span', { className: 'r', title: d.stale ? 'As of last mount ' + d.asOf : 'Live' }, d.used + ' / ' + d.size + (d.stale ? '*' : '')));
      })),
      p.note ? h('div', { className: 'mb-t3', style: { fontSize: 11.5 } }, p.note) : null);
  }

  /* ------------------------------------------------------------ progress + jobs */
  function Progress(p) {
    return h('div', { className: cx('mb-progress', p.tone && 'mb-tone-' + p.tone) },
      h('div', { className: 'mb-progress-track', role: 'progressbar', 'aria-valuenow': Math.round(p.value), 'aria-valuemin': 0, 'aria-valuemax': 100, 'aria-label': p.label || 'Progress' },
        h('div', { className: cx('mb-progress-fill', p.live && 'is-live'), style: { width: pct(p.value) } })),
      p.hidePct ? null : h('span', { className: 'mb-progress-pct' }, Math.round(p.value) + '%'));
  }
  var DEST_ICON = { disk: 'drive', cloud: 'cloud', landing: 'box' };
  function JobTable(p) {
    return h('div', { className: 'mb-table-wrap' }, h('table', { className: 'mb-table' },
      h('thead', null, h('tr', null, ['Source', 'Destination', 'Status', 'Progress', 'Started', 'Duration', 'Last result'].map(function (c, i) {
        return h('th', { key: c, scope: 'col', className: i === 5 ? 'r' : undefined }, c);
      }))),
      h('tbody', null, (p.jobs || []).map(function (j) {
        var running = j.state === 'running';
        return h('tr', { key: j.id },
          h('td', { 'data-k': 'src', style: { maxWidth: 220 } }, h('div', { className: 'mb-src' }, h('b', null, j.source), h('span', null, j.id + ' · ' + j.sourcePath))),
          h('td', { 'data-k': 'dest' }, h('span', { className: 'mb-dest' }, h(Icon, { name: DEST_ICON[j.destKind || 'disk'], size: 14 }), j.destKind === 'disk' || !j.destKind ? h('span', { className: 'mb-diskid', style: { fontSize: 12 } }, j.dest) : h('span', { className: 'mb-mono' }, j.dest))),
          h('td', { 'data-k': 'state' }, h(Badge, { kind: 'job', state: j.state })),
          h('td', { 'data-k': 'progress', style: { minWidth: 120 } }, j.progress != null ? h(Progress, { value: j.progress, live: running, tone: running ? 'info' : j.state === 'succeeded' ? 'good' : j.state === 'failed' ? 'danger' : 'warning' }) : h('span', { className: 'mb-t3', style: { fontSize: 12 } }, j.progressNote || '—')),
          h('td', { 'data-k': 'start', className: 'mb-mono mb-t2' }, j.start),
          h('td', { 'data-k': 'dur', className: 'mb-mono r' }, j.duration),
          h('td', { 'data-k': 'last' }, j.last ? h(Badge, { kind: 'job', state: j.last, variant: 'dot' }) : h('span', { className: 'mb-t3' }, 'First run')));
      }))));
  }
  function ExecutionTimeline(p) {
    var span = (p.hours || 24);
    return h('div', { className: 'mb-tl', role: 'img', 'aria-label': p.label || 'Backup execution timeline, last 24 hours' },
      h('div', { className: 'mb-tl-head' }, h('span', { className: 'mb-eyebrow' }, p.title || 'Execution · last 24 h'),
        h('div', { className: 'mb-legend' },
          h('span', null, h('i', { style: { background: 'var(--good)' } }), 'Succeeded'), h('span', null, h('i', { style: { background: 'var(--warning)' } }), 'Partial'),
          h('span', null, h('i', { style: { background: 'var(--danger)' } }), 'Failed'), h('span', null, h('i', { style: { background: 'var(--info)' } }), 'Running'),
          h('span', null, h('i', { style: { border: '1px dashed var(--info)' } }), 'Planned'))),
      (p.lanes || []).map(function (l) {
        return h('div', { key: l.name, className: 'mb-tl-lane' }, h('span', { title: l.name }, l.name),
          h('div', { className: 'mb-tl-track' }, l.runs.map(function (r, i) {
            var t = r.state === 'planned' ? 'info' : stateOf('job', r.state).tone;
            return h('i', { key: i, className: cx('mb-tl-run', 'mb-tone-' + t, r.state === 'planned' && 'is-planned'), title: l.name + ' · ' + r.label, style: { left: (r.start / span * 100) + '%', width: (Math.max(.25, r.end - r.start) / span * 100) + '%' } });
          }), p.now != null ? h('i', { className: 'mb-tl-now', style: { left: (p.now / span * 100) + '%' }, title: 'Now' }) : null));
      }),
      h('div', { className: 'mb-tl-axis' }, h('span'), h('div', null, (p.ticks || []).map(function (t) { return h('span', { key: t }, t); }))));
  }

  /* ------------------------------------------------------------ disks */
  function DiskList(p) {
    var sum = p.summary;
    return h(F, null,
      sum ? h('div', { className: 'mb-segment', role: 'list' }, [['connected', 'Connected'], ['offline', 'On shelf'], ['scheduled', 'Scheduled'], ['attention', 'Attention']].map(function (k) {
        var s = stateOf('disk', k[0]);
        return h('div', { key: k[0], role: 'listitem' }, h('b', null, sum[k[0]]), h(Badge, { kind: 'disk', state: k[0], variant: 'dot', label: k[1] }));
      })) : null,
      h('div', { className: 'mb-disks' }, (p.disks || []).map(function (d) {
        var s = stateOf('disk', d.state), off = s.tone === 'offline';
        return h('a', { key: d.id, className: 'mb-disk', href: d.href || '#disk-' + d.id },
          h('span', { className: cx('mb-disk-glyph', 'mb-tone-' + s.tone, off && 'is-offline') }, h(Icon, { name: s.icon === 'loader' ? 'drive' : s.icon, size: 15 })),
          h('span', { className: 'mb-disk-main' },
            h('span', { className: 'mb-disk-line' }, h('span', { className: 'mb-diskid' }, d.id), h('span', { className: 'mb-t3' }, d.serial + ' · ' + d.size)),
            h('span', { className: 'mb-disk-sub' }, d.note)),
          h('span', { className: 'mb-disk-side' }, h(Badge, { kind: 'disk', state: d.state }), h('span', { className: 'mb-mono' }, d.seen)));
      })));
  }

  /* ------------------------------------------------------------ verification */
  function Ring(p) {
    var r = 26, c = 2 * Math.PI * r;
    return h('svg', { className: 'mb-ring', width: 64, height: 64, viewBox: '0 0 64 64', role: 'img', 'aria-label': p.value + '% of data read back' },
      h('circle', { className: 'track', cx: 32, cy: 32, r: r }),
      h('circle', { className: 'val', cx: 32, cy: 32, r: r, strokeDasharray: (p.value / 100 * c) + ' ' + c }),
      h('text', { x: 32, y: 37, textAnchor: 'middle' }, p.value + '%'));
  }
  function VerificationSummary(p) {
    return h(F, null,
      h('div', { className: 'mb-verify-head' }, h(Ring, { value: p.coverage }),
        h('div', { style: { display: 'flex', flexDirection: 'column', gap: 4, minWidth: 0 } },
          h('span', { style: { fontWeight: 500 } }, 'Data read back in the last ' + (p.window || '30 days')),
          h('span', { className: 'mb-t2', style: { fontSize: 12 } }, p.summary),
          p.outstanding ? h(Badge, { kind: 'verify', state: 'overdue', label: p.outstanding }) : null)),
      h('div', { className: 'mb-vrows', role: 'list' }, (p.repos || []).map(function (r) {
        return h('div', { key: r.name, role: 'listitem', className: 'mb-vrow' },
          h('span', { className: 'name', title: r.name }, r.name),
          h('span', { className: 'mb-hist', 'aria-label': 'Last ' + r.history.length + ' checks' }, r.history.map(function (x, i) { return h('i', { key: i, className: x, title: { v: 'Verified', f: 'Failed', o: 'Overdue', '': 'Not run' }[x] }); })),
          h(Badge, { kind: 'verify', state: r.state, detail: r.last }));
      })),
      h('div', { className: 'mb-legend' },
        h('span', null, h('i', { style: { background: 'var(--accent)' } }), 'Verified (data read back)'),
        h('span', null, h('i', { style: { background: 'var(--danger)' } }), 'Failed'),
        h('span', null, h('i', { style: { border: '1px dashed var(--warning)' } }), 'Overdue')));
  }

  /* ------------------------------------------------------------ schedule */
  function ScheduleList(p) {
    return h('div', { className: 'mb-sched', role: 'list' }, (p.items || []).map(function (it, i) {
      var dep = it.requires, ds = dep ? stateOf('disk', dep.state) : null;
      return h('div', { key: i, role: 'listitem', className: cx('mb-sched-item', it.next && 'is-next') },
        h('span', { className: 'mb-sched-when' }, it.time, h('small', null, it.day)),
        h('span', { className: 'mb-sched-what' }, h('b', null, it.title), h('span', { className: 'mb-t3 mb-mono', style: { fontSize: 11 } }, it.detail),
          dep ? h('span', { className: cx('mb-dep', 'mb-tone-' + (dep.ok ? 'good' : 'warning')) }, h(Icon, { name: dep.ok ? 'check' : 'plug', size: 13 }),
            dep.ok ? 'Uses ' : 'Requires ', h('span', { className: 'mb-diskid', style: { fontSize: 11.5 } }, dep.disk), dep.ok ? ' · connected' : ' · on shelf') : null),
        it.countdown ? h('span', { className: 'mb-mono mb-t2', style: { fontSize: 11.5, whiteSpace: 'nowrap' } }, it.countdown) : null);
    }));
  }

  /* ------------------------------------------------------------ catalogue */
  function CatalogueSummary(p) {
    return h(F, null,
      h('div', { className: 'mb-metrics' }, (p.stats || []).map(function (s) { return h(Metric, { key: s.label, label: s.label, value: s.value, unit: s.unit, size: 'sm' }); })),
      h('div', { className: 'mb-cat-list', role: 'list' }, h('span', { className: 'mb-eyebrow' }, 'Largest datasets'), (p.datasets || []).map(function (d) {
        return h('div', { key: d.name, role: 'listitem', className: 'mb-cat-row' }, h('i', { style: { background: d.color } }),
          h('span', { className: 'n', title: d.path }, d.name), h('span', { className: 'mb-mono' }, d.snapshots + ' snaps'), h('span', { className: 'mb-mono' }, d.size));
      })));
  }

  /* ------------------------------------------------------------ sites */
  function SiteTopology(p) {
    var sites = p.sites || [], local = sites[0], remotes = sites.slice(1);
    var W = 380, H = 170, cx0 = 75, cy0 = H / 2;
    return h('div', { className: 'mb-sites' },
      h('svg', { className: 'mb-topo', viewBox: '0 0 ' + W + ' ' + H, role: 'img', 'aria-label': 'Site topology: ' + sites.map(function (s) { return s.name + ' ' + stateOf('site', s.state).label; }).join(', ') },
        remotes.map(function (s, i) {
          var y = remotes.length === 1 ? cy0 : 28 + i * ((H - 56) / (remotes.length - 1)), x = W - 96, tone = stateOf('site', s.state).tone;
          var mx = (cx0 + 65 + x - 46) / 2, my = (cy0 + y) / 2;
          return h('g', { key: s.name },
            h('path', { className: 'link ' + tone, d: 'M' + (cx0 + 65) + ' ' + cy0 + ' C ' + mx + ' ' + cy0 + ', ' + mx + ' ' + y + ', ' + (x - 46) + ' ' + y }),
            h('rect', { className: 'latbg', x: mx - 26, y: my - 8, width: 52, height: 16, rx: 3 }),
            h('text', { className: 'lat', x: mx, y: my + 3.5, textAnchor: 'middle' }, s.latency || '—'),
            h('rect', { className: 'node', x: x - 46, y: y - 18, width: 136, height: 36, rx: 6 }),
            h('circle', { className: 'dot ' + tone, cx: x - 34, cy: y - 5, r: 3.5 }),
            h('text', { className: 'lbl', x: x - 26, y: y - 1.5 }, s.name),
            h('text', { className: 'sub', x: x - 34, y: y + 11 }, s.short));
        }),
        h('rect', { className: 'node local', x: cx0 - 65, y: cy0 - 24, width: 130, height: 48, rx: 6 }),
        h('text', { className: 'lbl', x: cx0 - 53, y: cy0 - 4 }, local.name),
        h('text', { className: 'sub', x: cx0 - 53, y: cy0 + 11 }, local.short)),
      h('div', { className: 'mb-site-list', role: 'list' }, sites.map(function (s) {
        return h('div', { key: s.name, role: 'listitem', className: 'mb-site' }, h('b', null, s.name), h(Badge, { kind: 'site', state: s.state }), h('small', null, s.detail));
      })));
  }

  /* ------------------------------------------------------------ events */
  function EventStream(p) {
    var fs = R.useState('all'), f = fs[0], setF = fs[1];
    var evs = (p.events || []).filter(function (e) { return f === 'all' || (f === 'problems' ? (e.severity === 'warning' || e.severity === 'error') : e.severity === 'audit'); });
    return h(F, null,
      p.filters === false ? null : h('div', { className: 'mb-filters', role: 'group', 'aria-label': 'Filter events', style: { padding: '0 16px 8px' } },
        [['all', 'All'], ['problems', 'Problems'], ['audit', 'Admin']].map(function (x) { return h('button', { key: x[0], type: 'button', className: 'mb-chip', 'aria-pressed': String(f === x[0]), onClick: function () { setF(x[0]); } }, x[1]); })),
      evs.length ? h('ol', { className: 'mb-events', 'aria-live': 'polite' }, evs.map(function (e) {
        var s = stateOf('severity', e.severity);
        return h('li', { key: e.id, className: cx('mb-event', 'mb-tone-' + s.tone, e.isNew && 'is-new') },
          h('time', { dateTime: e.iso, title: e.iso }, e.t), h(Icon, { name: s.icon, size: 14, title: s.label }),
          h('div', { className: 'mb-event-msg' }, e.msg, e.meta ? h('small', null, e.meta) : null));
      })) : h('div', { className: 'mb-card-state', style: { minHeight: 100 } }, h(Icon, { name: 'inbox', size: 20 }), h('b', null, 'No matching events'), h('p', null, 'Nothing in the last 24 h for this filter.')));
  }

  /* ------------------------------------------------------------ alert */
  var TONE_ICON = { good: 'check-circle', warning: 'alert-triangle', danger: 'alert-octagon', info: 'info', verified: 'shield-check', neutral: 'info', offline: 'drive' };
  function Alert(p) {
    var tone = p.tone || 'info';
    return h('div', { className: cx('mb-alert', 'mb-tone-' + tone), role: tone === 'danger' ? 'alert' : 'status' },
      h(Icon, { name: p.icon || TONE_ICON[tone], size: 16 }),
      h('div', { className: 'mb-alert-title' }, p.title),
      p.onClose ? h(Button, { variant: 'ghost', size: 'sm', icon: 'x', 'aria-label': 'Dismiss', onClick: p.onClose, className: 'mb-alert-close' }) : null,
      p.children ? h('div', { className: 'mb-alert-body' }, p.children) : null,
      p.log ? h('pre', null, p.log) : null,
      p.actions ? h('div', { className: 'mb-alert-actions' }, p.actions) : null);
  }

  /* ------------------------------------------------------------ confirm dialog */
  function ConfirmDialog(p) {
    var st = R.useState(''), val = st[0], setVal = st[1];
    var ok = val.trim() === p.confirmText;
    var ref = R.useRef(null);
    R.useEffect(function () { if (!p.inline && ref.current) ref.current.focus(); }, []);
    return h('div', { className: cx('mb-scrim', p.inline && 'is-inline'), onKeyDown: function (e) { if (e.key === 'Escape' && p.onCancel) p.onCancel(); } },
      h('div', { className: 'mb', role: 'alertdialog', 'aria-modal': p.inline ? undefined : 'true', 'aria-labelledby': 'mb-dlg-t', 'aria-describedby': 'mb-dlg-d', style: { width: 'min(560px, 100%)' } },
        h('div', { className: 'mb-dialog' },
          h('div', { className: 'mb-dialog-head' }, h('span', { className: 'mb-ico' }, h(Icon, { name: p.icon || 'trash', size: 17 })),
            h('div', null, h('h2', { id: 'mb-dlg-t' }, p.title), h('p', { id: 'mb-dlg-d' }, p.description))),
          h('div', { className: 'mb-dialog-body' },
            p.details ? h('dl', { className: 'mb-kv' }, Object.keys(p.details).map(function (k) { return h(F, { key: k }, h('dt', null, k), h('dd', null, p.details[k])); })) : null,
            p.impact ? h('div', { className: 'mb-impact' }, h(Icon, { name: 'alert-octagon', size: 15 }), h('span', null, p.impact)) : null,
            h('div', { className: 'mb-field' },
              h('label', { htmlFor: 'mb-dlg-in' }, 'Type ', h('code', null, p.confirmText), ' to confirm'),
              h('input', { id: 'mb-dlg-in', ref: ref, className: cx('mb-input', ok && 'is-ok'), value: val, autoComplete: 'off', spellCheck: false, placeholder: p.confirmText, onChange: function (e) { setVal(e.target.value); } }),
              h('span', { className: cx('mb-hint', ok && 'ok'), 'aria-live': 'polite' }, ok ? 'Matches. The action is enabled.' : 'Must match exactly, including case.'))),
          h('div', { className: 'mb-dialog-foot' },
            h('span', { className: 'mb-audit' }, h(Icon, { name: 'logs', size: 13 }), 'Written to the audit log'),
            h(Button, { variant: 'ghost', onClick: p.onCancel }, 'Cancel'),
            h(Button, { variant: 'danger', icon: p.icon || 'trash', disabled: !ok, onClick: p.onConfirm }, p.actionLabel || 'Confirm')))));
  }

  /* ------------------------------------------------------------ app shell */
  var NAV = [
    ['overview', 'Overview', 'overview'], ['disks', 'Disk Inventory', 'drive'], ['sources', 'Sources', 'box'], ['jobs', 'Backup Jobs', 'jobs'], ['schedules', 'Schedules', 'calendar'],
    ['verification', 'Verification', 'shield-check'], ['catalogue', 'Storage Catalogue', 'catalogue'], ['sites', 'Sites & Federation', 'sites'],
    ['logs', 'Activity Logs', 'logs'], ['notifications', 'Notifications', 'bell'], ['settings', 'Settings', 'settings']
  ];
  var GROUPS = { overview: 'Operate', verification: 'Assure', logs: 'System' };
  var MOBILE = [['overview', 'Overview', 'overview'], ['disks', 'Disks', 'drive'], ['jobs', 'Jobs', 'jobs'], ['logs', 'Activity', 'logs'], ['more', 'More', 'menu']];
  function AppShell(p) {
    var cs = R.useState(!!p.collapsed), collapsed = cs[0], setCollapsed = cs[1];
    var ss = R.useState(p.site || (p.sites && p.sites[0] && p.sites[0].name)), site = ss[0], setSite = ss[1];
    var hs = stateOf('health', (p.health && p.health.state) || 'healthy');
    var counts = p.counts || {};
    var user = p.user || { name: 'Admin', initials: 'AD', role: 'Administrator' };
    return h('div', { className: 'mb mb-shell-host' }, h('div', { className: cx('mb-shell', collapsed && 'is-collapsed') },
      h('aside', { className: 'mb-side', 'aria-label': 'Primary' },
        h('div', { className: 'mb-side-top' }, h(Logo, { size: 26, href: '#overview' }),
          h(Button, { variant: 'ghost', size: 'sm', icon: 'panel-left', 'aria-label': collapsed ? 'Expand sidebar' : 'Collapse sidebar', 'aria-expanded': !collapsed, onClick: function () { setCollapsed(!collapsed); } })),
        h('nav', null, h('ul', { className: 'mb-nav' }, NAV.map(function (n) {
          var c = counts[n[0]];
          return h(F, { key: n[0] }, GROUPS[n[0]] ? h('li', { className: 'mb-nav-group mb-eyebrow', 'aria-hidden': 'true' }, GROUPS[n[0]]) : null,
            h('li', null, h('a', { href: '#' + n[0], 'aria-current': p.active === n[0] ? 'page' : undefined, title: collapsed ? n[1] : undefined },
              h(Icon, { name: n[2], size: 16 }), h('span', { className: 'lbl' }, n[1]),
              c ? h('span', { className: cx('count', c.tone && 'mb-tone-' + c.tone), 'aria-label': c.label }, c.n) : null)));
        }))),
        h('div', { className: 'mb-side-foot' }, h('span', { className: 'mb-mono' }, p.version || 'magpiebox 0.6.0 · restic 0.17.3'))),
      h('div', { className: 'mb-main' },
        h('header', { className: 'mb-top' },
          h('div', { className: 'mb-crumb' }, (p.crumbs || []).map(function (c) { return h(F, { key: c }, h('span', { className: 'hide-sm' }, c), h(Icon, { name: 'chevron-right', size: 13, className: 'hide-sm' })); }), h('h1', null, p.title || 'Overview')),
          p.topExtra || null,
          p.sample ? h('span', { className: 'mb-sample hide-sm', title: 'All figures on this page are sample data, not live telemetry' }, h(Icon, { name: 'info', size: 12 }), 'Sample data') : null,
          h('div', { className: 'mb-top-spacer' }),
          p.sites ? h(Menu, { width: 280, items: [{ heading: 'Hubs' }].concat(p.sites.map(function (s) {
            return { label: s.name, meta: stateOf('site', s.state).label, checked: s.name === site, onSelect: function () { setSite(s.name); if (p.onSiteChange) p.onSiteChange(s.name); } };
          })), renderTrigger: function (t) {
            return h('button', Object.assign({ type: 'button', className: 'mb-selector', 'aria-label': 'Current hub: ' + site }, t), h(Icon, { name: 'server', size: 14 }), h('span', { className: 'mb-mono' }, site), h(Icon, { name: 'chevron-down', size: 13 }));
          } }) : null,
          p.health ? h('a', { className: cx('mb-health-pill', 'mb-tone-' + hs.tone, 'hide-sm'), href: '#health', title: 'Global infrastructure health' }, h(Icon, { name: hs.icon, size: 14 }), hs.label, p.health.detail ? h('span', { className: 'mb-mono hide-md' }, p.health.detail) : null) : null,
          h(Menu, { width: 320, items: [{ heading: 'Notifications' }].concat((p.notifications || []).map(function (n) {
            var s = stateOf('severity', n.severity);
            return { render: function () { return h('a', { className: 'mb-menu-item', href: n.href || '#', style: { alignItems: 'flex-start', textDecoration: 'none' } }, h('span', { className: 'mb-tone-' + s.tone, style: { color: 'var(--t)', marginTop: 1 } }, h(Icon, { name: s.icon, size: 15 })), h('span', { style: { display: 'flex', flexDirection: 'column' } }, h('span', null, n.title), h('small', { style: { margin: 0, color: 'var(--text-3)' } }, n.time))); } };
          })).concat([{ sep: true }, { label: 'All notifications', icon: 'bell', onSelect: function () { location.hash = 'notifications'; } }]), renderTrigger: function (t) {
            return h('button', Object.assign({ type: 'button', className: 'mb-btn mb-btn-ghost mb-btn-icon', style: { position: 'relative' }, 'aria-label': 'Notifications' + ((p.notifications || []).length ? ', ' + p.notifications.length + ' unread' : '') }, t), h(Icon, { name: 'bell', size: 16 }), (p.notifications || []).length ? h('span', { className: 'mb-iconbtn-dot' }) : null);
          } }),
          p.onToggleTheme ? h(Button, { variant: 'ghost', icon: p.theme === 'light' ? 'moon' : 'sun', 'aria-label': 'Switch to ' + (p.theme === 'light' ? 'dark' : 'light') + ' theme', onClick: p.onToggleTheme, className: 'hide-sm' }) : null,
          h(Menu, { width: 220, items: [{ render: function () { return h('div', { style: { padding: '6px 8px 8px' } }, h('div', { style: { fontWeight: 600 } }, user.name), h('div', { className: 'mb-mono mb-t3', style: { fontSize: 11 } }, user.role)); } }, { sep: true }, { label: 'Account & API tokens', icon: 'key', onSelect: function () { location.hash = 'settings'; } }, { label: 'Sign out', icon: 'logout', onSelect: function () { location.hash = 'signout'; } }],
            renderTrigger: function (t) { return h('button', Object.assign({ type: 'button', className: 'mb-btn mb-btn-ghost mb-btn-icon', 'aria-label': 'Account menu for ' + user.name }, t), h('span', { className: 'mb-avatar' }, user.initials)); } })),
        h('main', { className: 'mb-content', id: 'main' }, p.children),
        h('nav', { className: 'mb-mobile-nav', 'aria-label': 'Primary' }, MOBILE.map(function (m) {
          return h('a', { key: m[0], href: '#' + m[0], 'aria-current': p.active === m[0] ? 'page' : undefined }, h(Icon, { name: m[2], size: 18 }), m[1]);
        })))));
  }

  window.MB = Object.assign(window.MB || {}, {
    Icon: Icon, Mark: Mark, Logo: Logo, Button: Button, Badge: Badge, BentoGrid: BentoGrid, BentoCard: BentoCard, Metric: Metric,
    HealthPanel: HealthPanel, OutcomeStrip: OutcomeStrip, StorageOverview: StorageOverview, Progress: Progress, JobTable: JobTable,
    ExecutionTimeline: ExecutionTimeline, DiskList: DiskList, VerificationSummary: VerificationSummary, ScheduleList: ScheduleList,
    CatalogueSummary: CatalogueSummary, SiteTopology: SiteTopology, EventStream: EventStream, Alert: Alert, ConfirmDialog: ConfirmDialog,
    Menu: Menu, AppShell: AppShell, stateOf: stateOf, states: S, icons: Object.keys(P)
  });
})();
